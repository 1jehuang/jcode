use super::*;

#[test]
fn recovered_images_keep_stable_markers_with_existing_attachments() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let old = ("image/png".to_string(), "old-image".to_string());
    let newer = ("image/png".to_string(), "newer-image".to_string());
    for has_newer_draft in [true, false] {
        let mut app = super::super::tests::create_test_app();
        app.pending_images = vec![newer.clone(), old.clone()];
        if has_newer_draft {
            app.input = "New draft [image 1]".to_string();
        }
        let payload = super::super::FallbackResendPayload {
            content: "Old [image 1] and [image 2]".to_string(),
            images: vec![old.clone(), newer.clone()],
            is_system: false,
            system_reminder: None,
            auto_retry: true,
            retry_attempts: 1,
            raw_input: None,
        };
        app.restore_failover_payload(payload.clone());
        app.sync_model_picker_preview_from_input();
        let expected = if has_newer_draft {
            "New draft [image 1] [image 2]"
        } else {
            "Old [image 2] and [image 1]"
        };
        assert_eq!(app.input, expected);
        assert_eq!(app.pending_images, vec![newer.clone(), old.clone()]);
        app.restore_failover_payload(payload);
        app.sync_model_picker_preview_from_input();
        assert_eq!(app.input, expected, "repeated restoration is idempotent");
        assert_eq!(app.pending_images, vec![newer.clone(), old.clone()]);
    }
}

#[test]
fn terminal_remote_retry_stops_preserve_user_attachments() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for stop in ["budget", "pause", "credential"] {
        let mut app = super::super::tests::create_test_app();
        let image = ("image/png".to_string(), "original-image".to_string());
        app.last_submitted_input = Some("Inspect this screenshot".to_string());
        app.rate_limit_pending_message = Some(PendingRemoteMessage {
            jarvis_voice: false,
            content: "Expanded screenshot instructions".to_string(),
            images: vec![image.clone()],
            is_system: false,
            system_reminder: None,
            auto_retry: true,
            retry_attempts: App::AUTO_RETRY_MAX_ATTEMPTS,
            retry_at: Some(Instant::now()),
        });
        app.rate_limit_reset = Some(Instant::now());
        match stop {
            "budget" => assert!(!app.schedule_pending_remote_retry("interrupted")),
            "pause" => app.pause_exhausted_auto_resume("Paused".to_string(), "Paused"),
            "credential" => app.trip_credential_failure_breaker("401 unauthorized"),
            _ => unreachable!(),
        }
        assert_eq!(app.input, "Inspect this screenshot [image 1]", "{stop}");
        assert_eq!(app.pending_images, vec![image], "{stop}");
        assert!(app.rate_limit_pending_message.is_none(), "{stop}");
        assert!(app.rate_limit_reset.is_none(), "{stop}");
    }
}

#[test]
fn terminal_remote_retry_preserves_draft_and_deduplicates_images() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut app = super::super::tests::create_test_app();
    let image = ("image/png".to_string(), "original-image".to_string());
    app.input = "Keep my new draft [image 1]".to_string();
    app.last_submitted_input = Some("Failed prompt".to_string());
    app.pending_images.push(image.clone());
    app.rate_limit_pending_message = Some(PendingRemoteMessage {
        jarvis_voice: false,
        content: "Expanded failed prompt".to_string(),
        images: vec![image.clone()],
        is_system: false,
        system_reminder: None,
        auto_retry: true,
        retry_attempts: App::AUTO_RETRY_MAX_ATTEMPTS,
        retry_at: None,
    });
    app.pause_exhausted_auto_resume("Paused".to_string(), "Paused");
    assert_eq!(app.input, "Keep my new draft [image 1]");
    assert_eq!(app.pending_images, vec![image]);
    assert!(app.display_messages().iter().any(|message| {
        message.content.contains("Failed prompt")
            && message.content.contains("draft text is preserved")
    }));
}

/// The classic consumption case: the restore filled the composer from an
/// empty draft, so the resend clears the restored slot and the emptied
/// composer no longer counts as holding an attachment.
#[test]
fn fallback_resend_clears_slots_it_restored_into_an_empty_draft() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut app = super::super::tests::create_test_app();
    let image = ("image/png".to_string(), "restored-image".to_string());
    let payload = super::super::FallbackResendPayload {
        content: "Failed prompt [image 1]".to_string(),
        images: vec![image.clone()],
        is_system: false,
        system_reminder: None,
        auto_retry: false,
        retry_attempts: 1,
        raw_input: Some("Failed prompt".to_string()),
    };
    app.restore_failover_payload(payload);
    assert_eq!(app.restored_failover_slots, vec![0]);
    assert_eq!(app.pending_images, vec![image]);

    app.clear_consumed_failover_slots(&[("image/png".to_string(), "restored-image".to_string())]);
    assert_eq!(app.pending_images, [(String::new(), String::new())]);
    assert!(app.take_pending_image_payloads().is_empty());
}

/// A newer draft can own the same image bytes the failover restore reuses.
/// After the fallback resend consumes the restored payload, only a slot the
/// restore produced and the draft does not own may be cleared; the newer
/// draft's identical attachment must survive so its next send keeps the
/// image (greptile PRRT_kwDOQz8JRs7J84jt).
#[test]
fn fallback_resend_does_not_clear_a_newer_drafts_identical_image() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut app = super::super::tests::create_test_app();
    let shared = ("image/png".to_string(), "same-bytes".to_string());
    // A newer draft already attached the same image in slot 0.
    app.pending_images = vec![shared.clone()];
    app.input = "Newer draft [image 1]".to_string();
    // The failed turn's payload restores, reusing the existing slot 0.
    let payload = super::super::FallbackResendPayload {
        content: "Failed prompt [image 1]".to_string(),
        images: vec![shared.clone()],
        is_system: false,
        system_reminder: None,
        auto_retry: false,
        retry_attempts: 1,
        raw_input: Some("Failed prompt".to_string()),
    };
    app.restore_failover_payload(payload.clone());
    // The newer draft's marker owns the shared slot, so the restore records
    // no clearable slot of its own.
    assert!(app.restored_failover_slots.is_empty());
    // The restore kept the newer draft and only its markers, so the shared
    // slot still backs the draft's `[image 1]` marker.
    assert_eq!(app.input, "Newer draft [image 1]");
    assert_eq!(app.pending_images, vec![shared.clone()]);

    // The fallback resend consumes the payload: only a slot the restore
    // produced and the draft does not own may be cleared. Here that is none.
    app.clear_consumed_failover_slots(&payload.images);
    assert_eq!(app.pending_images, vec![shared.clone()]);
    // The next send still carries the image.
    assert_eq!(app.take_pending_image_payloads(), vec![shared]);
}
