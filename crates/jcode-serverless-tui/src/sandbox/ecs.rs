//! Only task metadata from the dedicated execution cluster. Do not request logs,
//! overrides, attachments, tags, free-form reasons, or an unprojected response.
use chrono::DateTime;
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::process::Stdio;

pub(super) const REGION: &str = "us-east-1";
pub(super) const CLUSTER: &str = "jcode-execution";
pub(super) const HARD_LIMIT: u64 = 4 * 3600;
const DESCRIBE: &str = "{failed:length(failures || `[]`),tasks:tasks[].{\
    arn:taskArn,definition:taskDefinitionArn,last:lastStatus,desired:desiredStatus,\
    cpu:cpu,memory:memory,created:createdAt,started:startedAt,stopped:stoppedAt,\
    code:stopCode,exit:containers[?name=='execution'].exitCode | [0]}}";

// Only constant diagnostics can leave this module. CLI errors can contain
// credentials, identifiers, network details, or the entire command line.
pub(super) type Read<T> = Result<T, &'static str>;
const INVALID: &str = "Invalid ECS response";
const INCOMPLETE: &str = "Incomplete ECS task list, refresh to retry";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Phase {
    Warm,
    Starting,
    Stopping,
    Stopped,
}

pub(super) struct Task {
    pub id: String,
    pub phase: Phase,
    pub status: &'static str,
    pub revision: Option<u32>,
    pub cpu: Option<u32>,
    pub memory: Option<u32>,
    pub created: Option<u64>,
    pub started: Option<u64>,
    pub stopped: Option<u64>,
    pub exit: Option<i32>,
    pub code: Option<&'static str>,
}

impl Task {
    pub fn runtime(&self, now: u64) -> Option<u64> {
        let end = if self.phase == Phase::Stopped {
            self.stopped?
        } else {
            now
        };
        end.checked_sub(self.started?)
    }

    // The guest's PID 1 owns this timer. ECS startedAt is only an estimate of
    // when it began. ECS doesn't observe relay or turn heartbeats at all.
    pub fn hard_left(&self, now: u64) -> Option<u64> {
        if self.phase != Phase::Warm {
            return None;
        }
        Some(HARD_LIMIT.saturating_sub(self.runtime(now)?))
    }
}

fn task_id(arn: &Value) -> Read<&str> {
    arn.as_str()
        .and_then(|s| s.rsplit_once(":task/jcode-execution/"))
        .map(|(_, id)| id)
        .filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or(INVALID)
}

fn timestamp(value: &Value) -> Option<u64> {
    // CLI v2 defaults to ISO 8601, v1 and `cli_timestamp_format = wire`
    // can send epoch seconds with a fractional part instead.
    if let Some(seconds) = value.as_f64() {
        return (0.0..253_402_300_800.0)
            .contains(&seconds)
            .then_some(seconds as u64);
    }
    let Ok(time) = DateTime::parse_from_rfc3339(value.as_str()?) else {
        return None;
    };
    let seconds = time.timestamp();
    (seconds >= 0).then_some(seconds as u64)
}

// These optional fields are estimates, not evidence of identity or state.
// Show a missing measurement rather than zero or a raw untrusted string.
fn quantity(raw: &str) -> Option<u32> {
    let Ok(n) = raw.parse() else { return None };
    Some(n)
}

fn parse(task: &Value) -> Read<Task> {
    let status = [
        "PROVISIONING",
        "PENDING",
        "ACTIVATING",
        "RUNNING",
        "DEACTIVATING",
        "STOPPING",
        "DEPROVISIONING",
        "STOPPED",
        "DELETED",
    ]
    .into_iter()
    .find(|&s| task["last"] == s)
    .ok_or(INVALID)?;
    let phase = match status {
        "STOPPED" | "DELETED" => Phase::Stopped,
        "DEACTIVATING" | "STOPPING" | "DEPROVISIONING" => Phase::Stopping,
        _ if task["desired"] == "STOPPED" => Phase::Stopping,
        "RUNNING" => Phase::Warm,
        _ => Phase::Starting,
    };
    let revision = task["definition"]
        .as_str()
        .and_then(|arn| arn.rsplit_once(":task-definition/jcode-execution:"))
        .and_then(|(_, revision)| quantity(revision));
    let code = [
        "TaskFailedToStart",
        "EssentialContainerExited",
        "UserInitiated",
        "ServiceSchedulerInitiated",
        "SpotInterruption",
        "TerminationNotice",
    ]
    .into_iter()
    .find(|&code| task["code"] == code);
    Ok(Task {
        id: task_id(&task["arn"])?.to_owned(),
        phase,
        status,
        revision,
        cpu: task["cpu"].as_str().and_then(quantity),
        memory: task["memory"].as_str().and_then(quantity),
        created: timestamp(&task["created"]),
        started: timestamp(&task["started"]),
        stopped: timestamp(&task["stopped"]),
        exit: task["exit"].as_i64().and_then(|n| {
            let Ok(code) = i32::try_from(n) else {
                return None;
            };
            Some(code)
        }),
        code,
    })
}

