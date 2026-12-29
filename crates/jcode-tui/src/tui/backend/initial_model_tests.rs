//! Startup `--model` pin confirmation over the remote connection.

use super::*;

fn initial_model_reply(id: u64, error: Option<&str>) -> ServerEvent {
    ServerEvent::ModelChanged {
        id,
        model: "fixture-model".into(),
        provider_name: Some("serverless".into()),
        context_window: None,
        error: error.map(str::to_owned),
        resolved_credential: None,
        provider_oauth_email: None,
        provider_oauth_account_label: None,
        reasoning_effort: None,
    }
}

#[tokio::test]
async fn initial_model_waits_for_its_own_ack_and_replays_bootstrap_in_order() -> Result<()> {
    let mut remote = RemoteConnection::dummy();
    let (reader, mut writer) = remote.take_dummy_peer().unwrap().into_split();
    let mut reader = BufReader::new(reader);
    let peer = async {
        let mut line = String::new();
        reader.read_line(&mut line).await?;
        let Request::SetModel {
            id,
            model,
            persist_default,
            ..
        } = serde_json::from_str(&line)?
        else {
            panic!("missing initial model request");
        };
        assert_eq!(model, "fixture-model");
        // A startup --model pin is a session override, not a saved default.
        assert!(!persist_default);
        for event in [
            initial_model_reply(0, None), // resume sync, not a pin
            ServerEvent::Done { id: 99 },
            initial_model_reply(id, None),
            ServerEvent::Done { id: 100 },
        ] {
            writer
                .write_all(crate::protocol::encode_event(&event).as_bytes())
                .await?;
        }
        Ok::<_, anyhow::Error>(id)
    };
    let (id, ()) = tokio::try_join!(peer, remote.confirm_initial_model("fixture-model"))?;
    assert!(matches!(
        remote.next_event().await,
        RemoteRead::Event(ServerEvent::ModelChanged { id: 0, .. })
    ));
    assert!(matches!(
        remote.next_event().await,
        RemoteRead::Event(ServerEvent::Done { id: 99 })
    ));
    assert!(
        matches!(remote.next_event().await, RemoteRead::Event(ServerEvent::ModelChanged { id: actual, .. }) if actual == id)
    );
    assert!(matches!(
        remote.next_event().await,
        RemoteRead::Event(ServerEvent::Done { id: 100 })
    ));
    Ok(())
}

#[tokio::test]
async fn initial_model_never_accepts_an_unrelated_ack_on_failure() -> Result<()> {
    for rejection in [true, false] {
        let mut remote = RemoteConnection::dummy();
        let (_reader, mut writer) = remote.take_dummy_peer().unwrap().into_split();
        let id = remote.next_request_id_for_test();
        writer
            .write_all(crate::protocol::encode_event(&initial_model_reply(0, None)).as_bytes())
            .await?;
        if rejection {
            writer
                .write_all(
                    crate::protocol::encode_event(&initial_model_reply(id, Some("invalid route")))
                        .as_bytes(),
                )
                .await?;
        }
        writer.shutdown().await?;
        let error = remote
            .confirm_initial_model("wrong")
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(if rejection {
                "invalid route"
            } else {
                "Disconnected"
            }),
            "{error}"
        );
    }
    Ok(())
}
