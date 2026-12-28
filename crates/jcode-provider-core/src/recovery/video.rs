//! The private video RPC sends a string, including on already released workers.
//! Only these complete decoder replies may stand in for a missing *preview*.
//! Never infer this from a transport, binding, validation or arbitrary tool error.
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewUnavailable {
    Decode,
    Dependency,
    Timeout,
    Storage,
    NoTrack,
    NoFrames,
    Dimensions,
    Rotation,
}

impl PreviewUnavailable {
    pub const fn diagnostic(self) -> &'static str {
        match self {
            Self::Decode => "Could not decode the video. Try an MP4 with H.264 video.",
            Self::Dependency => {
                "Video decoding requires FFmpeg 6 or newer with ffmpeg and ffprobe on PATH and fd input support."
            }
            Self::Timeout => "Video decoding timed out. Try a shorter interval.",
            Self::Storage => "Could not prepare private video storage.",
            Self::NoTrack => "The file has no video track.",
            Self::NoFrames => "No frame in this interval. Try a wider interval.",
            Self::Dimensions => "Unsupported video frame dimensions.",
            Self::Rotation => "Unsupported video display rotation.",
        }
    }

    pub fn from_diagnostic(message: &str) -> Option<Self> {
        [
            Self::Decode,
            Self::Dependency,
            Self::Timeout,
            Self::Storage,
            Self::NoTrack,
            Self::NoFrames,
            Self::Dimensions,
            Self::Rotation,
        ]
        .into_iter()
        .find(|cause| message == cause.diagnostic())
    }
}

impl fmt::Display for PreviewUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.diagnostic())
    }
}

impl std::error::Error for PreviewUnavailable {}
