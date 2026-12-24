use crate::services::discord::SharedData;
use crate::services::discord::turn_finalizer::{
    FinalizeContext, FinalizeOutcome, TerminalEvent, TurnKey, actor_state::LedgerEntry,
};
use crate::services::provider::{CancelToken, ProviderKind};
use poise::serenity_prelude::ChannelId;
use std::{collections::HashMap, sync::Arc};

use crate::services::tui_input::human_frame::history::v2::{
    native::Disposition, native_support::Fixture,
};
use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding, SourceId};
use crate::services::tui_o::writer::input_facts::native::Observation;

fn b2b_shared(pool: Option<sqlx::PgPool>) -> Arc<SharedData> {
    let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(pool);
    Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 1;
    shared
}

fn b2b_batch(f: &Fixture) -> Observation {
    let source = f.ticket.source.as_ref().unwrap();
    let rows = [
        serde_json::json!({"type":"user","uuid":"own","sessionId":"native","message":{"content":"한국어 원본 입력"}}),
        serde_json::json!({"type":"system","subtype":"turn_duration"}),
    ];
    std::fs::write(
        &source.transcript,
        rows.iter().map(|r| format!("{r}\n")).collect::<String>(),
    )
    .unwrap();
    assert_eq!(
        f.history.receipt(
            "native-fixture",
            &f.ticket.key,
            (
                &source.transcript,
                0,
                "user",
                Some("own"),
                "한국어 원본 입력"
            )
        ),
        Some(true)
    );
    let binding = SourceBinding {
        channel_id: f.ticket.channel_id,
        provider: ShadowProvider::Claude,
        source: SourceId {
            session_id: source.session_id.clone(),
            path: source.transcript.clone(),
            dev: source.file[0],
            ino: source.file[1],
        },
    };
    let mut facts =
        crate::services::tui_o::writer::input_facts::InputFacts::open(binding.clone()).unwrap();
    facts.observe_native().unwrap();
    facts.poll(u64::MAX).unwrap();
    Observation {
        devices: Vec::new(),
        receipts: Vec::new(),
        terminal: None,
        binding,
        generation: 3,
        binding_seq: 4,
        revision: 5,
        through: facts.observation_progress().0,
        registrations_fingerprint:
            crate::services::tui_o::writer::input_facts::native::registrations_fingerprint(
                &f.history.native_evidence_registrations_for_test().unwrap(),
            )
            .unwrap(),
        evidence: facts
            .native_evidence(&f.history.native_evidence_registrations_for_test().unwrap())
            .unwrap(),
    }
}

fn b2b_row(f: &Fixture) -> crate::services::discord::inflight::InflightTurnState {
    use crate::domain::human_input::native_source::Execution;

    let episode = f.ticket.owning_episode.as_ref().unwrap();
    let source = f.ticket.source.as_ref().unwrap();
    let mut row = crate::services::discord::inflight::InflightTurnState::new(
        ProviderKind::Claude,
        f.ticket.channel_id,
        None,
        7,
        episode.user_message_id,
        episode.user_message_id,
        "original".into(),
        Some(source.session_id.clone()),
        source.target["owner"].as_str().map(str::to_owned),
        Some(source.transcript.display().to_string()),
        None,
        0,
    );
    row.turn_nonce = Some(episode.turn_nonce.clone());
    row.born_generation = episode.generation;
    match source.execution().unwrap() {
        Execution::Herdr(nonce) => row.hosted_execution_nonce = Some(nonce.into()),
        Execution::Tmux { nonce, .. } => row.tmux_execution_nonce = Some(nonce.into()),
    }
    crate::services::discord::inflight::save_inflight_state(&row).unwrap();
    crate::services::discord::inflight::load_inflight_state(
        &ProviderKind::Claude,
        f.ticket.channel_id,
    )
    .unwrap()
}

async fn b2b_active(f: &Fixture, shared: &Arc<SharedData>) -> (TurnKey, Arc<CancelToken>) {
    let episode = f.ticket.owning_episode.as_ref().unwrap();
    let key = TurnKey::new(
        ChannelId::new(f.ticket.channel_id),
        episode.user_message_id,
        episode.generation,
    )
    .with_episode_nonce(Some(&episode.turn_nonce));
    let actor = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        episode.turn_nonce.clone(),
    )));
    shared
        .mailbox(key.channel_id)
        .restore_active_turn(
            actor.clone(),
            serenity::model::id::UserId::new(7),
            serenity::model::id::MessageId::new(key.user_msg_id),
        )
        .await;
    shared
        .restart
        .global_active
        .store(1, std::sync::atomic::Ordering::SeqCst);
    (key, actor)
}

#[tokio::test]
async fn native_8148_b2b2_runtime_witness_rejects_nonce_aba_under_row_lock() {
    use crate::services::discord::inflight;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::at(runtime.path().join("runtime/frames.json"), 8148964, true);
    let captured = b2b_row(&f);
    let path = inflight::inflight_state_path(
        &inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Claude,
        captured.channel_id,
    );
    let mut replacement = captured.clone();
    replacement.hosted_execution_nonce = Some("successor-execution".into());
    let bytes = serde_json::to_vec(&replacement).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let root = runtime.path().canonicalize().unwrap();
    let shared = b2b_shared(None);
    let (outcome, reason) = shared.retire_native_row(&ProviderKind::Claude, &captured, false);
    assert_eq!(outcome, inflight::GuardedClearOutcome::UserMsgMismatch);
    assert_eq!(reason, "native_runtime_changed");
    let effect = blake3::hash(b"fixture captured projection effect");
    let result =
        crate::services::discord::turn_finalizer::native_effects::stage_projection_for_tests(
            &shared, &root, &captured, effect,
        );
    assert!(matches!(result, Err(reason) if reason == "native_runtime_changed"));
    assert_eq!(std::fs::read(path).unwrap(), bytes);
}

#[tokio::test]
async fn native_projection_retires_after_heartbeat_and_replays_its_retirement() {
    use crate::services::discord::{inflight, turn_finalizer::native_effects};
    use crate::services::turn_orchestrator::native_settlement::EffectConfirmation;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::at(runtime.path().join("runtime/frames.json"), 8148978, true);
    let captured = b2b_row(&f);
    let path = inflight::inflight_state_path(
        &inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Claude,
        captured.channel_id,
    );
    let mut heartbeat = captured.clone();
    heartbeat.save_generation += 1;
    heartbeat.updated_at = "2026-01-01T00:00:01Z".into();
    std::fs::write(&path, serde_json::to_vec(&heartbeat).unwrap()).unwrap();
    let root = runtime.path().canonicalize().unwrap();
    let shared = b2b_shared(None);
    let effect = blake3::hash(b"heartbeat projection effect");
    for _ in 0..2 {
        let result = native_effects::stage_projection_for_tests(&shared, &root, &captured, effect);
        assert!(matches!(result, Ok(EffectConfirmation::ProjectionRetired)));
        assert!(!path.exists());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_8148_b2b2_registered_scope_rejects_legacy_completion_and_body() {
    use crate::services::discord::{inflight, turn_bridge::native_input};
    use native_redesign_red::{bound_fixture, r3_keyed, r3_shared};
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let dir = root.join("runtime");
    std::fs::create_dir_all(&dir).unwrap();
    let singleton = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let shared = r3_shared(&root, &singleton, None, 1);
    let channel = 8148965;
    let (_, id, attempt, key) = bound_fixture(&shared, &dir, channel).await;
    r3_keyed(&shared, channel, &id, &attempt).await;
    let mailbox = shared.mailbox(key.channel_id);
    let actor = mailbox.snapshot().await.cancel_token.unwrap();
    let row = inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel).unwrap();
    let path = inflight::inflight_state_path(
        &inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Claude,
        channel,
    );
    let bytes = std::fs::read(&path).unwrap();

    assert_eq!(
        native_input::state(&shared, &ProviderKind::Claude, &row, &actor).await,
        native_input::State::Pending
    );
    let mut body = "foreign turn before our membership".to_owned();
    assert!(
        native_input::reject_legacy_body(&shared, &ProviderKind::Claude, &row, &actor, &mut body)
            .await
    );
    assert!(body.is_empty());
    assert!(native_input::neutral_exit(&shared, &ProviderKind::Claude, &row, &actor).await);
    for event in [
        TerminalEvent::Complete,
        TerminalEvent::GateTimeout {
            pane_quiescent: Some(true),
        },
    ] {
        let outcome = shared
            .turn_finalizer
            .submit_terminal(
                key,
                ProviderKind::Claude,
                event,
                FinalizeContext::watcher(),
                shared.clone(),
            )
            .await;
        assert!(matches!(outcome, FinalizeOutcome::Deferred));
    }
    let other = CancelToken::from_persisted_turn_nonce(Some("successor-native".into()));
    assert!(!native_input::neutral_exit(&shared, &ProviderKind::Claude, &row, &other).await);
    assert!(Arc::ptr_eq(
        mailbox.snapshot().await.cancel_token.as_ref().unwrap(),
        &actor
    ));
    assert_eq!(std::fs::read(path).unwrap(), bytes);
}

fn review_soft_input(id: u64) -> crate::services::turn_orchestrator::Intervention {
    crate::services::turn_orchestrator::pending_queue_item_to_intervention(
        serde_json::from_value(serde_json::json!({"author_id":7,"message_id":id,
            "source_message_ids":[id],"queued_generation":1,"text":"retained V1 input"}))
        .unwrap(),
        std::time::SystemTime::now(),
        std::time::Instant::now(),
    )
}

#[tokio::test]
async fn native_8148_review_v1_partial_release_keeps_terminal_accounting() {
    use crate::services::discord::{inflight, turn_completion_events};
    use crate::services::turn_orchestrator::test_support::{fail_queue_saves, queue_save_faults};
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use std::sync::atomic::Ordering;
    let _root = crate::config::TestRuntimeRootGuard::new();
    for capture_only in [false, true] {
        let channel = ChannelId::new(81489850 + u64::from(capture_only));
        let shared = b2b_shared(None);
        let provider = ProviderKind::Antigravity;
        let finish_context = crate::services::discord::turn_finalizer::FinalizeContext {
            clear_inflight: true,
            ..crate::services::discord::turn_finalizer::FinalizeContext::bridge()
        };
        let actor = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
            "v1-exact".into(),
        )));
        shared
            .mailbox(channel)
            .restore_active_turn(
                actor.clone(),
                serenity::model::id::UserId::new(7),
                serenity::model::id::MessageId::new(channel.get() + 1),
            )
            .await;
        shared.restart.global_active.store(1, Ordering::SeqCst);
        let key = TurnKey::new(channel, channel.get() + 1, 1).with_episode_nonce(Some("v1-exact"));
        let mut row = inflight::InflightTurnState::new(
            provider.clone(),
            channel.get(),
            None,
            7,
            key.user_msg_id,
            key.user_msg_id,
            "pipe input".into(),
            None,
            None,
            None,
            None,
            0,
        );
        row.turn_nonce = Some("v1-exact".into());
        row.born_generation = 1;
        inflight::save_inflight_state(&row).unwrap();
        let context =
            crate::services::discord::queue_persistence_context(&shared, &provider, channel);
        assert!(
            shared
                .mailbox(channel)
                .enqueue(review_soft_input(channel.get() + 2), context)
                .await
                .enqueued
        );
        assert!(shared.mailbox(channel).snapshot().await.v2_queue.is_none());
        let mut events = turn_completion_events::subscribe_turn_completion_events(&shared);
        fail_queue_saves(channel, 1);
        if capture_only {
            let captured = await_within(
                crate::services::discord::turn_finalizer::episode::claim_normal_episode(
                    &shared,
                    &provider,
                    key,
                    true,
                    Some(actor.clone()),
                ),
                WAIT_CAP,
            )
            .await
            .unwrap()
            .unwrap();
            assert!(
                captured
                    .finish
                    .removed_token
                    .as_ref()
                    .is_some_and(|t| Arc::ptr_eq(t, &actor))
            );
            assert!(captured.finish.persistence_error.is_some());
            let snapshot = captured.snapshot;
            let finish = captured.finish;
            let result =
                crate::services::discord::turn_finalizer::finalize::do_finalize_with_release(
                    key,
                    provider,
                    &crate::services::discord::turn_finalizer::TerminalEvent::Complete,
                    finish_context,
                    snapshot.as_ref(),
                    &shared,
                    Some(finish),
                    false,
                )
                .await;
            assert!(matches!(
                result,
                crate::services::discord::turn_finalizer::FinalizeOutcome::Finalized {
                    removed_token: Some(_),
                    ..
                }
            ));
        } else {
            let mut ledger = HashMap::from([(
                key.exact_key(),
                LedgerEntry::registered(
                    key,
                    provider.clone(),
                    crate::services::discord::inflight::RelayOwnerKind::None,
                    crate::services::discord::turn_finalizer::CompletionAdmissionPlan::Immediate,
                ),
            )]);
            let mut pending = HashMap::new();
            let evidence = || crate::services::discord::turn_finalizer::episode::TerminalEvidence {
                episode_captured: true,
                turn_nonce: Some("v1-exact".into()),
                claim_snapshot: None,
                probed_tmux_session: None,
            };
            let result = await_within(
                crate::services::discord::turn_finalizer::terminal_handler::handle_terminal(
                    &mut ledger,
                    &mut pending,
                    key,
                    provider.clone(),
                    crate::services::discord::turn_finalizer::TerminalEvent::Complete,
                    finish_context,
                    evidence(),
                    &shared,
                ),
                WAIT_CAP,
            )
            .await;
            assert!(matches!(
                result,
                crate::services::discord::turn_finalizer::FinalizeOutcome::Finalized {
                    removed_token: Some(_),
                    ..
                }
            ));
            assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
            let mut released = 0;
            let mut eligible = 0;
            while let Ok(event) = events.try_recv() {
                released += usize::from(
                    event.phase == turn_completion_events::TurnCompletionPhase::MailboxReleased,
                );
                eligible += usize::from(event.queue_is_eligible());
            }
            assert_eq!((released, eligible), (1, 1));
            let duplicate =
                crate::services::discord::turn_finalizer::terminal_handler::handle_terminal(
                    &mut ledger,
                    &mut pending,
                    key,
                    provider,
                    crate::services::discord::turn_finalizer::TerminalEvent::Complete,
                    finish_context,
                    evidence(),
                    &shared,
                )
                .await;
            assert!(matches!(
                duplicate,
                crate::services::discord::turn_finalizer::FinalizeOutcome::AlreadyFinalized
            ));
            crate::services::discord::turn_finalizer::reconcile::reconcile(
                channel,
                &mut ledger,
                &mut pending,
                &shared,
            )
            .await;
            assert!(events.try_recv().is_err());
        }
        assert_eq!(queue_save_faults(channel, true), 0);
        assert!(actor.cancelled.load(Ordering::SeqCst));
        assert!(actor.is_completion_cleanup());
        assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
        let snapshot = shared.mailbox(channel).snapshot().await;
        assert!(snapshot.cancel_token.is_none());
        assert_eq!(snapshot.intervention_queue.len(), 1);
        assert!(
            inflight::load_inflight_state_read_only(&row.provider_kind().unwrap(), channel.get())
                .is_none()
        );
    }
}

