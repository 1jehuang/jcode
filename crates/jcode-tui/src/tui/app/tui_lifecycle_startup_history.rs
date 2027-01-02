use super::*;

impl App {
    pub(super) fn restore_remote_startup_history(&mut self, session_id: &str) {
        let load_start = Instant::now();
        let compacted = self
            .session
            .compaction
            .as_ref()
            .map_or(0, |c| c.compacted_count);
        let Ok(preview) = crate::session::RemoteStartupPreview::load(session_id, compacted) else {
            return;
        };

        let render_start = Instant::now();
        // Narrow scope so render intermediates (rendered messages, display
        // message buffers) drop before we strip and retain the session.
        {
            let (rendered_messages, rendered_images) = preview.render();
            let display_messages =
                jcode_tui_messages::display_messages_from_rendered_messages(rendered_messages);
            self.replace_display_messages(display_messages);
            self.remote_side_pane_images = rendered_images;
            self.invalidate_side_pane_images_signature();
        }
        let render_ms = render_start.elapsed().as_millis();

        let image_ms = 0;
        let side_panel = match crate::side_panel::snapshot_for_session(session_id) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                crate::logging::debug(&format!("Could not restore startup side panel: {error}"));
                Default::default()
            }
        };
        self.set_side_panel_snapshot(side_panel);
        if self.remote_session_id.as_deref() != Some(session_id) {
            self.remote_available_service_tiers = None;
            self.remote_supports_compaction = None;
        }
        self.remote_session_id = Some(session_id.to_string());
        let (session, totals) = preview.into_client_stub();
        self.apply_history_usage(totals.has_history().then_some(totals), None, true, false);
        self.session = session;
        // Return temporary decode and render pages before server History arrives.
        crate::process_memory::release_retained_heap("remote_startup_history_stripped");
        self.autoreview_enabled = self
            .session
            .autoreview_enabled
            .unwrap_or(crate::config::config().autoreview.enabled);
        self.autojudge_enabled = self
            .session
            .autojudge_enabled
            .unwrap_or(crate::config::config().autojudge.enabled);
        if let Some(model) = self.session.model.clone() {
            self.update_context_limit_for_model(&model, None);
        }
        self.follow_chat_bottom();
        crate::logging::info(&format!(
            "Remote startup fast restore: session={}, display_messages={}, images={}, load={}ms, render={}ms, images_render={}ms, total={}ms",
            session_id,
            self.display_messages.len(),
            self.remote_side_pane_images.len(),
            load_start
                .elapsed()
                .as_millis()
                .saturating_sub(render_ms + image_ms),
            render_ms,
            image_ms,
            load_start.elapsed().as_millis()
        ));
    }
}
