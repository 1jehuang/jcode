//! Legacy session upload/download is byte-preserving, not a receipt channel.
use super::{TcpStream, TenantContext, respond, valid_session_id};
use anyhow::Result;
use serde::Deserializer;
use serde::de::{IgnoredAny, MapAccess, Visitor};

pub(super) const RESPONSE_USAGE_KEY: &str = "last_response_usage";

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
        while let Some(key) = map.next_key::<String>()? {
            if key == RESPONSE_USAGE_KEY {
                if *self.0 {
                    return Err(serde::de::Error::duplicate_field(RESPONSE_USAGE_KEY));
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
    object.remove(RESPONSE_USAGE_KEY);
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
    ] {
        assert!(has_receipt(bytes)?);
        let view: serde_json::Value = serde_json::from_slice(&export(bytes.to_vec())?)?;
        assert!(view.get(RESPONSE_USAGE_KEY).is_none());
    }
    for bytes in [
        &br#"{"last_response_usage":{},"last_\u0072esponse_usage":null}"#[..],
        br#"{"last_response_usage": {"#,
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
