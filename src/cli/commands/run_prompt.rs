use anyhow::{Context, Result};
use std::path::PathBuf;

/// Local and hosted runs both send file contents, never local file paths.
pub struct RunPrompt {
    pub(super) message: String,
    pub(super) attachments: Vec<(String, String)>,
}

impl<T: Into<String>> From<T> for RunPrompt {
    fn from(message: T) -> Self {
        Self {
            message: message.into(),
            attachments: Vec::new(),
        }
    }
}

impl RunPrompt {
    pub fn load(message: impl Into<String>, videos: &[PathBuf]) -> Result<Self> {
        let attachments = videos
            .iter()
            .map(|path| {
                crate::message::video::load(path)
                    .with_context(|| format!("Could not attach --video {}", path.display()))
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            message: message.into(),
            attachments,
        })
    }
}
