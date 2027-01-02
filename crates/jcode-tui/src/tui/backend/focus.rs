use super::{COMPOSER_FOCUS_INTERVAL, RemoteConnection};
use crate::protocol::Request;
use std::time::Instant;

impl RemoteConnection {
    /// Tell the server whether this window has focus, and whether an
    /// unfocused window is out of sight, once per change, so it can batch
    /// streamed text for sessions nobody is looking at. A no-op until the
    /// server has advertised support.
    pub async fn sync_focus(&mut self, focused: bool, hidden: bool) {
        let hidden = hidden && !focused;
        if !self.server_accepts_focus || self.reported_focus == Some((focused, hidden)) {
            return;
        }
        let id = self.next_request_id;
        self.next_request_id += 1;
        if self
            .send_request(Request::ClientFocus {
                id,
                focused,
                hidden,
            })
            .await
            .is_ok()
        {
            self.reported_focus = Some((focused, hidden));
            if focused && self.composer_focus_after.is_some() {
                self.composer_focus_after = Some(Instant::now() + COMPOSER_FOCUS_INTERVAL);
            }
        }
    }

    /// Repeat only an already-reported focus state. Never wait behind, or
    /// add to, a busy writer on the key-to-paint path.
    pub(in crate::tui) fn hint_hosted_composer_activity(&mut self) {
        let now = Instant::now();
        if !self.server_accepts_focus
            || self.reported_focus != Some((true, false))
            || self.composer_focus_after.is_none_or(|after| now < after)
            || self
                .outbound_pending
                .load(std::sync::atomic::Ordering::Acquire)
                != 0
            || self.writer.try_lock().is_err()
        {
            return;
        }
        let Ok(mut bytes) = serde_json::to_vec(&Request::ClientFocus {
            id: self.next_request_id,
            focused: true,
            hidden: false,
        }) else {
            crate::logging::debug("Could not encode composer focus hint");
            return;
        };
        bytes.push(b'\n');
        let Ok(done) = self.enqueue_outbound(bytes) else {
            crate::logging::debug("Could not queue composer focus hint");
            return;
        };
        self.next_request_id += 1;
        self.composer_focus_after = Some(now + COMPOSER_FOCUS_INTERVAL);
        // An advisory hint can go stale. Observe the receipt off the UI thread
        // but never retry it after a change of focus or attachment.
        tokio::spawn(async move {
            match done.await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => crate::logging::debug("Composer focus hint write failed"),
                Err(_) => crate::logging::debug("Composer focus hint writer closed"),
            }
        });
    }
}
