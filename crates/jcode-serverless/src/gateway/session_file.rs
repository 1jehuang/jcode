//! Legacy session upload/download is byte-preserving, not a receipt channel.
use super::{TcpStream, TenantContext, respond, valid_session_id};
use anyhow::Result;
use serde::Deserializer;
use serde::de::{IgnoredAny, MapAccess, Visitor};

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
struct ReceiptProbe<'a>(&'a mut bool);

impl<'de> Visitor<'de> for ReceiptProbe<'_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a session object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut seen = [false; RECEIPTS.len()];
        while let Some(key) = map.next_key::<String>()? {
            if let Some(index) = RECEIPTS.iter().position(|name| *name == key) {
                if std::mem::replace(&mut seen[index], true) {
                    return Err(serde::de::Error::duplicate_field(RECEIPTS[index]));
                }
                *self.0 = true;
            }
            map.next_value::<IgnoredAny>()?;
        }
        Ok(())
    }
}

fn has_receipt(bytes: &[u8]) -> Result<bool> {
    let mut found = false;
    let probe =
        serde_json::Deserializer::from_slice(bytes).deserialize_map(ReceiptProbe(&mut found));
    if found {
        probe?;
    }
    // Arbitrary opaque, non-JSON sessions remain valid legacy uploads.
    Ok(found)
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
        match ctx
            .store()
            .scoped_reader(format!("sessions/{session_id}.checkpoint.json"))
        {
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                ()
            }
            _ => {
                return respond(
                    stream,
                    "409 Conflict",
                    "text/plain",
                    b"hosted session is managed by the gateway",
                )
                .await;
            }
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
