use super::valid_session_id;
use std::path::PathBuf;

/// Resolves `<tenant>/<session>` to a saved gateway session file, rejecting traversal.
pub(super) fn admin_session_path<'a>(
    storage_root: &std::path::Path,
    rest: &'a str,
) -> Option<(&'a str, &'a str, PathBuf)> {
    let (tenant, session) = rest.split_once('/')?;
    if !valid_session_id(tenant) || !valid_session_id(session) {
        return None;
    }
    let file = storage_root
        .join("tenants")
        .join(tenant)
        .join("sessions")
        .join(format!("{session}.json"));
    Some((tenant, session, file))
}

/// Durable queue state, not proof of liveness. A draining generation may own
/// the turn. Unlike crash replay, admission can include worker-bound contexts.
pub(super) fn admin_awaiting_admission(
    tenant: &str,
    session: &str,
    checkpoint: &serde_json::Value,
) -> bool {
    use serde::Deserialize;

    // Borrow only queue metadata. A full TurnCheckpoint would copy the entire
    // conversation, including images, on every poll of a waiting session.
    #[derive(Deserialize)]
    struct Admission<'a> {
        tenant_id: &'a str,
        session_id: &'a str,
        provider: &'a str,
        #[serde(alias = "in_flight")]
        unfinished: bool,
        pending_turn_id: Option<&'a str>,
        pending_dispatch: &'a str,
    }

    if !checkpoint["pending_dispatch"].is_string()
        || !checkpoint["prompt"].is_string()
        || !checkpoint["updated_at_unix_s"].is_u64()
        || !(checkpoint["context"].is_null() || checkpoint["context"].is_object())
    {
        return false;
    }
    Admission::deserialize(checkpoint).is_ok_and(|cp| {
        cp.unfinished
            && cp.provider != "worker"
            && crate::isolation::owns_session(tenant, session, cp.tenant_id, cp.session_id)
            && cp.pending_turn_id.is_none_or(valid_session_id)
            && uuid::Uuid::parse_str(cp.pending_dispatch).is_ok()
    })
}

async fn read_optional(path: PathBuf) -> std::io::Result<Option<Vec<u8>>> {
    match tokio::fs::read(path).await {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(super) async fn serve(
    stream: &mut super::TcpStream,
    root: PathBuf,
    file: PathBuf,
    tenant: &str,
    session: &str,
    progress: Option<super::LiveTurnProgress>,
) -> anyhow::Result<()> {
    use super::respond;
    let checkpoint = read_optional(file.with_extension("checkpoint.json")).await?;
    let transcript = read_optional(file).await?;
    let scope = (tenant.to_owned(), session.to_owned());
    let view = match tokio::task::spawn_blocking(move || {
        super::client_view::load(&root, &scope.0, &scope.1)
    })
    .await
    {
        Ok(Ok(view)) => view,
        _ => {
            // An unreadable optional display log must never hide a chat.
            super::oplog::log(String::from("gateway client view read failed"));
            None
        }
    };
    match super::admin_transcript_view((tenant, session), transcript, checkpoint, progress, view) {
        Some(body) => respond(stream, "200 OK", "application/json", &body).await,
        None => {
            respond(
                stream,
                "404 Not Found",
                "text/plain",
                b"no saved transcript",
            )
            .await
        }
    }
}
