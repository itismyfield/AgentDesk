/// A Herdr start held before its first key.
mod unwind {
    use super::super::*;
    use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
    use crate::services::discord::queue_io::input_owner::drive::claim_turn;
    use crate::services::discord::queue_io::input_owner::refusal::Failure as EffectFailure;
    use crate::services::provider::cancel_token_claude_interrupt::HerdrSubmission;
    use crate::services::turn_host::TurnHost;
    use crate::services::turn_orchestrator::QueuePersistenceContext;
    use poise::serenity_prelude::{ChannelId, UserId};

    const HELD: &str = "NotSent(\"held: PreparationHold { reason: \\\"herdr_composer_not_ready\\\", phase: BeforePayload }\")";
    const MESSAGE: u64 = 8_441_001;

    async fn guarded_replies(channel: u64, ended: (HerdrSubmission, bool)) -> usize {
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Claude;
        let channel = ChannelId::new(channel);
        let mailbox = shared.mailbox(channel);
        let queue = crate::services::discord::runtime_store::discord_pending_queue_root()
            .unwrap()
            .join("claude")
            .join(&shared.token_hash)
            .join(format!("{channel}.json"));
        mailbox
            .v2_adopt(queue, shared.token_hash.clone())
            .await
            .unwrap();
        let item: PendingQueueItem = serde_json::from_value(serde_json::json!({"author_id":7,"message_id":MESSAGE,"channel_id":channel.get(),"queued_generation":1,"text":"exact original"})).unwrap();
        mailbox
            .v2_admit_ticket(item, "unwind".into())
            .await
            .unwrap();
        let front = mailbox
            .v2_request(|slot| {
                let owner = slot.as_mut().ok_or("owner")?;
                let front = owner.front().ok_or("front")?;
                owner.grant_front(&front)?;
                Ok(front)
            })
            .await
            .unwrap();
        let claim = claim_turn(&mailbox, MESSAGE, &front)
            .await
            .unwrap()
            .unwrap();
        let token = Arc::new(CancelToken::new());
        let state = token.prepare_herdr_interrupt(
            ProviderKind::Claude,
            &HostedOwner {
                provider: "claude".into(),
                discord_token_hash: shared.token_hash.clone(),
                channel_id: channel.to_string(),
                logical_key: format!("AgentDesk-claude-unwind-{channel}"),
                owner_node: "test-node".into(),
                runtime_root: "test-root".into(),
            },
        );
        let persistence =
            QueuePersistenceContext::new(&ProviderKind::Claude, &shared.token_hash, None);
        assert!(
            mailbox
                .try_start_owner_front((token.clone(), UserId::new(7)), front, persistence)
                .await
                .started
        );
        let (front, number) = (claim.front().clone(), claim.number());
        let attempt = serde_json::json!({"nonce":"n-8441","provider":"claude","target":{"host":"herdr",
            "owner":"unwind","root":"/test","execution_nonce":"e"},"source":{"kind":"pre_source",
            "expected_session_id":null,"expected_transcript":null,"binding_watermark":null}});
        let payload = serde_json::json!({"frame":"f","digest":"d","attribution":{}});
        let reserved = mailbox.v2_request(move |slot| {
            let attempt = serde_json::from_value(attempt).map_err(|e| e.to_string())?;
            let payload = serde_json::from_value(payload).map_err(|e| e.to_string())?;
            let owner = slot.as_mut().ok_or("owner")?;
            owner
                .reserve_claimed((&front, number), attempt, payload)
                .map(drop)
                .map_err(String::from)
        });
        reserved.await.unwrap();
        {
            let mut input = state.submission.lock().unwrap();
            assert!(state.prepare_input(&mut input));
            state.finish_input(&mut input, ended.0, ended.1);
        }
        let host = TurnHost::NonTerminal;
        let turn = StreamingTurn {
            shared: Some(&shared),
            cancel: token.clone(),
            ..StreamingTurn::test_fixture(
                None,
                &ProviderKind::Claude,
                &host,
                channel.get(),
                None,
                "exact original",
            )
        };
        let replies = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reply: super::super::owner_input::Reply = Arc::new({
            let replies = replies.clone();
            move |_| {
                replies.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let failure = Failure::claimed(&mailbox, &claim);
        let inside = failure.guard_reply(reply, token.clone());
        tokio::task::spawn_blocking(move || inside(&Err(EffectFailure::before_key(HELD))))
            .await
            .unwrap();
        let exit = failure.finish_attempt(&turn, Err(EffectFailure::before_key(HELD)), None);
        let refusal = exit.unwrap_err();
        assert!(refusal.proof().surely_unsent());
        assert_eq!(refusal.as_str(), HELD, "the owner keeps its front");
        replies.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[tokio::test]
    async fn a_start_whose_key_may_have_reached_the_pane_answers_its_owner_at_once() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let cases = [
            (HerdrSubmission::Submitted, false, 1),
            (HerdrSubmission::Unknown, false, 1),
            (HerdrSubmission::Unsubmitted, false, 1),
            (HerdrSubmission::Unsubmitted, true, 0),
        ];
        for (case, (submission, untouched, expected)) in cases.into_iter().enumerate() {
            let replies = guarded_replies(8_441_201 + case as u64, (submission, untouched)).await;
            assert_eq!(replies, expected, "case {case}");
        }
    }
}
