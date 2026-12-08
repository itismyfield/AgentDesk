use super::*;
use crate::services::discord::inflight::{InflightTurnState, save_inflight_state};
use crate::services::discord::queue_io::input_owner::{admission, routine, start};
use crate::services::turn_orchestrator::QueuePersistenceContext;
use poise::serenity_prelude::{MessageId, UserId};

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
    let (original, ticket) = routine::synthetic_original(&turn, channel.get(), PROMPT, 1).unwrap();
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
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::person_origin::",
        "imessage_rechecks_when_session_transition_unlocks_without_a_wake_pg"
    )) {
        return;
    }
    use crate::services::discord::queue_io::input_owner::{drive, held_watch};
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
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
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::person_origin::",
        "imessage_transition_hold_keeps_its_first_deadline_and_retains_unsent_pg"
    )) {
        return;
    }
    use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
    use crate::services::discord::queue_io::input_owner::drive;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use tokio::time::Instant;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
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
