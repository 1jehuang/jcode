use super::*;

impl BridgeState {
    pub(super) fn history_event(
        &mut self,
        event: &Value,
        history_activity: Option<bool>,
    ) -> Vec<ServerFrame> {
        let session = |state: &Self| state.session_id.as_deref().unwrap_or("").to_owned();
        let id = event["id"].as_u64().unwrap_or(0);
        // The daemon volunteers the full session set on `history`,
        // which is the only place it appears: remember it so
        // `list_sessions` can answer with more than this connection.
        self.note_sessions(event);
        if let Some(api_id) = self.take_simple(id, SimpleKind::OkOnHistory) {
            return vec![ServerFrame::reply(api_id, ApiEvent::Ok)];
        }
        if self
            .pending_recovery_history
            .as_ref()
            .is_some_and(|(subscribe_id, target)| {
                *subscribe_id == id
                    && event["session_id"].as_str().is_some_and(|sid| {
                        !sid.is_empty() && target.as_deref().is_none_or(|target| target == sid)
                    })
            })
        {
            self.pending_recovery_history = None;
            let mut frames: Vec<_> = Self::attachment_recovery(event).into_iter().collect();
            frames.extend(Self::side_panel_frame(
                event["session_id"].as_str().unwrap_or(""),
                &event["side_panel"],
            ));
            frames.extend(Self::applet_frame(
                event["session_id"].as_str().unwrap_or(""),
                &event["applets"],
            ));
            return frames;
        }
        // The catalog probe rides the same `history` reply shape but
        // carries no messages: it is model identity, not transcript.
        if self.pending_model_probe == Some(id) {
            self.pending_model_probe = None;
            self.note_models(event);
            return vec![
                ServerFrame::event(self.model_info(session(self), event)),
                ServerFrame::event(self.runtime_info()),
            ];
        }
        // A `list_models` that arrived before the catalog did: the
        // client asked too early, so answer it now that it is here.
        if let Some(api_id) = self.take_simple(id, SimpleKind::Models) {
            self.note_models(event);
            return vec![ServerFrame::reply(
                api_id,
                ApiEvent::Models {
                    session_id: session(self),
                    models: self.available_models.clone(),
                    current: self.current_model.clone(),
                },
            )];
        }
        if let Some(api_id) = self.take_simple(id, SimpleKind::RuntimeInfo) {
            self.note_models(event);
            return vec![ServerFrame::reply(api_id, self.runtime_info())];
        }
        let rewind_history = self.rewind_history_pending(id);
        let api_id = self.take_simple(id, SimpleKind::History);
        if api_id.is_none() && !rewind_history {
            return vec![];
        }
        let mut messages: Vec<HistoryMessage> =
            event["messages"]
                .as_array()
                .map_or_else(Vec::new, |messages| {
                    messages
                        .iter()
                        .map(|m| HistoryMessage {
                            response_stats: serde_json::from_value(m["response_stats"].clone())
                                .unwrap_or(None),
                            role: m["role"].as_str().unwrap_or("").to_string(),
                            content: m["content"].as_str().unwrap_or("").to_string(),
                            tool: Self::history_tool(m),
                        })
                        .collect()
                });
        // A stored terminal-looking row can still belong to a running
        // turn (e.g. an automatic continuation). Do not show a footer yet.
        if history_activity == Some(true) {
            let start = messages.iter().rposition(|m| m.role == "user").unwrap_or(0);
            for message in &mut messages[start..] {
                message.response_stats = None;
            }
        }
        let images = serde_json::from_value(event["images"].clone()).unwrap_or_else(|_| {
            if !event["images"].is_null() {
                eprintln!("Ignoring malformed history images");
            }
            Vec::new()
        });
        let history = ApiEvent::History {
            session_id: session(self),
            messages,
            images,
        };
        let mut frames = vec![match api_id {
            Some(api_id) => ServerFrame::reply(api_id, history),
            None => ServerFrame::event(history),
        }];
        // A snapshot requested before newer stream/terminal events must
        // not resurrect a completed turn or stop a newly started one.
        let fresh_activity =
            self.pending_activity_snapshots.remove(&id) == Some(self.activity_version);
        if fresh_activity && let Some(active) = history_activity {
            self.observed_turn_active = active;
            frames.push(ServerFrame::event(ApiEvent::SessionStatus {
                session_id: session(self),
                status: if active { "running" } else { "idle" }.into(),
                pending_soft_interrupts: None,
            }));
        }
        // Correlation establishes ownership, but reject a conflicting
        // explicit session id rather than hydrating the wrong panel.
        if event["session_id"]
            .as_str()
            .is_none_or(|sid| Some(sid) == self.session_id.as_deref())
        {
            frames.extend(Self::side_panel_frame(&session(self), &event["side_panel"]));
            frames.extend(Self::applet_frame(&session(self), &event["applets"]));
        }
        frames
    }
}
