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

    /// How a front reaches the channel while a turn holds it.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Holder {
        MailboxTurn,
        UnmanagedRow,
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_running_turn_takes_starts_but_never_inputs_that_open_their_own_session() {
        use crate::services::discord::queue_io::input_owner::{drive, effect, pump, restart_seed};
        use crate::services::turn_orchestrator::ChannelMailboxRegistry;
        use crate::services::turn_orchestrator::restart_operation::Operation;
        use crate::test_support::wait::{WAIT_CAP, await_within};

        let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _generation =
            discord::runtime_store::allocate_and_publish_process_generation_for_tests(true);
        let cases = [
            ("http", Holder::MailboxTurn, false),
            ("restart", Holder::MailboxTurn, true),
            ("restart", Holder::UnmanagedRow, true),
            ("dm_fresh", Holder::MailboxTurn, true),
        ];
        for (at, (source, holder, own_session)) in (0u64..).zip(cases) {
            let channel = ChannelId::new(7_896_414 + at);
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
            match holder {
                Holder::MailboxTurn => assert!(
                    mailbox
                        .try_start_turn(
                            Arc::new(CancelToken::new()),
                            UserId::new(7),
                            MessageId::new(42)
                        )
                        .await
                ),
                Holder::UnmanagedRow => {
                    use crate::services::discord::inflight::TurnSource;
                    let id = channel.get();
                    let mut row = InflightTurnState::new(
                        ProviderKind::Claude,
                        id,
                        None,
                        7,
                        id + 1,
                        0,
                        "external turn".into(),
                        None,
                        None,
                        None,
                        None,
                        0,
                    );
                    row.turn_source = TurnSource::ExternalInput;
                    row.tmux_session_name = Some(format!("external-{id}"));
                    save_inflight_state(&row).unwrap();
                }
            }
            let expected = match source {
                "restart" => {
                    let operation = Operation::new("claude", "token", channel.get(), "m:1");
                    let mut seed = restart_seed::Seed::of(&mailbox, &operation.unwrap())
                        .await
                        .unwrap();
                    let target = restart_seed::Target {
                        nonce: Some("old-nonce"),
                        dispatch: None,
                    };
                    let admitted = seed.admit(&mailbox, ("!restart", "fixture"), target).await;
                    assert!(matches!(admitted, restart_seed::Admitted::Created));
                    restart_seed::PROMPT
                }
                _ => {
                    let turn = format!("discord:{channel}:9100095826424066539");
                    let (original, ticket) =
                        routine::synthetic_original(&turn, channel.get(), PROMPT, 1).unwrap();
                    let fresh = source == "dm_fresh";
                    let mut context = start::HeadlessProvenance {
                        owner: (7, if fresh { "routine" } else { "http" }),
                        source: Some(if fresh { "routine" } else { "http" }),
                        metadata: fresh
                            .then(|| json!({"routine_id":"dm-fresh","execution_strategy":"fresh"})),
                        channel_hint: None,
                        label: None,
                        dm: fresh.then_some(true),
                    }
                    .json(&turn);
                    if fresh {
                        context["origin"] = "routine".into();
                    }
                    let admitted =
                        admission::admit_with_context(&mailbox, &original, ticket, context).await;
                    assert!(matches!(admitted, Admission::Accepted(_)), "{admitted:?}");
                    PROMPT
                }
            };

            let (sent, mut submissions) = tokio::sync::mpsc::unbounded_channel();
            let submitter = mailbox.clone();
            let idle: drive::Handoff = Arc::new(move |front| {
                let (mailbox, sent) = (submitter.clone(), sent.clone());
                Box::pin(async move {
                    let claim = drive::claim_turn(&mailbox, front.1.message_id, &front)
                        .await?
                        .ok_or("the start lost its grant")?;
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
            drive::wake(pump);
            let result = await_within(results.recv(), WAIT_CAP).await.unwrap();
            let case = format!("{source} {holder:?}");
            if own_session && holder == Holder::MailboxTurn {
                assert!(
                    result.is_err(),
                    "{case}: idle consumed the active mailbox's front"
                );
                assert!(submissions.try_recv().is_err(), "{case}");
                assert!(
                    !mailbox
                        .v2_request(|slot| Ok(slot.as_ref().unwrap().front_outstanding()))
                        .await
                        .unwrap()
                );
            } else if own_session {
                assert_eq!(result, Ok(()), "{case}");
                assert_eq!(submissions.try_recv().as_deref(), Ok(expected), "{case}");
            } else {
                // The busy entry, which reads the running turn's row; none is recorded here.
                assert_eq!(
                    result,
                    Err("NotSent(\"busy_turn_unobserved\")".into()),
                    "{case}"
                );
                assert!(submissions.try_recv().is_err(), "{case}: no idle submit");
            }
        }
    }

    /// A start on a pane whose transcript ends mid-record is claimed with no start hold: no unsent
    /// settlement or readiness hold; the writer's own read writes it once the record completes.
    #[tokio::test]
    async fn http_start_on_an_unproven_transcript_is_claimed_without_a_start_hold_pg() {
        if !creator_child(concat!(
            module_path!(),
            "::",
            "http_start_on_an_unproven_transcript_is_claimed_without_a_start_hold_pg"
        )) {
            return;
        }
        use crate::services::discord::queue_io::input_owner::{drive, held_watch};
        use crate::services::discord::turn_presence::activity::{
            Activity, activity_now,
            tests::{BindingRoot, bind_turn_mode_transcript, end, prompt, settled_reason, write},
        };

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
        let early = tokio::time::timeout(Duration::from_secs(3), settled.recv()).await;
        assert!(early.is_err(), "settled before the record ended: {early:?}");
        let during = rig.state().await;
        assert!(during["readiness_holds"].is_null(), "{during}");
        assert!(events(&rig.renderer).is_empty());

        transcript.write_all(&record.as_bytes()[10..]).unwrap();
        transcript.write_all(b"\n").unwrap();
        write(source, &[end()]);
        let ran = tokio::time::timeout(Duration::from_secs(30), settled.recv()).await;
        assert_eq!(ran.ok().flatten(), Some(Ok(())), "{}", rig.trace.text());
        let after = rig.state().await;
        assert_eq!(after["items"], json!([]), "{after}");
        assert!(after["head_injection"].is_null(), "{after}");
        assert_eq!(after["retained_inputs"], json!([]), "{after}");
        assert!(after["readiness_holds"].is_null(), "{after}");
        assert!(!held_watch::has_watch(id));
        assert_eq!(events(&rig.renderer), ["paste", "Enter"]);
        // A closed drive (`Ok(None)`) or silence is fine; only another settlement is a second send.
        let again = tokio::time::timeout(Duration::from_secs(3), settled.recv()).await;
        assert!(!matches!(again, Ok(Some(_))), "a second handoff: {again:?}");
        drop(rig);
        pool.close().await;
        db.drop().await;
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

    #[tokio::test]
    async fn restart_seed_outlives_the_active_mailbox_turn_cap_pg() {
        if creator_child(concat!(
            module_path!(),
            "::restart_seed_outlives_the_active_mailbox_turn_cap_pg"
        )) {
            successor_behind_turn(7_896_421, "restart").await;
        }
    }

    #[tokio::test]
    async fn fresh_routine_yields_to_a_person_in_the_running_turn_pg() {
        if creator_child(concat!(
            module_path!(),
            "::fresh_routine_yields_to_a_person_in_the_running_turn_pg"
        )) {
            successor_behind_turn(7_896_422, "fresh").await;
        }
    }

    #[tokio::test]
    async fn snapshot_yields_to_a_person_in_the_running_turn_pg() {
        if creator_child(concat!(
            module_path!(),
            "::snapshot_yields_to_a_person_in_the_running_turn_pg"
        )) {
            successor_behind_turn(7_896_423, "snapshot").await;
        }
    }

    async fn successor_behind_turn(id: u64, kind: &str) {
        use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
        use crate::services::discord::queue_io::input_owner::{drive, restart_seed};
        use crate::services::turn_orchestrator::restart_operation::Operation;
        use crate::test_support::wait::{WAIT_CAP, await_within};

        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let rig = busy_rig(id, pool.clone()).await;
        let _policy = force_pre_key_hold_for_test(id);
        let mailbox = &rig.mailbox;
        let text = if kind == "restart" {
            let op = Operation::new("claude", &rig.shared.token_hash, id, "m:42").unwrap();
            let mut seed = restart_seed::Seed::of(mailbox, &op).await.unwrap();
            let token = mailbox.cancel_token().await.unwrap().unwrap();
            let target = restart_seed::Target {
                nonce: token.turn_nonce(),
                dispatch: None,
            };
            let admitted = seed.admit(mailbox, ("!restart", "fixture"), target).await;
            assert!(matches!(admitted, restart_seed::Admitted::Created));
            restart_seed::PROMPT
        } else {
            let turn = format!("discord:{id}:9100095826424066541");
            let snapshot = kind == "snapshot";
            let mut context = start::HeadlessProvenance {
                owner: (7, "routine"), source: Some("routine"),
                metadata: Some(json!({"routine_id":"successor", "execution_strategy":if snapshot {"persistent"} else {"fresh"}})),
                channel_hint: None, label: snapshot.then_some("scheduled-snapshot"), dm: Some(!snapshot),
            }.json(&turn);
            context["origin"] = "routine".into();
            let (item, ticket) = routine::synthetic_original(&turn, id, "successor", 7).unwrap();
            let admitted = admission::admit_with_context(mailbox, &item, ticket, context).await;
            assert!(matches!(admitted, Admission::Accepted(_)));
            start_input(&rig, "imessage", "active-turn-follower").await;
            "successor"
        };

        let (drive, mut settled) = rig.drive();
        drive::test_clock::pin(id, chrono::Utc::now().timestamp_millis() as u64);
        drive::wake(drive.clone());
        let first = await_within(settled.recv(), WAIT_CAP).await;
        if kind != "restart" {
            assert_eq!(events(&rig.renderer), ["paste", "Enter"], "{first:?}");
            assert!(
                fs::read_to_string(rig.renderer.join("body"))
                    .unwrap()
                    .ends_with(PROMPT)
            );
        } else {
            assert!(events(&rig.renderer).is_empty());
        }
        assert!(
            !mailbox
                .v2_request(|slot| Ok(slot.as_ref().unwrap().front_outstanding()))
                .await
                .unwrap(),
            "{first:?}"
        );
        let before = rig.state().await;
        assert!(before["readiness_holds"].is_null(), "{before}");
        tokio::time::pause();
        tokio::time::advance(Duration::from_millis(600_001)).await;
        tokio::time::resume();
        drive::wake(drive);
        await_within(settled.recv(), WAIT_CAP)
            .await
            .unwrap()
            .unwrap_err();
        let state = rig.state().await;
        assert_eq!(state["items"].as_array().map(Vec::len), Some(1), "{state}");
        assert_eq!(state["items"][0]["text"], text);
        assert_eq!(state["retained_inputs"], json!([]), "{state}");
        assert!(state["readiness_holds"].is_null(), "{state}");
        assert_eq!(mailbox.has_active_turn().await, Ok(true));
        drop(rig);
        pool.close().await;
        db.drop().await;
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
