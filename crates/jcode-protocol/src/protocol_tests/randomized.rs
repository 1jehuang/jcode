#[test]
fn test_protocol_request_roundtrip_randomized_samples() -> Result<()> {
    use rand::{Rng, SeedableRng};

    fn sample_ascii(rng: &mut rand::rngs::StdRng, max_len: usize) -> String {
        let len = rng.random_range(0..=max_len);
        (0..len)
            .map(|_| char::from(rng.random_range(b'a'..=b'z')))
            .collect()
    }

    let mut rng = rand::rngs::StdRng::seed_from_u64(0xC0DEC0DE);

    for id in 0..32u64 {
        let content = sample_ascii(&mut rng, 24);
        let images = if rng.random_bool(0.5) {
            vec![("image/png".to_string(), sample_ascii(&mut rng, 12))]
        } else {
            Vec::new()
        };
        let system_reminder = if rng.random_bool(0.5) {
            Some(sample_ascii(&mut rng, 20))
        } else {
            None
        };
        let req = Request::Message {
            id,
            jarvis_voice: false,
            content: content.clone(),
            images: images.clone(),
            system_reminder: system_reminder.clone(),
            active_skill: None,
            no_reply: rng.random_bool(0.5),
        };
        let decoded = parse_request_json(&serde_json::to_string(&req)?)?;
        let Request::Message {
            id: decoded_id,
            content: decoded_content,
            images: decoded_images,
            system_reminder: decoded_system_reminder,
            no_reply: decoded_no_reply,
            ..
        } = decoded
        else {
            return Err(anyhow!("expected randomized Message"));
        };
        assert_eq!(decoded_id, id);
        assert_eq!(decoded_content, content);
        assert_eq!(decoded_images, images);
        assert_eq!(decoded_system_reminder, system_reminder);
        assert_eq!(
            decoded_no_reply,
            matches!(req, Request::Message { no_reply: true, .. })
        );
    }

    for id in 100..132u64 {
        let working_dir = rng
            .random_bool(0.5)
            .then(|| format!("/tmp/{}", sample_ascii(&mut rng, 12)));
        let selfdev = rng.random_bool(0.5).then(|| rng.random_bool(0.5));
        let target_session_id = rng.random_bool(0.5).then(|| format!("sess_{}", id));
        let client_instance_id = rng.random_bool(0.5).then(|| format!("client-{}", id));
        let client_has_local_history = rng.random_bool(0.5);
        let allow_session_takeover = rng.random_bool(0.5);
        let crash_on_disconnect = rng.random_bool(0.5);
        let continue_on_disconnect = rng.random_bool(0.5);
        let req = Request::Subscribe {
            agent_profile_name: None,
            system_prompt: None,
            supports_pdf_panels: false,
            supports_user_response: false,
            supports_ask_user: false,
            supports_server_failover: false,
            supports_turn_identity: false,
            id,
            working_dir: working_dir.clone(),
            selfdev,
            target_session_id: target_session_id.clone(),
            client_instance_id: client_instance_id.clone(),
            client_has_local_history,
            history_base: None,
            allow_session_takeover,
            crash_on_disconnect,
            continue_on_disconnect,
            terminal_env: Vec::new(),
            account_pins: Vec::new(),
            supports_session_accounts: false,
            client_name: None,
            mcp_servers: Default::default(),
        };
        let decoded = parse_request_json(&serde_json::to_string(&req)?)?;
        let Request::Subscribe {
            agent_profile_name: _,
            system_prompt: _,
            supports_pdf_panels: _,
            supports_user_response: _,
            supports_ask_user: _,
            supports_server_failover: _,
            supports_turn_identity: _,
            id: decoded_id,
            working_dir: decoded_working_dir,
            selfdev: decoded_selfdev,
            target_session_id: decoded_target_session_id,
            client_instance_id: decoded_client_instance_id,
            client_has_local_history: decoded_client_has_local_history,
            history_base: _,
            allow_session_takeover: decoded_allow_session_takeover,
            crash_on_disconnect: decoded_crash_on_disconnect,
            continue_on_disconnect: decoded_continue_on_disconnect,
            terminal_env: _,
            account_pins: _,
            supports_session_accounts: _,
            client_name: _,
            mcp_servers: _,
        } = decoded
        else {
            return Err(anyhow!("expected randomized Subscribe"));
        };
        assert_eq!(decoded_id, id);
        assert_eq!(decoded_working_dir, working_dir);
        assert_eq!(decoded_selfdev, selfdev);
        assert_eq!(decoded_target_session_id, target_session_id);
        assert_eq!(decoded_client_instance_id, client_instance_id);
        assert_eq!(decoded_client_has_local_history, client_has_local_history);
        assert_eq!(decoded_allow_session_takeover, allow_session_takeover);
        assert_eq!(decoded_crash_on_disconnect, crash_on_disconnect);
        assert_eq!(decoded_continue_on_disconnect, continue_on_disconnect);
    }

    Ok(())
}

#[test]
fn test_resume_session_roundtrip_preserves_client_sync_flags() -> Result<()> {
    let req = Request::ResumeSession {
        id: 90,
        session_id: "sess_resume".to_string(),
        client_instance_id: Some("client-456".to_string()),
        client_has_local_history: true,
        allow_session_takeover: true,
        client_name: None,
    };
    let json = serde_json::to_string(&req)?;
    assert!(json.contains("\"type\":\"resume_session\""));
    let decoded = parse_request_json(&json)?;
    let Request::ResumeSession {
        id,
        session_id,
        client_instance_id,
        client_has_local_history,
        allow_session_takeover,
        client_name: _,
    } = decoded
    else {
        return Err(anyhow!("expected ResumeSession"));
    };
    assert_eq!(id, 90);
    assert_eq!(session_id, "sess_resume");
    assert_eq!(client_instance_id.as_deref(), Some("client-456"));
    assert!(client_has_local_history);
    assert!(allow_session_takeover);
    Ok(())
}