struct SupplyBindings {
    events: std::sync::Mutex<Vec<crate::services::tui_o::writer::binding::BindingEvent>>,
    notice: tokio::sync::watch::Sender<u64>,
}
impl crate::services::tui_o::writer::binding::BindingEvents for SupplyBindings {
    fn binding_events_since(
        &self,
        channel: u64,
        after: u64,
    ) -> Result<Vec<crate::services::tui_o::writer::binding::BindingEvent>, String> {
        Ok(self
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.channel_id == channel && e.seq > after)
            .cloned()
            .collect())
    }
    fn subscribe(&self, _: u64) -> tokio::sync::watch::Receiver<u64> {
        self.notice.subscribe()
    }
}

type SupplyWriter = crate::services::tui_o::writer::deliver::ChannelWriter<
    crate::services::tui_o::writer::host::test_io::Posts,
    crate::services::tui_o::writer::host::test_io::AnyLease,
    crate::services::tui_o::writer::host::test_io::Alarms,
>;
struct SupplyCapture {
    writer: SupplyWriter,
    sources: crate::services::tui_o::writer::rotation::Sources<SupplyBindings>,
    deriver: crate::services::tui_o::writer::pieces::UnitDeriver,
    owed: std::collections::VecDeque<crate::services::tui_o::writer::pieces::Derived>,
    bindings: Arc<SupplyBindings>,
    posts: Arc<crate::services::tui_o::writer::host::test_io::Posts>,
    _store: crate::services::tui_o::store::OStore,
}
impl SupplyCapture {
    fn new(f: &Fixture, root: &std::path::Path, enabled: bool) -> Self {
        use sha2::Digest;
        Self::resume_at(f, root, enabled, 0, hex::encode(sha2::Sha256::digest(b"")))
    }
    fn resume_at(
        f: &Fixture,
        root: &std::path::Path,
        enabled: bool,
        through: u64,
        prefix_hash: String,
    ) -> Self {
        let dev = f.ticket.source.as_ref().unwrap().file[0];
        Self::resume_at_dev(f, root, enabled, (through, prefix_hash), dev)
    }
    fn resume_at_dev(
        f: &Fixture,
        root: &std::path::Path,
        enabled: bool,
        (through, prefix_hash): (u64, String),
        dev: u64,
    ) -> Self {
        let target = &f.ticket.source.as_ref().unwrap().target;
        Self::resume_at_scope(
            &f.ticket,
            root,
            enabled,
            (through, prefix_hash),
            dev,
            (
                target["owner"].as_str().unwrap(),
                target["execution_nonce"].as_str().unwrap(),
            ),
            |event| vec![event],
        )
    }
    fn resume_at_scope(
        ticket: &crate::domain::human_input::native_source::Ticket,
        root: &std::path::Path,
        enabled: bool,
        (through, prefix_hash): (u64, String),
        dev: u64,
        (logical, execution): (&str, &str),
        events: impl FnOnce(
            crate::services::tui_o::writer::binding::BindingEvent,
        ) -> Vec<crate::services::tui_o::writer::binding::BindingEvent>,
    ) -> Self {
        use crate::services::tui_o::{
            store::{InitSource, Initialized, OStore, StoreConfig},
            writer::{
                binding::{
                    BindingCause, BindingEvent, BindingEvidence, BindingRecord, BindingTarget,
                },
                host::test_io::{Alarms, AnyLease, Posts},
            },
        };
        let s = ticket.source.as_ref().unwrap();
        let provider = match s.provider.as_str() {
            "claude" => ShadowProvider::Claude,
            "codex" => ShadowProvider::Codex,
            other => panic!("unsupported native provider {other}"),
        };
        let source = SourceId {
            session_id: s.session_id.clone(),
            path: s.transcript.clone(),
            dev,
            ino: s.file[1],
        };
        let channel = ticket.channel_id;
        let event = BindingEvent {
            seq: 1,
            channel_id: channel,
            provider,
            tmux_session: logical.into(),
            execution_nonce: execution.into(),
            committed_at: chrono::Utc::now(),
            record: BindingRecord::Bound {
                old: None,
                new: BindingTarget::Source(source.clone()),
                cause: BindingCause::Startup,
                parent_hint: None,
                evidence: BindingEvidence {
                    hook_event: "SessionStart".into(),
                    received_at: chrono::Utc::now(),
                    reclaims: false,
                },
            },
        };
        let events = events(event);
        let seq = events.last().map_or(0, |event| event.seq);
        let bindings = Arc::new(SupplyBindings {
            events: std::sync::Mutex::new(events),
            notice: tokio::sync::watch::channel(seq).0,
        });
        std::fs::create_dir_all(root).unwrap();
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root)
            .unwrap()
            .unwrap();
        let era = store
            .begin_fixture_era(&[channel], chrono::Utc::now(), |channel| {
                Ok(Initialized {
                    initial_binding_seq: None,
                    channel,
                    sources: vec![InitSource {
                        source_id: source.clone(),
                        delivery_start: through,
                        prefix_hash: prefix_hash.clone(),
                    }],
                    initial_anchor: 100,
                    build_digest: "native-supply".into(),
                    at: chrono::Utc::now(),
                    policy_parent: None,
                })
            })
            .unwrap();
        let gate = Arc::new(crate::services::tui_o::ownership::OwnershipGate::default());
        gate.acquired();
        let posts = Arc::new(Posts::default());
        let writer = SupplyWriter::new(
            store.open_channel(&era, channel).unwrap().unwrap(),
            gate,
            posts.clone(),
            AnyLease,
            Alarms::default(),
        );
        let mut rig = Self {
            writer,
            sources: crate::services::tui_o::writer::rotation::Sources::new(
                channel,
                provider,
                bindings.clone(),
            )
            .with_native_inputs(enabled),
            deriver: crate::services::tui_o::writer::pieces::UnitDeriver::new(channel, provider),
            owed: Default::default(),
            bindings,
            posts,
            _store: store,
        };
        rig.sources
            .resume(&mut rig.writer, &mut rig.deriver, &mut rig.owed)
            .unwrap();
        rig.sources.follow(&mut rig.writer).unwrap();
        rig.sources
            .capture(&mut rig.writer, &mut rig.deriver, &mut rig.owed)
            .unwrap();
        rig
    }
    async fn poll(&mut self, shared: &Arc<SharedData>) {
        self.sources.follow(&mut self.writer).unwrap();
        self.sources
            .capture(&mut self.writer, &mut self.deriver, &mut self.owed)
            .unwrap();
        self.sources.tend(&mut self.writer).unwrap();
        let port = crate::services::discord::turn_finalizer::native_effects::port_for_tests(
            self.writer.channel(),
            shared.clone(),
            self.bindings.clone(),
        );
        self.sources.offer_native(&port).await;
    }
}

fn supply_rows(f: &Fixture, withdraw: bool, strict: bool) -> u64 {
    let text = "한국어 원본 입력";
    let mut rows =
        vec![serde_json::json!({"type":"queue-operation","operation":"enqueue","content":text})];
    if withdraw {
        rows.push(
            serde_json::json!({"type":"queue-operation","operation":"remove","content":text}),
        );
    } else {
        rows.extend([serde_json::json!({"type":"queue-operation","operation":"dequeue"}),serde_json::json!({"type":"user","uuid":"own","sessionId":"native","message":{"content":text}})]);
        rows.push(if strict {
            serde_json::json!({"type":"system","subtype":"turn_duration"})
        } else {
            serde_json::json!({"type":"Stop"})
        });
    }
    let own_end = rows.iter().map(|v| format!("{v}\n").len() as u64).sum();
    for i in 0..3 {
        rows.push(serde_json::json!({"type":"user","uuid":format!("external-{i}"),"sessionId":"native","origin":"human","promptSource":"typed","turnOrigin":"human","message":{"content":format!("external input {i}")}}));
        rows.push(serde_json::json!({"type":"system","subtype":"turn_duration"}));
    }
    std::fs::write(
        &f.ticket.source.as_ref().unwrap().transcript,
        rows.iter().map(|v| format!("{v}\n")).collect::<String>(),
    )
    .unwrap();
    own_end
}

