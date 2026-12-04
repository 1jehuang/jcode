//! Device operations shared by the ordinary and sandbox-capable env tools.
//!
//! A serverless session keeps its agent loop in the runtime while workspace
//! tools run in an execution environment (the user's laptop, jcode cloud, a
//! sandbox). Environments come and go: a laptop sleeps, a network drops.
//! `wait` parks the tool call on a connection event instead of polling, so
//! the model is not called (and no tokens are spent) until an environment is
//! back or the timeout expires.

use super::{Tool, ToolContext, ToolOutput, remote_exec};
use anyhow::{Result, bail};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

const DEFAULT_WAIT_SECONDS: u64 = 600;
const MAX_WAIT_SECONDS: u64 = 60 * 60;

/// A parallel container cannot sequence a route change before a workspace
/// command. Refuse it before batch dispatch, including qualified tool names.
pub(super) fn check_subcall(session: &str, name: &str, input: &Value) -> Result<()> {
    if remote_exec::reserved_worker_scope(session)
        && super::Registry::resolve_tool_name_for_session(session, name) == "env"
        && (input["action"] == "switch"
            || (input["action"] == "sandbox" && input["operation"] != "status"))
    {
        bail!(
            "Call env separately and verify the active environment before running workspace tools."
        );
    }
    Ok(())
}

pub struct EnvTool;

impl EnvTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for EnvTool {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Deserialize)]
struct EnvInput {
    action: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    timeout_seconds: Option<u64>,
}

fn render(session: &str) -> String {
    let envs = remote_exec::list_envs(session);
    if envs.is_empty() {
        if remote_exec::reserved_worker_scope(session) {
            return "No execution environment is attached. Serverless chat still works. Workspace tools never run on the gateway.".into();
        }
        return format!(
            "No remote execution environments are registered for this session. Tools run in `{}` (this runtime).",
            remote_exec::LOCAL_ENV_NAME
        );
    }
    let mut out = String::from("Execution environments:\n");
    for env in envs {
        out.push_str(&format!(
            "- {}{}: {}",
            env.name,
            if env.active { " (active)" } else { "" },
            if env.online { "online" } else { "offline" },
        ));
        if let Some(dir) = &env.working_dir {
            out.push_str(&format!(", cwd {}", dir.display()));
        }
        if let Some(secs) = env.connected_secs_ago {
            out.push_str(&format!(", last connected {secs}s ago"));
        }
        out.push('\n');
    }
    out
}

#[async_trait]
impl Tool for EnvTool {
    fn name(&self) -> &str {
        "env"
    }

