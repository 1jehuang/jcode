use super::*;
use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    sync::atomic::{AtomicUsize, Ordering},
    task::Poll,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn saved_claude_capture_follows_rename_and_rejects_replaced_uuid_before_exchange() {
    for replace in [false, true] {
        let _home = crate::auth::account_pins::tests::TestHome::new();
        let label = seed("claude", "work", "original");
        let calls = Arc::new(AtomicUsize::new(0));
        let result =
            refresh_claude_source_with("original".into(), "original-refresh".into(), |_| {
                if replace {
                    claude_auth::remove_account(&label).unwrap();
                    seed("claude", &label, "original");
                } else {
                    claude_auth::rename_account(&label, "claude-renamed").unwrap();
                    seed("claude", &label, "replacement");
                }
                async {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(rotated())
                }
            })
            .await;
        assert_eq!(calls.load(Ordering::SeqCst), usize::from(!replace));
        if replace {
            assert!(result.is_err());
        } else {
            assert_eq!(result.unwrap().access_token, "rotated");
            assert_eq!(
                claude_auth::load_credentials_for_account("claude-renamed")
                    .unwrap()
                    .access_token,
                "rotated"
            );
            assert_eq!(
                claude_auth::load_credentials_for_account(&label)
                    .unwrap()
                    .access_token,
                "replacement"
            );
        }
    }
}

#[tokio::test]
async fn saved_openai_capture_follows_rename_and_rejects_replaced_uuid_before_exchange() {
    for replace in [false, true] {
        let _home = crate::auth::account_pins::tests::TestHome::new();
        let label = seed("openai", "work", "original");
        let pin = crate::auth::account_pins::openai_pin(&label).unwrap();
        if replace {
            crate::auth::codex::remove_account(&label).unwrap();
            seed("openai", &label, "original");
        } else {
            crate::auth::codex::rename_account(&label, "openai-renamed").unwrap();
            seed("openai", &label, "replacement");
        }
        let calls = std::cell::Cell::new(0);
        let result = openai_refresh_cas::refresh_openai_pin_with("original-refresh", &pin, async {
            calls.set(calls.get() + 1);
            Ok(rotated())
        })
        .await;
        assert_eq!(calls.get(), usize::from(!replace));
        if replace {
            assert!(result.is_err());
        } else {
            assert_eq!(result.unwrap().access_token, "rotated");
            assert_eq!(
                crate::auth::codex::load_credentials_for_account("openai-renamed")
                    .unwrap()
                    .access_token,
                "rotated"
            );
            assert_eq!(
                crate::auth::codex::load_credentials_for_account(&label)
                    .unwrap()
                    .access_token,
                "replacement"
            );
        }
    }
}

fn seed(provider: &str, label: &str, token: &str) -> String {
    if provider == "claude" {
        claude_auth::upsert_account(claude_account(label, token)).unwrap()
    } else {
        crate::auth::codex::upsert_account_from_tokens(
            label,
            token,
            &format!("{token}-refresh"),
            None,
            Some(1),
        )
        .unwrap()
    }
}

fn rotated() -> OAuthTokens {
    OAuthTokens {
        access_token: "rotated".into(),
        refresh_token: "rotated-refresh".into(),
        expires_at: chrono::Utc::now().timestamp_millis() + 3_600_000,
        id_token: None,
        scopes: vec!["user:inference".into()],
    }
}

