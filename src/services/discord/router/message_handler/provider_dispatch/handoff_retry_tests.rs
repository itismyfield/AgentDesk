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

    const PORT_DISCOVERY_AGENT: &str = "Go-http-client/1.1";

    /// A Discord REST client whose every request is recorded and whose every post fails.
    async fn failing_rest(
        on_first_post: impl FnOnce() + Send + 'static,
    ) -> (Requests, Arc<crate::services::discord::serenity::Http>) {
        use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
        let requests = Requests::default();
        let seen = requests.clone();
        let on_first_post = Arc::new(Mutex::new(Some(on_first_post)));
        let app =
            axum::Router::new().fallback(move |method: Method, uri: Uri, headers: HeaderMap| {
                let status = if method == Method::GET
                    && uri == "/"
                    && !headers.contains_key(header::AUTHORIZATION)
                    && headers
                        .get(header::USER_AGENT)
                        .is_some_and(|value| value == PORT_DISCOVERY_AGENT)
                {
                    StatusCode::NOT_FOUND
                } else {
                    seen.lock()
                        .unwrap()
                        .push(format!("{method} {}", uri.path()));
                    if method == Method::POST
                        && let Some(on_post) = on_first_post.lock().unwrap().take()
                    {
                        on_post();
                    }
                    StatusCode::INTERNAL_SERVER_ERROR
                };
                async move { status }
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
        let proxy = http.proxy.clone().unwrap();
        let transport = reqwest::Client::builder()
            .no_proxy()
            .user_agent(PORT_DISCOVERY_AGENT)
            .build()
            .unwrap();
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
        let mut discovery_status = None;
        for index in 0..=HOLDS.len() {
            drive::wake(drive.clone());
            assert_eq!(await_within(looks.recv(), WAIT_CAP).await, Some(index));
            if index == 3 {
                discovery_status = Some(
                    await_within(transport.get(proxy.as_str()).send(), WAIT_CAP)
                        .await
                        .unwrap()
                        .status(),
                );
            }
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
            (3, 4),
            "one marker per hold; a notice candidate only per hold waiting for a person"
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
        assert_eq!(discovery_status, Some(reqwest::StatusCode::NOT_FOUND));

        let before = requests.lock().unwrap().len();
        let authenticated = transport
            .get(proxy.as_str())
            .header(reqwest::header::AUTHORIZATION, "Bot test-token");
        let response = await_within(authenticated.send(), WAIT_CAP).await.unwrap();
        assert_eq!(
            response.status(),
            reqwest::StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(&requests.lock().unwrap()[before..], ["GET /"]);
    }

    #[tokio::test]
    async fn a_refusal_retried_within_the_grace_posts_nothing_and_one_past_it_posts_once() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let channel = 100_000_009_284_100;
        let (retried, held) = (100_000_009_284_101_u64, 100_000_009_284_102_u64);
        let shared = crate::services::discord::make_shared_data_for_tests();
        let _writer =
            crate::services::tui_o::writer::host::process_readiness().claim_for_test(channel);
        let (requests, http) = failing_rest(|| {}).await;
        let _rest = crate::services::discord::shared_state::test_rest::install(http.clone());
        shared.turn_view_reconciler.record_test_reactions(http);
        let mailbox = shared.mailbox(ChannelId::new(channel));
        let dir = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
        let path = dir.join(format!("codex/held-grace/{channel}.json"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        mailbox
            .v2_adopt(path.clone(), "input-owner".into())
            .await
            .unwrap();
        for message in [retried, held] {
            let original: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
                "message_id":message,"channel_id":channel,"source_message_ids":[message],
                "queued_generation":1,"text":"person input","queue_notice_claimed":false}))
            .unwrap();
            let admitted = admit(&mailbox, &original, AdmissionTicket::new()).await;
            assert!(matches!(
                admitted,
                crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
            ));
        }
        let refused = Arc::new(Mutex::new(Vec::new()));
        let (queue, seen) = (mailbox.clone(), refused.clone());
        let idle: Handoff = Arc::new(move |front: Front| {
            let (queue, seen) = (queue.clone(), seen.clone());
            Box::pin(async move {
                let message = front.1.message_id;
                let first = !seen.lock().unwrap().contains(&message);
                if message == retried && !first {
                    let ctx = QueuePersistenceContext::new(&ProviderKind::Codex, "held", None);
                    queue
                        .cancel_queued_primary_message(MessageId::new(message), ctx)
                        .await;
                    return Ok(());
                }
                seen.lock().unwrap().push(message);
                let hold = queue.v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front));
                hold.await.unwrap();
                let reason = if message == held && first {
                    "NotSent(\"owner_start_failed\")"
                } else {
                    "NotSent(\"LockContended\")"
                };
                Err(reason.to_string())
            })
        });
        let drive = owner_drive(
            (mailbox.clone(), None),
            (ProviderKind::Codex, channel),
            idle,
            Some(shared.clone()),
        );
        drive::wake(drive.clone());
        tokio::time::sleep(std::time::Duration::from_secs(14)).await;
        let posts: Vec<_> = (requests.lock().unwrap().iter())
            .filter(|r| r.starts_with("POST "))
            .cloned()
            .collect();
        assert_eq!(refused.lock().unwrap().first(), Some(&retried));
        assert_eq!(
            posts.len(),
            1,
            "only the front held past the grace: {posts:?}"
        );
        let stored: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(stored["items"].as_array().unwrap().len(), 1, "{stored}");
        assert_eq!(stored["items"][0]["message_id"], held, "{stored}");
        assert_eq!(stored["items"][0]["queue_notice_claimed"], true, "{stored}");
    }
    #[tokio::test(flavor = "current_thread")]
    async fn draft_and_dialog_post_once_before_their_front_is_delivered_once() {
        use crate::services::discord::queue_io::input_ingress::Hold;
        use crate::services::discord::queue_io::input_owner::drive::claim_turn;
        use crate::services::discord::shared_state::test_rest::recording_mock;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let _root = crate::config::TestRuntimeRootGuard::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        for (offset, (refusal, hold)) in [
            ("NotSent(\"DraftNotFullyVisible\")", Hold::Draft),
            ("NotSent(\"Waits(Modal)\")", Hold::Dialog),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(Hold::from_refusal(refusal), Some(hold));
            let channel = 100_000_009_284_320 + offset as u64;
            let message = channel + 10;
            let id = ChannelId::new(channel);
            let queue = shared.mailbox(id);
            let path = crate::services::discord::runtime_store::discord_pending_queue_root()
                .unwrap()
                .join(format!("person-hold-{channel}.json"));
            queue
                .v2_adopt(path, shared.token_hash.clone())
                .await
                .unwrap();
            let item: PendingQueueItem = serde_json::from_value(json!({
                "author_id": 7, "message_id": message, "channel_id": channel,
                "source_message_ids": [message], "queued_generation": 1,
                "text": "person input", "queue_notice_claimed": false
            }))
            .unwrap();
            assert!(matches!(
                admit(&queue, &item, AdmissionTicket::new()).await,
                crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
            ));
            let (log, _rest) = recording_mock(message + 10, channel).await;
            let release = Arc::new(AtomicBool::new(false));
            let delivered = Arc::new(AtomicUsize::new(0));
            let performed = Arc::new(Notify::new());
            let idle: Handoff = {
                let (queue, release, delivered, performed) = (
                    queue.clone(),
                    release.clone(),
                    delivered.clone(),
                    performed.clone(),
                );
                Arc::new(move |front: Front| {
                    let (queue, release, delivered, performed) = (
                        queue.clone(),
                        release.clone(),
                        delivered.clone(),
                        performed.clone(),
                    );
                    Box::pin(async move {
                        if !release.load(Ordering::SeqCst) {
                            queue
                                .v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front))
                                .await?;
                            return Err(refusal.into());
                        }
                        let claim = claim_turn(&queue, message, &front).await?.unwrap();
                        queue
                            .v2_request(move |slot| {
                                slot.as_mut().unwrap().complete_claimed_locally(
                                    (claim.front(), claim.number()),
                                    claim.followers().len(),
                                )
                            })
                            .await?;
                        delivered.fetch_add(1, Ordering::SeqCst);
                        performed.notify_one();
                        Ok(())
                    })
                })
            };
            let mut drive = owner_drive(
                (queue.clone(), None),
                (ProviderKind::Claude, channel),
                idle,
                Some(shared.clone()),
            );
            let pass_settled = Arc::new(Notify::new());
            let completed = pass_settled.clone();
            Arc::get_mut(&mut drive).unwrap().settled = Some(Arc::new(move || {
                let completed = completed.clone();
                Box::pin(async move {
                    completed.notify_one();
                })
            }));
            let posts = || {
                log.lock()
                    .unwrap()
                    .iter()
                    .filter(|(method, _)| method == "POST")
                    .count()
            };
            drive::wake(drive.clone());
            await_within(pass_settled.notified(), WAIT_CAP).await;
            assert_eq!(posts(), 1, "{hold:?}: first handoff posts without waiting");
            assert_eq!(delivered.load(Ordering::SeqCst), 0);
            release.store(true, Ordering::SeqCst);
            drive::wake(drive.clone());
            await_within(performed.notified(), WAIT_CAP).await;
            drive::wake(drive.clone());
            await_within(pass_settled.notified(), WAIT_CAP).await;
            assert_eq!(delivered.load(Ordering::SeqCst), 1);
            assert_eq!(posts(), 1);
            assert!(
                queue
                    .v2_request(|slot| Ok(slot.as_ref().unwrap().front().is_none()))
                    .await
                    .unwrap()
            );
        }
    }
}

