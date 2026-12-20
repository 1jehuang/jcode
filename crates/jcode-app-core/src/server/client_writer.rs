use crate::protocol::{ServerEvent, encode_event};
use anyhow::Result;
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;

/// Project wire copies only. Persisted state and opted-in API bridges retain
/// PDF bytes, while old native clients can decode the complete History event.
pub(super) fn side_panel_for_client(
    mut snapshot: crate::side_panel::SidePanelSnapshot,
    supports_pdf_panels: bool,
) -> crate::side_panel::SidePanelSnapshot {
    if !supports_pdf_panels {
        for page in &mut snapshot.pages {
            if page.format == crate::side_panel::SidePanelPageFormat::Pdf {
                page.format = crate::side_panel::SidePanelPageFormat::Markdown;
                // This is a generated fallback, not a linked Markdown file.
                // Otherwise old TUIs re-read binary PDF bytes as text on change.
                page.source = crate::side_panel::SidePanelPageSource::Ephemeral;
            }
            page.pdf_data = None;
        }
    }
    snapshot
}

/// The session's stored todo card state (todos, plan, goals) as a wire event.
/// `pushes` tells the client this daemon sends the event on every change.
pub(super) fn todos_snapshot_event(session_id: &str) -> ServerEvent {
    let workers = crate::serverless_todos::workers(session_id);
    let payload = serde_json::json!({
        "workers": workers.statuses,
        "worker_live": workers.live,
        "todos": crate::todo::load_todos(session_id).unwrap_or_else(|error| {
            crate::logging::warn(&format!("Failed to load todos for {session_id}: {error}"));
            Vec::new()
        }),
        "plan": crate::todo::load_plan(session_id).unwrap_or_else(|error| {
            crate::logging::warn(&format!("Failed to load todo plan for {session_id}: {error}"));
            Default::default()
        }),
        "goals": crate::todo::load_goals(session_id).unwrap_or_else(|error| {
            crate::logging::warn(&format!("Failed to load todo goals for {session_id}: {error}"));
            Default::default()
        }),
    });
    ServerEvent::Todos {
        session_id: session_id.to_owned(),
        payload: payload.to_string(),
        pushes: true,
    }
}

