use super::*;
use crate::gateway::github::tests::{envelope, workspace};

fn key() -> Key {
    Key {
        tenant: TenantId::remote("a").unwrap(),
        session: "session_chat".into(),
        command: Uuid::new_v4(),
    }
}

fn phone() -> Side {
    Side::Phone(
        Relay::default()
            .open(envelope().to_string().as_bytes())
            .unwrap()
            .1,
    )
}

#[tokio::test(start_paused = true)]
async fn bounded_even_when_a_client_disappears_and_drops_unmatched_logins_without_traffic() {
    let deliveries = Arc::new(Deliveries::default());
    let first = key();
    deliveries.join(first.clone(), phone()).unwrap();
    for _ in 1..PER_TENANT {
        deliveries.join(key(), phone()).unwrap();
    }
    assert_eq!(
        deliveries.join(key(), phone()),
        Err("429 Too Many Requests")
    );
    deliveries
        .join(
            Key {
                tenant: TenantId::remote("b").unwrap(),
                ..key()
            },
            phone(),
        )
        .unwrap();
    // Joining an existing entry doesn't allocate or extend the window.
    let (_owner, mut w) = workspace("a", "session_chat", u64::MAX);
    let access = deliveries.native(&mut w, first.command).unwrap();
    tokio::time::sleep(WINDOW + Duration::from_millis(1)).await;
    tokio::task::yield_now().await;
    assert!(deliveries.entries.lock().unwrap().is_empty());
    assert!(w.github_enabled());
    drop(access);
    assert!(!w.github_enabled());
}

#[tokio::test]
async fn links_are_exact_and_never_migrate_to_a_later_turn_or_change_after_sandbox_use() {
    let deliveries = Arc::new(Deliveries::default());
    let id = key();
    deliveries.join(id.clone(), phone()).unwrap();
    assert!(deliveries.join(id.clone(), phone()).is_err());
    for (tenant, session, command) in [
        ("b", "session_chat", id.command),
        ("a", "session_other", id.command),
        ("a", "session_chat", Uuid::new_v4()),
    ] {
        let (_account, mut w) = workspace(tenant, session, u64::MAX);
        let _access = deliveries.native(&mut w, command).unwrap();
        assert!(!w.github_enabled());
    }
    let (_account, mut actual) = workspace("a", "session_chat", u64::MAX);
    let _access = deliveries.native(&mut actual, id.command).unwrap();
    assert!(actual.github_enabled());
    let (_account, mut next) = workspace("a", "session_chat", u64::MAX);
    assert!(deliveries.native(&mut next, id.command).is_none());
    assert!(!next.github_enabled());
    assert!(deliveries.join(id, phone()).is_err());
    for seal in [true, false] {
        let other = key();
        let (account, mut w) = workspace("a", "session_chat", u64::MAX);
        let _access = deliveries.native(&mut w, other.command).unwrap();
        if seal {
            assert!(!w.github_enabled());
        } else {
            drop(account);
        }
        assert!(deliveries.join(other, phone()).is_err());
        assert!(!w.github_enabled());
    }
}
