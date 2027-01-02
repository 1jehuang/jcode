use super::*;
use crate::gateway::*;
use jcode_form_wire::{Channel, HISTORY_MIME, Tag, take};
use serde_json::{Value, json};

const HEADER: &str = "x-jcode-phone-history-prefix";
const ID: &str = "session_finch_1770000000000_cafe000000000000";
const TURN: &str = "a57c7591-f4e0-45ab-bc30-1c5af41f2092";

#[test]
fn offers_are_bounded_canonical_and_single() {
    let digest = "ab".repeat(32);
    for invalid in [
        "v2:2048",
        "v1:2047",
        "v1:524289",
        "v1:+2048",
        "v1:02048",
        "v1:0",
    ] {
        assert!(!Viewer::default().record(HEADER, &format!("{invalid}:{digest}")));
    }
    for invalid in [digest.to_uppercase(), "ab".repeat(31), "z".repeat(64)] {
        assert!(!Viewer::default().record(HEADER, &format!("v1:2048:{invalid}")));
    }
    for n in [2048, 524288] {
        let mut viewer = Viewer::default();
        let offer = format!("v1:{n}:{digest}");
        assert!(viewer.record(HEADER, &offer));
        assert!(!viewer.record(HEADER, &offer));
    }
}

#[tokio::test]
async fn authenticated_active_projection_round_trips_exactly() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("synthetic"));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let handlers = GatewayHandlers {
        turn_executor: Some(Arc::new(move |_, _, _| {
            let tx = tx.clone();
            Box::pin(async move {
                let (finish, wait) = tokio::sync::oneshot::channel();
                assert!(tx.send((live_event_reporter().unwrap(), finish)).is_ok());
                wait.await?;
                Ok(TurnResult {
                    context: None,
                    response: "done".into(),
                    served_account: None,
                    usage: None,
                })
            })
        })),
        ..Default::default()
    };
    let gateway = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse()?,
        root.path().into(),
        "unused".into(),
        signer.clone(),
        handlers,
    )
    .await?;
    let url = format!("http://{}/v1/sessions/{ID}", gateway.addr());
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()?;
    let grant = |tenant| signer.issue(&TenantId::remote(tenant).unwrap(), "anthropic", 600);
    let post = client.post(format!("{url}/turn"))
        .header(GRANT_HEADER, grant("owner").expose()).header(TURN_ID_HEADER, TURN)
        .json(&json!({"provider":"anthropic", "prompt":"review", "context":{"system":"private-policy"}}));
    let turn = tokio::spawn(post.send());
    let (report, finish) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await?
        .unwrap();
    report(LiveTurnEvent::Text {
        text: "界x".repeat(16384),
    });
    report(LiveTurnEvent::Reasoning {
        text: "private-reasoning".into(),
    });
    report(LiveTurnEvent::ToolStart {
        id: "check".into(),
        name: "read".into(),
    });
    let get = |tenant| {
        client
            .get(format!("{url}/continuity"))
            .header(GRANT_HEADER, grant(tenant).expose())
            .header("x-jcode-continuity-view", "mobile")
            .header("x-jcode-phone-tool-intents", "1")
            .header("x-jcode-phone-tool-metrics", "1")
    };
    let first = get("owner")
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    let old: Active = serde_json::from_slice(&first)?;
    let history = old.history.get().as_bytes();
    let cached = &history[..history.len() - 1024];
    let mut hash = Sha256::new();
    hash.update(format!("owner\0{ID}\0\0{TURN}\0{}\0", old.cursor));
    hash.update(cached);
    let offer = format!("v1:{}:{}", cached.len(), hex::encode(hash.finalize()));
    let poll = |tenant, cursor: &str| {
        get(tenant)
            .header("x-jcode-continuity-known", cursor)
            .header(HEADER, &offer)
    };
    assert_eq!(poll("another", old.cursor).send().await?.status(), 404);
    let same = poll("owner", old.cursor).send().await?.error_for_status()?;
    assert!(!same.headers().contains_key(HEADER));
    assert!(same.json::<Value>().await?.get("history").is_none());
    report(LiveTurnEvent::ToolDone {
        id: "check".into(),
        output: "private-output".into(),
        is_error: true,
    });
    report(LiveTurnEvent::Text {
        text: "résumé 🗺".into(),
    });
    let plain = get("owner")
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    assert!(!std::str::from_utf8(&plain)?.contains("private-"));
    for miss in [
        get("owner")
            .header("x-jcode-continuity-known", old.cursor)
            .header(HEADER, format!("v1:{}:{}", cached.len(), "0".repeat(64))),
        poll("owner", &"f".repeat(64)),
        poll("owner", old.cursor).header("x-jcode-phone-local", "1"),
    ] {
        let fallback = miss.send().await?.error_for_status()?;
        assert_eq!(fallback.headers()["content-type"], "application/json");
        assert!(!fallback.headers().contains_key(HEADER));
        assert_eq!(fallback.bytes().await?, plain);
    }
    let delta = poll("owner", old.cursor).send().await?.error_for_status()?;
    assert_eq!(delta.headers()["content-type"], HISTORY_MIME);
    assert_eq!(delta.headers()["cache-control"], "no-store");
    assert_eq!(delta.headers()[HEADER], offer);
    let frame = delta.bytes().await?;
    let mut input = frame.as_ref();
    let (a, head) = take(&mut input, Channel::History, MAX_JSON)?;
    let (b, suffix) = take(&mut input, Channel::History, MAX_JSON)?;
    assert_eq!((a, b, input.len()), (Tag::Head, Tag::Suffix, 0));
    assert_eq!([head, cached, suffix].concat(), plain.as_ref());
    assert!(frame.len() * 20 < plain.len());
    println!(
        "active history response bytes: json={} form={} prefix={} offer_line={}",
        plain.len(),
        frame.len(),
        cached.len(),
        HEADER.len() + offer.len() + 4
    );
    finish.send(()).unwrap();
    turn.await??.error_for_status()?;
    Ok(())
}