async fn renamed_exchange_runs_once(provider: &str, change: &str) {
    let _home = crate::auth::account_pins::tests::TestHome::new();
    let label = seed(provider, "work", "original");
    let calls = Arc::new(AtomicUsize::new(0));
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/token", listener.local_addr().unwrap());
    let mut server = None;
    let mut first: Pin<Box<dyn Future<Output = Result<OAuthTokens>>>> = if provider == "claude" {
        let calls = calls.clone();
        let request = move |token| async move {
            assert_eq!(token, "original-refresh");
            calls.fetch_add(1, Ordering::SeqCst);
            started_tx.send(()).unwrap();
            release_rx.await.unwrap();
            Ok(rotated())
        };
        if change == "label-caller" {
            Box::pin(refresh_claude_account_with(
                "original-refresh".into(),
                label.clone(),
                request,
            ))
        } else {
            Box::pin(refresh_claude_source_with(
                "original".into(),
                "original-refresh".into(),
                request,
            ))
        }
    } else {
        let calls = calls.clone();
        server = Some(tokio::spawn(async move {
            let mut first = Some((started_tx, release_rx));
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some((key, value)) = line.split_once(':')
                        && key.eq_ignore_ascii_case("content-length")
                    {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                }
                let mut body = vec![0; length];
                stream.read_exact(&mut body).await.unwrap();
                let body = String::from_utf8(body).unwrap();
                assert!(
                    body.contains("refresh_token=original-refresh")
                        || body.contains("refresh_token=other-refresh")
                );
                calls.fetch_add(1, Ordering::SeqCst);
                let gate = first.take();
                tokio::spawn(async move {
                    if let Some((started, release)) = gate {
                        started.send(()).unwrap();
                        release.await.unwrap();
                    }
                    let body = r#"{"access_token":"rotated","refresh_token":"rotated-refresh","expires_in":3600}"#;
                    stream.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
                });
            }
        }));
        if change == "label-caller" {
            Box::pin(refresh_openai_tokens_at(
                &url,
                Duration::from_secs(3),
                "original-refresh",
                Some(label.clone()),
            ))
        } else {
            Box::pin(refresh_openai_source_at(
                "original".into(),
                "original-refresh".into(),
                &url,
                Duration::from_secs(3),
            ))
        }
    };
    tokio::select! { result = &mut first => panic!("exchange ended before barrier: {result:?}"), _ = started_rx => {} }
    let renamed = format!("{provider}-renamed");
    let next = if change == "unrelated" {
        seed(provider, "other", "other");
        "other"
    } else {
        if provider == "claude" {
            claude_auth::rename_account(&label, &renamed).unwrap();
        } else {
            crate::auth::codex::rename_account(&label, &renamed).unwrap();
        }
        if change == "reused-label" {
            seed(provider, &label, "replacement");
        }
        "original"
    };
    let mut second: Pin<Box<dyn Future<Output = Result<OAuthTokens>>>> = if provider == "claude" {
        let calls = calls.clone();
        Box::pin(refresh_claude_source_with(
            next.into(),
            format!("{next}-refresh"),
            move |_| async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(rotated())
            },
        ))
    } else {
        Box::pin(refresh_openai_source_at(
            next.into(),
            format!("{next}-refresh"),
            &url,
            Duration::from_secs(3),
        ))
    };
    if change == "unrelated" {
        let result = tokio::time::timeout(Duration::from_secs(3), second)
            .await
            .expect("another saved account must finish while the first exchange is held")
            .unwrap();
        assert_eq!(result.refresh_token, "rotated-refresh");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        release_tx.send(()).unwrap();
        assert_eq!(first.await.unwrap().refresh_token, "rotated-refresh");
        if let Some(server) = server {
            server.abort();
        }
        return;
    }
    let early = std::future::poll_fn(|cx| {
        Poll::Ready(match second.as_mut().poll(cx) {
            Poll::Ready(result) => Some(result),
            Poll::Pending => None,
        })
    })
    .await;
    release_tx.send(()).unwrap();
    let (first, second) = tokio::join!(first, async {
        match early {
            Some(result) => result,
            None => second.await,
        }
    });
    if let Some(server) = server {
        server.abort();
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "rename must join the actual in-flight exchange"
    );
    if change == "reused-label" {
        let access = if provider == "claude" {
            claude_auth::load_credentials_for_account(&label)
                .unwrap()
                .access_token
        } else {
            crate::auth::codex::load_credentials_for_account(&label)
                .unwrap()
                .access_token
        };
        assert_eq!(access, "replacement");
    }
    for result in [first, second] {
        assert_eq!(result.unwrap().refresh_token, "rotated-refresh");
    }
}

#[tokio::test]
async fn saved_claude_rename_joins_one_provider_exchange() {
    renamed_exchange_runs_once("claude", "renamed").await;
}

#[tokio::test]
async fn saved_openai_rename_joins_one_provider_exchange() {
    renamed_exchange_runs_once("openai", "renamed").await;
}

#[tokio::test]
async fn saved_claude_reused_label_does_not_redirect_a_refresh() {
    renamed_exchange_runs_once("claude", "reused-label").await;
}
#[tokio::test]
async fn saved_openai_reused_label_does_not_redirect_a_refresh() {
    renamed_exchange_runs_once("openai", "reused-label").await;
}
#[tokio::test]
async fn saved_claude_unrelated_account_refresh_remains_parallel() {
    renamed_exchange_runs_once("claude", "unrelated").await;
}
#[tokio::test]
async fn saved_openai_unrelated_account_refresh_remains_parallel() {
    renamed_exchange_runs_once("openai", "unrelated").await;
}

#[test]
fn saved_flight_key_scopes_existing_record_to_home_and_provider() {
    let (pin, key) = {
        let _home = crate::auth::account_pins::tests::TestHome::new();
        let label = seed("claude", "work", "original");
        let pin = crate::auth::account_pins::claude_pin(&label).unwrap();
        let key = crate::auth::refresh_coordinator::saved_account_key("claude", &pin).unwrap();
        assert_ne!(
            key,
            crate::auth::refresh_coordinator::saved_account_key("openai", &pin).unwrap()
        );
        claude_auth::remove_account(&label).unwrap();
        let label = seed("claude", &label, "original");
        let replacement = crate::auth::account_pins::claude_pin(&label).unwrap();
        assert_eq!(pin.identity, replacement.identity);
        assert_ne!(
            key,
            crate::auth::refresh_coordinator::saved_account_key("claude", &replacement).unwrap()
        );
        (pin, key)
    };
    let _home = crate::auth::account_pins::tests::TestHome::new();
    seed("claude", "work", "original");
    assert_ne!(
        key,
        crate::auth::refresh_coordinator::saved_account_key("claude", &pin).unwrap()
    );
}

#[tokio::test]
async fn saved_claude_label_and_source_callers_share_the_same_renamed_flight() {
    renamed_exchange_runs_once("claude", "label-caller").await;
}
#[tokio::test]
async fn saved_openai_label_and_source_callers_share_the_same_renamed_flight() {
    renamed_exchange_runs_once("openai", "label-caller").await;
}
