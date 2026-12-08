use super::*;

mod clock_tests {
    //! A Decision start waiting before any reserve behind a durable external row keeps its delay
    //! clock unless a live turn holds the channel; with the staged policy off the wait times nothing.
    use super::super::super::super::owner_drive_for_test as owner_drive;
    use super::{CancelToken, ChannelId, PendingQueueItem, ProviderKind};
    use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
    use crate::services::discord::inflight::{InflightTurnState, TurnSource, save_inflight_state};
    use crate::services::discord::queue_io::input_owner::admission::{
        Admission, AdmissionTicket, admit_with_context,
    };
    use crate::services::discord::queue_io::input_owner::drive::Handoff;
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    use serde_json::json;

    const START_WAITS: &str = "NotSent(\"synthetic_waits_idle\")";

    /// Seeds the channel's durable row: a prior process's Herdr row AgentDesk started ("prior") or
    /// did not ("prior-external"), an unreadable file ("unread"), or a live turn's own ("live").
    fn seed(channel: u64, row: &str) {
        if row == "unread" {
            let root = crate::services::discord::runtime_store::discord_inflight_root().unwrap();
            std::fs::create_dir_all(root.join("claude")).unwrap();
            std::fs::write(root.join("claude").join(format!("{channel}.json")), "{").unwrap();
            return;
        }
        let (k, c, t) = (ProviderKind::Claude, channel, "native".to_string());
        let mut state =
            InflightTurnState::new(k, c, None, 7, c, c + 1, t, None, None, None, None, 0);
        if row != "prior" {
            state.turn_source = TurnSource::ExternalInput;
        }
        if row != "live" {
            state.born_generation = 0;
            state.hosted_execution_nonce = Some("prior".into());
        }
        save_inflight_state(&state).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_decision_start_keeps_its_delay_clock_behind_a_prior_process_herdr_row() {
        const EARLIER: &str = "busy_readiness_unproven";
        let _root = crate::config::TestRuntimeRootGuard::new();
        let registry = ChannelMailboxRegistry::default();
        let dir = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
        let context = json!({"origin":"headless","source":"decision","metadata":{"human_input":
            {"origin_id":"decision:00000000-0000-4000-8000-000000008459"}}});
        for (channel, row, on, kept) in [
            (8_459_271_u64, "prior", true, Some(EARLIER)),
            (8_459_272, "unread", true, Some("start_unproven")),
            (8_459_273, "prior-external", true, Some(EARLIER)),
            (8_459_274, "live", true, None),
            (8_459_275, "live", false, Some(EARLIER)),
            (8_459_276, "active", true, None),
        ] {
            let _switch = on.then(|| force_pre_key_hold_for_test(channel));
            let mailbox = registry.handle(ChannelId::new(channel));
            let path = dir.join(format!("claude/start-clock/{channel}.json"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            mailbox.v2_adopt(path, "input-owner".into()).await.unwrap();
            let original: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
                "message_id":channel,"channel_id":channel,"source_message_ids":[channel],
                "queued_generation":1,"text":"decided"}))
            .unwrap();
            let ticket = AdmissionTicket::new();
            let admitted = admit_with_context(&mailbox, &original, ticket, context.clone()).await;
            assert!(matches!(admitted, Admission::Accepted(_)), "{row}");
            if row == "active" {
                use poise::serenity_prelude::{MessageId, UserId};
                let (token, by) = (std::sync::Arc::new(CancelToken::new()), UserId::new(7));
                let live = mailbox.restore_active_turn(token, by, MessageId::new(9));
                live.await;
            } else {
                seed(channel, row);
            }
            // Every row but the unread one was already timed by an earlier unproven wait.
            if kept != Some("start_unproven") {
                let earlier = mailbox.v2_request(|slot| {
                    let owner = slot.as_mut().ok_or("no owner")?;
                    let front = owner.front().ok_or("no front")?;
                    owner.hold_readiness(&front, EARLIER, 1_000).map(drop)
                });
                earlier.await.unwrap();
            }
            let idle: Handoff = std::sync::Arc::new(|_| Box::pin(async { Err("idle".into()) }));
            let at = (ProviderKind::Claude, channel);
            let drive = owner_drive((mailbox.clone(), None), at, idle, None);
            let mut clocks = Vec::new();
            for pass in 0..2 {
                let front = mailbox.v2_request(|slot| {
                    let owner = slot.as_mut().ok_or("no owner")?;
                    let front = owner.front().ok_or("no front")?;
                    owner.grant_front(&front)?;
                    Ok(front)
                });
                let result = (drive.handoff)(front.await.unwrap()).await;
                assert_eq!(result, Err(START_WAITS.to_string()), "{row} pass {pass}");
                let state = mailbox.v2_request(|slot| slot.as_ref().unwrap().json());
                let state = state.await.unwrap();
                let holds = state["readiness_holds"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let causes: Vec<_> = holds.iter().map(|hold| hold["cause"].as_str()).collect();
                let expected: Vec<_> = kept.iter().map(|cause| Some(*cause)).collect();
                assert_eq!(causes, expected, "{row} on={on} pass {pass}: {state}");
                clocks.push(holds.first().map(|hold| hold["started_at_ms"].clone()));
            }
            assert_eq!(clocks[0], clocks[1], "{row}: one clock across passes");
            let earlier = kept != Some(EARLIER) || clocks[0] == Some(json!(1_000));
            assert!(earlier, "{row}: the earlier clock");
        }
    }
}

mod held_once_tests {
    //! A person's refused front owes its hold-notice candidate and handback marker once per
    //! hold, however often the owner drive re-judges it; A→B→A is a new hold each time.
    use super::super::super::super::owner_drive_for_test as owner_drive;
    use super::super::super::super::owner_input::held_effects::spy;
    use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
    use crate::services::discord::queue_io::input_owner::drive::{self, Front, Handoff};
    use crate::services::provider::ProviderKind;
    use crate::services::turn_orchestrator::{PendingQueueItem, QueuePersistenceContext};
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use poise::serenity_prelude::{ChannelId, MessageId};
    use serde_json::json;
    use std::os::unix::fs::MetadataExt;
    use std::sync::{Arc, Mutex};
    use tokio::sync::Notify;

