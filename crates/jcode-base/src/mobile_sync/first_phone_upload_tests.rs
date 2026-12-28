use super::*;

// The same ~1.5 MiB of visible history in both cases. Time only the actual
// incremental pass, not the durable save or the background coalescing window.
async fn initial_upload(phone: bool, delay: Duration) -> Vec<usize> {
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _env = enable_fixture(home.path(), &listener);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut session = Session::create_with_id("initial-upload".into(), None, None);
    session.is_debug = false;
    session.created_from_phone = phone;
    for _ in 0..672 {
        session.add_message(
            Role::User,
            vec![ContentBlock::Text {
                text: "x".repeat(2240),
                cache_control: None,
            }],
        );
    }
    session.save_prepared().unwrap();

    let mut chunks = Vec::new();
    let mut bytes = 0;
    let server = async {
        let mut next = 0;
        while next < 672 {
            let (socket, raw) =
                request_bytes(&listener, "POST /mobile/sessions/initial-upload").await;
            bytes += raw.len();
            let body: serde_json::Value = serde_json::from_slice(&raw).unwrap();
            let rows = body["messages"].as_array().unwrap();
            assert!(!rows.is_empty());
            chunks.push(rows.len());
            for row in rows {
                assert_eq!(row["seq"], next);
                next += 1;
            }
            assert!(!load_state().sessions.contains_key(&session.id));
            assert!(!take_phone_upload_hint());
            if !delay.is_zero() {
                assert!(
                    timeout(delay, listener.accept()).await.is_err(),
                    "overlapping request"
                );
            }
            respond(socket, "200 OK", "{}").await;
        }
    };
    let start = Instant::now();
    let (pass, ()) = timeout(Duration::from_secs(10), async {
        tokio::join!(sync_pass(&client, false), server)
    })
    .await
    .unwrap();
    let elapsed = start.elapsed();
    assert_eq!(
        pass.unwrap(),
        SyncReport {
            sessions_uploaded: 1,
            messages_uploaded: 672,
            errors: 0,
        }
    );
    assert_eq!(load_state().sessions[&session.id].uploaded, 672);
    assert_eq!(
        take_phone_upload_hint(),
        phone && session_source() == "local"
    );
    eprintln!("phone={phone} chunks={chunks:?} bytes={bytes} delay={delay:?} elapsed={elapsed:?}");
    chunks
}

#[tokio::test]
async fn only_initial_local_phone_uploads_use_the_full_row_limit() {
    let _lock = storage::lock_test_env();
    let ordinary = [200, 200, 200, 72];
    assert_eq!(initial_upload(false, Duration::ZERO).await, ordinary);
    assert_eq!(initial_upload(true, Duration::ZERO).await, [500, 172]);
    let _cloud = EnvVarGuard::set("JCODE_CLOUD_MACHINE", "1");
    assert_eq!(initial_upload(true, Duration::ZERO).await, ordinary);
}

#[tokio::test]
#[ignore = "paired serial loopback benchmark with 100ms per response"]
async fn benchmark_first_phone_upload() {
    let _lock = storage::lock_test_env();
    for pair in 0..5 {
        for phone in [pair % 2 != 0, pair % 2 == 0] {
            initial_upload(phone, Duration::from_millis(100)).await;
        }
    }
}