pub(super) async fn write_direct_event(
    writer: &Arc<Mutex<crate::transport::WriteHalf>>,
    event: &ServerEvent,
) -> Result<()> {
    let json = encode_event(event);
    let mut w = writer.lock().await;
    w.write_all(json.as_bytes()).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::side_panel::{
        SidePanelPage, SidePanelPageFormat, SidePanelPageSource, SidePanelSnapshot,
    };

    #[test]
    fn gateway_lane_status_only_updates_push_until_relay_drops() {
        use crate::{
            bus::{Bus, BusEvent},
            serverless_todos::{apply, snapshot_with_workers},
        };
        let _lock = crate::storage::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _env = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
        let id = "gateway-worker-mirror";
        let worker = "gateway-swarm:::test";
        crate::todo::save_todos(
            id,
            &[crate::todo::TodoItem {
                id: "lane".into(),
                status: "in_progress".into(),
                assigned_to: Some(worker.into()),
                ..Default::default()
            }],
        )
        .unwrap();
        let wire = |id: &str| {
            let ServerEvent::Todos { payload, .. } = todos_snapshot_event(id) else {
                unreachable!()
            };
            serde_json::from_str::<serde_json::Value>(&payload).unwrap()
        };
        let mut last = None;
        let mut guard = None;
        let mut bus = Bus::global().subscribe();
        let mut pushed = || {
            std::iter::from_fn(|| bus.try_recv().ok())
                .any(|event| matches!(event, BusEvent::TodoStateStored(session) if session == id))
        };
        for status in [
            "running",
            "failed",
            "running",
            "stopped",
            "completed",
            "running",
        ] {
            let workers =
                std::collections::BTreeMap::from([(worker.to_owned(), status.to_owned())]);
            assert!(snapshot_with_workers(id, &mut last, workers.clone()).is_some());
            assert!(snapshot_with_workers(id, &mut last, workers).is_none());
            guard = apply(id, last.as_deref().unwrap(), &Default::default()).unwrap();
            assert!(pushed());
            assert_eq!(wire(id)["workers"][worker], status);
            assert!(wire("other-session")["workers"][worker].is_null());
        }
        let mut sample = std::collections::BTreeMap::from([(
            worker.to_owned(),
            crate::protocol::SwarmLiveStatus {
                phase: "thinking".into(),
                elapsed_ms: 12000,
                ..Default::default()
            },
        )]);
        let mut old = guard.take().unwrap();
        old.update_live(&sample);
        assert!(pushed());
        assert_eq!(wire(id)["worker_live"][worker]["elapsed_ms"], 12000);
        assert!(wire("other-session")["worker_live"][worker].is_null());
        old.update_live(&sample);
        assert!(!pushed());
        sample.get_mut(worker).unwrap().phase = "streaming".into();
        let guard = apply(id, last.as_deref().unwrap(), &sample).unwrap();
        assert!(pushed());
        old.update_live(&Default::default());
        drop(old);
        assert!(!pushed());
        assert_eq!(wire(id)["worker_live"][worker]["phase"], "streaming");
        drop(guard);
        assert!(pushed());
        assert!(wire(id)["workers"][worker].is_null());
        assert!(wire(id)["worker_live"][worker].is_null());
        let mut legacy = wire(id);
        legacy.as_object_mut().unwrap().remove("workers");
        assert!(
            apply(id, &legacy.to_string(), &Default::default())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn pdf_panels_live_projection_preserves_fallback_and_opted_in_payload() {
        let snapshot = SidePanelSnapshot {
            focus_revision: 123,
            focused_page_id: Some("report".into()),
            pages: vec![SidePanelPage {
                id: "report".into(),
                title: "Report".into(),
                format: SidePanelPageFormat::Pdf,
                source: SidePanelPageSource::LinkedFile,
                content: "PDF document fallback".into(),
                pdf_data: Some("JVBERi0xLjQKJSVFT0Y=".into()),
                ..Default::default()
            }],
        };
        let opted = side_panel_for_client(snapshot.clone(), true);
        assert_eq!(opted, snapshot);
        let mut projected = side_panel_for_client(snapshot.clone(), false);
        assert_eq!(projected.focus_revision, 123);
        assert_eq!(projected.focused_page_id, snapshot.focused_page_id);
        assert_eq!(projected.pages[0].content, snapshot.pages[0].content);
        assert_eq!(projected.pages[0].format, SidePanelPageFormat::Markdown);
        assert!(projected.pages[0].pdf_data.is_none());
        assert_eq!(projected.pages[0].source, SidePanelPageSource::Ephemeral);
        assert!(!crate::side_panel::refresh_linked_page_content(
            &mut projected,
            None
        ));

        // The shipped native reader has this closed enum. Unknown fields are
        // tolerated, but a new value in this existing field is not.
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum LegacyFormat {
            Markdown,
        }
        #[derive(serde::Deserialize)]
        struct LegacyPage {
            format: LegacyFormat,
        }
        #[derive(serde::Deserialize)]
        struct LegacySnapshot {
            pages: Vec<LegacyPage>,
        }
        #[derive(serde::Deserialize)]
        struct LegacyEvent {
            snapshot: LegacySnapshot,
        }
        let wire = encode_event(&ServerEvent::SidePanelState {
            snapshot: projected,
        });
        let legacy: LegacyEvent = serde_json::from_str(&wire).unwrap();
        assert!(matches!(
            legacy.snapshot.pages[0].format,
            LegacyFormat::Markdown
        ));
        assert!(!wire.contains("pdf_data"));
        let wire = encode_event(&ServerEvent::SidePanelState { snapshot: opted });
        assert!(serde_json::from_str::<LegacyEvent>(&wire).is_err());
        assert!(wire.contains("JVBERi0xLjQKJSVFT0Y="));
    }
}
