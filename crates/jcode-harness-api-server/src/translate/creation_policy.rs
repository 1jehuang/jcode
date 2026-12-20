use super::*;

impl BridgeState {
    pub(super) fn creation_ceiling(
        &self,
        req: &str,
        request: &Value,
    ) -> Result<Option<Vec<String>>, &'static str> {
        if req != "create_session" {
            return Ok(None);
        }
        let Ok(jcode_harness_api::ApiRequest::CreateSession {
            read_only,
            tool_allowlist,
            ..
        }) = serde_json::from_value(request.clone())
        else {
            return Err("Invalid create_session options");
        };
        if !read_only && tool_allowlist.is_none() {
            return Ok(None);
        }
        if self.session_id.is_some() || self.pending_attach_id.is_some() {
            return Err("Restricted create_session requires a fresh connection");
        }
        if !self.session_tool_policy_supported {
            return Err("Daemon does not support session_tool_policy");
        }
        if !read_only {
            return Ok(tool_allowlist);
        }
        Ok(Some(
            ["read", "agentgrep"]
                .into_iter()
                .filter(|name| {
                    tool_allowlist
                        .as_ref()
                        .is_none_or(|list| list.iter().any(|s| s == name))
                })
                .map(str::to_owned)
                .collect(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restricted_creation_is_atomic_and_fails_closed() {
        for (options, expected) in [
            (json!({"read_only":true}), json!(["read", "agentgrep"])),
            (json!({"tool_allowlist":[]}), json!([])),
            (
                json!({"read_only":true,"tool_allowlist":["bash","read"]}),
                json!(["read"]),
            ),
        ] {
            let mut request = options;
            request["req"] = json!("create_session");
            let mut state = BridgeState::default();
            assert!(matches!(
                state.api_request_to_legacy(&request).as_slice(),
                [Outbound::Reply(_)]
            ));
            state.session_tool_policy_supported = true;
            let frames = state.api_request_to_legacy(&request);
            assert!(
                matches!(&frames[0], Outbound::Legacy(subscribe) if subscribe["tool_allowlist"]==expected)
            );
            assert!(matches!(
                state.api_request_to_legacy(&request).as_slice(),
                [Outbound::Reply(_)]
            ));
        }
    }
}
