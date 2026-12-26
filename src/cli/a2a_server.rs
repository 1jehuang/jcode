//! Opt-in loopback A2A binding. Each request is an independent, tool-free completion.
use super::provider_init::{ProviderChoice, init_provider_for_run};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
    routing::{get, post},
};
use futures::{FutureExt, StreamExt, future::BoxFuture, stream};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::VecDeque, convert::Infallible, net::Ipv4Addr, sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex, watch};
use uuid::Uuid;

const MAX_TASKS: usize = 128;
const MAX_ACTIVE: usize = 4;
const MAX_BODY: usize = 64 * 1024;
const MAX_OUTPUT: usize = 256 * 1024;

type Worker = Arc<dyn Fn(String) -> BoxFuture<'static, anyhow::Result<String>> + Send + Sync>;

struct Server {
    worker: Worker,
    url: String,
    token_hash: [u8; 32],
    tasks: Mutex<VecDeque<Arc<Task>>>,
}

pub(super) async fn serve(
    port: u16,
    token: String,
    choice: &ProviderChoice,
    model: Option<&str>,
) -> anyhow::Result<()> {
    // Resolve the provider once, before listening. Never enter the agent loop or
    // tool registry. Native agent backends can ignore an empty tool list.
    let provider = init_provider_for_run(choice, model, false).await?;
    anyhow::ensure!(
        !provider.owns_agent_loop() && !provider.relays_remote_agent_activity(),
        "A2A requires an inference-only provider"
    );
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    let url = format!("http://{}/a2a", listener.local_addr()?);
    eprintln!("Jcode A2A listening at {url}");
    let server = Arc::new(Server {
        worker: Arc::new(move |prompt| {
            let provider = provider.clone();
            async move {
                crate::provider::collect_bounded_completion(
                    provider.as_ref(),
                    &prompt,
                    "Answer from the supplied text only. You have no tools.",
                    MAX_OUTPUT,
                )
                .await
                .map(|(text, _)| text)
            }
            .boxed()
        }),
        url,
        token_hash: Sha256::digest(token).into(),
        tasks: Mutex::default(),
    });
    axum::serve(listener, routes(server)).await?;
    Ok(())
}

fn routes(server: Arc<Server>) -> Router {
    Router::new()
        .route("/.well-known/agent-card.json", get(card))
        .route("/a2a", post(rpc))
        .route("/", post(rpc))
        .with_state(server)
}

async fn card(State(server): State<Arc<Server>>, headers: HeaderMap) -> Response {
    let mut card = json!({"name":"Jcode","version":env!("CARGO_PKG_VERSION"),"description":"Single-turn text assistance without tools",
        "capabilities":{"streaming":true},"defaultInputModes":["text/plain"],"defaultOutputModes":["text/plain"],
        "skills":[{"id":"coding","name":"Coding assistance","description":"Answer programming questions from supplied text","tags":["code"]}]});
    match headers.get("a2a-version").map(|v| v.as_bytes()) {
        Some(b"0.3" | b"0.3.0") => {
            card["protocolVersion"] = json!("0.3.0");
            card["url"] = json!(server.url);
            card["preferredTransport"] = json!("JSONRPC");
            card["securitySchemes"] = json!({"bearer":{"type":"http","scheme":"bearer"}});
            card["security"] = json!([{"bearer":[]}]);
        }
        None | Some(b"1.0" | b"1.0.0") => {
            card["supportedInterfaces"] =
                json!([{"url":server.url,"protocolBinding":"JSONRPC","protocolVersion":"1.0"}]);
            card["securitySchemes"] =
                json!({"bearer":{"httpAuthSecurityScheme":{"scheme":"bearer"}}});
            card["securityRequirements"] = json!([{"schemes":{"bearer":{"list":[]}}}]);
        }
        _ => return StatusCode::BAD_REQUEST.into_response(),
    }
    ([("vary", "A2A-Version")], Json(card)).into_response()
}

struct Task {
    id: String,
    context: String,
    outcome: watch::Sender<Option<Outcome>>,
}

enum Outcome {
    Completed(String),
    Failed,
    Canceled,
}

impl Task {
    // Cancellation and completion race for the same single terminal transition.
    fn finish(&self, outcome: Outcome) -> bool {
        self.outcome.send_if_modified(|slot| {
            if slot.is_some() {
                return false;
            }
            *slot = Some(outcome);
            true
        })
    }

    async fn wait(&self) {
        let mut rx = self.outcome.subscribe();
        let _ = rx.wait_for(Option::is_some).await;
    }

