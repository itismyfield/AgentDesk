use super::*;
use crate::services::discord::admin_host_guard::tests::{Recorder, api_child};
use crate::services::discord::tmux::tmux_watcher::{WatcherDispatch, finalize_dispatch};
use crate::services::discord::turn_bridge::RuntimeDatabase;
use axum::http::StatusCode;

const WORK: &str = "native-work";

async fn seed(pool: &sqlx::PgPool, id: &str, kind: &str) {
    sqlx::query("INSERT INTO agents (id,name) VALUES ('worker','worker') ON CONFLICT DO NOTHING")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO kanban_cards (id,title,status,assigned_agent_id) VALUES ($1,$1,'in_progress','worker')")
        .bind(id).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO task_dispatches (id,kanban_card_id,to_agent_id,dispatch_type,status) VALUES ($1,$1,'worker',$2,'pending')")
        .bind(id).bind(kind).execute(pool).await.unwrap();
}

async fn state(pool: &sqlx::PgPool, id: &str) -> (String, Option<String>, Option<String>, i64) {
    sqlx::query_as(
        "SELECT status, result::jsonb->>'completion_source', result::jsonb->>'completed_commit',
        (SELECT count(*) FROM dispatch_events WHERE dispatch_id=$1 AND to_status='completed')
        FROM task_dispatches WHERE id=$1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

struct WorkFixture {
    // The live DB configuration must be restored while the ROOT lock still belongs to the fixture.
    live: RuntimeDatabase,
    completion: CompletionFixture,
}

impl WorkFixture {
    async fn new() -> Self {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let completion = CompletionFixture::in_runtime(runtime).await;
        let live = RuntimeDatabase::after_env_lock();
        live.install(&completion.db.database_url);
        Self { live, completion }
    }

    async fn close(self) {
        drop(self.live);
        self.completion.close().await;
    }
}

async fn watcher(
    shared: &SharedData,
    row: &inflight::InflightTurnState,
    held: bool,
    body: &str,
) -> (Option<String>, bool) {
    finalize_dispatch(WatcherDispatch {
        shared,
        channel_id: ChannelId::new(row.channel_id),
        watcher_provider: &ProviderKind::Claude,
        tmux_session_name: row.tmux_session_name.as_deref().unwrap(),
        pin: (held, Some(row)),
        late: (held, Some(row)),
        full_response: body,
        has_assistant_response: true,
        lifecycle_stage_paused: false,
        completion_is_stale_for_newer_turn: false,
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_8148_watcher_dispatch_fallback_preserves_work_types_pg() {
    if !api_child(concat!(
        module_path!(),
        "::native_8148_watcher_dispatch_fallback_preserves_work_types_pg"
    )) {
        return;
    }
    let work = WorkFixture::new().await;
    let fixture = &work.completion;
    let pool = &fixture.pool;
    let row = b2b_row(&fixture.input(81480611));
    let shared = fixture.shared(1);
    for (kind, id, held, blocked, completes) in [
        ("implementation", "implementation", false, false, true),
        ("rework", "rework", false, false, true),
        ("implementation", "held-without-id", true, false, true),
        ("implementation", "held-with-id", true, true, false),
    ] {
        let mut row = row.clone();
        row.dispatch_id = blocked.then(|| id.to_owned());
        let api = Recorder::start_with_status(Arc::new(move |_, uri| match uri.path() {
            "/api/internal/pending-dispatch-for-thread" => {
                Some((StatusCode::OK, json!({"dispatch_id":id})))
            }
            "/api/internal/card-thread" => Some((StatusCode::OK, json!({"dispatch_type":kind}))),
            _ => None,
        }))
        .await;
        crate::services::discord::internal_api::init(api.port, None);
        seed(pool, id, kind).await;
        assert!(crate::services::discord::adk_session::parse_dispatch_id(&row.user_text).is_none());
        let observed =
            inflight::o_seed_observation::Guard::new(&ProviderKind::Claude, row.channel_id);
        assert_eq!(
            watcher(&shared, &row, held, "watcher fallback").await,
            (Some(id.into()), true),
            "{id}"
        );
        let progress = observed.snapshot();
        assert_eq!(
            progress.event_count("watcher_dispatch_call"),
            usize::from(!blocked),
            "{id}"
        );
        assert_eq!(
            progress.event_count("watcher_dispatch_non_work"),
            usize::from(!completes && !blocked),
            "{id}"
        );
        let calls = api.take();
        assert!(
            calls
                .iter()
                .any(|call| call.starts_with("GET /api/internal/pending-dispatch-for-thread "))
        );
        assert_eq!(
            calls
                .iter()
                .any(|call| call.starts_with("GET /api/internal/card-thread ")),
            !blocked,
            "{id}"
        );
        assert_eq!(state(pool, id).await.3, i64::from(completes), "{id}");
    }
    work.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_8148_dispatch_snapshot_failure_settles_policy_and_cleans_row_pg() {
    if !api_child(concat!(
        module_path!(),
        "::native_8148_dispatch_snapshot_failure_settles_policy_and_cleans_row_pg"
    )) {
        return;
    }
    let work = WorkFixture::new().await;
    let fixture = &work.completion;
    let pool = &fixture.pool;
    seed(pool, WORK, "implementation").await;
    let api = Recorder::start_with_status(Arc::new(|method, uri| {
        (method == axum::http::Method::GET && uri.path() == "/api/dispatches/native-work")
            .then(|| (StatusCode::SERVICE_UNAVAILABLE, json!({})))
    }))
    .await;
    crate::services::discord::internal_api::init(api.port, None);
    let f = fixture.input(81480612);
    let mut row = b2b_row(&f);
    row.dispatch_id = Some(WORK.into());
    inflight::save_inflight_state(&row).unwrap();
    let evidence = proof(&f, Some("native answer"), Disposition::Executed);
    durable(&f, &evidence);
    let shared = fixture.shared(2);
    fixture.restore(&shared).await;
    assert_eq!(state(pool, WORK).await.0, "failed");
    let failures: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM dispatch_events WHERE dispatch_id=$1 AND transition_source='turn_bridge_dispatch_failure'",
    ).bind(WORK).fetch_one(pool).await.unwrap();
    assert_eq!(failures, 1);
    assert!(transcript(pool, &turn(&row)).await.is_some());
    assert!(on_disk(row.channel_id).is_none());
    assert!(cleanup_complete(&f));
    assert!(
        api.take()
            .iter()
            .any(|call| call.starts_with("GET /api/dispatches/native-work "))
    );
    work.close().await;
}

use crate::services::discord::turn_view_reconciler::TurnViewTarget;
use poise::serenity_prelude::MessageId;

pub(super) fn queued_view(
    fixture: &CompletionFixture,
    shared: &SharedData,
    row: &inflight::InflightTurnState,
) -> TurnViewTarget {
    let target = TurnViewTarget::intake_user_message(
        ChannelId::new(row.channel_id),
        MessageId::new(row.user_msg_id),
    );
    let view = fixture.root.join(format!(
        "discord_turn_view_reconciler/intake_user_message/{}-{}.json",
        row.channel_id, row.user_msg_id
    ));
    crate::services::discord::runtime_store::atomic_write(
        &view,
        &json!({
            "version": 2, "provider": "claude", "kind": "intake_user_message",
            "channel_id": row.channel_id, "message_id": row.user_msg_id,
            "owner_generation": row.born_generation, "owner_turn_id": turn(&row),
            "applied": "queued", "identity_label": "intake", "token_hash": shared.token_hash,
        })
        .to_string(),
    )
    .unwrap();
    target
}

const CLASSIFIER_TASK: &str = "<task-notification><task-id>status-1</task-id><status>completed</status><summary>Done</summary></task-notification>";

#[tokio::test]
async fn classifier_refusal_closes_primary_and_runs_waiting_input_pg() {
    let fixture = CompletionFixture::new().await;
    for case in ["original", "task", "replaced", "observe"] {
        assert_eq!(refusal_case(&fixture, case).await, (1, 0), "{case}");
    }
    fixture.close().await;
}

fn replay_classifier_fixture(f: &Fixture, namespace: &str, task: bool) -> (Evidence, [u64; 2]) {
    use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding, SourceId};
    use crate::services::tui_o::writer::input_facts::native::{
        Projection, registrations_fingerprint,
    };
    use sha2::{Digest, Sha256};

    let source = f.ticket.source.as_ref().unwrap();
    let id = "e09ef188-8a0a-43c2-9a43-d44b0e37b09e";
    let content = f.input["payload"]["frame"].as_str().unwrap();
    let mut opener = json!({"type":"user", "uuid":id, "sessionId":source.session_id,
        "message":{"role":"user","content":content}});
    if task {
        opener["isMeta"] = true.into();
        opener["origin"] = json!({"kind":"task-notification"});
    }
    let member = format!("{opener}\n");
    let refusal = json!({"type":"system","subtype":"model_refusal_no_fallback",
        "isSidechain":false,"sessionId":source.session_id,"refusedUserMessageUuid":id});
    let body = format!("{member}{refusal}\n");
    let end = body.len() as u64;
    std::fs::write(&source.transcript, &body).unwrap();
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
    let reopen = |body: &str| {
        Projection::reopen(
            binding.clone(),
            body.len() as u64,
            &hex::encode(Sha256::digest(body.as_bytes())),
        )
        .unwrap()
        .1
        .unwrap()
    };
    let projection = reopen(&body);
    let regs = f.history.native_classification_registrations().unwrap();
    let before = registrations_fingerprint(&regs).unwrap();
    assert!(projection.analyze(&regs).unwrap().evidence.is_empty());

    if task {
        let owner = ("fixture-pane", "incarnation-1");
        let collect = |registrations: &[_]| projection.classifier_receipts(registrations, owner);
        assert!(collect(&[]).is_empty());
        assert!(
            projection
                .classifier_receipts(&regs, (owner.0, "other-nonce"))
                .is_empty()
        );
        let mut nonprimary = (*regs[0]).clone();
        nonprimary.ticket.owning_episode = None;
        assert!(collect(&[Arc::new(nonprimary)]).is_empty());
        let mut foreign = (*regs[0]).clone();
        foreign.ticket.source.as_mut().unwrap().target["execution_nonce"] = "other-nonce".into();
        foreign.ticket.key["attempt"]["target"]["execution_nonce"] = "other-nonce".into();
        assert!(collect(&[Arc::new(foreign)]).is_empty());
        let mut duplicate = (*regs[0]).clone();
        duplicate.namespace.push_str("/other");
        assert!(collect(&[regs[0].clone(), Arc::new(duplicate)]).is_empty());
        let human = json!({"type":"user","uuid":"earlier","sessionId":source.session_id,
            "message":{"role":"user","content":"another open turn"}});
        let nested = format!("{human}\n{body}");
        std::fs::write(&source.transcript, &nested).unwrap();
        assert!(reopen(&nested).classifier_receipts(&regs, owner).is_empty());
        std::fs::write(&source.transcript, &body).unwrap();

        let candidates = collect(&regs);
        let [candidate] = candidates.as_slice() else {
            panic!("an isolated task has exactly one matching receipt candidate: {candidates:?}");
        };
        assert_eq!(candidate.identity(), (namespace, &f.ticket));
        let (kind, row, range, hash) = candidate.record();
        assert_eq!((kind, row, range), ("user", id, (0, member.len() as u64)));
        let record = (kind, row, range, end, hash);
        assert!(
            f.history
                .try_native_receipt(namespace, &f.ticket, record, &before)
                .is_err()
        );
        assert_eq!(
            f.history.native_classification_registrations().unwrap()[0]
                .receipts
                .len(),
            0
        );
        f.history.note_native_any_key(namespace, &f.ticket).unwrap();
        let current = f.history.native_classification_registrations().unwrap();
        let ready = registrations_fingerprint(&current).unwrap();
        f.history
            .try_native_receipt(namespace, &f.ticket, record, &ready)
            .unwrap();
    } else {
        f.history.note_native_any_key(namespace, &f.ticket).unwrap();
        let current = f.history.native_classification_registrations().unwrap();
        let ready = registrations_fingerprint(&current).unwrap();
        let hash = hex::encode(Sha256::digest(content.as_bytes()));
        f.history
            .try_native_receipt(
                namespace,
                &f.ticket,
                ("user", id, (0, member.len() as u64), end, &hash),
                &ready,
            )
            .unwrap();
    }

    let registrations = f.history.native_classification_registrations().unwrap();
    let [registered] = registrations.as_slice() else {
        panic!("expected exactly one classifier registration");
    };
    let mut foreign = (**registered).clone();
    foreign.ticket.source.as_mut().unwrap().target["execution_nonce"] = "other-nonce".into();
    assert!(
        projection
            .analyze(&[Arc::new(foreign)])
            .unwrap()
            .evidence
            .is_empty()
    );
    let mut analysis = projection.analyze(&registrations).unwrap();
    assert_eq!(analysis.evidence.len(), 1);
    let evidence = analysis.evidence.remove(0);
    assert_eq!(evidence.disposition, Disposition::Cancelled);
    assert_eq!(evidence.membership_row.as_deref(), Some(id));
    assert_eq!(evidence.membership_range, Some((0, member.len() as u64)));
    let range = projection
        .classifier_refusal(&evidence, registered)
        .unwrap();
    assert_eq!(range, [member.len() as u64, end]);
    (evidence, range)
}

const CLASSIFIER_WAITING_INPUT: &str = "같은 채널에 대기 중인 원본 B";
const CLASSIFIER_NOTICE: &str = "Claude의 응답이 안전 분류기에 의해 중단되었습니다.";

struct WaitingClassifierInput {
    drive: Arc<crate::services::discord::queue_io::input_owner::drive::Drive>,
    submitted: Arc<std::sync::atomic::AtomicUsize>,
    done: tokio::sync::oneshot::Receiver<()>,
}

async fn classifier_waiting_input(
    shared: &SharedData,
    root: &Path,
    channel: u64,
    message: u64,
) -> WaitingClassifierInput {
    use crate::services::discord::queue_io::input_owner::drive::{self, Drive, Front};

    let mailbox = shared.mailbox(ChannelId::new(channel));
    let lane = format!("after-classifier-{channel}");
    mailbox
        .v2_adopt(root.join(format!("{lane}.json")), lane.clone())
        .await
        .unwrap();
    let original = serde_json::from_value(json!({"author_id":7, "message_id":message,
        "channel_id":channel, "source_message_ids":[message], "queued_generation":1,
        "text":CLASSIFIER_WAITING_INPUT}))
    .unwrap();
    mailbox.v2_admit_ticket(original, lane).await.unwrap();
    let submitted: Arc<std::sync::atomic::AtomicUsize> = Arc::default();
    let count = submitted.clone();
    let owner = mailbox.clone();
    let (tx, done) = tokio::sync::oneshot::channel();
    let tx = std::sync::Mutex::new(Some(tx));
    let drive = Arc::new(Drive {
        mailbox,
        channel,
        notice: None,
        handoff: Arc::new(move |front: Front| {
            let owner = owner.clone();
            let count = count.clone();
            Box::pin(async move {
                let _claim = drive::claim_turn(&owner, message, &front)
                    .await?
                    .ok_or("waiting classifier input lacks its front claim")?;
                assert_eq!(front.1.message_id, message);
                assert_eq!(front.1.source_message_ids, [message]);
                assert_eq!(front.1.text, CLASSIFIER_WAITING_INPUT);
                owner.v2_request(move |slot| {
                    let owner = slot.as_mut().ok_or("owner missing")?;
                    let attempt = serde_json::from_value(json!({"nonce":format!("waiting-{message}"),
                        "provider":"claude","target":{"host":"herdr","owner":"next-pane","root":"/test",
                        "execution_nonce":"after-classifier"},"source":{"kind":"pre_source",
                        "expected_session_id":null,"expected_transcript":null,"binding_watermark":null}}))
                        .map_err(|error| error.to_string())?;
                    let key = owner.reserve_unit(attempt, |item| Some(("user".into(), item.text.clone())))?;
                    drop(owner.arm(&key, 1)?);
                    owner.settle(&key, true, 2)
                }).await?;
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            })
        }),
        settled: Some(Arc::new(move || {
            if let Some(tx) = tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            Box::pin(async {})
        })),
    });
    WaitingClassifierInput {
        drive,
        submitted,
        done,
    }
}

async fn refusal_case(fixture: &CompletionFixture, case: &str) -> (usize, usize) {
    use super::super::terminal::{EFFECT_NAMESPACE, effect_fixture_for, effect_store};
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::discord::queue_io::input_owner::drive;
    use crate::services::discord::turn_finalizer::native_effects::{
        NativeEffectPorts, capture_classifier_result, capture_result,
    };
    use crate::services::tui_o::cutover::test_override::force_channels;
    use crate::services::tui_o::store::InitSource;
    use crate::services::tui_o::writer::binding::{BindingCause, BindingTarget};
    use crate::services::tui_o::writer::test_support::{
        FakeBindings, Harness, bound, halt, polls, spawn_with,
    };
    use crate::services::turn_orchestrator::native_settlement::{self as owner, EffectReason};
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within, poll_within};
    use sha2::{Digest, Sha256};

    let observe = case == "observe";
    let task = case == "task";
    let generation = if case == "original" { 1 } else { 2 };
    let shared = fixture.shared(generation);
    let channel = 1_430_000_000_000_008_748
        + 10 * (generation - 1 + u64::from(observe) + 2 * u64::from(task));
    let _owned = force_channels(&[(channel, ClaudeTui)]);
    let mut f = effect_fixture_for(
        &fixture.root.join(format!("refusal-{case}.json")),
        channel,
        Some(generation),
    );
    if task {
        use crate::services::tui_input::human_frame::history::v2::Registry;
        f.input["payload"]["frame"] = CLASSIFIER_TASK.into();
        f.history = Registry::at(fixture.root.join("task-classifier-registration.json"));
        f.history.prepare(EFFECT_NAMESPACE, &f.input).unwrap();
        f.history
            .prepare_native(EFFECT_NAMESPACE, &f.ticket)
            .unwrap();
    }
    let (key, actor) = b2b_active(&f, &shared).await;
    let mut row = b2b_row(&f);
    row.runtime_kind = Some(ClaudeTui);
    inflight::save_inflight_state(&row).unwrap();
    let row = inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel).unwrap();
    let f = if observe {
        effect_fixture_for(&fixture.root.join("refusal-follower.json"), channel, None)
    } else {
        f
    };
    let mut marker = row.clone();
    marker.user_msg_id = f.ticket.key["identity"]["primary"].as_u64().unwrap();
    marker.born_generation = f.ticket.key["identity"]["queued_generation"]
        .as_u64()
        .unwrap();
    let target = queued_view(fixture, &shared, &marker);
    let (evidence, range) = replay_classifier_fixture(&f, EFFECT_NAMESPACE, task);
    let notice_key = format!(
        "{}#safety_classifier",
        evidence.membership_row.as_deref().unwrap()
    );
    let [opening, end] = range;
    let source = f.ticket.source.as_ref().unwrap();
    let source_id = SourceId {
        session_id: source.session_id.clone(),
        path: source.transcript.clone(),
        dev: source.file[0],
        ino: source.file[1],
    };
    let o = Harness::build_channel(channel, |_| {
        vec![InitSource {
            source_id: source_id.clone(),
            delivery_start: 0,
            prefix_hash: hex::encode(Sha256::digest(b"")),
        }]
    });
    o.gate.acquired();
    let bindings = Arc::new(FakeBindings::new());
    let mut binding = bound(
        1,
        None,
        BindingTarget::Source(source_id),
        BindingCause::Startup,
        None,
    );
    binding.channel_id = channel;
    binding.tmux_session = "fixture-pane".into();
    binding.execution_nonce = "incarnation-1".into();
    bindings.commit(binding);
    let (stop, o_actor) = spawn_with(o.writer(), ShadowProvider::Claude, bindings.clone());
    poll_within(
        async || {
            let posts = o.port.posts();
            (posts == [CLASSIFIER_NOTICE])
                .then_some(())
                .ok_or_else(|| format!("{posts:?}"))
        },
        WAIT_CAP,
        "O posts the actual classifier notice once",
    )
    .await
    .unwrap();
    let runtime = fixture.root.parent().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(runtime).unwrap();
    let (mut store, id) = effect_store(&authority, runtime, &f, &evidence);
    let work = if observe {
        let prepared = NativePrepared::capture(
            &f.history,
            EFFECT_NAMESPACE,
            f.ticket.clone(),
            TurnKey::new(key.channel_id, marker.user_msg_id, marker.born_generation),
            None,
            &shared,
        )
        .await
        .unwrap();
        prepared.any_key(&f.history).unwrap();
        let source = f.ticket.source.as_ref().unwrap();
        let batch = Observation {
            binding: SourceBinding {
                channel_id: channel,
                provider: ShadowProvider::Claude,
                source: SourceId {
                    session_id: source.session_id.clone(),
                    path: source.transcript.clone(),
                    dev: source.file[0],
                    ino: source.file[1],
                },
            },
            generation: 1,
            binding_seq: 1,
            revision: 1,
            through: end,
            registrations_fingerprint:
                crate::services::tui_o::writer::input_facts::native::registrations_fingerprint(
                    &f.history.native_classification_registrations().unwrap(),
                )
                .unwrap(),
            devices: vec![],
            terminal: None,
            receipts: vec![],
            evidence: vec![evidence],
        };
        prepared
            .admit(&batch, &batch, 0, &source.target, &f.history, &shared)
            .await
            .unwrap()
    } else {
        NativeCleanup::effect_fixture(evidence, key, actor.clone(), row.clone()).unwrap()
    };
    let next =
        classifier_waiting_input(&shared, &fixture.root, channel, marker.user_msg_id + 1).await;
    let waiting_hash =
        owner::FrameHash::Sha256(Sha256::digest(CLASSIFIER_WAITING_INPUT.as_bytes()).into());
    let waiting = owner::AttemptId {
        namespace: id.namespace.clone(),
        key: "waiting-after-refusal".into(),
    };
    store
        .apply(
            store.settlement().epoch(),
            owner::SettlementEvent::Plan {
                attempt: waiting.clone(),
                ticket: owner::Ticket {
                    input: marker.user_msg_id + 1,
                    generation: 1,
                },
                frame: owner::Frame {
                    hash: waiting_hash,
                    offset: 0,
                },
                attribution: None,
            },
        )
        .unwrap();
    store.wait_commit().unwrap();
    assert!(matches!(
        capture_result(store.settlement(), &id, &work)
            .unwrap()
            .1
            .reason,
        EffectReason::Outcome
    ));
    assert!(capture_classifier_result(store.settlement(), &id, &work, [opening + 1, end]).is_err());
    let (command, capture) =
        capture_classifier_result(store.settlement(), &id, &work, range).unwrap();
    assert_eq!(
        capture.reason,
        EffectReason::ClassifierRefused { notice_key }
    );
    let port = NativeEffectPorts::new(&shared, Some(&work));
    let mut wakes = shared.turn_completion_events.subscribe();
    let mut steps = vec![];
    for index in 0..2 {
        store
            .publish_effect(id.clone(), command.clone(), capture.clone())
            .await
            .unwrap();
        if index == 0 {
            if case == "replaced" {
                let mut next = row.clone();
                next.turn_nonce = Some("after-refusal".into());
                next.hosted_execution_nonce = Some("next-execution".into());
                inflight::save_inflight_state(&next).unwrap();
                assert!(on_disk(channel).unwrap().save_generation > row.save_generation);
            }
            assert_eq!(
                port.dispatch(&mut store, &id).await.unwrap(),
                Some(owner::EffectStep::CloseRefusal)
            );
            assert!(wakes.try_recv().is_err());
        }
        while let Some(step) = port.dispatch(&mut store, &id).await.unwrap() {
            assert_eq!(index, 0, "replay repeated {step:?}");
            steps.push(step);
        }
    }
    let should_wake = matches!(case, "original" | "task");
    assert_eq!(store.settlement().queue_eligible(&id), should_wake);
    if should_wake {
        use owner::EffectStep::{Projection, QueueEligible, ReleaseLease, TerminalReceipt};
        assert_eq!(
            steps,
            [TerminalReceipt, Projection, ReleaseLease, QueueEligible]
        );
        assert_eq!(
            wakes.try_recv().unwrap(),
            crate::services::discord::turn_completion_events::TurnCompletionEvent::queue_eligible(
                key.channel_id,
                Some(row.user_msg_id),
            )
        );
        assert!(on_disk(channel).is_none());
    }
    assert!(wakes.try_recv().is_err());
    assert_eq!(next.submitted.load(Ordering::SeqCst), 0);
    let receipts: Vec<String> = sqlx::query_scalar(
        "SELECT terminal_outcome::text FROM turns WHERE turn_id=$1 AND terminal_outcome IS NOT NULL",
    )
    .bind(turn(&marker))
    .fetch_all(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        receipts,
        if observe {
            vec![]
        } else {
            vec![String::from("cancelled")]
        }
    );
    if observe {
        let state = shared.mailbox(key.channel_id).snapshot().await;
        assert!(Arc::ptr_eq(&actor, state.cancel_token.as_ref().unwrap()));
        assert_eq!(
            on_disk(channel).unwrap().save_generation,
            row.save_generation
        );
        assert!(!store.settlement().queue_eligible(&id));
    }
    if case == "replaced" {
        assert_eq!(
            on_disk(channel).unwrap().turn_nonce.as_deref(),
            Some("after-refusal")
        );
    }
    let original = shared.turn_view_reconciler.ops();
    let ops = original.iter().filter(|op| op.target == target);
    assert!(matches!(
        &store.settlement().attempt(&waiting).unwrap().phase,
        owner::AttemptPhase::Planned { frame } if frame.hash == waiting_hash
    ));
    if should_wake {
        drive::wake(next.drive.clone());
        drive::wake(next.drive.clone());
        await_within(next.done, WAIT_CAP).await.unwrap();
        assert_eq!(next.submitted.load(Ordering::SeqCst), 1);
    } else {
        let front = next
            .drive
            .mailbox
            .v2_request(|slot| Ok(slot.as_ref().and_then(|owner| owner.front())))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(front.1.message_id, marker.user_msg_id + 1);
        assert_eq!(front.1.text, CLASSIFIER_WAITING_INPUT);
        assert_eq!(next.submitted.load(Ordering::SeqCst), 0);
    }
    halt(stop, o_actor).await;
    let (stop, o_actor) = spawn_with(o.writer(), ShadowProvider::Claude, bindings);
    polls(3).await;
    halt(stop, o_actor).await;
    assert_eq!(o.port.posts(), [CLASSIFIER_NOTICE]);
    let posted: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(posted, 0);
    (
        ops.clone().filter(|op| op.emoji == '⏳' && !op.add).count(),
        ops.filter(|op| op.emoji == '✅' && op.add).count(),
    )
}

pub(super) async fn queued_t2_clear(fixture: &CompletionFixture) -> Vec<i64> {
    use super::super::terminal::{EFFECT_NAMESPACE, effect_fixture_at, effect_store};
    use crate::services::discord::turn_finalizer::native_effects::{
        NativeEffectPorts, capture_result,
    };
    use crate::services::turn_orchestrator::native_settlement as owner;
    let runtime = fixture.root.parent().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(runtime).unwrap();
    let mut counts = Vec::new();
    for executed in [false, true] {
        let channel = 8691000 + u64::from(executed);
        let shared = fixture.shared(1);
        let f = effect_fixture_at(&fixture.root.join(format!("t2-{channel}.json")), channel);
        let (key, actor) = b2b_active(&f, &shared).await;
        let row = b2b_row(&f);
        let evidence = proof_in(
            &f,
            EFFECT_NAMESPACE,
            Some("queued T2"),
            Disposition::Executed,
        );
        let (mut store, id) = effect_store(&authority, runtime, &f, &evidence);
        let work = NativeCleanup::effect_fixture(evidence, key, actor, row.clone()).unwrap();
        let (command, capture) = capture_result(store.settlement(), &id, &work).unwrap();
        if executed {
            store
                .publish_effect(id.clone(), command.clone(), capture.clone())
                .await
                .unwrap();
        }
        let owner = store.settlement();
        let attribution = owner.attempt(&id).unwrap().attribution.as_ref().unwrap();
        let removed = owner::ClearTargets {
            originals: [key.user_msg_id + 1].into_iter().collect(),
            ..Default::default()
        };
        let episode = owner::ClearEpisode {
            attempt: id.clone(),
            episode: attribution.owning_episode.clone().unwrap(),
            target: attribution.key.attempt.target.clone(),
        };
        let fence = owner::ClearFence {
            request: uuid::Uuid::new_v4(),
            epoch: owner.epoch(),
            revision: owner.revision(),
            episode: Some(episode.clone()),
            targets: removed.clone(),
            selector: owner::SelectorExpectation::VerifiedAbsent,
        };
        let epoch = owner.epoch();
        store
            .apply(
                epoch,
                owner::SettlementEvent::Clear(owner::ClearEvent::Fence(Box::new(fence))),
            )
            .unwrap();
        store.wait_commit().unwrap();
        let permit = store.settlement().clear_permit().unwrap();
        assert!(!store.settlement().clear_removal_ready());
        if !executed {
            let mut cancelled = capture.clone();
            cancelled.proof = None;
            store
                .publish_effect(
                    id.clone(),
                    owner::Command::CommitControl(owner::Control::Cancelled { row: None }),
                    cancelled,
                )
                .await
                .unwrap();
            store
                .apply(
                    epoch,
                    owner::SettlementEvent::Clear(owner::ClearEvent::Ack(
                        permit,
                        owner::ClearAck::Cancelled,
                    )),
                )
                .unwrap();
            store.wait_commit().unwrap();
            assert!(
                store
                    .publish_effect(id.clone(), command, capture)
                    .await
                    .is_err()
            );
        }
        let port = NativeEffectPorts::new(&shared, Some(&work));
        while port.dispatch(&mut store, &id).await.unwrap().is_some() {}
        assert_eq!(store.settlement().pending_effects().count(), 0);
        assert!(store.settlement().clear_removal_ready());
        let mut other = episode.clone();
        other.target.execution_nonce = "successor".into();
        assert!(
            store
                .apply(
                    epoch,
                    owner::SettlementEvent::Clear(owner::ClearEvent::Ack(
                        permit,
                        owner::ClearAck::Host(owner::ClearHostResult::Ended(other)),
                    ))
                )
                .is_err()
        );
        for ack in [
            owner::ClearAck::Removed(removed.clone()),
            owner::ClearAck::Selector(owner::SelectorResult::VerifiedAbsent),
        ] {
            store
                .apply(
                    epoch,
                    owner::SettlementEvent::Clear(owner::ClearEvent::Ack(permit, ack)),
                )
                .unwrap();
            store.wait_commit().unwrap();
        }
        drop(store);
        let mut store = owner::ChannelStore::open(
            &authority,
            runtime,
            EFFECT_NAMESPACE,
            channel,
            Default::default(),
        )
        .unwrap();
        let epoch = store.settlement().epoch();
        let new_permit = store.settlement().clear_permit().unwrap();
        assert_ne!(new_permit, permit);
        let old_host = owner::SettlementEvent::Clear(owner::ClearEvent::Ack(
            permit,
            owner::ClearAck::Host(owner::ClearHostResult::Ended(episode.clone())),
        ));
        assert!(store.apply(epoch, old_host).is_err());
        let progress = store.settlement().clear_fence().unwrap();
        assert_eq!(
            progress.selector_result(),
            Some(owner::SelectorResult::VerifiedAbsent)
        );
        assert!(!progress.confirmed());
        store
            .commit_clear(owner::ClearEvent::Ack(
                new_permit,
                owner::ClearAck::Host(owner::ClearHostResult::Ended(episode)),
            ))
            .await
            .unwrap();
        let clear = store.settlement().clear_fence().unwrap();
        assert_eq!(clear.discarded(), Some(&removed.originals));
        assert!(clear.confirmed());
        assert!(!store.settlement().queue_eligible(&id));
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM session_transcripts WHERE turn_id = $1")
                .bind(turn(&row))
                .fetch_one(&fixture.pool)
                .await
                .unwrap();
        counts.push(count);
    }
    counts
}