    fn description(&self) -> &str {
        "List, check status, switch, or wait for execution environments (laptop, jcode cloud) that run workspace tools. \
         wait blocks without spending tokens until an environment reconnects."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "required": ["action", "intent"],
            "properties": {
                "intent": super::intent_schema_property(),
                "action": {
                    "type": "string",
                    "enum": ["list", "status", "switch", "wait"],
                    "description": "status checks recent Jcode link latency, CPU, RAM and disk without switching or starting compute. switch changes where bash/read/edit run. Files and cwd differ per environment."
                },
                "name": {
                    "type": "string",
                    "description": "Exact name from list. For status, omit for all visible environments. Required for switch. For wait, omit to wait for any."
                },
                "timeout_seconds": {
                    "type": "integer",
                    "description": "wait: default 600, max 3600."
                }
            }
        })
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        if input["action"] == "status" {
            return remote_exec::environment_status(&ctx, &input, None).await;
        }
        let input: EnvInput = serde_json::from_value(input)?;
        let session = ctx.session_id.as_str();
        match input.action.as_str() {
            "list" => Ok(ToolOutput::new(render(session))),
            "switch" => {
                let Some(name) = input
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                else {
                    bail!("switch requires `name`");
                };
                let env = remote_exec::switch_env(session, name).await?;
                Ok(ToolOutput::new(format!(
                    "Switched to `{}`. Workspace tools now run there{}. Re-check paths and state: files differ between environments.",
                    env.name,
                    env.working_dir
                        .as_ref()
                        .map(|d| format!(" (cwd {})", d.display()))
                        .unwrap_or_else(String::new)
                )))
            }
            "wait" => {
                let requested = input
                    .timeout_seconds
                    .unwrap_or(DEFAULT_WAIT_SECONDS)
                    .clamp(1, MAX_WAIT_SECONDS);
                let name = input
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|n| !n.is_empty());
                if remote_exec::list_envs(session).is_empty() && name.is_none() {
                    return Ok(ToolOutput::new(render(session)));
                }
                // Apply the script budget after the ordinary one-second minimum:
                // an exhausted script can only check if the device is online.
                let secs = super::codemode::cap_wait_seconds(requested);
                match remote_exec::wait_for_env(session, name, Duration::from_secs(secs)).await {
                    remote_exec::EnvWaitOutcome::Online(env) => {
                        let mut msg = format!("`{}` is online.", env.name);
                        if !env.active && env.name == remote_exec::sandbox::NAME {
                            msg.push_str(" It is not active. Use action=sandbox to select it.");
                        } else if !env.active {
                            msg.push_str(&format!(
                                " It is not active. Use action=switch name=`{}` to run tools there.",
                                env.name
                            ));
                        }
                        Ok(ToolOutput::new(msg))
                    }
                    remote_exec::EnvWaitOutcome::TimedOut => Ok(ToolOutput::new(format!(
                        "Timed out after {secs}s; still offline.\n{}",
                        render(session)
                    ))),
                }
            }
            other => bail!("unknown action `{other}`. Use list, status, switch, or wait."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn wait_wakes_on_reconnect_and_switch_routes() {
        let sid = "env-tool-test-session";
        let (a_rt, a_worker) = tokio::io::duplex(1024);
        let (ar, aw) = tokio::io::split(a_rt);
        let laptop = tokio::spawn(remote_exec::attach_named_session_worker_stream(
            sid,
            Some("laptop".into()),
            None,
            ar,
            aw,
            None,
        ));
        assert!(matches!(
            remote_exec::wait_for_env(sid, Some("laptop"), Duration::from_secs(5)).await,
            remote_exec::EnvWaitOutcome::Online(_)
        ));
        assert!(!laptop.is_finished());
        let envs = remote_exec::list_envs(sid);
        assert_eq!(envs.len(), 1);
        assert!(envs[0].active && envs[0].online);

        // Laptop dies.
        drop(a_worker);
        tokio::time::timeout(Duration::from_secs(5), laptop)
            .await
            .expect("attachment should end when the worker disconnects")
            .unwrap();
        let waiter = tokio::spawn(async move {
            remote_exec::wait_for_env(sid, Some("laptop"), Duration::from_secs(5)).await
        });
        assert!(!remote_exec::list_envs(sid)[0].online);
        assert!(!waiter.is_finished());

        // Cloud attaches: takes over as active because laptop is offline.
        let (c_rt, c_worker) = tokio::io::duplex(1024);
        let (cr, cw) = tokio::io::split(c_rt);
        let cloud = tokio::spawn(remote_exec::attach_named_session_worker_stream(
            sid,
            Some("cloud".into()),
            None,
            cr,
            cw,
            None,
        ));
        assert!(matches!(
            remote_exec::wait_for_env(sid, Some("cloud"), Duration::from_secs(5)).await,
            remote_exec::EnvWaitOutcome::Online(_)
        ));
        let active: Vec<_> = remote_exec::list_envs(sid)
            .into_iter()
            .filter(|e| e.active)
            .collect();
        assert_eq!(active[0].name, "cloud");
        assert!(remote_exec::switch_env(sid, "laptop").await.is_err());

        // Laptop comes back: the waiter wakes.
        let (b_rt, b_worker) = tokio::io::duplex(1024);
        let (br, bw) = tokio::io::split(b_rt);
        let reconnected = tokio::spawn(remote_exec::attach_named_session_worker_stream(
            sid,
            Some("laptop".into()),
            None,
            br,
            bw,
            None,
        ));
        match waiter.await.unwrap() {
            remote_exec::EnvWaitOutcome::Online(env) => assert_eq!(env.name, "laptop"),
            other => panic!("unexpected {other:?}"),
        }
        let env = remote_exec::switch_env(sid, "laptop").await.unwrap();
        assert!(env.active);

        let timed = remote_exec::wait_for_env(sid, Some("nope"), Duration::from_millis(20)).await;
        assert_eq!(timed, remote_exec::EnvWaitOutcome::TimedOut);

        drop((b_worker, c_worker));
        tokio::time::timeout(Duration::from_secs(5), async {
            reconnected.await.unwrap();
            cloud.await.unwrap();
        })
        .await
        .expect("attachments should end when the workers disconnect");
        remote_exec::unregister_session_worker(sid).await;
        assert!(remote_exec::list_envs(sid).is_empty());
    }
}