    async fn run(self: Arc<Self>, worker: Worker, prompt: String) {
        let completion = std::panic::AssertUnwindSafe(worker(prompt)).catch_unwind();
        let result = tokio::select! {
            biased;
            _ = self.wait() => return,
            result = tokio::time::timeout(Duration::from_secs(300), completion) => result,
        };
        self.finish(match result {
            Ok(Ok(Ok(text))) if !text.trim().is_empty() && text.len() <= MAX_OUTPUT => {
                Outcome::Completed(text)
            }
            _ => Outcome::Failed,
        });
    }

    fn snapshot(&self, legacy: bool) -> Value {
        let outcome = self.outcome.borrow();
        let state = match outcome.as_ref() {
            None => "working",
            Some(Outcome::Completed(_)) => "completed",
            Some(Outcome::Canceled) => "canceled",
            Some(Outcome::Failed) => "failed",
        };
        let state = if legacy {
            state.to_owned()
        } else {
            format!("TASK_STATE_{}", state.to_ascii_uppercase())
        };
        let mut task = json!({"id":self.id,"contextId":self.context,"status":{"state":state}});
        if legacy {
            task["kind"] = json!("task");
        }
        if let Some(Outcome::Completed(text)) = outcome.as_ref() {
            let mut part = json!({"text":text});
            if legacy {
                part["kind"] = json!("text");
            }
            task["artifacts"] = json!([{"artifactId":self.id,"parts":[part]}]);
        }
        task
    }

    fn stream(self: Arc<Self>, id: Value, legacy: bool, initial: Value) -> Response {
        let first = stream::iter([event(&id, wrap(initial, legacy, "task"))]);
        let updates=stream::once(async move {
            self.wait().await;
            let mut task=self.snapshot(legacy);
            let mut events=Vec::new();
            if let Some(artifact)=task.pointer_mut("/artifacts/0") {
                let mut update=json!({"taskId":self.id,"contextId":self.context,"artifact":artifact.take(),"lastChunk":true,"append":false});
                if legacy { update["kind"]=json!("artifact-update"); }
                events.push(event(&id,wrap(update,legacy,"artifactUpdate")));
            }
            let mut status=json!({"taskId":self.id,"contextId":self.context,"status":task["status"]});
            if legacy {status["kind"]=json!("status-update");status["final"]=json!(true);}
            events.push(event(&id,wrap(status,legacy,"statusUpdate")));
            stream::iter(events)
        }).flatten();
        Sse::new(first.chain(updates))
            .keep_alive(KeepAlive::default())
            .into_response()
    }
}

fn wrap(value: Value, legacy: bool, key: &str) -> Value {
    if legacy { value } else { json!({(key):value}) }
}
fn success(id: &Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}
fn event(id: &Value, result: Value) -> Result<Event, Infallible> {
    Ok(Event::default().data(success(id, result).to_string()))
}
fn error(id: &Value, code: i32, message: &str) -> Response {
    Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})).into_response()
}

