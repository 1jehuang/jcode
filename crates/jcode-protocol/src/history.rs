//! Purpose: Define transcript synchronization payloads and deterministic prefix fingerprints.
//! Invariants: Fingerprints preserve field order, separators and FNV-1a constants across client and server builds.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/history.rs
//! ├── crates/jcode-message-types/src/lib.rs
//! ├── crates/jcode-session-types/src/lib.rs
//! ├── external: serde [runtime]
//! └── external: serde_json [runtime]
//! Inbound consuming file tree:
//! crates/jcode-protocol/src/history.rs
//! └── crates/jcode-protocol/src/lib.rs

use jcode_message_types::ToolCall;
use serde::{Deserialize, Serialize};

/// A client's claim about the transcript prefix it already holds, used to
/// request only the remaining History messages.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryBase {
    /// Number of leading History messages the client holds.
    pub count: usize,
    /// [`history_prefix_fingerprint`] of those messages.
    pub fingerprint: u64,
    /// [`history_images_fingerprint`] of the rendered images the client holds.
    /// When it matches, History omits `images` and sets `images_unchanged`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images_fingerprint: Option<u64>,
    /// Opt into a recent rendered-history window on a full bootstrap. Only
    /// honored when `count` is zero, never combined with prefix validation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recent_messages: Option<usize>,
}

/// Synthetic lazy-window marker used by remote transcript bootstraps.
pub const RECENT_HISTORY_MARKER_PREFIX: &str = "Earlier remote history - ";

impl HistoryBase {
    /// Request a bounded initial view. Older servers ignore this hint and
    /// return their ordinary full History payload.
    pub fn recent(visible: usize) -> Self {
        Self {
            count: 0,
            fingerprint: 0,
            images_fingerprint: None,
            recent_messages: Some(visible),
        }
    }
}

/// Stable fingerprint of a History image set (order, metadata and data).
pub fn history_images_fingerprint(images: &[jcode_session_types::RenderedImage]) -> u64 {
    let mut fingerprinter = HistoryFingerprinter::default();
    for image in images {
        fingerprinter.feed(image.media_type.as_bytes());
        fingerprinter.feed(image.data.as_bytes());
        fingerprinter.feed(image.label.as_deref().unwrap_or("\u{0}").as_bytes());
        fingerprinter.feed(
            serde_json::to_string(&(&image.source, &image.anchor, &image.history_message_index))
                .unwrap_or_default()
                .as_bytes(),
        );
        fingerprinter.count += 1;
    }
    fingerprinter.finish()
}

/// Stable, process-independent fingerprint of History messages, shared by the
/// client (to describe what it has) and the server (to verify the claim).
/// Covers every field the client renders, so any divergence falls back to a
/// full transcript.
pub fn history_prefix_fingerprint<'a>(
    messages: impl IntoIterator<Item = HistoryMessageRef<'a>>,
) -> u64 {
    let mut fingerprinter = HistoryFingerprinter::default();
    for message in messages {
        fingerprinter.push(message);
    }
    fingerprinter.finish()
}

/// Streaming form of [`history_prefix_fingerprint`], so a client can extend
/// the fingerprint of an applied transcript with a delta tail without
/// re-hashing (or retaining) the prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryFingerprinter {
    hash: u64,
    count: usize,
}

impl Default for HistoryFingerprinter {
    fn default() -> Self {
        // FNV-1a 64: deterministic across processes and builds, unlike
        // std's randomized DefaultHasher.
        Self {
            hash: 0xcbf2_9ce4_8422_2325,
            count: 0,
        }
    }
}

impl HistoryFingerprinter {
    fn feed(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.hash ^= u64::from(*byte);
            self.hash = self.hash.wrapping_mul(0x0100_0000_01b3);
        }
        // Separator so field boundaries cannot alias.
        self.hash ^= 0xff;
        self.hash = self.hash.wrapping_mul(0x0100_0000_01b3);
    }

    pub fn push(&mut self, message: HistoryMessageRef<'_>) {
        self.count += 1;
        self.feed(message.role.as_bytes());
        self.feed(message.content.as_bytes());
        for call in message.tool_calls {
            self.feed(call.as_bytes());
        }
        self.feed(&(message.tool_calls.len() as u64).to_le_bytes());
        match message.tool_data {
            Some(tool) => {
                self.feed(b"tool");
                self.feed(tool.id.as_bytes());
                self.feed(tool.name.as_bytes());
                self.feed(
                    serde_json::to_string(&tool.input)
                        .unwrap_or_default()
                        .as_bytes(),
                );
            }
            None => self.feed(b"-"),
        }
    }

    /// Number of messages pushed so far.
    pub fn count(&self) -> usize {
        self.count
    }

    /// Fingerprint of everything pushed so far. Does not consume, so more
    /// messages can be pushed afterwards.
    pub fn finish(&self) -> u64 {
        let mut done = *self;
        done.feed(&(self.count as u64).to_le_bytes());
        done.hash
    }

    pub fn base(&self) -> HistoryBase {
        HistoryBase {
            count: self.count,
            fingerprint: self.finish(),
            images_fingerprint: None,
            recent_messages: None,
        }
    }
}

/// Borrowed view of the fields [`history_prefix_fingerprint`] covers, so the
/// client can fingerprint its rendered transcript without converting it.
#[derive(Debug, Clone, Copy)]
pub struct HistoryMessageRef<'a> {
    pub role: &'a str,
    pub content: &'a str,
    pub tool_calls: &'a [String],
    pub tool_data: Option<&'a ToolCall>,
}

impl<'a> From<&'a HistoryMessage> for HistoryMessageRef<'a> {
    fn from(message: &'a HistoryMessage) -> Self {
        Self {
            role: &message.role,
            content: &message.content,
            tool_calls: message.tool_calls.as_deref().unwrap_or(&[]),
            tool_data: message.tool_data.as_ref(),
        }
    }
}

/// A message in conversation history (for sync)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryMessage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_stats: Option<jcode_session_types::ResponseStats>,
    pub role: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_data: Option<ToolCall>,
}