    type Requests = Arc<Mutex<Vec<String>>>;

    /// A Discord REST client whose every request is recorded and whose every post fails.
    async fn failing_rest(
        on_first_post: impl FnOnce() + Send + 'static,
    ) -> (Requests, Arc<crate::services::discord::serenity::Http>) {
        use axum::http::{Method, StatusCode, Uri};
        let requests = Requests::default();
        let seen = requests.clone();
        let on_first_post = Arc::new(Mutex::new(Some(on_first_post)));
        let app = axum::Router::new().fallback(move |method: Method, uri: Uri| {
            seen.lock()
                .unwrap()
                .push(format!("{method} {}", uri.path()));
            if method == Method::POST
                && let Some(on_post) = on_first_post.lock().unwrap().take()
            {
                on_post();
            }
            async { StatusCode::INTERNAL_SERVER_ERROR }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = crate::services::discord::serenity::HttpBuilder::new("test-token")
            .proxy(proxy)
            .ratelimiter_disabled(true)
            .build();
        (requests, Arc::new(http))
    }

    #[tokio::test]
    async fn hold_effects_run_once_per_writer_generation_even_when_the_writer_changes_mid_notice() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let (channel, message) = (100_000_008_458_300, 100_000_008_458_301_u64);
        // The owner's notice and marker read the channel through the runtime's own mailbox.
        let shared = crate::services::discord::make_shared_data_for_tests();
        let readiness = crate::services::tui_o::writer::host::process_readiness();
        let writer = readiness.claim_for_test(channel);
        let old_host = readiness.hosted_by(channel).unwrap();
        let new_writer = Arc::new(Mutex::new(None));
        let replacement = new_writer.clone();
        let (requests, http) = failing_rest(move || {
            drop(writer);
            *replacement.lock().unwrap() = Some(readiness.claim_for_test(channel));
            assert_ne!(readiness.hosted_by(channel), Some(old_host));
        })
        .await;
        let _rest = crate::services::discord::shared_state::test_rest::install(http.clone());
        shared.turn_view_reconciler.record_test_reactions(http);
        let mailbox = shared.mailbox(ChannelId::new(channel));
        let dir = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
        let path = dir.join(format!("codex/held-once/{channel}.json"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        mailbox
            .v2_adopt(path.clone(), "input-owner".into())
            .await
            .unwrap();
        let original: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
            "message_id":message,"channel_id":channel,"source_message_ids":[message],
            "queued_generation":1,"text":"held person input","queue_notice_claimed":false}))
        .unwrap();
        let admitted = admit(&mailbox, &original, AdmissionTicket::new()).await;
        assert!(matches!(
            admitted,
            crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
        ));

        // Five looks under one Modal hold whose detail changes, CopyMode, Modal and a repeat; a
        // ninth look's reach proves the eighth settled, and it waits until all is observed.
        const HOLDS: [&str; 8] = [
            "Modal: /tmp/pane-a 1",
            "Modal: /tmp/pane-b 2",
            "Modal: /tmp/pane-c 3",
            "Modal: /tmp/pane-d 4",
            "Modal: /tmp/pane-e 5",
            "CopyMode",
            "Modal",
            "Modal: /tmp/pane-f 6",
        ];
        let (look, mut looks) = tokio::sync::mpsc::unbounded_channel();
        let observed = Arc::new(Notify::new());
        let (held, release) = (mailbox.clone(), observed.clone());
        let sequence = std::sync::atomic::AtomicUsize::new(0);
        let idle: Handoff = Arc::new(move |front: Front| {
            let index = sequence.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let (look, held) = (look.clone(), held.clone());
            let release = release.clone();
            Box::pin(async move {
                let _ = look.send(index);
                await_within(release.notified(), WAIT_CAP).await;
                let Some(hold) = HOLDS.get(index) else {
                    let ctx = QueuePersistenceContext::new(&ProviderKind::Codex, "held", None);
                    let id = MessageId::new(front.1.message_id);
                    held.cancel_queued_primary_message(id, ctx).await;
                    return Ok(());
                };
                let held = held.v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front));
                held.await.unwrap();
                Err(format!("NotSent({hold:?})"))
            })
        });
        let at = (ProviderKind::Codex, channel);
        let drive = owner_drive((mailbox.clone(), None), at, idle, Some(shared.clone()));
        // After each look settled: the queue file's inode and bytes, REST requests, reaction ops.
        let mut after = Vec::new();
        for index in 0..=HOLDS.len() {
            drive::wake(drive.clone());
            assert_eq!(await_within(looks.recv(), WAIT_CAP).await, Some(index));
            let file = (
                std::fs::metadata(&path).unwrap().ino(),
                std::fs::read(&path).unwrap(),
            );
            let rest = requests.lock().unwrap().clone();
            let ops = shared.turn_view_reconciler.ops();
            let marks = ops.iter().filter(|op| op.add && op.emoji == '📬');
            let marks = marks
                .filter(|op| op.target.message_id.get() == message)
                .count();
            after.push((file, rest, (ops.len(), marks), spy::seen(channel)));
            observed.notify_one();
        }
        assert!(new_writer.lock().unwrap().is_some());
        assert_eq!(
            after[2].3,
            (2, 2),
            "the replacement writer reaches its first notice candidate and marker"
        );
        assert_eq!(
            after[8].3,
            (4, 4),
            "one notice candidate and marker per hold"
        );
        let (file, rest, ops, _) = &after[1];
        // The first hold claimed its notice durably, tried its post once and added its marker.
        let stored: serde_json::Value = serde_json::from_slice(&file.1).unwrap();
        assert_eq!(stored["items"][0]["queue_notice_claimed"], true, "{stored}");
        let posts = |rest: &[String]| rest.iter().filter(|r| r.starts_with("POST ")).count();
        assert_eq!(posts(rest), 1, "one failed notice post: {rest:?}");
        assert_eq!(ops.1, 1, "the first hold's one 📬 marker");
        // Re-judging that hold published no queue write, sent nothing and touched no reaction.
        let (file, rest, ops, _) = &after[2];
        for (look, later) in after[3..=5].iter().enumerate() {
            assert_eq!(later.0.0, file.0, "look {}: no publish", look + 2);
            assert_eq!(later.0.1, file.1, "look {}: same bytes", look + 2);
            assert_eq!(later.1, *rest, "look {}: no request", look + 2);
            assert_eq!(
                later.2,
                *ops,
                "look {}: no reaction op of any kind",
                look + 2
            );
        }
        // The failed post is never retried by a later hold either: the claim stays spent.
        assert_eq!(posts(&after[8].1), 1, "{:?}", after[8].1);
    }
}