#[tokio::test]
async fn native_8148_supply_stop_labels_do_not_close_the_prepared_input_pg() {
    use native_redesign_red::{bound_fixture, r3_boot, r3_channel, r3_keyed, r3_poll};
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let dir = root.join("runtime");
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let singleton = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let shared = r3_boot(&root, &singleton, &pool, 1);
    let channel = 81489874;
    let (fixture, id, key, turn) = bound_fixture(&shared, &dir, channel).await;
    r3_keyed(&shared, channel, &id, &key).await;
    let source = &fixture.ticket.source.as_ref().unwrap().transcript;
    let lines = std::fs::read_to_string(source).unwrap();
    let without_close = lines
        .lines()
        .filter(|line| !line.contains("turn_duration"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(
        source,
        format!("{without_close}\n{{\"type\":\"Stop\"}}\n{{\"type\":\"Stop\"}}\n"),
    )
    .unwrap();
    let mut capture = SupplyCapture::new(&fixture, &dir.join("stop-labels"), true);
    r3_poll(&mut capture, &shared).await;
    let owner = r3_channel(&shared, channel).await;
    let state = owner.lock().await;
    let attempt = state.settlement().attempt(&id).unwrap();
    assert!(attempt.phase.unresolved());
    assert!(attempt.phase.outcome().is_none());
    drop(state);
    assert_eq!(
        shared
            .mailbox(turn.channel_id)
            .snapshot()
            .await
            .active_user_message_id
            .map(|id| id.get()),
        Some(turn.user_msg_id)
    );
    assert!(
        crate::services::discord::inflight::load_inflight_state_read_only(
            &ProviderKind::Claude,
            channel
        )
        .is_some()
    );
    let completed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM turns WHERE turn_id=$1 AND terminal_outcome='completed'",
    )
    .bind(crate::db::turns::discord_turn_id(channel, turn.user_msg_id))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(completed, 0);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_receipt_actual_o_capture_settles_without_fixture_receipt_pg() {
    use native_redesign_red::{bound_fixture, deliver_fixture, r3_boot, r3_channel, r3_keyed};
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let dir = root.join("runtime");
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let singleton = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let shared = r3_boot(&root, &singleton, &pool, 1);
    for (channel, existing_receipt) in [(81489888, false), (81489889, true)] {
        let (fixture, id, key, turn) = bound_fixture(&shared, &dir, channel).await;
        r3_keyed(&shared, channel, &id, &key).await;
        let owner = r3_channel(&shared, channel).await;
        assert!(
            owner
                .lock()
                .await
                .settlement()
                .attempt(&id)
                .unwrap()
                .phase
                .receipts()
                .is_none()
        );
        if existing_receipt {
            let source = fixture.ticket.source.as_ref().unwrap();
            let bytes = std::fs::read(&source.transcript).unwrap();
            let end = bytes.iter().position(|byte| *byte == b'\n').unwrap() + 1;
            terminal::exact_member(&owner, &id, &fixture, end as u64, bytes.len() as u64).await;
        }
        let capture = SupplyCapture::new(
            &fixture,
            &dir.join(format!("writer-actual-receipt-{channel}")),
            true,
        );
        assert_eq!(deliver_fixture(&shared, capture, &id).await, Ok(true));
        let state = owner.lock().await;
        let attempt = state.settlement().attempt(&id).unwrap();
        assert_eq!(attempt.phase.receipts().unwrap().len(), 1);
        drop(state);
        let completed: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM turns WHERE turn_id=$1 AND terminal_outcome='completed'",
        )
        .bind(crate::db::turns::discord_turn_id(channel, turn.user_msg_id))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(completed, 1);
    }
    pool.close().await;
    db.drop().await;
}

#[path = "native_completion_tests.rs"]
mod completion;
#[path = "native_terminal_tests.rs"]
mod terminal;

#[path = "native_receipt_tests.rs"]
mod native_receipt_tests;

#[path = "native_memo_port_tests.rs"]
mod memo_port;

mod native_redesign_red {
    use super::*;
    use crate::services::discord::runtime_store::durable_publish::flush_probe::{
        Gate, Plan, Step, Watch,
    };
    use crate::services::discord::{
        turn_completion_events::subscribe_turn_completion_events,
        turn_finalizer::native_effects::port_for_tests,
    };
    use crate::services::tui_input::human_frame::history::v2::Registry;
    use crate::services::tui_o::writer::binding::BindingEvent;
    use crate::services::turn_orchestrator::pending_queue_file_path;
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use serde_json::{Value, json};
    use std::path::Path;

    const NS: &str = "native-fixture";
    const FRAME: &str = "한국어 원본 입력";
    const PASSIVE: usize = 6_816;

    struct ReleasePublish(Arc<Gate>);

    impl Drop for ReleasePublish {
        fn drop(&mut self) {
            self.0.release();
        }
    }

    fn file_id(path: &Path) -> [u64; 2] {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path).unwrap();
        [meta.dev(), meta.ino()]
    }

    fn attempt_input(dir: &Path, channel: u64, message: u64, execution: &str) -> Value {
        let transcript = dir.join(format!("{channel}-{message}-{execution}.jsonl"));
        if !transcript.exists() {
            std::fs::write(&transcript, "native input\n").unwrap();
        }
        json!({"identity":{"primary":message,"sources":[{"message_id":message,"queued_generation":1}]},
            "attempt":{"nonce":format!("attempt-{channel}-{message}-{execution}"),"provider":"claude",
                "target":{"host":"herdr","owner":"fixture-pane","execution_nonce":execution},
                "source":{"kind":"existing","session_id":"native","transcript":transcript,
                    "file":file_id(&transcript),"offset":0}},
            "original":{"author_id":7},"payload":{"frame":FRAME}})
    }

    fn seed_passive(history: &Registry, dir: &Path, count: usize) {
        let mut input = attempt_input(dir, 1, 1, "other");
        for start in (0..count).step_by(64) {
            let namespace = format!("other-{start}");
            let mut terminal = Vec::new();
            for id in start..count.min(start + 64) {
                input["identity"]["primary"] = json!(id + 1);
                input["identity"]["sources"][0]["message_id"] = json!(id + 1);
                input["attempt"]["nonce"] = json!(format!("other-{id}"));
                history.prepare(&namespace, &input).unwrap();
                terminal.push(json!({"identity":input["identity"]}));
            }
            history
                .project(&json!({"namespace":namespace,"terminal_identities":terminal}))
                .unwrap();
        }
    }

    fn latch(path: &Path) -> (Arc<Gate>, Watch, ReleasePublish) {
        let gate = Arc::new(Gate::default());
        let watch = Watch::new(
            path,
            Plan {
                block: Some(gate.clone()),
                ..Plan::default()
            },
        );
        (gate.clone(), watch, ReleasePublish(gate))
    }

    async fn entered(gate: &Arc<Gate>) -> bool {
        let gate = gate.clone();
        await_within(
            tokio::task::spawn_blocking(move || gate.wait_entered(WAIT_CAP)),
            WAIT_CAP,
        )
        .await
        .unwrap()
    }

    fn published_bytes(watch: &Watch) -> usize {
        watch
            .events()
            .iter()
            .filter(|event| event.step == Step::ParentSync && event.ok)
            .map(|event| event.target_bytes.as_ref().map_or(0, String::len))
            .sum()
    }

    pub(super) async fn bound_fixture(
        shared: &Arc<SharedData>,
        dir: &Path,
        channel: u64,
    ) -> (Fixture, R3Attempt, R3Key, TurnKey) {
        bound_fixture_at(shared, dir, channel, 1).await
    }

    async fn bound_fixture_at(
        shared: &Arc<SharedData>,
        dir: &Path,
        channel: u64,
        binding_seq: u64,
    ) -> (Fixture, R3Attempt, R3Key, TurnKey) {
        let transcript = dir.join(format!("correlated-{channel}.jsonl"));
        let rows = [
            json!({"type":"user", "uuid":"own", "sessionId":"native", "message":{"content":FRAME}}),
            json!({"type":"assistant", "uuid":"answer", "sessionId":"native", "apiBlockIndex":0,
                "message":{"id":"answer", "role":"assistant", "stop_reason":"end_turn",
                    "content":[{"type":"text", "text":"fixture reply"}]}}),
            json!({"type":"system", "subtype":"turn_duration"}),
        ];
        std::fs::write(
            &transcript,
            rows.iter()
                .map(|row| format!("{row}\n"))
                .collect::<String>(),
        )
        .unwrap();
        let source = R3Source {
            target: json!({"host":"herdr","root":dir,"owner":"fixture-pane","execution_nonce":"incarnation-1"}),
            provider: "claude".into(),
            session_id: "native".into(),
            file: file_id(&transcript),
            transcript,
            offset: 0,
            binding_watermark: None,
        };
        super::terminal::bound_herdr_session(shared, channel, &source.target).await;
        let (id, key) =
            r3_reserve(shared, channel, "independent-native", &source, true, true).await;
        r3_owners(shared)
            .bind_source_for_tests(channel, &id, source, binding_seq)
            .await
            .unwrap();
        let ticket = r3_channel(shared, channel)
            .await
            .lock()
            .await
            .native_ticket(&id)
            .unwrap();
        let fixture = Fixture {
            history: Registry::at(dir.join("injected_frames.json")),
            ticket,
            input: Value::Null,
        };
        let (turn, _) = b2b_active(&fixture, shared).await;
        b2b_row(&fixture);
        (fixture, id, key, turn)
    }

    pub(super) async fn deliver_fixture(
        shared: &Arc<SharedData>,
        mut capture: SupplyCapture,
        attempt: &R3Attempt,
    ) -> Result<bool, String> {
        use crate::services::turn_orchestrator::native_settlement::AttemptPhase;
        let channel = capture.writer.channel();
        let channel_id = ChannelId::new(channel);
        let generic = shared
            .mailbox(channel_id)
            .finish_turn(
                crate::services::discord::queue_dispatch::persistence_context(
                    shared,
                    &ProviderKind::Claude,
                    channel_id,
                ),
            )
            .await;
        assert!(generic.removed_token.is_none());
        assert!(generic.persistence_error.is_some());
        r3_poll(&mut capture, shared).await;
        let owner = r3_channel(shared, channel).await;
        if !owner
            .lock()
            .await
            .settlement()
            .attempt(attempt)
            .is_some_and(|input| matches!(input.phase, AttemptPhase::Retired { .. }))
        {
            return Err(format!("native effect receipt not retired for {channel}"));
        }
        publish(&mut capture).await?;
        Ok(true)
    }

    async fn publish(capture: &mut SupplyCapture) -> Result<(), String> {
        use crate::services::tui_o::{
            shadow::UnitKind, store::ledger::PieceOutcome, writer::deliver::Step,
        };
        while let Some(piece) = capture.owed.pop_front() {
            if capture.writer.deliver(&piece).await != Step::Done {
                return Err("native output did not complete".into());
            }
        }
        let ledger = capture.writer.store().ledger();
        let posted = (0..ledger.next_serial())
            .filter_map(|serial| ledger.piece(serial))
            .filter(|piece| {
                piece.unit_key.kind == UnitKind::Body
                    && matches!(piece.outcome, Some(PieceOutcome::Posted(_)))
            })
            .count();
        if posted != 1 {
            return Err(format!("native output posted {posted} times"));
        }
        Ok(())
    }

    async fn completed(pool: &sqlx::PgPool, turn: &TurnKey) -> bool {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM turns WHERE turn_id=$1 AND terminal_outcome='completed')",
        )
        .bind(crate::db::turns::discord_turn_id(
            turn.channel_id.get(),
            turn.user_msg_id,
        ))
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn deliver_once(capture: &mut SupplyCapture, shared: &Arc<SharedData>) {
        capture.poll(shared).await;
        publish(capture).await.unwrap();
        let posts = capture.posts.to(capture.writer.channel());
        assert!(
            matches!(posts.as_slice(), [reply] if reply.contains("fixture reply")),
            "{posts:?}"
        );
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ReceiptHistory {
        Startup,
        OtherIncarnation,
        Clear,
        StopWhilePending,
        ConfirmBeforeResolution,
        PromptReclaim,
    }

    fn receipt_history(case: ReceiptHistory, event: BindingEvent) -> Vec<BindingEvent> {
        use crate::services::tui_o::writer::binding::{
            BindingCause, BindingEvidence, BindingRecord, BindingTarget, bound_source,
        };
        use BindingCause::{Clear, SameSessionVerified, Startup, Unknown};
        use BindingTarget::Source;
        let source = bound_source(&event).unwrap();
        let row = |seq, record| BindingEvent {
            seq,
            record,
            ..event.clone()
        };
        let bound = |seq, old, new, cause, hook: &str| {
            row(
                seq,
                BindingRecord::Bound {
                    old,
                    new,
                    cause,
                    parent_hint: None,
                    evidence: BindingEvidence {
                        hook_event: hook.into(),
                        received_at: event.committed_at,
                        reclaims: hook == "user_prompt_submit",
                    },
                },
            )
        };
        let pending = |session: &str, path: &Path| BindingTarget::Pending {
            payload_session_id: session.into(),
            payload_transcript_path: path.into(),
        };
        let waiting = || pending(&source.session_id, &source.path);
        let start = |seq, old, new, cause| bound(seq, old, new, cause, "session_start");
        let resolved = |seq, resolves_seq| {
            row(
                seq,
                BindingRecord::Resolved {
                    resolves_seq,
                    source: source.clone(),
                },
            )
        };
        let repin = |seq, target: &SourceId, cause, hook| {
            bound(
                seq,
                Some(target.clone()),
                Source(target.clone()),
                cause,
                hook,
            )
        };
        let stop = |seq, target: &SourceId| repin(seq, target, SameSessionVerified, "stop");
        let other_path = source.path.with_extension("other.jsonl");
        match case {
            ReceiptHistory::Startup | ReceiptHistory::OtherIncarnation | ReceiptHistory::Clear => {
                let cause = if case == ReceiptHistory::Clear {
                    Clear
                } else {
                    Startup
                };
                let mut repinned = repin(3, source, cause, "session_start");
                if case == ReceiptHistory::OtherIncarnation {
                    repinned.execution_nonce = "other-incarnation".into();
                }
                vec![
                    start(1, None, waiting(), cause),
                    resolved(2, 1),
                    repinned,
                    stop(4, source),
                ]
            }
            ReceiptHistory::StopWhilePending | ReceiptHistory::PromptReclaim => {
                let last = if case == ReceiptHistory::PromptReclaim {
                    repin(3, source, Unknown, "user_prompt_submit")
                } else {
                    stop(3, source)
                };
                let next = pending("other", &other_path);
                vec![
                    start(1, None, Source(source.clone()), Startup),
                    start(2, Some(source.clone()), next, Clear),
                    last,
                ]
            }
            ReceiptHistory::ConfirmBeforeResolution => {
                std::fs::write(&other_path, []).unwrap();
                let [dev, ino] = file_id(&other_path);
                let other = SourceId {
                    session_id: "other".into(),
                    path: other_path,
                    dev,
                    ino,
                };
                vec![
                    start(1, None, Source(other.clone()), Startup),
                    start(2, Some(other.clone()), waiting(), Clear),
                    stop(3, &other),
                    resolved(4, 2),
                    stop(5, source),
                ]
            }
        }
    }

    #[tokio::test]
    async fn pending_native_turn_settles_after_same_file_session_start_and_stop_pg() {
        use sha2::Digest;

        let runtime = crate::config::TestRuntimeRootGuard::new();
        let root = runtime.path().canonicalize().unwrap();
        let dir = root.join("runtime");
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let singleton =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let shared = r3_boot(&root, &singleton, &pool, 1);
        let mut failures = Vec::new();
        for (channel, case) in [
            (9_054_301, ReceiptHistory::Startup),
            (9_054_302, ReceiptHistory::OtherIncarnation),
            (9_054_303, ReceiptHistory::StopWhilePending),
            (9_054_304, ReceiptHistory::ConfirmBeforeResolution),
            (9_054_305, ReceiptHistory::Clear),
            (9_054_306, ReceiptHistory::PromptReclaim),
        ] {
            let binding_seq = if case == ReceiptHistory::ConfirmBeforeResolution {
                2
            } else {
                1
            };
            let (fixture, id, key, turn) =
                bound_fixture_at(&shared, &dir, channel, binding_seq).await;
            r3_keyed(&shared, channel, &id, &key).await;
            assert!(!completed(&pool, &turn).await);
            let capture = SupplyCapture::resume_at_scope(
                &fixture.ticket,
                &dir.join(format!("receipt-source-refresh-{channel}")),
                true,
                (0, hex::encode(sha2::Sha256::digest(b""))),
                fixture.ticket.source.as_ref().unwrap().file[0],
                ("fixture-pane", "incarnation-1"),
                |event| receipt_history(case, event),
            );
            let result = deliver_fixture(&shared, capture, &id).await;
            let done = completed(&pool, &turn).await;
            let transcript: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM session_transcripts WHERE turn_id=$1)",
            )
            .bind(crate::db::turns::discord_turn_id(channel, turn.user_msg_id))
            .fetch_one(&pool)
            .await
            .unwrap();
            let accepted = case != ReceiptHistory::OtherIncarnation;
            let expected = if accepted {
                Ok(true)
            } else {
                Err(format!("native effect receipt not retired for {channel}"))
            };
            if result != expected || done != accepted || transcript != accepted {
                failures.push((case, result, done, transcript));
            }
        }
        pool.close().await;
        db.drop().await;
        assert!(
            failures.is_empty(),
            "(case, delivery, completed, transcript): {failures:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn r1_shared_history_publish_latch_of_one_channel_holds_no_other_channel() {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let _hosting = crate::services::provider_hosting::ForcedHosting::non_terminal("claude");
        let root = runtime.path().canonicalize().unwrap();
        let dir = root.join("runtime");
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let singleton =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let channel = |n: u64| 9_050_100 + n;
        let previous = r3_boot(&root, &singleton, &pool, 1);
        let (a, id, key, turn) = bound_fixture(&previous, &dir, channel(0)).await;
        r3_keyed(&previous, channel(0), &id, &key).await;
        drop(previous);
        let shared = r3_boot(&root, &singleton, &pool, 2);
        r3_channel(&shared, channel(0)).await;
        let mut wakes = subscribe_turn_completion_events(&shared);
        let path = dir.join(format!(
            "native-settlement/claude~{}/{}.json",
            shared.token_hash,
            channel(0)
        ));
        let (gate, watch, release) = latch(&path);
        let mut recovered = SupplyCapture::new(&a, &dir.join("r1-a"), true);
        let port = port_for_tests(channel(0), shared.clone(), recovered.bindings.clone());
        let latched = {
            let shared = shared.clone();
            tokio::spawn(async move { deliver_once(&mut recovered, &shared).await })
        };
        assert!(entered(&gate).await);
        let mut follow = port.inner.retry();
        let peer = |n| {
            let (shared, dir, pool) = (shared.clone(), dir.join(format!("pane-{n}")), pool.clone());
            tokio::spawn(async move {
                std::fs::create_dir_all(&dir).unwrap();
                let (fixture, id, key, turn) = bound_fixture(&shared, &dir, channel(n)).await;
                r3_keyed(&shared, channel(n), &id, &key).await;
                let mut capture = SupplyCapture::new(&fixture, &dir.join(format!("r1-{n}")), true);
                deliver_once(&mut capture, &shared).await;
                assert!(completed(&pool, &turn).await);
                capture
            })
        };
        let clear = async {
            r3_channel(&shared, channel(3)).await;
            crate::services::discord::host_defer_gate::tests::map_channel(
                &shared,
                ChannelId::new(channel(3)),
                "r1-clear",
            )
            .await;
            let report = crate::services::discord::commands::clear_channel_session_state(
                &Arc::new(poise::serenity_prelude::Http::new("")),
                &shared,
                &ProviderKind::Claude,
                ChannelId::new(channel(3)),
                "/clear",
            )
            .await
            .unwrap();
            assert!(report.confirmed());
            assert_eq!(report.discarded_count(), Some(0));
        };
        let (b, c, ()) = tokio::select! {
            biased;
            () = &mut follow => panic!("A overtook its unconfirmed receipt"),
            result = await_within(async { tokio::join!(peer(1), peer(2), clear) }, WAIT_CAP) => result,
        };
        let mut b = b.unwrap();
        c.unwrap();
        let mut eligible = || {
            use tokio::sync::broadcast::error::TryRecvError;
            let mut channels = Vec::new();
            loop {
                match wakes.try_recv() {
                    Ok(event)
                        if event.queue_is_eligible()
                            && (channel(0)..=channel(2)).contains(&event.channel_id.get()) =>
                    {
                        channels.push(event.channel_id.get())
                    }
                    Ok(_) => {}
                    Err(TryRecvError::Empty) => break,
                    Err(error) => panic!("completion lost: {error}"),
                }
            }
            channels.sort_unstable();
            channels
        };
        assert!(watch.flushed(Step::ParentSync).is_empty());
        assert!(!completed(&pool, &turn).await);
        assert_eq!(eligible(), [channel(1), channel(2)]);
        drop(release);
        await_within(follow, WAIT_CAP).await;
        await_within(latched, WAIT_CAP).await.unwrap();
        assert!(completed(&pool, &turn).await);
        assert_eq!(eligible(), [channel(0)]);
        deliver_once(&mut b, &shared).await;
        assert!(eligible().is_empty());
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn r2_finalizer_db_wait_of_one_channel_holds_no_other_native_settlement_pg() {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let root = runtime.path().canonicalize().unwrap();
        let dir = root.join("runtime");
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let singleton =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let shared = r3_boot(&root, &singleton, &pool, 1);
        let mut work = Vec::new();
        for channel in 9_050_200..9_050_203 {
            let (fixture, id, key, turn) = bound_fixture(&shared, &dir, channel).await;
            r3_keyed(&shared, channel, &id, &key).await;
            let capture = SupplyCapture::new(&fixture, &dir.join(format!("r2-{channel}")), true);
            work.push((turn, (capture, id)));
        }
        let submit = |(capture, id)| {
            let shared = shared.clone();
            tokio::spawn(async move { deliver_fixture(&shared, capture, &id).await })
        };
        let isolated = super::terminal::under_terminal_latch(&pool, work, submit).await;
        pool.close().await;
        db.drop().await;
        isolated.unwrap();
    }

    type R3Source = crate::domain::human_input::native_source::Source;
    type R3Attempt = crate::services::turn_orchestrator::native_settlement::AttemptId;
    type R3Key = crate::services::turn_orchestrator::queued_head::v2_types::AttemptRef;

    pub(super) fn r3_boot(
        runtime: &Path,
        singleton: &crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot,
        pool: &sqlx::PgPool,
        generation: u64,
    ) -> Arc<SharedData> {
        r3_shared(runtime, singleton, Some(pool.clone()), generation)
    }

    pub(super) fn r3_shared(
        runtime: &Path,
        singleton: &crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot,
        pool: Option<sqlx::PgPool>,
        generation: u64,
    ) -> Arc<SharedData> {
        use crate::services::discord::shared_state::ChannelOwners;
        use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
        let mut shared = b2b_shared(pool);
        let data = Arc::get_mut(&mut shared).unwrap();
        let namespace = format!("claude/{}", data.token_hash);
        let root = ActivationRoot::activate(singleton, runtime, &namespace, || Ok(())).unwrap();
        data.restart.current_generation = generation;
        assert!(
            data.restart
                .native_channel_owners
                .set(ChannelOwners::new(root).unwrap().with_clear_ports(
                    crate::services::discord::commands::control::native::clear_ports(),
                ))
                .is_ok()
        );
        shared
    }

    fn r3_owners(shared: &SharedData) -> &crate::services::discord::shared_state::ChannelOwners {
        shared.restart.native_channel_owners.get().unwrap()
    }

    pub(super) async fn r3_channel(
        shared: &SharedData,
        channel: u64,
    ) -> Arc<adk_discord::services::discord::native_owners::ChannelOwner> {
        r3_owners(shared).channel(channel).await.unwrap()
    }

    pub(super) async fn r3_reserve(
        shared: &Arc<SharedData>,
        channel: u64,
        nonce: &str,
        source: &R3Source,
        primary: bool,
        enqueue: bool,
    ) -> (R3Attempt, R3Key) {
        r3_reserve_at(
            shared,
            channel,
            (channel + 1, FRAME, None),
            nonce,
            source,
            primary,
            enqueue,
        )
        .await
    }

    pub(super) async fn r3_reserve_at(
        shared: &Arc<SharedData>,
        channel: u64,
        (message, text, context): (u64, &str, Option<serde_json::Value>),
        nonce: &str,
        source: &R3Source,
        primary: bool,
        enqueue: bool,
    ) -> (R3Attempt, R3Key) {
        use crate::services::tui_input::human_frame::history::v2::native::{Episode, Intent};
        use crate::services::turn_orchestrator::{
            PendingQueueItem, queued_head::v2_types::PreparedPayload,
        };
        use sha2::{Digest, Sha256};
        let item: PendingQueueItem = serde_json::from_value(json!({
            "author_id": 7, "message_id": message, "channel_id": channel,
            "text": text, "queued_generation": 1
        }))
        .unwrap();
        let attempt = serde_json::from_value(json!({
            "nonce": nonce, "provider": source.provider, "target": source.target,
            "source": {"kind": "existing", "session_id": source.session_id,
                "transcript": source.transcript, "file": source.file, "offset": source.offset}
        }))
        .unwrap();
        let intent = if primary {
            Intent::Primary(Episode {
                user_message_id: message,
                generation: shared.restart.current_generation,
                turn_nonce: format!("episode-{channel}"),
                extra: context
                    .into_iter()
                    .map(|v| ("execution".to_owned(), v))
                    .collect(),
            })
        } else {
            Intent::Follower
        };
        let mailbox = shared.mailbox(ChannelId::new(channel));
        let persistence = crate::services::discord::queue_dispatch::persistence_context(
            shared,
            &shared.provider,
            ChannelId::new(channel),
        );
        mailbox
            .v2_ensure_channel(&persistence, ChannelId::new(channel))
            .await
            .unwrap();
        let original = item.clone();
        let frame = text.to_owned();
        let key = mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().unwrap();
                if enqueue {
                    assert!(owner.enqueue(&item)?);
                }
                owner.reserve(
                    attempt,
                    PreparedPayload {
                        digest: hex::encode(Sha256::digest(frame.as_bytes())),
                        frame,
                        attribution: intent.attribution(&[]),
                        followers: Vec::new(),
                    },
                )
            })
            .await
            .unwrap();
        let owner = r3_channel(shared, channel).await;
        let (id, permit) = owner
            .lock()
            .await
            .prepare_first_key(&mailbox, &key, &original, 10_000)
            .await
            .unwrap();
        drop(permit.consume(&key).unwrap());
        (id, key)
    }

    pub(super) async fn r3_keyed(
        shared: &Arc<SharedData>,
        channel: u64,
        id: &R3Attempt,
        key: &R3Key,
    ) {
        let mailbox = shared.mailbox(ChannelId::new(channel));
        let key = key.clone();
        mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .unwrap()
                    .approve_native_first_key(&key, &|| 10_000)
            })
            .await
            .unwrap();
        let owner = r3_channel(shared, channel).await;
        let mut state = owner.lock().await;
        state.authorize_first_key(id).await.unwrap();
        state.retain_native_custody(&mailbox, id).await.unwrap();
    }

    pub(super) async fn r3_poll(capture: &mut SupplyCapture, shared: &Arc<SharedData>) {
        capture.poll(shared).await;
    }

    #[tokio::test]
    async fn restart_keyed_keeps_hourglass_and_notifies_once_without_resend_pg() {
        use crate::services::discord::{
            host_teardown_gate::test_support::ResumeOwnerWakeProbe,
            queue_io::input_owner::early_pending,
            router::message_handler::owner_recover,
            turn_view_reconciler::{TurnViewTarget, recovered_reaction_cleanup},
        };
        use crate::services::turn_orchestrator::native_settlement::{
            AttemptPhase, Command, Disposition, EffectCapture, EffectReason, Outcome,
        };
        use poise::serenity_prelude::{Http, Message, MessageId};

        async fn stop(shared: Arc<SharedData>) {
            let running = Arc::downgrade(&shared);
            drop(shared);
            await_within(
                async {
                    while running.strong_count() > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    }
                },
                WAIT_CAP,
            )
            .await;
        }

        async fn assert_no_catch_up_remove(shared: &Arc<SharedData>, target: TurnViewTarget) {
            let http = Arc::new(Http::new("Bot test-token"));
            let mut message = Message::default();
            message.channel_id = target.channel_id;
            message.id = target.message_id;
            message.reactions.push(serde_json::from_value(json!({
                "count": 1, "count_details": {"normal": 1, "burst": 0}, "me": true, "me_burst": false,
                "emoji": {"id": null, "name": "⏳"}, "burst_colors": []
            })).unwrap());
            let cleanup = recovered_reaction_cleanup(shared, &http, &message).unwrap();
            Box::pin(cleanup).await;
            assert!(
                !shared
                    .turn_view_reconciler
                    .ops()
                    .iter()
                    .any(|op| { op.target == target && op.emoji == '⏳' && !op.add })
            );
        }

        let runtime = crate::config::TestRuntimeRootGuard::new();
        let root = runtime.path().canonicalize().unwrap();
        let dir = root.join("runtime");
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let singleton =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let channel = ChannelId::new(
            ((chrono::Utc::now().timestamp_millis() as u64 - 1_420_070_400_000) << 22) + 8_487,
        );
        let shared = r3_boot(&root, &singleton, &pool, 1);
        shared
            .turn_view_reconciler
            .record_test_reactions(Arc::new(Http::new("")));
        let mut prior = Vec::new();
        for (channel, receipt_at) in [
            (channel, 4),
            (ChannelId::new(channel.get() + 10), 1),
            (ChannelId::new(channel.get() + 20), 2),
            (ChannelId::new(channel.get() + 30), 3),
            (ChannelId::new(channel.get() + 40), 5),
        ] {
            let (fixture, id, key, turn) = bound_fixture(&shared, &dir, channel.get()).await;
            let target =
                TurnViewTarget::intake_user_message(channel, MessageId::new(turn.user_msg_id));
            assert!(
                shared
                    .turn_view_reconciler
                    .note_early_for_tests(&shared, target)
                    .await
            );
            r3_keyed(&shared, channel.get(), &id, &key).await;
            let path = fixture.ticket.source.as_ref().unwrap().transcript.clone();
            let bytes = std::fs::read(&path).unwrap();
            let end = bytes.iter().position(|byte| *byte == b'\n').unwrap() + 1;
            if receipt_at == 1 {
                let owner = r3_channel(&shared, channel.get()).await;
                super::terminal::exact_member(
                    &owner,
                    &id,
                    &fixture,
                    end as u64,
                    bytes.len() as u64,
                )
                .await;
            } else {
                std::fs::write(&path, []).unwrap();
            }
            assert_eq!(crate::services::discord::queue_io::input_owner::notice::drain_synchronously_for_tests(
                &pool, &shared.mailbox(channel), "claude", channel.get(),
            ).await, Ok(0));
            if receipt_at == 5 {
                sqlx::query("DELETE FROM sessions WHERE channel_id = $1")
                    .bind(channel.get().to_string())
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            prior.push((channel, target, receipt_at, fixture, id, key, bytes, end));
        }
        let posts = async || {
            sqlx::query_as::<_, (String, String)>(
                "SELECT target, content FROM message_outbox WHERE source='retained_input_notice' ORDER BY id",
            ).fetch_all(&pool).await.unwrap()
        };
        assert!(posts().await.is_empty());
        stop(shared).await;

        let shared = r3_shared(&root, &singleton, None, 2);
        shared
            .turn_view_reconciler
            .record_test_reactions(Arc::new(Http::new("")));
        for (channel, target, receipt_at, fixture, id, _, bytes, end) in &prior {
            let mailbox = shared.mailbox(*channel);
            let (_wake, _) = ResumeOwnerWakeProbe::install(&shared, *channel, &mailbox);
            Box::pin(owner_recover(&shared, *channel)).await;
            if *receipt_at == 4 {
                assert_no_catch_up_remove(&shared, *target).await;
            }
            Box::pin(early_pending::sweep_boot(&shared, *channel)).await;
            if *receipt_at == 4 {
                assert_no_catch_up_remove(&shared, *target).await;
            }
            if *receipt_at > 1 {
                assert!(
                    shared
                        .turn_view_reconciler
                        .early_persisted_for_tests(&shared, *target)
                );
                assert!(
                    !shared
                        .turn_view_reconciler
                        .ops()
                        .iter()
                        .any(|op| op.target == *target && op.emoji == '⏳' && !op.add)
                );
                let owner = r3_channel(&shared, channel.get()).await;
                assert!(matches!(
                    owner.lock().await.settlement().attempt(id).unwrap().phase,
                    AttemptPhase::Keyed { .. }
                ));
                if *receipt_at == 2 {
                    let path = &fixture.ticket.source.as_ref().unwrap().transcript;
                    std::fs::write(path, bytes).unwrap();
                    super::terminal::exact_member(
                        &owner,
                        id,
                        fixture,
                        *end as u64,
                        bytes.len() as u64,
                    )
                    .await;
                } else if *receipt_at == 3 {
                    let row = crate::services::discord::inflight::load_inflight_state_read_only(
                        &ProviderKind::Claude,
                        channel.get(),
                    )
                    .unwrap();
                    owner
                        .lock()
                        .await
                        .publish_effect(
                            id.clone(),
                            Command::CommitOutcome(Outcome {
                                disposition: Disposition::Transferred,
                                range: None,
                            }),
                            EffectCapture {
                                row: Some(json!(row)),
                                proof: None,
                                joined: Vec::new(),
                                origins: Vec::new(),
                                confirmed_at: chrono::Utc::now(),
                                reason: EffectReason::Outcome,
                            },
                        )
                        .await
                        .unwrap();
                }
            }
        }
        assert!(posts().await.is_empty());
        stop(shared).await;

        for generation in [3, 4] {
            let shared = r3_boot(&root, &singleton, &pool, generation);
            shared
                .turn_view_reconciler
                .record_test_reactions(Arc::new(Http::new("")));
            for (channel, target, receipt_at, fixture, id, key, bytes, end) in &prior {
                let mailbox = shared.mailbox(*channel);
                let (_wake, _) = ResumeOwnerWakeProbe::install(&shared, *channel, &mailbox);
                let retry = generation == 3 && *receipt_at == 4;
                if retry {
                    sqlx::query("ALTER TABLE message_outbox RENAME TO message_outbox_unavailable")
                        .execute(&pool)
                        .await
                        .unwrap();
                }
                assert!(Box::pin(owner_recover(&shared, *channel)).await);
                if retry {
                    assert!(
                        shared
                            .turn_view_reconciler
                            .early_persisted_for_tests(&shared, *target)
                    );
                    sqlx::query("ALTER TABLE message_outbox_unavailable RENAME TO message_outbox")
                        .execute(&pool)
                        .await
                        .unwrap();
                    let owner = r3_channel(&shared, channel.get()).await;
                    tokio::time::timeout(
                        std::time::Duration::from_secs(20),
                        owner.wait_for_restart_notice_retry_for_tests(),
                    )
                    .await
                    .expect("idle restart notice debt did not clear after outbox recovery");
                }
                let state = mailbox
                    .v2_request(|slot| slot.as_ref().unwrap().json())
                    .await
                    .unwrap();
                assert!(state["items"].as_array().unwrap().is_empty(), "{state}");
                assert!(state["head_injection"].is_null(), "{state}");
                if *receipt_at == 4 {
                    assert_no_catch_up_remove(&shared, *target).await;
                    assert!(
                        shared
                            .turn_view_reconciler
                            .early_persisted_for_tests(&shared, *target)
                    );
                    assert!(
                        !shared
                            .turn_view_reconciler
                            .ops()
                            .iter()
                            .any(|op| op.target == *target && op.emoji == '⏳' && !op.add)
                    );
                    let kept = &state["retained_inputs"][0];
                    assert_eq!(kept["disposition"], "native_held", "{state}");
                    assert_eq!(kept["notice"]["enqueued"], true, "{state}");
                    assert_eq!(
                        kept["input"]["attempt"]["nonce"], key.attempt.nonce,
                        "{state}"
                    );
                    if generation == 4 {
                        let path = &fixture.ticket.source.as_ref().unwrap().transcript;
                        std::fs::write(path, bytes).unwrap();
                        let owner = r3_channel(&shared, channel.get()).await;
                        super::terminal::exact_member(
                            &owner,
                            id,
                            fixture,
                            *end as u64,
                            bytes.len() as u64,
                        )
                        .await;
                        let members = vec![key.identity.clone()];
                        let key = key.clone();
                        mailbox
                            .v2_request(move |slot| {
                                slot.as_mut().unwrap().settle_native(&key, &members, 20_000)
                            })
                            .await
                            .unwrap();
                        let state = mailbox
                            .v2_request(|slot| slot.as_ref().unwrap().json())
                            .await
                            .unwrap();
                        assert!(
                            state["retained_inputs"].as_array().unwrap().is_empty(),
                            "{state}"
                        );
                    }
                }
            }
            let rows = posts().await;
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert_eq!(rows[0].0, format!("channel:{channel}"));
            assert!(
                rows[0].1.contains("재시작 시")
                    && rows[0].1.contains("자동으로 다시 보내지 않습니다"),
                "{rows:?}"
            );
            stop(shared).await;
        }
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn contested_old_receipt_does_not_block_new_primary_done_pg() {
        use crate::services::turn_orchestrator::native_settlement::{AttemptPhase, Disposition};
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let root = runtime.path().canonicalize().unwrap();
        let dir = root.join("runtime");
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let singleton =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let shared = r3_boot(&root, &singleton, &pool, 1);
        let channel = 9_054_720;
        let transcript = dir.join("contested.jsonl");
        let user = |id: &str, text: &str| json!({"type":"user", "uuid":id, "sessionId":"native", "message":{"content":text}});
        let old = [
            user("old", FRAME),
            user("old-stop", "[Request interrupted by user]"),
        ]
        .map(|row| format!("{row}\n"))
        .concat();
        std::fs::write(&transcript, &old).unwrap();
        let mut source = R3Source {
            target: json!({"host":"herdr","root":dir,"owner":"fixture-pane","execution_nonce":"incarnation-1"}),
            provider: "claude".into(),
            session_id: "native".into(),
            file: file_id(&transcript),
            transcript: transcript.clone(),
            offset: 0,
            binding_watermark: None,
        };
        super::terminal::bound_herdr_session(&shared, channel, &source.target).await;
        let mut attempts = Vec::new();
        for (message, text, offset, primary) in [
            (channel + 1, FRAME, 0, false),
            (channel + 2, FRAME, 0, false),
            (channel + 3, "new input", old.len() as u64, true),
        ] {
            source.offset = offset;
            let nonce = format!("attempt-{message}");
            let (id, key) = r3_reserve_at(
                &shared,
                channel,
                (message, text, None),
                &nonce,
                &source,
                primary,
                true,
            )
            .await;
            r3_owners(&shared)
                .bind_source_for_tests(channel, &id, source.clone(), 1)
                .await
                .unwrap();
            r3_keyed(&shared, channel, &id, &key).await;
            attempts.push(id);
        }
        let owner = r3_channel(&shared, channel).await;
        let ticket = owner.lock().await.native_ticket(&attempts[2]).unwrap();
        let fixture = Fixture {
            history: Registry::at(dir.join("injected_frames.json")),
            ticket,
            input: Value::Null,
        };
        b2b_active(&fixture, &shared).await;
        b2b_row(&fixture);
        let mut capture = SupplyCapture::new(&fixture, &dir.join("contested-writer"), true);
        r3_poll(&mut capture, &shared).await;
        let rows = [
            user("new", "new input"),
            json!({"type":"assistant", "uuid":"answer", "sessionId":"native", "apiBlockIndex":0,
                "message":{"id":"answer", "role":"assistant", "stop_reason":"end_turn",
                    "content":[{"type":"text", "text":"new reply"}]}}),
            json!({"type":"system", "subtype":"turn_duration"}),
        ]
        .map(|row| format!("{row}\n"))
        .concat();
        std::fs::write(&transcript, format!("{old}{rows}")).unwrap();
        r3_poll(&mut capture, &shared).await;
        r3_poll(&mut capture, &shared).await;
        let state = owner.lock().await;
        let phases: Vec<_> = attempts
            .iter()
            .map(|id| state.settlement().attempt(id).unwrap().phase.clone())
            .collect();
        drop(state);
        pool.close().await;
        db.drop().await;
        assert!(
            matches!(
                phases[2],
                AttemptPhase::Retired {
                    disposition: Disposition::Executed,
                    ..
                }
            ),
            "{phases:?}"
        );
        assert!(
            phases[..2].iter().all(|phase| phase.unresolved()),
            "{phases:?}"
        );
    }

    #[tokio::test]
    async fn closed_episode_completes_once_after_its_row_lock_was_refused_pg() {
        use crate::services::discord::{
            inflight, turn_completion_events::subscribe_turn_completion_events,
            turn_finalizer::native_effects::NativeEffectPorts,
        };
        use crate::services::turn_orchestrator::native_settlement::{AttemptPhase, Disposition};
        use std::sync::atomic::Ordering::SeqCst;
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let root = runtime.path().canonicalize().unwrap();
        let dir = root.join("runtime");
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let singleton =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let shared = r3_boot(&root, &singleton, &pool, 1);
        let channel = 9_054_730;
        let (_, id, key, turn) = bound_fixture(&shared, &dir, channel).await;
        r3_keyed(&shared, channel, &id, &key).await;
        shared.restart.global_active.store(2, SeqCst);
        let owner = r3_channel(&shared, channel).await;
        let mailbox = shared.mailbox(turn.channel_id);
        let actor = mailbox.snapshot().await.cancel_token.unwrap();
        let row = inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel).unwrap();
        let revision = owner.lock().await.settlement().revision();
        owner
            .release_closed(
                &shared,
                (&id, revision + 1),
                &row,
                [0, 8],
                || -> Result<(), String> { panic!("a changed channel must not be released") },
            )
            .await
            .unwrap_err();
        assert!(
            owner
                .lock()
                .await
                .settlement()
                .attempt(&id)
                .unwrap()
                .phase
                .unresolved()
        );

        let path = inflight::inflight_state_path(
            &inflight::inflight_runtime_root().unwrap(),
            &ProviderKind::Claude,
            channel,
        );
        let lock = path.with_extension("json.lock");
        std::fs::remove_file(&lock).unwrap();
        std::fs::create_dir(&lock).unwrap();
        let mut events = subscribe_turn_completion_events(&shared);
        owner
            .release_closed(&shared, (&id, revision), &row, [0, 8], || Ok(()))
            .await
            .unwrap_err();
        assert!(mailbox.snapshot().await.cancel_token.is_some());
        assert!(path.is_file() && events.try_recv().is_err());
        std::fs::remove_dir(&lock).unwrap();
        let ports = NativeEffectPorts::new(&shared);
        assert_eq!(ports.drive(&owner, &id).await, Ok(true));
        assert_eq!(ports.drive(&owner, &id).await, Ok(true));
        let mut eligible = 0;
        while let Ok(event) = events.try_recv() {
            eligible += usize::from(event.queue_is_eligible());
        }
        assert_eq!(eligible, 1);
        assert!(mailbox.snapshot().await.cancel_token.is_none());
        assert!(actor.is_completion_cleanup() && !path.exists());
        assert_eq!(shared.restart.global_active.load(SeqCst), 1);
        assert!(matches!(
            owner.lock().await.settlement().attempt(&id).unwrap().phase,
            AttemptPhase::Retired {
                disposition: Disposition::ClosedEpisode,
                ..
            }
        ));
        let receipt: String =
            sqlx::query_scalar("SELECT terminal_outcome FROM turns WHERE turn_id = $1")
                .bind(crate::db::turns::discord_turn_id(channel, turn.user_msg_id))
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(receipt, "completed");
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn r3_not_sent_sibling_never_contests_the_absorbed_attempt_across_restart_pg() {
        use crate::services::claude_tui::owner_input;
        use crate::services::turn_orchestrator::native_settlement::{
            AttemptPhase, Disposition, Provenance, ReceiptKind,
            SourceBinding as NativeSourceBinding, SourceGrant, SourceId as NativeSourceId,
            SourceRelease,
        };
        use sha2::{Digest, Sha256};
        use std::io::Write;

        let runtime = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let root = runtime.path().canonicalize().unwrap();
        let dir = root.join("runtime");
        std::fs::create_dir_all(&dir).unwrap();
        let singleton =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let mut shared = r3_boot(&root, &singleton, &pool, 1);
        let (a, b) = (9_050_301, 9_050_311);
        let transcript = dir.join("r3-shared.jsonl");
        let prefix = [
            json!({"type":"user", "uuid":"predecessor", "sessionId":"native", "message":{"content":FRAME}}),
            json!({"type":"assistant", "uuid":"predecessor-answer", "sessionId":"native", "apiBlockIndex":0,
                "message":{"id":"predecessor-answer", "role":"assistant", "stop_reason":"end_turn",
                    "content":[{"type":"text", "text":"predecessor answer"}]}}),
            json!({"type":"system", "subtype":"turn_duration"}),
        ].iter().map(|row| format!("{row}\n")).collect::<String>();
        std::fs::write(&transcript, &prefix).unwrap();
        let end = prefix.len() as u64;
        let digest = hex::encode(Sha256::digest(prefix.as_bytes()));
        let file = file_id(&transcript);
        let first = R3Source {
            target: json!({"host":"herdr","root":"/r3","owner":"fixture-pane","execution_nonce":"incarnation-1"}),
            provider: "claude".into(),
            session_id: "native".into(),
            transcript: transcript.clone(),
            file,
            offset: 0,
            binding_watermark: None,
        };
        let mut overlap = first.clone();
        overlap.target = json!({"host":"herdr","root":"/r3","owner":"successor-pane","execution_nonce":"incarnation-2"});
        let successor = R3Source {
            offset: end,
            ..overlap.clone()
        };
        let physical = NativeSourceId {
            path: transcript.to_str().unwrap().into(),
            ino: file[1],
        };

        super::terminal::bound_herdr_session(&shared, a, &first.target).await;
        super::terminal::bound_herdr_session(&shared, b, &successor.target).await;
        let (left, left_key) = r3_reserve(&shared, a, "predecessor", &first, true, true).await;
        r3_owners(&shared)
            .bind_source_for_tests(a, &left, first.clone(), 1)
            .await
            .unwrap();
        r3_keyed(&shared, a, &left, &left_key).await;
        let a_ticket = r3_channel(&shared, a)
            .await
            .lock()
            .await
            .native_ticket(&left)
            .unwrap();
        let legacy = dir.join("injected_frames.json");
        let fixture = Fixture {
            history: Registry::at(legacy.clone()),
            ticket: a_ticket.clone(),
            input: Value::Null,
        };
        b2b_active(&fixture, &shared).await;
        let mut row = b2b_row(&fixture);
        let left_turn = crate::db::turns::discord_turn_id(a, a + 1);
        let b_turn = crate::db::turns::discord_turn_id(b, b + 1);
        row.terminal_receipt = Some(crate::services::discord::inflight::TerminalReceiptStamp {
            outcome: crate::db::turns::TerminalOutcome::Failed,
            confirmed_at: chrono::Utc::now(),
        });
        let (legacy_restore, _) =
            crate::services::discord::receipt_settle::settle_boot(&shared, vec![row]).await;
        assert!(legacy_restore.is_empty());
        let legacy_count: i64 = sqlx::query_scalar("SELECT count(*) FROM turns WHERE turn_id = $1")
            .bind(&left_turn)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(legacy_count, 0);
        let mut left_writer = SupplyCapture::new(&fixture, &dir.join("r3-left"), true);
        r3_poll(&mut left_writer, &shared).await;
        let completed: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM turns WHERE turn_id = $1 AND terminal_outcome = 'completed'",
        )
        .bind(&left_turn)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(completed, 1);
        {
            let owner = r3_channel(&shared, a).await;
            let store = owner.lock().await;
            assert!(matches!(
                store.settlement().attempt(&left).unwrap().phase,
                AttemptPhase::Retired { .. }
            ));
            assert_eq!(
                store
                    .settlement()
                    .provenance(&physical, ReceiptKind::User, 0),
                Provenance::Attempt(left.clone())
            );
            assert!(store.source_route(&physical).unwrap().seal.is_none());
        }

        let (not_sent, old_key) =
            r3_reserve(&shared, b, "not-sent-sibling", &overlap, false, true).await;
        let blocked = r3_owners(&shared)
            .bind_source_for_tests(b, &not_sent, overlap.clone(), 1)
            .await
            .unwrap_err();
        assert_eq!(blocked, "native source predecessor is still open");
        let mut target = overlap.target.clone();
        target["_attempt"] = serde_json::to_value(&old_key).unwrap();
        let (_, proof) = owner_input::capture_scope(
            "claude".into(),
            target,
            b,
            Arc::new(|_| Ok(())),
            Arc::new(|_, _| Ok(())),
            Arc::new(|_| Ok(())),
            || owner_input::vetoed(&blocked),
        );
        let proof = proof.unwrap();
        let old = r3_channel(&shared, b).await;
        old.lock()
            .await
            .confirm_no_first_key(&not_sent, &proof)
            .await
            .unwrap();
        shared
            .mailbox(ChannelId::new(b))
            .v2_request(move |slot| slot.as_mut().unwrap().hold_not_sent(&old_key, proof))
            .await
            .unwrap();
        assert!(!shared.relay_settlement_clear(ChannelId::new(b)));
        old.lock().await.ack_no_first_key(&not_sent).await.unwrap();
        assert!(shared.relay_settlement_clear(ChannelId::new(b)));
        assert!(old.lock().await.settlement().input_not_sent(b + 1));
        drop(old);

        drop(shared);
        shared = r3_boot(&root, &singleton, &pool, 2);
        let (interrupted, _) =
            r3_reserve(&shared, b, "interrupted-handoff", &successor, false, false).await;
        assert_eq!(
            r3_owners(&shared)
                .bind_source_for_tests(b, &interrupted, successor.clone(), 1)
                .await
                .unwrap_err(),
            blocked
        );
        r3_owners(&shared)
            .seal_execution_for_tests(a, "fixture-pane", "incarnation-1")
            .await
            .unwrap();
        let mut changed = prefix.as_bytes().to_owned();
        changed[0] = b' ';
        std::fs::write(&transcript, changed).unwrap();
        assert!(
            r3_owners(&shared)
                .bind_source_for_tests(b, &interrupted, successor.clone(), 1)
                .await
                .is_err()
        );
        assert!(
            r3_channel(&shared, a)
                .await
                .lock()
                .await
                .source_route(&physical)
                .unwrap()
                .release
                .is_none()
        );
        std::fs::write(&transcript, &prefix).unwrap();
        {
            let before = r3_channel(&shared, a).await;
            let after = r3_channel(&shared, b).await;
            let mut before = before.lock().await;
            let mut after = after.lock().await;
            let route = before.source_route(&physical).unwrap();
            let release = SourceRelease {
                serial: route.serial,
                from: route.binding.clone(),
                to: NativeSourceBinding {
                    namespace: interrupted.namespace.clone(),
                    channel: b,
                    logical: "successor-pane".into(),
                    nonce: "incarnation-2".into(),
                    ordinal: 1,
                    session: successor.session_id.clone(),
                    file: successor.file,
                    start: end,
                },
                to_attempt: interrupted.clone(),
                through: end,
                digest: digest.clone(),
            };
            after
                .stage_source_grant(
                    &interrupted,
                    SourceGrant {
                        source: successor.clone(),
                        release: release.clone(),
                    },
                )
                .await
                .unwrap();
            before
                .release_source(physical.clone(), release)
                .await
                .unwrap();
            assert!(after.source_route(&physical).is_none());
            assert!(after.settlement().native_retry_pending());
        }
        assert!(!shared.relay_settlement_clear(ChannelId::new(b)));
        drop(shared);
        shared = r3_boot(&root, &singleton, &pool, 3);
        {
            let owner = r3_channel(&shared, b).await;
            let mailbox = shared.mailbox(ChannelId::new(b));
            let context = crate::services::discord::queue_dispatch::persistence_context(
                &shared,
                &ProviderKind::Claude,
                ChannelId::new(b),
            );
            mailbox
                .v2_ensure_channel(&context, ChannelId::new(b))
                .await
                .unwrap();
            r3_owners(&shared)
                .recover_source_grants(b, &owner)
                .await
                .unwrap();
            let mut store = owner.lock().await;
            assert_eq!(store.source_route(&physical).unwrap().floor, end);
            assert!(store.staged_source_grants().is_empty());
            store.recover_no_first_keys(&mailbox).await.unwrap();
            assert!(matches!(
                store.settlement().attempt(&interrupted).unwrap().phase,
                AttemptPhase::Abandoned { .. }
            ));
        }
        assert!(shared.relay_settlement_clear(ChannelId::new(b)));
        let (right, right_key) =
            r3_reserve(&shared, b, "absorbed-attempt", &successor, false, false).await;
        r3_owners(&shared)
            .bind_source_for_tests(b, &right, successor.clone(), 1)
            .await
            .unwrap();
        r3_keyed(&shared, b, &right, &right_key).await;

        drop(shared);
        shared = r3_boot(&root, &singleton, &pool, 4);
        let right_owner = r3_channel(&shared, b).await;
        let ticket = right_owner.lock().await.native_ticket(&right).unwrap();
        let mut right_writer = SupplyCapture::resume_at_scope(
            &ticket,
            &dir.join("r3-right"),
            true,
            (0, hex::encode(Sha256::digest(b""))),
            file[0],
            ("successor-pane", "incarnation-2"),
            |event| vec![event],
        );
        r3_poll(&mut right_writer, &shared).await;
        {
            let store = right_owner.lock().await;
            let route = store.source_route(&physical).unwrap();
            let handoff = route.from.as_ref().unwrap();
            assert_eq!(
                (handoff.from.channel, handoff.to.channel, handoff.through),
                (a, b, end)
            );
            assert_eq!(handoff.digest, digest);
            assert_eq!((route.floor, route.serial), (end, 2));
            assert_eq!(
                store
                    .settlement()
                    .provenance(&physical, ReceiptKind::User, 0),
                Provenance::Unknown
            );
            assert!(matches!(
                store.settlement().attempt(&right).unwrap().phase,
                AttemptPhase::Keyed { .. }
            ));
        }

        let pasted =
            format!("<pasted_content id=\"abcd\">\n{FRAME}\n</pasted_content id=\"abcd\">");
        let queue = |operation| json!({"type":"queue-operation", "operation":operation, "sessionId":"native"});
        let mut enqueue = queue("enqueue");
        enqueue["content"] = json!(pasted);
        let mut absorbed = queue("remove");
        absorbed["content"] = json!(pasted);
        absorbed["reason"] = json!("absorbed_mid_turn");
        absorbed["commandUuid"] = json!("absorption-input");
        let rows = [
            queue("enqueue"),
            queue("dequeue"),
            json!({"type":"user", "uuid":"slot-turn", "sessionId":"native", "message":{"content":"slot turn"}}),
            enqueue,
            absorbed,
            json!({"type":"attachment", "uuid":"own-command", "sessionId":"native", "attachment":{
                "type":"queued_command", "prompt":pasted, "commandMode":"prompt", "origin":{"kind":"human"}}}),
            json!({"type":"assistant", "uuid":"own-answer", "sessionId":"native", "apiBlockIndex":0,
                "message":{"id":"own-answer", "role":"assistant", "stop_reason":"end_turn",
                    "content":[{"type":"text", "text":"the absorbed answer"}]}}),
            json!({"type":"system", "subtype":"turn_duration"}),
        ];
        let absorbed_start = end
            + rows[..4]
                .iter()
                .map(|row| format!("{row}\n").len() as u64)
                .sum::<u64>();
        let absorbed_row = end
            + rows[..5]
                .iter()
                .map(|row| format!("{row}\n").len() as u64)
                .sum::<u64>();
        let mut append = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        for row in rows {
            writeln!(append, "{row}").unwrap();
        }
        drop(append);
        r3_poll(&mut right_writer, &shared).await;
        r3_poll(&mut left_writer, &shared).await;
        let revision = {
            let store = right_owner.lock().await;
            let state = store.settlement();
            assert!(matches!(
                state.attempt(&not_sent).unwrap().phase,
                AttemptPhase::NotSent { .. }
            ));
            let result = state.attempt(&right).unwrap();
            assert!(matches!(
                result.phase,
                AttemptPhase::Retired {
                    disposition: Disposition::Executed,
                    ..
                }
            ));
            assert!(state.pending_effects().next().is_none());
            assert_eq!(
                state.provenance(&physical, ReceiptKind::User, 0),
                Provenance::Unknown
            );
            assert_eq!(
                state.provenance(&physical, ReceiptKind::Command, absorbed_row),
                Provenance::Attempt(right.clone())
            );
            assert!(!state.input_not_sent(b + 1));
            state.revision()
        };
        r3_poll(&mut right_writer, &shared).await;
        assert_eq!(right_owner.lock().await.settlement().revision(), revision);
        let a_owner = r3_channel(&shared, a).await;
        {
            let store = a_owner.lock().await;
            let route = store.source_route(&physical).unwrap();
            assert_eq!(route.release.as_ref().unwrap().to.channel, b);
            assert!(!matches!(
                store
                    .settlement()
                    .provenance(&physical, ReceiptKind::Command, absorbed_row),
                Provenance::Attempt(_)
            ));
        }
        let queue = shared
            .mailbox(ChannelId::new(b))
            .v2_request(|slot| slot.as_ref().unwrap().json())
            .await
            .unwrap();
        assert!(queue["items"].as_array().unwrap().is_empty());
        assert!(queue["retained_inputs"].as_array().unwrap().is_empty());
        let committed = queue["terminal_identities"].as_array().unwrap();
        assert_eq!(committed.len(), 1);
        assert_eq!(committed[0]["identity"]["primary"], json!(b + 1));
        assert!(committed[0]["native_attempt"].is_null());
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM turns WHERE turn_id = ANY($1)")
            .bind(vec![left_turn, b_turn])
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            count, 1,
            "Observe must not create or repeat a primary receipt"
        );
        use crate::services::tui_o::{
            shadow::SourceRange,
            writer::{actor::native_input::NoticeOwner, input_notices::NoticeOrigin},
        };
        let origin = NoticeOrigin {
            logical_session: "successor-pane".into(),
            execution_nonce: "incarnation-2".into(),
            binding_seq: 1,
            record: SourceRange {
                source: SourceId {
                    path: transcript.clone(),
                    session_id: "native".into(),
                    dev: file[0],
                    ino: file[1],
                },
                start: absorbed_start,
                end: absorbed_row,
            },
        };
        let make_port = |shared: &Arc<SharedData>, channel| {
            crate::services::discord::turn_finalizer::native_effects::port_for_tests(
                channel,
                shared.clone(),
                right_writer.bindings.clone(),
            )
        };
        {
            let locked = right_owner.lock().await;
            assert!(matches!(
                make_port(&shared, b)
                    .inner
                    .notice_owner(&origin, FRAME, "absorption-input", None),
                Ok(NoticeOwner::Busy),
            ));
            drop(locked);
        }
        drop(right_owner);
        drop(a_owner);
        drop(shared);
        let shared = r3_boot(&root, &singleton, &pool, 5);
        assert!(matches!(
            make_port(&shared, b + 1000).inner.notice_owner(
                &origin,
                FRAME,
                "absorption-input",
                None
            ),
            Ok(NoticeOwner::Unowned),
        ));
        let native = make_port(&shared, b);
        assert!(matches!(
            native
                .inner
                .notice_owner(&origin, FRAME, "absorption-input", None),
            Ok(NoticeOwner::Pending),
        ));
        r3_channel(&shared, b).await;
        assert!(matches!(
            native
                .inner
                .notice_owner(&origin, FRAME, "absorption-input", None),
            Ok(NoticeOwner::Injected),
        ));
        let mut other = origin;
        other.record.start = absorbed_row;
        other.record.end = absorbed_row + 1;
        assert!(matches!(
            native
                .inner
                .notice_owner(&other, FRAME, "different-human", None),
            Ok(NoticeOwner::Unowned),
        ));
        assert!(!legacy.exists());
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handler_cost_and_latch_are_independent_of_another_channels_passive() {
        use crate::services::tui_o::writer::actor::native_input::NoticeOwner;
        use std::io::Write;

        let source_dir = tempfile::tempdir().unwrap();
        let channel = 9_050_401;
        let mut work = Vec::new();
        for passive in [0, PASSIVE] {
            let runtime = crate::config::TestRuntimeRootGuard::new();
            let root = runtime.path().canonicalize().unwrap();
            std::fs::create_dir_all(root.join("runtime")).unwrap();
            let singleton =
                adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
            let shared = r3_shared(&root, &singleton, None, 1);
            let (fixture, id, key, _) = bound_fixture(&shared, source_dir.path(), channel).await;
            let source = fixture.ticket.source.as_ref().unwrap().transcript.clone();
            let raw = std::fs::read(&source).unwrap();
            let end = raw.iter().position(|byte| *byte == b'\n').unwrap() + 1;
            std::fs::write(&source, []).unwrap();
            let history = Registry::runtime().unwrap();
            seed_passive(&history, source_dir.path(), passive);
            let external = attempt_input(source_dir.path(), 2, 2, "foreign");
            let legacy = runtime.path().join("runtime/injected_frames.json");
            let (gate, publishing, release) = latch(&legacy);
            let writer = tokio::task::spawn_blocking(move || {
                history.prepare("foreign-writer", &external).unwrap();
                history
            });
            assert!(entered(&gate).await);
            let old = std::fs::read(&legacy).unwrap();
            let job = tokio::spawn(async move {
                let mut capture = SupplyCapture::new(&fixture, &root.join("writer"), true);
                let port = port_for_tests(channel, shared.clone(), capture.bindings.clone());
                capture.poll(&shared).await;
                r3_keyed(&shared, channel, &id, &key).await;
                let queue = pending_queue_file_path(
                    &ProviderKind::Claude,
                    &shared.token_hash,
                    ChannelId::new(channel),
                )
                .unwrap();
                let original = std::fs::read(&queue).unwrap();
                let path = root.join(format!(
                    "runtime/native-settlement/claude~{}/{channel}.json",
                    shared.token_hash
                ));
                let watch = Watch::new(&path, Plan::default());
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(source)
                    .unwrap()
                    .write_all(&raw[..end])
                    .unwrap();
                capture.poll(&shared).await;
                let origin = memo_port::origin(&fixture, end as u64);
                assert!(matches!(
                    port.inner.notice_owner(&origin, FRAME, "own", None),
                    Ok(NoticeOwner::Injected)
                ));
                let view = port.inner.snapshot(origin).await.unwrap();
                assert!(
                    view.registrations
                        .iter()
                        .any(|row| row.ticket == fixture.ticket)
                );
                assert!(
                    view.registrations
                        .iter()
                        .all(|row| row.ticket.channel_id == channel)
                );
                let bytes = published_bytes(&watch);
                assert!(bytes > 0);
                capture.poll(&shared).await;
                assert_eq!(published_bytes(&watch), bytes);
                assert_eq!(std::fs::read(queue).unwrap(), original);
                (view.registrations.len(), bytes)
            });
            work.push(await_within(job, WAIT_CAP).await.unwrap());
            assert_eq!(std::fs::read(legacy).unwrap(), old);
            assert!(publishing.flushed(Step::ParentSync).is_empty());
            drop(release);
            let history = await_within(writer, WAIT_CAP).await.unwrap();
            assert_eq!(
                history.json().unwrap()["passive"].as_array().unwrap().len(),
                passive
            );
        }
        assert_eq!(work[0], work[1]);
    }
}

