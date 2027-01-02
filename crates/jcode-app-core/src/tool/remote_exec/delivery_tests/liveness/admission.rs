use super::*;
use futures::FutureExt;

fn child_id() -> String {
    format!("{SWARM_CHILD_PREFIX}{}", uuid::Uuid::new_v4())
}

async fn expect_eof(peer: &mut Peer) {
    assert!(
        timeout(LIMIT, transport::read_frame(peer))
            .await
            .unwrap()
            .unwrap()
            .is_none(),
        "unexpected dispatch or replay"
    );
}

#[tokio::test(start_paused = true)]
async fn replaced_submitter_cannot_receive_prepared_context_or_replay_an_accepted_infer()
-> Result<()> {
    let session = "transport::infer-admission";
    let (old, mut original) = capable(session).await;
    advance(Duration::from_secs(10)).await;
    // Inference must not add a probe round trip, even on an idle capable device.
    let (_, mut accepted) = open(session, &mut original, &Callbacks::default()).await;
    let mut replacement = None;
    let result = inference::submit(session, "submitter", &Default::default(), || {
        // The native attach is synchronous. Replace the slot between lookup
        // and enqueue, exactly where the real context is being cloned.
        replacement = Some(attach(session).now_or_never().unwrap());
        Frame::Infer {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            binding: "binding".into(),
            messages: vec![],
            tools: vec![],
            system: "private".into(),
            callback_v1: None,
        }
    });
    let error = result.err().context("accepted stale inference")?;
    assert_eq!(
        error.to_string(),
        "no attached inference worker for session"
    );
    let (fresh, mut next) = replacement.unwrap();
    assert!(old.online() && fresh.online());
    assert_eq!(old.pending_count(), 1);
    assert_eq!(fresh.pending_count(), 0);
    drop(original);
    let error = timeout(LIMIT, accepted.next()).await?.unwrap().unwrap_err();
    assert_eq!(
        crate::network_retry::hosted_turn_stop(&error.to_string()),
        Some(crate::network_retry::HostedTurnStop::Unknown)
    );
    drop(fresh);
    unregister_session_worker(session).await;
    expect_eof(&mut next).await;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn unanswered_child_probe_blocks_a_new_write_but_lost_prior_receipt_stays_unknown()
-> Result<()> {
    let parent = "transport::child-stall";
    let (client, mut peer) = capable(parent).await;
    let child = child_id();
    let _binding = bind_swarm_child(parent, &child)?;
    let ctx = context(&child);
    let accepted = submit_call("write", Value::Null, &ctx).await?;
    assert!(matches!(read(&mut peer).await, Frame::Call { .. }));
    advance(Duration::from_secs(10)).await;
    let (result, probe) = tokio::join!(
        timeout(Duration::from_secs(10), execute("write", Value::Null, &ctx)),
        health_probe(&mut peer)
    );
    let error = result?.unwrap_err();
    assert!(!error.is::<UnknownToolOutcome>() && error.to_string().contains("not run"));
    assert!(!client.online());
    assert_eq!(client.pending_count(), 1);
    assert!(matches!(read(&mut peer).await, Frame::Cancel { id } if id == probe));

    let (fresh, mut next) = attach(parent).await;
    drop(peer);
    let lost = timeout(LIMIT, receive_call(accepted, &child))
        .await?
        .unwrap_err();
    assert!(lost.is::<UnknownToolOutcome>() && lost.to_string().contains("Do not replay"));
    assert_eq!(fresh.pending_count(), 0);
    // A new request can use the pinned slot again, but this legacy socket
    // did not negotiate probes. Only the explicit new request may arrive.
    advance(Duration::from_secs(10)).await;
    let _explicit = submit_call("read", Value::Null, &ctx).await?;
    assert!(matches!(read(&mut next).await, Frame::Call {name, ..} if name == "read"));
    unregister_session_worker(parent).await;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn child_probe_cannot_authorize_a_changed_socket_binding_or_directory() -> Result<()> {
    enum Change {
        Socket,
        Binding,
        Directory,
    }
    let parent = "transport::child-replace";
    let child = child_id();
    let ctx = context(&child);
    for change in [Change::Socket, Change::Binding, Change::Directory] {
        let (old, mut peer) = capable(parent).await;
        let mut binding = Some(bind_swarm_child(parent, &child)?);
        advance(Duration::from_secs(10)).await;
        let race = async {
            let id = health_probe(&mut peer).await;
            let replacement = match change {
                Change::Socket => Some(capable(parent).await),
                Change::Binding => {
                    drop(binding.take());
                    binding = Some(bind_swarm_child(parent, &child).unwrap());
                    None
                }
                Change::Directory => {
                    let mut envs = SESSION_ENVS.lock().unwrap();
                    let entry = envs.get_mut(parent).unwrap();
                    let slot = entry.envs.get_mut(DEFAULT_ENV_NAME).unwrap();
                    slot.config.working_dir = Some("/different".into());
                    None
                }
            };
            healthy(&mut peer, id).await;
            replacement
        };
        let (result, replacement) = tokio::join!(execute("write", Value::Null, &ctx), race);
        let error = result.unwrap_err();
        assert!(!error.is::<UnknownToolOutcome>() && error.to_string().contains("not run"));
        assert!(old.online());
        assert_eq!(old.pending_count(), 0);
        drop((binding, old));
        unregister_session_worker(parent).await;
        expect_eof(&mut peer).await;
        if let Some((fresh, mut next)) = replacement {
            assert_eq!(fresh.pending_count(), 0);
            drop(fresh);
            expect_eof(&mut next).await;
        }
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn parent_switch_does_not_redirect_a_child_or_probe_a_guest() -> Result<()> {
    let parent = "transport::child-pins";
    let _turn = sandbox::enter(parent, false, true, true);
    let (_, mut device) = capable(parent).await;
    let first = child_id();
    let _device_binding = bind_swarm_child(parent, &first)?;
    let (stream, peer) = duplex(8192);
    let mut guest = BufReader::new(peer);
    let handshake = async {
        let Frame::ProbeEnv {
            id,
            health_only: false,
            ..
        } = read(&mut guest).await
        else {
            panic!("missing private sandbox handshake")
        };
        env_info(&mut guest, id, "/guest").await;
    };
    let (installed, ()) = tokio::join!(
        sandbox::attach(
            parent.into(),
            "/guest".into(),
            sandbox::Guest {
                id: [1; 32],
                github: None
            },
            stream,
            Duration::from_secs(60),
            ()
        ),
        handshake
    );
    installed?;
    advance(Duration::from_secs(10)).await;
    let ctx = context(&first);
    let (device_request, ()) = tokio::join!(submit_call("read", Value::Null, &ctx), async {
        let id = health_probe(&mut device).await;
        sandbox::select(parent);
        healthy(&mut device, id).await;
    });
    let second = child_id();
    let _guest_binding = bind_swarm_child(parent, &second)?;
    let guest_request = submit_call("read", Value::Null, &context(&second)).await?;
    for (peer, request, child, cwd) in [
        (&mut device, device_request?, first, "/device"),
        (&mut guest, guest_request, second, "/guest"),
    ] {
        let Frame::Call {
            id,
            session_id,
            working_dir,
            ..
        } = read(peer).await
        else {
            panic!("expected exactly the child's Call")
        };
        assert_eq!(id, request.id);
        assert_eq!(session_id, child);
        assert_eq!(working_dir, Some(cwd.into()));
    }
    assert!(sandbox::release(parent)?);
    unregister_session_worker(parent).await;
    Ok(())
}