mod person_origin {
    use super::super::super::super::owner_input::tests::{BUSY, PROMPT, rollback::IntakeRig};
    use super::super::super::super::{
        owner_drive_for_test as owner_drive, submission_tests::creator_child,
    };
    use crate::services::claude_tui::input::submission::tests::events;
    use crate::services::discord;
    use crate::services::discord::inflight::{InflightTurnState, save_inflight_state};
    use crate::services::discord::queue_io::input_owner::admission::Admission;
    use crate::services::discord::queue_io::input_owner::{admission, routine, start};
    use crate::services::provider::{CancelToken, ProviderKind};
    use crate::services::turn_orchestrator::QueuePersistenceContext;
    use poise::serenity_prelude::{ChannelId, MessageId, UserId};
    use serde_json::json;
    use std::{fs, sync::Arc, time::Duration};

    #[tokio::test(start_paused = true)]
    async fn http_start_rechecks_after_active_turn_ends_without_a_wake() {
        use crate::services::discord::queue_io::input_owner::{drive, effect, held_watch, pump};
        use crate::services::turn_orchestrator::ChannelMailboxRegistry;
        use crate::test_support::wait::{WAIT_CAP, await_within};

        let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _generation =
            discord::runtime_store::allocate_and_publish_process_generation_for_tests(true);
        let channel = ChannelId::new(7_896_414);
        let registry = ChannelMailboxRegistry::default();
        let mailbox = registry.handle(channel);
        let queue = discord::runtime_store::discord_pending_queue_root()
            .unwrap()
            .join("claude/http-start");
        fs::create_dir_all(&queue).unwrap();
        mailbox
            .v2_adopt(queue.join(format!("{channel}.json")), "http".into())
            .await
            .unwrap();
        assert!(
            mailbox
                .try_start_turn(
                    Arc::new(CancelToken::new()),
                    UserId::new(7),
                    MessageId::new(42)
                )
                .await
        );

        let turn = format!("discord:{channel}:9100095826424066539");
        let (original, ticket) =
            routine::synthetic_original(&turn, channel.get(), PROMPT, 1).unwrap();
        let context = start::HeadlessProvenance {
            owner: (7, "http"),
            source: Some("http"),
            metadata: None,
            channel_hint: None,
            label: None,
            dm: None,
        }
        .json(&turn);
        let admitted = admission::admit_with_context(&mailbox, &original, ticket, context).await;
        assert!(matches!(admitted, Admission::Accepted(_)), "{admitted:?}");

        let (sent, mut submissions) = tokio::sync::mpsc::unbounded_channel();
        let submitter = mailbox.clone();
        let idle: drive::Handoff = Arc::new(move |front| {
            let (mailbox, sent) = (submitter.clone(), sent.clone());
            Box::pin(async move {
                let claim = drive::claim_turn(&mailbox, front.1.message_id, &front)
                    .await?
                    .ok_or("HTTP start lost its grant")?;
                let nonce = uuid::Uuid::new_v4().simple().to_string();
                let payload = effect::PreparedPayload {
                    frame: front.1.text.clone(),
                    sources: vec![],
                    attempt: json!({"nonce":nonce,"provider":"claude",
                    "target":{"host":"herdr","owner":"http-start","root":"/drive",
                        "execution_nonce":nonce},
                    "source":{"kind":"pre_source","expected_session_id":null,
                        "expected_transcript":null,"binding_watermark":null}}),
                };
                let leaf: effect::Leaf = Box::new(move |frame| {
                    sent.send(frame).unwrap();
                    Ok(effect::Completion::Submitted)
                });
                let clock = Arc::new(|| chrono::Utc::now().timestamp_millis() as u64);
                match pump::submit_front(&mailbox, Some(claim), payload, clock, leaf).await? {
                    effect::Completion::Submitted => Ok(()),
                    other => Err(format!("{other:?}")),
                }
            })
        });
        let (settled, mut passes) = tokio::sync::mpsc::unbounded_channel();
        let mut pump = owner_drive(
            (mailbox.clone(), None),
            (ProviderKind::Claude, channel.get()),
            idle,
            None,
        );
        let (judged, mut results) = tokio::sync::mpsc::unbounded_channel();
        let handoff = pump.handoff.clone();
        Arc::get_mut(&mut pump).unwrap().handoff = Arc::new(move |front| {
            let handoff = handoff.clone();
            let judged = judged.clone();
            Box::pin(async move {
                let result = handoff(front).await;
                let _ = judged.send(result.clone());
                result
            })
        });
        Arc::get_mut(&mut pump).unwrap().settled = Some(Arc::new(move || {
            let _ = settled.send(());
            Box::pin(async {})
        }));
        drive::wake(pump);
        assert_eq!(await_within(passes.recv(), WAIT_CAP).await, Some(()));
        assert_eq!(
            await_within(results.recv(), WAIT_CAP).await,
            Some(Err("NotSent(\"synthetic_waits_idle\")".into()))
        );
        assert!(
            submissions.try_recv().is_err(),
            "nothing sent during the active turn"
        );
        assert!(!held_watch::has_watch(channel.get()));
        let state = || mailbox.v2_request(|slot| slot.as_ref().unwrap().json());
        assert_eq!(
            state().await.unwrap()["items"][0]["message_id"],
            original.message_id
        );

        let finished = mailbox
            .finish_turn(QueuePersistenceContext::new(
                &ProviderKind::Claude,
                "http",
                None,
            ))
            .await;
        assert!(finished.removed_token.is_some());
        assert_eq!(mailbox.has_active_turn().await, Ok(false));
        let cap = Duration::from_secs(10);
        await_within(
            async {
                assert_eq!(
                    await_within(submissions.recv(), cap).await.as_deref(),
                    Some(PROMPT)
                );
                assert_eq!(await_within(passes.recv(), cap).await, Some(()));
                let after = state().await.unwrap();
                assert_eq!(after["items"], json!([]), "{after}");
                assert!(after["head_injection"].is_null(), "{after}");
                assert_eq!(after["retained_inputs"], json!([]), "{after}");
                assert_eq!(
                    await_within(submissions.recv(), cap).await,
                    None,
                    "exactly one submission"
                );
            },
            cap,
        )
        .await;
    }