mod renumber {
    //! Re-pinning a writer source keeps its captured prefix across a synthetic device change.
    //! The native history continues to stat the fixture file on its actual device.
    use super::*;
    use crate::services::tui_o::writer::binding::{
        BindingCause, BindingEvent, BindingEvidence, BindingRecord, BindingTarget,
    };

    /// Separates the fixture’s stored or reported writer device from the OS device.
    const STORED: u64 = 1 << 40;

    /// The re-pin a same-session hook logs once its stat finds the pinned file under a new dev.
    fn repin(channel: u64, old: &SourceId, new: &SourceId) -> BindingEvent {
        BindingEvent {
            seq: 2,
            channel_id: channel,
            provider: ShadowProvider::Claude,
            tmux_session: "fixture-pane".into(),
            execution_nonce: "incarnation-1".into(),
            committed_at: chrono::Utc::now(),
            record: BindingRecord::Bound {
                old: Some(old.clone()),
                new: BindingTarget::Source(new.clone()),
                cause: BindingCause::SameSessionVerified,
                parent_hint: None,
                evidence: BindingEvidence {
                    hook_event: "user_prompt_submit".into(),
                    received_at: chrono::Utc::now(),
                    reclaims: false,
                },
            },
        }
    }

    #[tokio::test]
    async fn hook_refresh_applies_a_renumber_and_settles_the_native_turn_pg() {
        verified_device_refresh(false).await;
    }

