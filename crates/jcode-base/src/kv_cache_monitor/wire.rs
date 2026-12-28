//! Evidence about a single provider request, separate from the agent's
//! pre-normalization signature. Never use a session's last-known transport.
use super::MissReason;
pub use jcode_message_types::cache::CacheEvidence;
use jcode_message_types::cache::{CacheObservation, WebSocketReset, WireInput, WirePrefix};
use std::sync::Arc;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestWire {
    input: Option<Arc<WireInput>>,
    pub diagnostics: WireDiagnostics,
}

impl RequestWire {
    pub fn observe(&mut self, observation: CacheObservation, previous: Option<&Self>) {
        match observation {
            CacheObservation::Input(input) => {
                self.diagnostics = WireDiagnostics::default();
                self.diagnostics.evidence.prefix = previous
                    .and_then(|p| p.input.as_deref())
                    .and_then(|prev| compare(prev, &input));
                self.input = Some(Arc::new(input));
            }
            CacheObservation::WebSocketReset(reason) => {
                self.diagnostics.evidence.ws_reset = Some(reason);
            }
        }
    }
}

fn compare(previous: &WireInput, current: &WireInput) -> Option<WirePrefix> {
    if previous.system? != current.system? {
        return Some(WirePrefix::SystemChanged);
    }
    if previous.tools? != current.tools? {
        return Some(WirePrefix::ToolsChanged);
    }
    if previous.items.is_empty() {
        return None;
    }
    let common = previous
        .items
        .iter()
        .zip(&current.items)
        .take_while(|(a, b)| a == b)
        .count();
    Some(if common < previous.items.len() {
        WirePrefix::InputChanged { index: common }
    } else {
        WirePrefix::Matched
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WireDiagnostics {
    pub evidence: CacheEvidence,
    transport: Option<&'static str>,
}

const TRANSPORTS: &[(&str, &str)] = &[
    ("websocket/persistent-reuse", "WS reused"),
    ("websocket/persistent-fresh", "WS new"),
    ("websocket", "WS"),
    ("https/sse", "HTTPS/SSE"),
    ("https", "HTTPS"),
];

const RESET_LABELS: &[(WebSocketReset, &str)] = &[
    (WebSocketReset::PrefixChanged, "WS reset"),
    (WebSocketReset::MissingCursor, "WS reset (cursor)"),
    (WebSocketReset::InputNotGrowing, "WS reset (no growth)"),
    (WebSocketReset::EmptyDelta, "WS reset (empty delta)"),
    (WebSocketReset::IdentityChanged, "WS reset (identity)"),
    (WebSocketReset::CacheKeyChanged, "WS reset (cache key)"),
    (WebSocketReset::MaxAge, "WS reset (age)"),
    (WebSocketReset::HealthCheck, "WS reset (health)"),
    (WebSocketReset::ReuseFailed, "WS reset (retry)"),
];

fn is_socket_tag(tag: &str) -> bool {
    TRANSPORTS.iter().any(|&(_, label)| tag == label)
        || tag.split_once(" → ").is_some_and(|(reason, transport)| {
            matches!(transport, "new" | "HTTPS/SSE")
                && RESET_LABELS.iter().any(|&(_, label)| reason == label)
        })
}

impl WireDiagnostics {
    /// Last observed transport wins on retries, including WS to HTTPS fallback.
    /// Never interpolate arbitrary provider text in a transcript badge.
    pub fn connection(&mut self, connection: &str) {
        self.transport = TRANSPORTS
            .iter()
            .find_map(|&(key, label)| (connection == key).then_some(label));
    }

    pub fn changed(&self) -> Option<MissReason> {
        match self.evidence.prefix {
            Some(WirePrefix::SystemChanged) => Some(MissReason::SystemChanged),
            Some(WirePrefix::ToolsChanged) => Some(MissReason::ToolsChanged),
            Some(WirePrefix::InputChanged { .. }) => Some(MissReason::PrefixChanged),
            _ if self.evidence.ws_reset == Some(WebSocketReset::PrefixChanged) => {
                Some(MissReason::PrefixChanged)
            }
            _ => None,
        }
    }

    pub fn change_detail(&self, reason: MissReason) -> Option<&'static str> {
        (self.changed() == Some(reason)).then_some(match reason {
            MissReason::SystemChanged => "the provider's normalized system instructions changed",
            MissReason::ToolsChanged => "the provider's normalized tool definitions changed",
            MissReason::PrefixChanged => {
                "the provider's normalized input changed before the previous request boundary"
            }
            _ => return None,
        })
    }

    /// Prefix tags describe only the layer actually checked. A matching agent
    /// transcript does not establish that the provider sent the same input.
    pub fn tags(&self, agent_matched: bool) -> String {
        let mut tags = match self.evidence.prefix {
            Some(WirePrefix::SystemChanged) => " [wire system changed]".into(),
            Some(WirePrefix::ToolsChanged) => " [wire tools changed]".into(),
            Some(WirePrefix::InputChanged { index }) => {
                format!(" [wire prefix changed #{}]", index.saturating_add(1))
            }
            _ if self.evidence.ws_reset == Some(WebSocketReset::PrefixChanged) => {
                " [wire prefix changed]".into()
            }
            Some(WirePrefix::Matched) if agent_matched => " [wire prefix matched]".into(),
            _ if agent_matched => " [agent prefix matched]".into(),
            _ => String::new(),
        };
        if let Some(transport) = self.transport {
            tags.push_str(" [");
            if matches!(transport, "WS new" | "HTTPS/SSE")
                && let Some(reset) = self.evidence.ws_reset
                && let Some((_, label)) = RESET_LABELS.iter().find(|(r, _)| *r == reset)
            {
                tags.push_str(label);
                tags.push_str(" → ");
                tags.push_str(transport.strip_prefix("WS ").unwrap_or(transport));
            } else {
                tags.push_str(transport);
            }
            tags.push(']');
        }
        tags
    }
}

fn prefix_evidence(tag: &str) -> Option<&str> {
    match tag {
        // Older notices compared the agent transcript, not the provider input.
        "prefix unchanged" => Some("agent prefix matched"),
        "agent prefix matched"
        | "wire prefix matched"
        | "wire prefix changed"
        | "wire system changed"
        | "wire tools changed" => Some(tag),
        _ => {
            let index = tag.strip_prefix("wire prefix changed #")?;
            (!index.is_empty() && index.len() <= 20 && index.bytes().all(|b| b.is_ascii_digit()))
                .then_some(tag)
        }
    }
}

/// Read only consecutive evidence tags after the reason. Do not pick up
/// bracketed examples, untrusted provider text or IDs from the explanation.
pub fn notice_tags(mut tail: &str) -> (Option<&str>, Option<&str>, &str) {
    let mut prefix = None;
    let mut socket = None;
    while let Some((tag, rest)) = tail
        .trim_start_matches(' ')
        .strip_prefix('[')
        .and_then(|s| s.split_once(']'))
    {
        tail = rest;
        if socket.is_none() && is_socket_tag(tag) {
            socket = Some(tag);
        } else if prefix.is_none() {
            prefix = prefix_evidence(tag);
        }
    }
    (prefix, socket, tail)
}