    #[tokio::test]
    async fn http_start_rechecks_persisted_readiness_without_a_watch_pg() {
        if !creator_child(concat!(
            module_path!(),
            "::",
            "http_start_rechecks_persisted_readiness_without_a_watch_pg"
        )) {
            return;
        }
        use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
        use crate::services::discord::queue_io::input_owner::{drive, held_watch};
        use crate::services::discord::turn_presence::activity::{
            Activity, activity_now,
            tests::{BindingRoot, bind_turn_mode_transcript, end, prompt, settled_reason, write},
        };
        use crate::test_support::wait::{WAIT_CAP, await_within};

        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let id = 7_896_420;
        let provider = ProviderKind::Claude;
        let rig = IntakeRig::build(
            id,
            false,
            provider.clone(),
            Some(pool.clone()),
            Some(false),
            None,
            None,
        )
        .await;
        let _policy = force_pre_key_hold_for_test(id);
        use std::io::Write;

        let source = &rig.transcript;
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        write(source, &[prompt("previous"), end()]);
        let binding = tempfile::tempdir().unwrap();
        let _binding = BindingRoot::enter(binding.path());
        let pane = provider.build_tmux_session_name(&format!("a1-rollback-{id}"));
        let _mode = bind_turn_mode_transcript(&rig.shared, &provider, id, &pane, source);
        assert_eq!(settled_reason(&rig.shared, &provider, id).await, "closed");
        let record = prompt("completed").to_string();
        let mut transcript = fs::OpenOptions::new().append(true).open(source).unwrap();
        transcript.write_all(&record.as_bytes()[..10]).unwrap();
        assert_eq!(
            activity_now(&rig.shared, &provider, rig.channel)
                .await
                .activity,
            Activity::Unknown
        );

        let (drive, mut settled) = rig.drive();
        drive::wake(drive);
        assert_eq!(
            await_within(settled.recv(), WAIT_CAP).await,
            Some(Err("NotSent(\"synthetic_waits_idle\")".into())),
            "{}",
            rig.trace.text()
        );
        let held = rig.state().await;
        assert_eq!(
            held["readiness_holds"][0]["cause"], "start_unproven",
            "{held}"
        );
        assert!(!held_watch::armed(id));
        assert!(!held_watch::has_watch(id));
        assert!(events(&rig.renderer).is_empty());

        transcript.write_all(&record.as_bytes()[10..]).unwrap();
        transcript.write_all(b"\n").unwrap();
        write(source, &[end()]);
        let cap = Duration::from_secs(10);
        await_within(
            async {
                assert_eq!(
                    await_within(settled.recv(), cap).await,
                    Some(Ok(())),
                    "{}",
                    rig.trace.text()
                );
                let after = rig.state().await;
                assert_eq!(after["items"], json!([]), "{after}");
                assert!(after["head_injection"].is_null(), "{after}");
                assert_eq!(after["retained_inputs"], json!([]), "{after}");
                assert_eq!(await_within(settled.recv(), cap).await, None);
                assert_eq!(events(&rig.renderer), ["paste", "Enter"]);
            },
            cap,
        )
        .await;
        drop(rig);
        pool.close().await;
    }