    #[tokio::test]
    async fn hook_refresh_settles_the_original_keyed_ticket_after_boot_pg() {
        verified_device_refresh(true).await;
    }

    async fn verified_device_refresh(restart: bool) {
        use super::native_redesign_red::{bound_fixture, r3_boot, r3_channel, r3_keyed, r3_poll};
        use crate::services::turn_orchestrator::native_settlement::{
            AttemptPhase, Disposition as DurableDisposition,
        };
        use sha2::Digest;
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let root = runtime.path().canonicalize().unwrap();
        let dir = root.join("runtime");
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let singleton =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let mut shared = r3_boot(&root, &singleton, &pool, 1);
        let channel = 723_841 + u64::from(restart);
        let (f, attempt, key, _) = bound_fixture(&shared, &dir, channel).await;
        r3_keyed(&shared, channel, &attempt, &key).await;
        let source = f.ticket.source.as_ref().unwrap();
        let bytes = std::fs::read(&source.transcript).unwrap();
        let prefix = hex::encode(sha2::Sha256::digest(&bytes));
        let stored = source.file[0] ^ STORED;
        let id = |dev| SourceId {
            session_id: source.session_id.clone(),
            path: source.transcript.clone(),
            dev,
            ino: source.file[1],
        };
        let old = id(stored);
        let current = id(source.file[0]);
        let capture_dir = dir.join("native-device-refresh");
        let mut capture = SupplyCapture::resume_at_dev(
            &f,
            &capture_dir,
            true,
            (bytes.len() as u64, prefix.clone()),
            stored,
        );
        let old_cursor = capture.writer.store().cursor(&old).unwrap().clone();
        if restart {
            drop(capture);
            drop(shared);
            shared = r3_boot(&root, &singleton, &pool, 2);
            capture = SupplyCapture::resume_at_dev(
                &f,
                &capture_dir,
                true,
                (bytes.len() as u64, prefix.clone()),
                stored,
            );
        }
        let owner = r3_channel(&shared, channel).await;
        assert!(
            owner
                .lock()
                .await
                .settlement()
                .attempt(&attempt)
                .unwrap()
                .phase
                .unresolved()
        );
        let event = repin(channel, &old, &current);
        capture.bindings.events.lock().unwrap().push(event);
        capture.bindings.notice.send_replace(2);
        let owed = capture.owed.len();
        r3_poll(&mut capture, &shared).await;
        let saved = owner
            .lock()
            .await
            .settlement()
            .attempt(&attempt)
            .unwrap()
            .phase
            .clone();
        assert!(matches!(
            &saved,
            AttemptPhase::Retired {
                disposition: DurableDisposition::Executed,
                ..
            }
        ));
        r3_poll(&mut capture, &shared).await;
        assert_eq!(
            owner
                .lock()
                .await
                .settlement()
                .attempt(&attempt)
                .unwrap()
                .phase,
            saved
        );
        assert_eq!(
            capture.writer.store().binding_checkpoint().unwrap(),
            Some(2)
        );
        assert_eq!(capture.owed.len(), owed);
        let cursor = capture.writer.store().cursor(&current).unwrap();
        assert_eq!(
            (cursor.captured_through, &cursor.prefix_hash),
            (old_cursor.captured_through, &old_cursor.prefix_hash)
        );
        assert!(capture.writer.store().cursor(&old).is_none());
        assert!(
            crate::services::discord::inflight::load_inflight_state_read_only(
                &ProviderKind::Claude,
                channel
            )
            .is_none()
        );
        pool.close().await;
        db.drop().await;
    }
}