async fn rpc(State(server): State<Arc<Server>>, request: Request) -> Response {
    let authorized = request
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .is_some_and(|(scheme, token)| {
            scheme.eq_ignore_ascii_case("bearer")
                && bool::from(server.token_hash.ct_eq(&Sha256::digest(token)))
        });
    if !authorized {
        return (StatusCode::UNAUTHORIZED, [("www-authenticate", "Bearer")]).into_response();
    }
    let (parts, body) = request.into_parts();
    let Ok(bytes) = to_bytes(body, MAX_BODY).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Ok(req) = serde_json::from_slice::<Value>(&bytes) else {
        return error(&Value::Null, -32700, "Parse error");
    };
    let id = &req["id"];
    if req["jsonrpc"] != "2.0" || !(id.is_string() || id.is_number()) || !req["method"].is_string()
    {
        return error(&Value::Null, -32600, "Invalid request");
    }
    let method = req["method"].as_str().unwrap_or_default();
    let legacy = method.contains('/');
    match parts.headers.get("a2a-version").map(|v| v.as_bytes()) {
        None => {}
        Some(b"0.3" | b"0.3.0") if legacy => {}
        Some(b"1.0" | b"1.0.0") if !legacy => {}
        _ => return error(id, -32009, "Unsupported A2A version"),
    }
    let params = &req["params"];
    let invalid = || error(id, -32602, "Invalid params");
    match method {
        "tasks/get" | "GetTask" | "tasks/cancel" | "CancelTask" => {
            let Some(key) = params["id"].as_str() else {
                return invalid();
            };
            let Some(task) = server
                .tasks
                .lock()
                .await
                .iter()
                .find(|t| t.id == key)
                .cloned()
            else {
                return error(id, -32001, "Task not found");
            };
            if matches!(method, "tasks/cancel" | "CancelTask") && !task.finish(Outcome::Canceled) {
                return error(id, -32002, "Task not cancelable");
            }
            Json(success(id, task.snapshot(legacy))).into_response()
        }
        "SendMessage"
        | "SendStreamingMessage"
        | "message/send"
        | "message/stream"
        | "tasks/send"
        | "tasks/sendSubscribe" => {
            let message = &params["message"];
            if message["role"] != if legacy { "user" } else { "ROLE_USER" } {
                return invalid();
            }
            if !message["taskId"].is_null() {
                return error(id, -32004, "Task continuation is not supported");
            }
            let config = &params["configuration"];
            if !config["taskPushNotificationConfig"].is_null()
                || !config["pushNotificationConfig"].is_null()
            {
                return error(id, -32003, "Push notifications are not supported");
            }
            let Some(parts) = message["parts"].as_array() else {
                return invalid();
            };
            let mut prompt = String::new();
            for part in parts {
                let Some(text) = part["text"].as_str() else {
                    return error(id, -32005, "Only text is supported");
                };
                if !part["kind"].is_null() && part["kind"] != "text" {
                    return error(id, -32005, "Only text is supported");
                }
                if !prompt.is_empty() {
                    prompt.push('\n');
                }
                prompt.push_str(text);
            }
            if prompt.trim().is_empty() {
                return invalid();
            }
            let context = match message.get("contextId") {
                None => Uuid::new_v4().to_string(),
                Some(Value::String(s)) if !s.is_empty() && s.len() <= 512 => s.clone(),
                _ => return invalid(),
            };
            let task = Arc::new(Task {
                id: Uuid::new_v4().to_string(),
                context,
                outcome: watch::channel(None).0,
            });
            let mut tasks = server.tasks.lock().await;
            if tasks
                .iter()
                .filter(|t| t.outcome.borrow().is_none())
                .count()
                >= MAX_ACTIVE
            {
                return error(id, -32000, "Server busy");
            }
            if tasks.len() >= MAX_TASKS
                && let Some(index) = tasks.iter().position(|t| t.outcome.borrow().is_some())
            {
                tasks.remove(index);
            }
            tasks.push_back(task.clone());
            drop(tasks);
            let initial = task.snapshot(legacy);
            tokio::spawn(task.clone().run(server.worker.clone(), prompt));
            if matches!(
                method,
                "SendStreamingMessage" | "message/stream" | "tasks/sendSubscribe"
            ) {
                return task.stream(id.clone(), legacy, initial);
            }
            let immediate = if legacy {
                config["blocking"] != true
            } else {
                config["returnImmediately"] == true
            };
            let result = if immediate {
                initial
            } else {
                task.wait().await;
                task.snapshot(legacy)
            };
            Json(success(id, wrap(result, legacy, "task"))).into_response()
        }
        _ => error(id, -32601, "Method not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    fn server() -> Arc<Server> {
        Arc::new(Server {
            worker: Arc::new(|prompt| async move { Ok(prompt) }.boxed()),
            token_hash: Sha256::digest("test-token").into(),
            url: "http://127.0.0.1:8080/a2a".into(),
            tasks: Mutex::default(),
        })
    }

    async fn call(server: &Arc<Server>, method: &str, params: Value) -> Response {
        let req = json!({"jsonrpc":"2.0","id":"request","method":method,"params":params});
        let request = Request::builder()
            .header("authorization", "Bearer test-token")
            .body(Body::from(req.to_string()))
            .unwrap();
        rpc(State(server.clone()), request).await
    }

    async fn body(response: Response) -> String {
        String::from_utf8(
            to_bytes(response.into_body(), MAX_BODY)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap()
    }
    async fn decode(response: Response) -> Value {
        serde_json::from_str(&body(response).await).unwrap()
    }

    #[tokio::test]
    async fn client_discovers_streams_and_retrieves_the_same_task() {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let mut state = server();
        Arc::get_mut(&mut state).unwrap().url = format!("{base}/a2a");
        let worker =
            tokio::spawn(async move { axum::serve(listener, routes(state)).await.unwrap() });
        let updates = std::sync::Mutex::new(Vec::new());
        let streamed = crate::a2a::request(
            &base,
            Some("test-token"),
            "stream",
            Some("hello"),
            None,
            Some("ctx"),
            &|event| updates.lock().unwrap().push(event),
        )
        .await
        .unwrap();
        assert_eq!(streamed["artifacts"][0]["parts"][0]["text"], "hello");
        assert_eq!(streamed["status"]["state"], "completed");
        assert_eq!(updates.into_inner().unwrap().len(), 3);
        let fetched = crate::a2a::request(
            &base,
            Some("test-token"),
            "get",
            None,
            streamed["id"].as_str(),
            None,
            &|_| {},
        )
        .await
        .unwrap();
        assert_eq!(fetched, streamed);
        worker.abort();
    }

    #[tokio::test]
    async fn public_cards_advertise_auth_but_do_not_disclose_secrets() {
        let server = server();
        let v1 = decode(card(State(server.clone()), HeaderMap::new()).await).await;
        assert_eq!(v1["supportedInterfaces"][0]["url"], server.url);
        assert_eq!(
            v1["securitySchemes"]["bearer"]["httpAuthSecurityScheme"]["scheme"],
            "bearer"
        );
        let mut headers = HeaderMap::new();
        headers.insert("a2a-version", "0.3".parse().unwrap());
        let v03 = decode(card(State(server.clone()), headers).await).await;
        assert_eq!(v03["url"], server.url);
        assert_eq!(v03["securitySchemes"]["bearer"]["scheme"], "bearer");
        for value in [v1, v03] {
            assert!(!value.to_string().contains("test-token"));
        }
        for auth in [None, Some("Bearer wrong"), Some("Basic test-token")] {
            let mut request = Request::builder();
            if let Some(value) = auth {
                request = request.header("authorization", value);
            }
            assert_eq!(
                rpc(State(server.clone()), request.body(Body::empty()).unwrap())
                    .await
                    .status(),
                StatusCode::UNAUTHORIZED
            );
        }
    }

    #[tokio::test]
    async fn blocking_send_returns_artifact_and_get_returns_bare_task() {
        let server = server();
        let params = json!({"message":{"role":"ROLE_USER","messageId":"m","contextId":"ctx","parts":[{"text":"-v"},{"text":"hello"}]}});
        let response = decode(call(&server, "SendMessage", params).await).await;
        let task = &response["result"]["task"];
        assert_eq!(task["contextId"], "ctx");
        assert_eq!(task["status"]["state"], "TASK_STATE_COMPLETED");
        assert_eq!(task["artifacts"][0]["parts"][0]["text"], "-v\nhello");
        let lookup = json!({"id":task["id"]});
        assert_eq!(
            &decode(call(&server, "GetTask", lookup.clone()).await).await["result"],
            task
        );
        assert_eq!(
            decode(call(&server, "CancelTask", lookup).await).await["error"]["code"],
            -32002
        );
    }

    #[tokio::test]
    async fn legacy_cancel_stops_worker_and_cannot_be_overwritten() {
        let mut server = server();
        Arc::get_mut(&mut server).unwrap().worker =
            Arc::new(|_| futures::future::pending().boxed());
        let params = json!({"message":{"role":"user","parts":[{"kind":"text","text":"test"}]},"configuration":{"blocking":false}});
        let task = decode(call(&server, "message/send", params).await).await;
        assert_eq!(task["result"]["status"]["state"], "working");
        let lookup = json!({"id":task["result"]["id"]});
        let canceled = decode(call(&server, "tasks/cancel", lookup.clone()).await).await;
        assert_eq!(canceled["result"]["status"]["state"], "canceled");
        let task = server.tasks.lock().await.front().unwrap().clone();
        assert!(!task.finish(Outcome::Completed("too late".into())));
        assert_eq!(
            decode(call(&server, "tasks/get", lookup).await).await,
            canceled
        );
        tokio::task::yield_now().await;
        assert_eq!(Arc::strong_count(&task), 2);
    }

    #[tokio::test]
    async fn streams_have_initial_task_artifact_and_final_status() {
        for (method, role) in [
            ("SendStreamingMessage", "ROLE_USER"),
            ("message/stream", "user"),
        ] {
            let response = call(
                &server(),
                method,
                json!({"message":{"role":role,"parts":[{"text":"hello"}]}}),
            )
            .await;
            assert_eq!(response.headers()["content-type"], "text/event-stream");
            let events: Vec<Value> = body(response)
                .await
                .lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .map(|s| serde_json::from_str(s).unwrap())
                .collect();
            assert_eq!(events.len(), 3);
            if role == "user" {
                assert_eq!(events[0]["result"]["kind"], "task");
                assert_eq!(events[1]["result"]["kind"], "artifact-update");
                assert_eq!(events[2]["result"]["final"], true);
            } else {
                assert_eq!(
                    events[0]["result"]["task"]["status"]["state"],
                    "TASK_STATE_WORKING"
                );
                assert_eq!(
                    events[1]["result"]["artifactUpdate"]["artifact"]["parts"][0]["text"],
                    "hello"
                );
                assert_eq!(
                    events[2]["result"]["statusUpdate"]["status"]["state"],
                    "TASK_STATE_COMPLETED"
                );
            }
        }
    }
}
