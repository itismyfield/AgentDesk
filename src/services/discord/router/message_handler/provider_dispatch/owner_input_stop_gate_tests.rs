use super::*;
use crate::services::discord::queue_io::input_owner::refusal::{Cause, Failure, NoKey};

#[tokio::test]
async fn busy_upload_failure_reaches_the_drive_as_a_held_unsent_original() {
    use crate::services::discord::queue_io::input_owner::ingress::Hold;

    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = 100_000_008_458_503_u64;
    let message = channel + 1;
    let (_route, _rest) =
        crate::services::discord::shared_state::test_rest::recording_mock_for_provider(
            800, channel, "-cdx",
        )
        .await;
    let _writer = crate::services::tui_o::writer::host::process_readiness().claim_for_test(channel);
    let mailbox = shared.mailbox(poise::serenity_prelude::ChannelId::new(channel));
    let path = crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join(format!("codex/hold-uploads/{channel}.json"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    mailbox.v2_adopt(path, "hold-uploads".into()).await.unwrap();
    let original: PendingQueueItem = serde_json::from_value(json!({
        "author_id":7, "channel_id":channel, "message_id":message,
        "source_message_ids":[message], "queued_generation":1, "text":PROMPT, "queue_notice_claimed":false,
        "pending_uploads":[{
            "bundle_id":uuid::Uuid::new_v4(), "source_count":1,
            "identity":{"provider":"codex","channel_id":channel.to_string(),"user_msg_id":message.to_string()}
        }]
    }))
    .unwrap();
    mailbox
        .v2_admit_ticket(original.clone(), "held-upload".into())
        .await
        .unwrap();

    let handoff: Handoff = Arc::new({
        let mailbox = mailbox.clone();
        move |front| {
            let mailbox = mailbox.clone();
            Box::pin(async move {
                let claim = claim_turn(&mailbox, front.1.message_id, &front)
                    .await?
                    .ok_or_else(|| {
                        Failure::veto(NoKey::new(Cause::FrontChanged, "front_not_granted"))
                    })?;
                let owner = Registration {
                    native: None,
                    mailbox,
                    execution: Execution::LocalTui,
                    origin: InputOrigin::Discord,
                    phase: target::Phase::Busy,
                    attempt: Value::Null,
                    sources: vec![message.to_string()],
                    transcript: PathBuf::new(),
                    pane: None,
                    author: AUTHOR.into(),
                    name: NAME.into(),
                    clock: Arc::new(|| 10_000),
                    until_done: None,
                    observation: None,
                    recovery: Default::default(),
                };
                let (settled, answer) = tokio::sync::oneshot::channel();
                let worker = paste_busy(
                    (None, ProviderKind::Codex, None),
                    (channel, "held-upload".into(), TurnHost::NonTerminal),
                    claim,
                    owner,
                    (settled, None),
                )
                .await;
                assert!(worker.is_none(), "no provider effect starts");
                answer.await.unwrap()
            })
        }
    });
    let drive = owner_drive(
        (mailbox.clone(), None),
        (ProviderKind::Codex, channel),
        handoff,
        Some(shared),
    );
    let front = mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            let front = owner.front().unwrap();
            assert!(owner.grant_front(&front)?);
            Ok(front)
        })
        .await
        .unwrap();
    let error = (drive.handoff)(front).await.unwrap_err();
    assert_eq!(
        error,
        Failure::veto(NoKey::new(Cause::Uploads, "upload_materialization_failed"))
    );
    assert_eq!(Hold::from_refusal(error.proof()), Some(Hold::Uploads));
    let saved = mailbox
        .v2_request(|slot| slot.as_ref().unwrap().json())
        .await
        .unwrap();
    assert!(saved["head_injection"].is_null(), "{saved}");
    assert_eq!(saved["items"].as_array().unwrap().len(), 1);
    assert_eq!(saved["items"][0]["message_id"], message);
    assert_eq!(saved["items"][0]["text"], json!(original.text));
    assert!(
        saved["items"][0].get("queue_notice_claimed").is_none(),
        "{saved}"
    );
    assert_eq!(
        saved["items"][0]["pending_uploads"],
        json!(original.pending_uploads)
    );
}

#[test]
fn a_successful_driver_that_never_took_the_launch_is_unsent() {
    let modal = || Failure::veto(NoKey::new(Cause::Modal, "fixture modal"));
    let launch = || {
        let attempted = LaunchAttempt::default();
        let saved = attempted.clone();
        let guard = scope::install_launch(Box::new(move |_, _, _, _, _| {
            let refusal = modal();
            *saved.borrow_mut() = Some(Err(refusal.clone()));
            Err(refusal.into())
        }));
        Launch { guard, attempted }
    };
    assert_eq!(
        launch().finish(|| Ok(())).0,
        Err(Failure::veto(NoKey::new(
            Cause::LaunchNotOwned,
            "launch_not_owned"
        )))
    );
    for diagnostic in [r#"NotSent("launch_not_owned")"#, "runtime root unavailable"] {
        let failure = launch().finish(|| Err(diagnostic.into())).0.unwrap_err();
        assert_eq!(failure.proof(), Refusal::Unknown);
        assert_eq!(failure.as_str(), diagnostic);
    }
    let owned = launch();
    let (settled, _) = owned.finish(|| {
        scope::launch_hook().unwrap()(
            scope::Lineage::Created,
            Value::Null,
            Value::Null,
            None,
            Box::new(|_| panic!("callback refused before submit")),
        )
    });
    assert_eq!(settled, Err(modal()));
}