    async fn busy_rig(channel: u64, pool: sqlx::PgPool) -> IntakeRig {
        let rig = IntakeRig::build(
            channel,
            true,
            ProviderKind::Claude,
            Some(pool),
            None,
            None,
            None,
        )
        .await;
        let generation = discord::runtime_store::generation_path().unwrap();
        fs::create_dir_all(generation.parent().unwrap()).unwrap();
        fs::write(generation, "1").unwrap();
        let persistence =
            QueuePersistenceContext::new(&ProviderKind::Claude, &rig.shared.token_hash, None);
        rig.mailbox.clear(persistence).await;
        let native = rig.renderer.join("transcript");
        fs::write(&native, BUSY).unwrap();
        fs::remove_file(&rig.transcript).unwrap();
        fs::hard_link(&native, &rig.transcript).unwrap();
        let session = rig.shared.core.lock().await.sessions[&rig.channel]
            .session_id
            .clone();
        let name = ProviderKind::Claude.build_tmux_session_name(&format!("a1-rollback-{channel}"));
        let token = Arc::new(CancelToken::new());
        rig.mailbox
            .restore_active_turn(token.clone(), UserId::new(7), MessageId::new(42))
            .await;
        let mut row = InflightTurnState::new(
            ProviderKind::Claude,
            channel,
            None,
            7,
            42,
            43,
            "이미 진행 중인 턴".into(),
            session,
            Some(name),
            Some(rig.transcript.display().to_string()),
            None,
            0,
        );
        row.turn_nonce = token.turn_nonce().map(str::to_string);
        save_inflight_state(&row).unwrap();
        rig
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn imessage_rechecks_when_session_transition_unlocks_without_a_wake_pg() {
        if !creator_child(concat!(
            module_path!(),
            "::",
            "imessage_rechecks_when_session_transition_unlocks_without_a_wake_pg"
        )) {
            return;
        }
        use crate::services::discord::queue_io::input_owner::{drive, held_watch};
        use crate::test_support::wait::{WAIT_CAP, await_within};

        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let rig = busy_rig(7_896_418, pool.clone()).await;
        assert!(!crate::services::claude_tui::owner_input::pre_key_hold_enabled(rig.channel.get()));
        let lock = rig.shared.session_transition_locks.lock(rig.channel);
        let transition = await_within(lock.lock_owned(), WAIT_CAP).await;
        start_input(&rig, "imessage", "transition-lock-recheck").await;
        let (drive, mut settled) = rig.drive();
        drive::wake(drive);
        assert_eq!(
            await_within(settled.recv(), WAIT_CAP).await,
            Some(Err("NotSent(\"session_transition_busy\")".into()))
        );
        assert!(events(&rig.renderer).is_empty());
        let held = rig.state().await;
        assert_eq!(held["items"].as_array().map(Vec::len), Some(1), "{held}");
        assert_eq!(held["items"][0]["text"], PROMPT);
        assert!(held["head_injection"].is_null(), "{held}");
        assert!(!held_watch::has_watch(rig.channel.get()));

        let cap = Duration::from_secs(10);
        drop(transition);
        await_within(
            async {
                assert_eq!(
                    await_within(settled.recv(), cap).await,
                    Some(Ok(())),
                    "{}",
                    rig.trace.text()
                );
                let after = rig.state().await;
                assert_eq!(after["items"], json!([]), "{after}");
                assert!(after["head_injection"].is_null(), "{after}");
                assert_eq!(after["retained_inputs"], json!([]), "{after}");
                assert_eq!(await_within(settled.recv(), cap).await, None);
                assert_eq!(events(&rig.renderer), ["paste", "Enter"]);
                assert_eq!(rig.mailbox.has_active_turn().await, Ok(true));
            },
            cap,
        )
        .await;
        drop(rig);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn imessage_transition_hold_keeps_its_first_deadline_and_retains_unsent_pg() {
        if !creator_child(concat!(
            module_path!(),
            "::",
            "imessage_transition_hold_keeps_its_first_deadline_and_retains_unsent_pg"
        )) {
            return;
        }
        use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
        use crate::services::discord::queue_io::input_owner::drive;
        use crate::test_support::wait::{WAIT_CAP, await_within};
        use tokio::time::Instant;

        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let rig = busy_rig(7_896_419, pool.clone()).await;
        let _policy = force_pre_key_hold_for_test(rig.channel.get());
        let lock = rig.shared.session_transition_locks.lock(rig.channel);
        let transition = await_within(lock.lock_owned(), WAIT_CAP).await;
        start_input(&rig, "imessage", "transition-lock-cap").await;
        let (mut drive, mut settled) = rig.drive();
        Arc::get_mut(&mut drive).unwrap().notice = None;
        let wall = chrono::Utc::now().timestamp_millis() as u64;
        let pinned = Instant::now();
        drive::test_clock::pin(rig.channel.get(), wall);
        drive::wake(drive);
        assert_eq!(
            await_within(settled.recv(), WAIT_CAP).await,
            Some(Err("NotSent(\"session_transition_busy\")".into()))
        );
        let held = await_within(rig.state(), WAIT_CAP).await;
        let holds = held["readiness_holds"]
            .as_array()
            .expect("first hold was saved");
        assert_eq!(holds.len(), 1, "{held}");
        let start = holds[0]["started_at_ms"].as_u64().expect("hold start");
        assert!(
            (wall..=wall + pinned.elapsed().as_millis() as u64).contains(&start),
            "{held}"
        );
        let original = held["items"][0]["message_id"].clone();
        assert!(original.is_u64());
        assert!(events(&rig.renderer).is_empty());

        tokio::time::pause();
        let due = pinned + Duration::from_millis(start - wall + 600_000);
        tokio::time::advance(due.saturating_duration_since(Instant::now())).await;
        await_within(
            async {
                while let Some(result) = await_within(settled.recv(), WAIT_CAP).await {
                    assert_eq!(result, Err("NotSent(\"session_transition_busy\")".into()));
                }
            },
            WAIT_CAP,
        )
        .await;
        let capped = await_within(rig.state(), WAIT_CAP).await;
        assert_eq!(capped["items"], json!([]), "{capped}");
        assert!(capped["head_injection"].is_null(), "{capped}");
        let retained = capped["retained_inputs"].as_array().unwrap();
        assert_eq!(retained.len(), 1, "{capped}");
        assert_eq!(retained[0]["input"]["original"]["message_id"], original);
        assert_eq!(retained[0]["disposition"], "known_not_sent");
        assert_eq!(
            retained[0]["notice"],
            json!({"kind":"retained_retry_required","enqueued":false})
        );
        assert!(events(&rig.renderer).is_empty());

        drop(transition);
        tokio::time::advance(Duration::from_secs(10)).await;
        assert!(events(&rig.renderer).is_empty());
        assert_eq!(
            await_within(rig.state(), WAIT_CAP).await["retained_inputs"],
            capped["retained_inputs"]
        );
        tokio::time::resume();
        drop(rig);
        pool.close().await;
        db.drop().await;
    }

    async fn start_input(rig: &IntakeRig, source: &str, origin: &str) {
        // A Decision original takes its event's stable id, as `start::original` gives it.
        let metadata = json!({"human_input": {"origin_id": origin}});
        let stable =
            crate::services::discord::queue_io::input_owner::origin::InputOrigin::decision_identity(
                rig.channel.get(),
                Some(source),
                Some(&metadata),
            );
        let message = stable.map_or(9_100_095_826_424_066_539, |(message, _)| message);
        let turn = format!("discord:{}:{message}", rig.channel);
        let mut context = start::HeadlessProvenance {
            owner: (7, source),
            source: Some(source),
            metadata: Some(
                json!({"human_input":{"origin_id":origin,"source":source,"reply_contract":"v1"}}),
            ),
            channel_hint: None,
            label: None,
            dm: None,
        }
        .json(&turn);
        // The Decision delivery admits the original the owner start builds: its approved actor is
        // the author, which the owner checks against the event before it writes.
        let (original, ticket) = match source {
            "decision" => {
                let asked = (turn.as_str(), rig.channel.get(), PROMPT);
                let built = start::original(&rig.mailbox, asked, &mut context).await;
                built.unwrap()
            }
            _ => routine::synthetic_original(&turn, rig.channel.get(), PROMPT, 1).unwrap(),
        };
        assert!(matches!(
            admission::admit_with_context(&rig.mailbox, &original, ticket, context).await,
            Admission::Accepted(_)
        ));
    }
}
