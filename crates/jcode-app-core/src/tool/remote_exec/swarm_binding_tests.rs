use super::*;

fn child_id() -> String {
    format!("gateway-swarm:::{}", uuid::Uuid::new_v4())
}

async fn attach(
    parent: &str,
    name: &str,
    dir: &str,
) -> (tokio::io::DuplexStream, oneshot::Receiver<()>) {
    let (stream, peer) = tokio::io::duplex(256);
    let (reader, writer) = tokio::io::split(stream);
    let disconnected = attach_named_session_worker_stream(
        parent,
        Some(name.into()),
        None,
        reader,
        writer,
        Some(dir.into()),
    )
    .await;
    (peer, disconnected)
}

#[tokio::test]
async fn reserved_children_require_a_live_attached_parent() {
    let parent = "tenant-sw-test::command";
    let child = child_id();
    assert!(routes("bash", &child));
    assert!(has_remote_worker(&child));
    assert!(client_for(&child).await.is_err());
    assert!(bind_swarm_child(parent, &child).is_err());
    register_session_worker(parent, "false", None);
    assert!(bind_swarm_child(parent, &child).is_err());
    let _peer = attach(parent, "device", "/workspace").await;
    for invalid in [parent, "gateway-swarm:::bad", "tenant::gateway-swarm:::bad"] {
        assert!(bind_swarm_child(parent, invalid).is_err());
    }
    let guard = bind_swarm_child(parent, &child).unwrap();
    assert!(bind_swarm_child(parent, &child).is_err());
    assert!(bind_swarm_child(&child, &child_id()).is_err());
    drop(guard);
    assert!(routes("read", &child));
    assert!(client_for(&child).await.is_err());
    assert!(client_for(parent).await.is_ok());
    unregister_session_worker(parent).await;
}

#[tokio::test]
async fn child_follows_only_the_bound_slot_across_reconnect() {
    let parent = "tenant-sw-a::shared";
    let other = "tenant-sw-b::shared";
    let child = child_id();
    let (peer, disconnected) = attach(parent, "device", "/first").await;
    let _other = attach(other, "device", "/other").await;
    let guard = bind_swarm_child(parent, &child).unwrap();
    let (original, _) = client_for(parent).await.unwrap();
    let _second = attach(parent, "second", "/second").await;
    switch_env(parent, "second").await.unwrap();
    let (selected, dir) = client_for(&child).await.unwrap();
    assert!(Arc::ptr_eq(&original, &selected));
    assert_eq!(dir, Some(PathBuf::from("/first")));
    drop(peer);
    let _ = disconnected.await;
    let waiting = client_for(&child);
    tokio::pin!(waiting);
    assert!(futures::poll!(&mut waiting).is_pending());
    let (replacement, disconnected) = attach(parent, "device", "/new").await;
    let (selected, dir) = tokio::time::timeout(std::time::Duration::from_secs(1), waiting)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(dir, Some(PathBuf::from("/new")));
    assert!(!Arc::ptr_eq(&original, &selected));
    assert_eq!(
        selected_worker_usage(&child, None).await.0.as_deref(),
        Some("device")
    );
    drop(replacement);
    let _ = disconnected.await;
    let waiting = client_for(&child);
    tokio::pin!(waiting);
    assert!(futures::poll!(&mut waiting).is_pending());
    drop(guard);
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(1), waiting)
            .await
            .unwrap()
            .is_err()
    );
    unregister_session_worker(parent).await;
    unregister_session_worker(other).await;
}
