use super::{ContentBlock, Role, Session};
use std::collections::HashSet;

/// Per-message display limit, independent of the much larger model-input limit.
/// Bill decoded bytes but forward the original base64 unchanged.
#[derive(Default)]
pub struct RenderedVideoBudget {
    count: usize,
    bytes: usize,
}

impl RenderedVideoBudget {
    pub fn accept(&mut self, mime: &str, data: &str) -> bool {
        let remaining = 1024 * 1024 - self.bytes;
        if self.count >= 4
            || !matches!(mime, "video/mp4" | "video/quicktime" | "video/webm")
            || data.len() > remaining.div_ceil(3) * 4
        {
            return false;
        }
        let Ok(bytes) = crate::message::video::decode(mime, data) else {
            return false;
        };
        if bytes.len() > remaining {
            return false;
        }
        self.count += 1;
        self.bytes += bytes.len();
        true
    }
}

/// Select at most four recent visible messages (4 MiB total) before cloning
/// anything. Render in the normal forward pass to preserve mixed-media order,
/// tool boundaries and prompt ordinals.
pub(super) fn recent_slots(session: &Session, start: usize) -> HashSet<(usize, usize)> {
    let mut slots = HashSet::new();
    let mut messages_left = 4;
    for (i, message) in session.messages.iter().enumerate().skip(start).rev() {
        if message.role != Role::User
            || !message
                .content
                .iter()
                .any(|b| matches!(b, ContentBlock::Video { .. }))
            || !matches!(
                crate::session::display_role(message),
                "user" | "jarvis_user"
            )
            || super::is_internal_system_reminder(message)
            || super::is_auto_poke_user_message(message)
        {
            continue;
        }
        let mut budget = RenderedVideoBudget::default();
        for (j, block) in message.content.iter().enumerate() {
            if let ContentBlock::Video { media_type, data } = block
                && budget.accept(media_type, data)
            {
                slots.insert((i, j));
            }
        }
        if budget.count > 0 {
            messages_left -= 1;
            if messages_left == 0 {
                break;
            }
        }
    }
    slots
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{RenderedImageAnchor, StoredDisplayRole, render_messages_and_media};
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    const MP4: &str = "AAAAGGZ0eXBpc29tAAAAAGlzb21tcDQy";

    #[test]
    fn video_budget_validates_both_container_and_total_decoded_size() {
        let mp4 = |size| {
            let mut bytes = STANDARD.decode(MP4).unwrap();
            bytes.resize(size, 0);
            STANDARD.encode(bytes)
        };
        let mut budget = RenderedVideoBudget::default();
        assert!(!budget.accept("video/mp4", "not-base64"));
        assert!(!budget.accept("video/webm", MP4));
        assert!(!budget.accept("video/3gpp", MP4));
        // One excess decoded byte fits the same base64 size as the limit.
        assert!(!budget.accept("video/mp4", &mp4(1024 * 1024 + 1)));
        assert!(budget.accept("video/mp4", &mp4(512 * 1024)));
        assert!(!budget.accept("video/mp4", &mp4(512 * 1024 + 1)));
        assert!(budget.accept("video/quicktime", &mp4(512 * 1024)));
        assert!(!budget.accept("video/mp4", MP4));
        let mut budget = RenderedVideoBudget::default();
        for _ in 0..4 {
            assert!(budget.accept("video/webm", "GkXfow=="));
        }
        assert!(!budget.accept("video/webm", "GkXfow=="));
    }

    #[test]
    fn video_history_keeps_recent_visible_clips_and_image_only_fallback() {
        let mut session = Session::create_with_id("display-video".into(), None, None);
        let clip = || ContentBlock::Video {
            media_type: "video/mp4".into(),
            data: MP4.into(),
        };
        for _ in 0..5 {
            session.add_message(Role::User, vec![clip()]);
        }
        session.add_message(Role::User, vec![clip()]);
        session.messages.last_mut().unwrap().display_role = Some(StoredDisplayRole::System);
        session.add_message(Role::Assistant, vec![clip()]);
        session.add_message(
            Role::User,
            vec![
                ContentBlock::Text {
                    text: "<system-reminder>private".into(),
                    cache_control: None,
                },
                clip(),
            ],
        );
        session.add_message(
            Role::User,
            vec![
                ContentBlock::Video {
                    media_type: "video/mp4".into(),
                    data: "broken".into(),
                },
                ContentBlock::Image {
                    media_type: "image/png".into(),
                    data: "photo".into(),
                },
            ],
        );
        let (text, images) = crate::session::render_messages_and_images(&session);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].data, "photo");
        assert_eq!(text[0].content.trim(), "[Video]");
        let (mobile_text, media) = render_messages_and_media(&session, true);
        assert_eq!(
            serde_json::to_value(text).unwrap(),
            serde_json::to_value(mobile_text).unwrap()
        );
        assert_eq!(media.len(), 5);
        for (i, item) in media[..4].iter().enumerate() {
            assert_eq!(
                item.anchor,
                Some(RenderedImageAnchor::UserPrompt { ordinal: i + 1 })
            );
            assert_eq!(item.data, MP4);
        }
        assert_eq!(media[4], images[0]);
    }
}
