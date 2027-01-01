use super::*;
use inference_jobs::Part;
use jcode_serverless::gateway::WorkerCapabilities;
use uuid::Uuid;

async fn joined(session: &str, link: Uuid) -> Peer {
    let (client, peer) = attach(session).await;
    client.configure(WorkerCapabilities {
        inference_pin: Some([42; 16]),
        inference_link: Some(link),
        ..Default::default()
    });
    peer
}

#[tokio::test]
async fn inference_rejoins_during_a_long_callback_even_without_an_agent_poll() -> Result<()> {
    let session = "transport::job-callback-gap";
    let link = Uuid::new_v4();
    let mut peer = joined(session, link).await;
    let slot = Callbacks::new(false, true);
    let (id, mut stream) = open(session, &mut peer, &slot).await;
    send(
        &mut peer,
        Frame::InferPart {
            id,
            seq: 1,
            part: Part::Callback {
                request_id: "one".into(),
                tool_name: "write".into(),
                input: serde_json::json!({}),
            },
        },
    )
    .await;
    assert!(matches!(
        stream.next().await,
        Some(Ok(StreamEvent::NativeToolCall { .. }))
    ));
    assert!(matches!(
        read(&mut peer).await,
        Frame::InferAck {
            through: 1,
            answer: None,
            ..
        }
    ));
    let sender = slot.sender().unwrap();
    drop(peer);
    let mut next = joined(session, link).await;
    // No polling of the inference stream until the tool produces its receipt.
    assert!(
        matches!(read(&mut next).await,Frame::InferResume{id:job,through:1,answer:None} if job==id)
    );
    tokio::time::pause();
    tokio::time::advance(inference_jobs::GRACE + LIMIT).await;
    sender
        .send(NativeToolResult::success("one".into(), "proof".into()))
        .await
        .unwrap();
    let poll = tokio::spawn(async move { stream.next().await });
    assert!(
        matches!(read(&mut next).await,Frame::InferAck{through:1,answer:Some(answer),..} if answer.content=="proof")
    );
    send(
        &mut next,
        Frame::InferPart {
            id,
            seq: 2,
            part: Part::End { error: None },
        },
    )
    .await;
    assert!(poll.await?.is_none());
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test]
async fn inference_ordinary_replacement_and_sequence_gaps_never_replay() -> Result<()> {
    for replace in [true, false] {
        let session = if replace {
            "transport::job-replaced"
        } else {
            "transport::job-gap"
        };
        let link = Uuid::new_v4();
        let mut peer = joined(session, link).await;
        let (id, mut stream) = open(session, &mut peer, &Callbacks::default()).await;
        let event = |seq| Frame::InferPart {
            id,
            seq,
            part: Part::Event {
                event: Box::new(StreamEvent::TextDelta("once".into())),
                input_includes_cache: None,
            },
        };
        send(&mut peer, event(1)).await;
        assert!(matches!(stream.next().await,Some(Ok(StreamEvent::TextDelta(s))) if s=="once"));
        drop(peer);
        let mut next = joined(session, if replace { Uuid::new_v4() } else { link }).await;
        let poll = tokio::spawn(async move { stream.next().await });
        if !replace {
            assert!(
                matches!(read(&mut next).await,Frame::InferResume{id:job,through:1,..} if job==id)
            );
            send(&mut next, event(3)).await;
        }
        let err = timeout(LIMIT, poll).await??.unwrap().unwrap_err();
        assert!(err.to_string().contains("hosted turn outcome unknown"));
        if replace {
            assert!(
                timeout(Duration::from_millis(20), transport::read_frame(&mut next))
                    .await
                    .is_err()
            );
        } else {
            assert!(matches!(read(&mut next).await,Frame::Cancel{id:job} if job==id));
        }
        unregister_session_worker(session).await;
    }
    Ok(())
}
