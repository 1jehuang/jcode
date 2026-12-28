//! Legacy session upload/download is byte-preserving, not a receipt channel.
use super::{TcpStream, TenantContext, respond};
use anyhow::Result;
use serde::Deserializer;
use serde::de::{IgnoredAny, MapAccess, Visitor};

/// Use the same component allowlist for gateway routes and transcript discovery.
pub fn valid_session_id(id: &str) -> bool {
    crate::isolation::valid_component(id.as_bytes())
}

const RECEIPTS: [&str; 3] = [
    "last_response_usage",
    "last_session_api_cost",
    "native_commits",
];

pub(super) fn remove_receipts(object: &mut serde_json::Map<String, serde_json::Value>) {
    for key in RECEIPTS {
        object.remove(key);
    }
}

// Inspect only top-level names, not the contents of user-supplied messages.
// Mark the field before visiting its value so null, malformed or duplicate
// fields (including escaped names) cannot bypass the upload check.
#[derive(Default)]
struct SessionFields {
    receipt: bool,
    history: bool,
}

impl<'de> Visitor<'de> for &mut SessionFields {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a session object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut seen = [false; RECEIPTS.len()];
        while let Some(key) = map.next_key::<String>()? {
            self.history |= matches!(key.as_str(), "turns" | "context" | "relay_history")
                || key.starts_with("last_");
            if let Some(index) = RECEIPTS.iter().position(|name| *name == key) {
                if std::mem::replace(&mut seen[index], true) {
                    return Err(serde::de::Error::duplicate_field(RECEIPTS[index]));
                }
                self.receipt = true;
            }
            map.next_value::<IgnoredAny>()?;
        }
        Ok(())
    }
}

fn has_receipt(bytes: &[u8]) -> Result<bool> {
    let mut fields = SessionFields::default();
    let probe = serde_json::Deserializer::from_slice(bytes).deserialize_map(&mut fields);
    if fields.receipt {
        probe?;
    }
    // Arbitrary opaque, non-JSON sessions remain valid legacy uploads.
    Ok(fields.receipt)
}

fn checkpoint_absent(ctx: &TenantContext, session_id: &str) -> bool {
    ctx.store()
        .scoped_reader(format!("sessions/{session_id}.checkpoint.json"))
        .is_err_and(|e| {
            e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        })
}

/// Only classify a complete, unmanaged object with no hosted turn history.
/// A damaged transcript, receipt or unreadable checkpoint is not a client error.
pub(super) fn is_unmanaged_document(ctx: &TenantContext, session_id: &str, bytes: &[u8]) -> bool {
    let mut fields = SessionFields::default();
    let mut json = serde_json::Deserializer::from_slice(bytes);
    // Forked mobile conversations can have managed history before a checkpoint.
    !super::valid_mobile_id(session_id)
        && json.deserialize_map(&mut fields).is_ok()
        && json.end().is_ok()
        && !fields.history
        && !fields.receipt
        && checkpoint_absent(ctx, session_id)
}

fn export(bytes: Vec<u8>) -> Result<Vec<u8>> {
    if !has_receipt(&bytes)? {
        return Ok(bytes);
    }
    let mut object: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(&bytes)?;
    remove_receipts(&mut object);
    Ok(serde_json::to_vec(&object)?)
}

#[test]
fn opaque_uploads_round_trip_but_only_the_gateway_can_write_receipts() -> Result<()> {
    for bytes in [
        &b"not JSON\0\xff"[..],
        br#" { "context": {"last_response_usage": "user content"} } "#,
        br#"[1,2,3]"#,
    ] {
        assert!(!has_receipt(bytes)?);
        assert_eq!(export(bytes.to_vec())?, bytes);
    }
    for bytes in [
        &br#"{"last_response_usage":null}"#[..],
        br#"{"last_\u0072esponse_usage":[1,2,3,4,true]}"#,
        br#"{"turns":[],"last_response_usage":{"input_tokens":2}}"#,
        br#"{"turns":[],"last_session_api_cost":{"nanos":"45","partial":false}}"#,
        br#"{"last_session_api_cost":{},"last_response_usage":{}}"#,
        br#"{"native_commits":[{"turn_id":"forged","mobile":true}]}"#,
    ] {
        assert!(has_receipt(bytes)?);
        let view: serde_json::Value = serde_json::from_slice(&export(bytes.to_vec())?)?;
        assert!(RECEIPTS.iter().all(|key| view.get(key).is_none()));
    }
    for bytes in [
        &br#"{"last_response_usage":{},"last_\u0072esponse_usage":null}"#[..],
        br#"{"last_response_usage": {"#,
        br#"{"last_session_api_cost":{},"last_session_api_c\u006fst":null}"#,
    ] {
        assert!(has_receipt(bytes).is_err());
        assert!(export(bytes.to_vec()).is_err());
    }
    Ok(())
}

pub(super) async fn handle(
    stream: &mut TcpStream,
    ctx: &TenantContext,
    method: &str,
    session_id: &str,
    body: &[u8],
) -> Result<()> {
    if !valid_session_id(session_id) {
        return respond(
            stream,
            "400 Bad Request",
            "text/plain",
            b"invalid session id",
        )
        .await;
    }
    let rel = format!("sessions/{session_id}.json");
    // An older file-sync client must not erase an execution receipt, even
    // if its PUT races the first hosted POST. Unmanaged blobs still round trip.
    let _lease = if method == "PUT" && super::continuity::native_id(session_id) {
        let Some(lease) = super::handoff::Lease::acquire(ctx, session_id)? else {
            return respond(stream, "409 Conflict", "text/plain", b"session is busy").await;
        };
        if !checkpoint_absent(ctx, session_id) {
            return respond(
                stream,
                "409 Conflict",
                "text/plain",
                b"hosted session is managed by the gateway",
            )
            .await;
        }
        Some(lease)
    } else {
        None
    };
    match method {
        "PUT" if !matches!(has_receipt(body), Ok(false)) => {
            respond(
                stream,
                "400 Bad Request",
                "text/plain",
                b"reserved session metadata",
            )
            .await
        }
        "PUT" => match ctx.store().write_scoped(&rel, body) {
            Ok(_) => respond(stream, "200 OK", "application/json", br#"{"saved":true}"#).await,
            Err(_) => {
                respond(
                    stream,
                    "500 Internal Server Error",
                    "text/plain",
                    b"write failed",
                )
                .await
            }
        },
        "GET" => match ctx.store().read_scoped(&rel) {
            Ok(data) => match export(data) {
                Ok(body) => respond(stream, "200 OK", "application/json", &body).await,
                Err(_) => {
                    respond(
                        stream,
                        "500 Internal Server Error",
                        "text/plain",
                        b"read failed",
                    )
                    .await
                }
            },
            Err(_) => respond(stream, "404 Not Found", "text/plain", b"not found").await,
        },
        _ => {
            respond(
                stream,
                "405 Method Not Allowed",
                "text/plain",
                b"method not allowed",
            )
            .await
        }
    }
}