pub(super) fn fetch() -> Read<Vec<Task>> {
    fetch_with(|args| {
        let output = jcode_env::command("aws")
            .arg("ecs")
            .args(args)
            .args([
                "--cluster",
                CLUSTER,
                "--region",
                REGION,
                "--output",
                "json",
                "--cli-connect-timeout",
                "3",
                "--cli-read-timeout",
                "8",
            ])
            .env("AWS_PAGER", "")
            .env("AWS_CLI_AUTO_PROMPT", "off")
            .env("AWS_MAX_ATTEMPTS", "1")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map_err(|_| "Cannot start AWS CLI")?;
        if !output.status.success() {
            return Err("ECS read failed, check AWS access");
        }
        serde_json::from_slice(&output.stdout).map_err(|_| INVALID)
    })
}

fn fetch_with(mut aws: impl FnMut(&[&str]) -> Read<Value>) -> Read<Vec<Task>> {
    // ECS never assigns a desired status of PENDING. RUNNING includes tasks
    // that are still starting. A transition between the two lists can repeat an ID.
    let mut ids = BTreeSet::new();
    for desired in ["RUNNING", "STOPPED"] {
        let list = aws(&[
            "list-tasks",
            "--desired-status",
            desired,
            "--query",
            "taskArns",
        ])?;
        for arn in list.as_array().ok_or(INVALID)? {
            ids.insert(task_id(arn)?.to_owned());
        }
    }
    let ids: Vec<_> = ids.into_iter().collect();
    let mut tasks = Vec::with_capacity(ids.len());
    for batch in ids.chunks(100) {
        let mut args = vec!["describe-tasks", "--query", DESCRIBE, "--tasks"];
        args.extend(batch.iter().map(String::as_str));
        let reply = aws(&args)?;
        if reply["failed"] != 0 {
            return Err(INCOMPLETE);
        }
        let mut missing: BTreeSet<_> = batch.iter().map(String::as_str).collect();
        for record in reply["tasks"].as_array().ok_or(INVALID)? {
            let task = parse(record)?;
            if !missing.remove(task.id.as_str()) {
                return Err(INCOMPLETE);
            }
            tasks.push(task);
        }
        if !missing.is_empty() {
            return Err(INCOMPLETE);
        }
    }
    tasks.sort_by_key(|t| (t.phase == Phase::Stopped, Reverse(t.stopped.or(t.created))));
    Ok(tasks)
}

pub(super) fn demo(now: u64) -> Read<Vec<Task>> {
    use serde_json::json;

    // Exercise the live parser offline, including a launch that never ran.
    let ago = |seconds| now.saturating_sub(seconds);
    [
        (
            "31dcf712",
            json!({"last":"RUNNING", "created":ago(486), "started":ago(452)}),
        ),
        ("ab327ef9", json!({"last":"PENDING", "created":ago(17)})),
        (
            "c9b6714a",
            json!({"last":"STOPPED", "created":ago(1510), "started":ago(1480),
            "stopped":ago(548), "exit":0, "code":"EssentialContainerExited"}),
        ),
        (
            "a3eedb42",
            json!({"last":"STOPPED", "created":ago(1784), "stopped":ago(1739),
            "code":"TaskFailedToStart"}),
        ),
        (
            "1df2ec04",
            json!({"last":"STOPPED", "created":ago(3342), "started":ago(3292),
            "stopped":ago(2680), "exit":137, "code":"UserInitiated"}),
        ),
    ]
    .into_iter()
    .map(|(id, mut row)| {
        row["arn"] = json!(format!("demo:task/{CLUSTER}/{}", id.repeat(4)));
        row["definition"] = json!(format!("demo:task-definition/{CLUSTER}:12"));
        row["cpu"] = json!("1024");
        row["memory"] = json!("2048");
        parse(&row)
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn arn(id: &str) -> String {
        format!("arn:aws:ecs:us-east-1:000000000000:task/jcode-execution/{id}")
    }

    #[test]
    fn only_projected_reads_deduplicate_transitions_and_batch_at_100() {
        let mut calls = Vec::new();
        let tasks = fetch_with(|args| match args {
            [
                "list-tasks",
                "--desired-status",
                status,
                "--query",
                "taskArns",
            ] => {
                calls.push(status.to_string());
                let ids = if *status == "RUNNING" { 0..=1 } else { 1..=100 };
                Ok(json!(
                    ids.map(|n| arn(&format!("{n:032x}"))).collect::<Vec<_>>()
                ))
            }
            ["describe-tasks", "--query", query, "--tasks", ids @ ..] => {
                calls.push(ids.len().to_string());
                assert!(query.contains("containers[?name=='execution'].exitCode"));
                for private in [
                    "reason",
                    "overrides",
                    "tags",
                    "attachments",
                    "environment",
                    "command",
                    "network",
                ] {
                    assert!(!query.to_lowercase().contains(private));
                }
                let rows: Vec<_> = ids
                    .iter()
                    .map(|id| {
                        let n = u64::from_str_radix(id, 16).unwrap();
                        if n == 0 {
                            json!({"arn":arn(id), "last":"PENDING"})
                        } else {
                            json!({"arn":arn(id), "last":"STOPPED", "stopped":n})
                        }
                    })
                    .collect();
                Ok(json!({"failed":0, "tasks":rows}))
            }
            _ => panic!("unexpected request"),
        })
        .unwrap();
        assert_eq!(calls, ["RUNNING", "STOPPED", "100", "1"]);
        assert_eq!(tasks.len(), 101);
        assert_eq!(tasks[0].phase, Phase::Starting);
        assert_eq!(tasks[1].stopped, Some(100));
    }

    #[test]
    fn cold_requires_complete_success_and_no_describe_when_empty() {
        let empty = fetch_with(|args| {
            assert_eq!(args[0], "list-tasks");
            Ok(json!([]))
        })
        .unwrap();
        assert!(empty.is_empty());
        for failure in [
            json!({"tasks":[], "failed":1}),
            json!({"tasks":[], "failed":0}),
        ] {
            let result = fetch_with(|args| match args[0] {
                "list-tasks" => Ok(json!([arn(&"a".repeat(32))])),
                _ => Ok(failure.clone()),
            });
            assert_eq!(result.err(), Some(INCOMPLETE));
        }
        assert!(fetch_with(|_| Ok(json!(null))).is_err());
        assert!(fetch_with(|_| Ok(json!(["--invalid"]))).is_err());
    }

    #[test]
    fn estimates_from_actual_start_and_stops_at_reported_end() {
        let mut row = json!({"arn":arn(&"f".repeat(32)), "last":"RUNNING", "created":125.1,
            "started":"1970-01-01T01:02:30.600+01:00", "code":"not a stop code",
            "definition":"not metadata", "exit":"sensitive", "memory":"\u{1b}[H"});
        let task = parse(&row).unwrap();
        assert_eq!((task.created, task.started), (Some(125), Some(150)));
        assert_eq!(
            (task.code, task.revision, task.exit, task.memory),
            (None, None, None, None)
        );
        assert_eq!(task.hard_left(149), None);
        assert_eq!(task.hard_left(250), Some(14_300));
        assert_eq!(task.hard_left(20_000), Some(0));
        row["desired"] = json!("STOPPED");
        assert_eq!(parse(&row).unwrap().phase, Phase::Stopping);
        row["last"] = json!("STOPPED");
        assert_eq!(parse(&row).unwrap().runtime(500), None);
        row["stopped"] = json!(201.9);
        assert_eq!(parse(&row).unwrap().runtime(500), Some(51));
        assert_eq!(parse(&row).unwrap().hard_left(500), None);
        row["last"] = json!("untrusted status");
        assert_eq!(parse(&row).err(), Some(INVALID));
    }
}
