use super::super::Fixture;
use super::*;
use crate::krx_db_tests::canonical_identity_pg as canonical_fixture;
use crate::services::discord::SharedData;
use crate::services::discord::herdr_terminate::root_replaced as recovery;
use crate::services::discord::recovery_engine::herdr_reader::{
    ATTACHES, reconnect_restarted_herdr_with_shared,
};
use crate::services::session_host::herdr_socket_rig_tests::{PROVIDER, SHELL};
use crate::services::turn_orchestrator::{Intervention, InterventionMode};
use poise::serenity_prelude::{ChannelId, MessageId, UserId};

struct IntakeGate {
    _live: crate::config_live_reload::TestLiveGuard,
    trace: crate::services::platform::tmux::session_inventory::test_support::ChannelProbeTrace,
    _namespace: crate::services::platform::tmux::session_inventory::test_support::ChannelNamespace,
    _confirmed: crate::services::tui_o::turn_mode::TestConfirmation,
}

impl IntakeGate {
    fn configure(case: &Case) -> Self {
        crate::config::test_env_lock::assert_shared_test_env_lock_held();
        let root = crate::config::runtime_root().unwrap();
        let gate = Self {
            _live: crate::config_live_reload::test_live_guard_after_shared_test_env_lock(),
            trace:
                crate::services::platform::tmux::session_inventory::test_support::ChannelProbeTrace::new(
                    CHANNEL,
                ),
            _namespace:
                crate::services::platform::tmux::session_inventory::test_support::ChannelNamespace::new(
                    CHANNEL,
                    root.join("rr-private-tmux.sock"),
                ),
            _confirmed: crate::services::tui_o::turn_mode::TestConfirmation::new(CHANNEL),
        };
        let name = case.fx.logical().strip_prefix("AgentDesk-claude-").unwrap();
        let mut config: crate::config::Config = serde_yaml::from_str(&format!(
            "server: {{}}\ncluster: {{instance_id: {NODE}}}\nagents:\n  - id: rr-fixture\n    name: rr-fixture\n    provider: claude\n    channels:\n      claude: {{id: '{CHANNEL}', name: {name}, runtime: tui}}\n"
        )).unwrap();
        config.session_hosts =
            crate::config::session_hosts::with_boot(|boot| boot.unwrap().config().clone());
        let path = crate::runtime_layout::config_file_path(&root);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_yaml::to_string(&config).unwrap()).unwrap();
        crate::config_live_reload::install(config);
        case.fx.rt.block_on(async {
            use crate::db::dispatched_session_canonical_identity::{
                CanonicalSessionIdentity, SessionIdentityKind, upsert_hook_session_with_identity_pg,
            };
            use crate::db::dispatched_sessions::hosted_execution::{
                HostedLookupKey, load_hosted_execution_pg,
            };
            let primary = super::super::session_key(&case.fx.owner);
            let local = crate::services::discord::adk_session::build_namespaced_session_key(
                &case.shared.token_hash,
                &ProviderKind::Claude,
                case.fx.logical(),
            );
            let before =
                load_hosted_execution_pg(&case.fx.pool, HostedLookupKey::SessionKey(&primary))
                    .await;
            let channel = CHANNEL.to_string();
            let mut params = canonical_fixture::params(&local, &channel);
            params.instance_id = Some(NODE);
            let outcome = upsert_hook_session_with_identity_pg(
                &case.fx.pool,
                params,
                Some(CanonicalSessionIdentity {
                    kind: SessionIdentityKind::DiscordChannel,
                    discord_token_hash: TOKEN,
                    channel_id: &channel,
                }),
            )
            .await
            .unwrap();
            assert!(!outcome.inserted);
            assert_eq!(outcome.session_key, primary);
            assert_eq!(
                load_hosted_execution_pg(&case.fx.pool, HostedLookupKey::SessionKey(&local)).await,
                before,
                "the intake hostname alias must preserve the full original hosted row"
            );
            assert_eq!(
                load_hosted_execution_pg(&case.fx.pool, HostedLookupKey::SessionKey(&primary))
                    .await,
                before,
                "the fixture primary key and hosted row remain unchanged"
            );
            crate::services::discord::host_defer_gate::tests::map_channel(
                &case.shared,
                ChannelId::new(CHANNEL),
                name,
            )
            .await;
        });
        gate
    }
}

fn queued_input() -> Intervention {
    let message_id = MessageId::new(7_186_911);
    Intervention {
        author_id: UserId::new(7_186_910),
        author_is_bot: false,
        message_id,
        queued_generation: 1,
        source_message_ids: vec![message_id],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: "복구 뒤 대기 입력".into(),
        mode: InterventionMode::Soft,
        created_at: Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

struct Case {
    fx: Fixture,
    nonce: String,
    shared: Arc<SharedData>,
    _hosts: crate::config::session_hosts::ForcedSessionHosts,
}

impl Case {
    fn launched(tag: &str) -> Self {
        let root = crate::config::TestRuntimeRootGuard::new();
        let mut fx = Fixture::with_root(tag, None, root);
        let _: &crate::db::auto_queue::test_support::TestPostgresDb = fx
            .db
            .as_ref()
            .expect("the recovery fixture owns a PostgreSQL database");
        fx.owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
        crate::services::tui_prompt_dedupe::reset_state_for_tests();
        let launcher = Arc::new(Launcher::default());
        let (nonce, started) = launch_pinless(&fx, &launcher);
        assert!(started.path.exists());
        assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
        assert_eq!(
            fx.rig.sends().len(),
            2,
            "the real initial attach admitted one prompt"
        );
        let hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[(CHANNEL, NODE)]);
        let endpoint = crate::config::session_hosts::herdr_endpoint(CHANNEL).unwrap();
        let HostedRecord::Known(mut record) = fx.record() else {
            panic!("launched N1")
        };
        // The fixture's initial launch uses its own rig address; recovery uses the forced boot alias.
        let location = record.location.as_mut().unwrap();
        location.endpoint_config_key = endpoint.key;
        location.socket_addr = endpoint.socket_path.display().to_string();
        location.named_session = endpoint.herdr_session;
        fx.store(&record);
        let mut shared = {
            let _runtime = fx.rt.enter();
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()))
        };
        Arc::get_mut(&mut shared).unwrap().token_hash = TOKEN.into();
        shared.restart.reconcile_done.store(true, Ordering::Release);
        crate::services::tui_prompt_dedupe::reset_state_for_tests();
        crate::services::tui_prompt_dedupe::binding_events::forget_channel_for_tests(CHANNEL);
        fx.rig.restore_as_new_shell(&context_of(&nonce));
        fx.rig.exists(SHELL, false);
        fx.rig.exists(PROVIDER, false);
        fx.rig.show_panes(&[PANE]);
        crate::services::claude::herdr_turn::hold(&nonce).unwrap();
        recovery::prune(&[]);
        recovery::CLEANUPS.with(|count| count.set(0));
        recovery::BEFORE_CAS.with(|slot| slot.borrow_mut().take());
        recovery::AFTER_CAS.with(|slot| slot.borrow_mut().take());
        recovery::AFTER_FINAL_PROOF.with(|slot| slot.borrow_mut().take());
        recovery::CAS_ATTEMPTS.with(|count| count.set(0));
        ATTACHES.with(|count| count.set(0));
        Self {
            fx,
            nonce,
            shared,
            _hosts: hosts,
        }
    }

    fn pass(&self) {
        let _runtime = self.fx.rt.enter();
        let endpoint = crate::config::session_hosts::herdr_endpoint(CHANNEL).unwrap();
        let _registry = self.fx.rig.registry_as_on_this_thread(
            &endpoint.execution_node,
            &endpoint.key,
            &endpoint.socket_path,
            &endpoint.herdr_session,
        );
        reconnect_restarted_herdr_with_shared(&self.shared, &ProviderKind::Claude);
    }

    fn cleanups(&self) -> usize {
        recovery::CLEANUPS.with(std::cell::Cell::get)
    }

    fn target(&self) -> crate::services::session_host::HerdrTarget {
        let endpoint = crate::config::session_hosts::herdr_endpoint(CHANNEL).unwrap();
        let _registry = self.fx.rig.registry_as_on_this_thread(
            &endpoint.execution_node,
            &endpoint.key,
            &endpoint.socket_path,
            &endpoint.herdr_session,
        );
        let HostedRecord::Known(record) = self.fx.record() else {
            panic!("captured N1")
        };
        herdr_endpoints().target(&record).unwrap()
    }

    fn hold_path(&self) -> PathBuf {
        crate::services::claude::herdr_turn::hold_path(&self.nonce).unwrap()
    }

    fn effects(&self) -> Vec<Value> {
        self.fx
            .rig
            .requests()
            .into_iter()
            .filter(|request| {
                request["method"].as_str().is_some_and(|method| {
                    (method.starts_with("pane.")
                        && !matches!(method, "pane.get" | "pane.read" | "pane.process_info"))
                        || method == "workspace.create"
                })
            })
            .collect()
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        recovery::BEFORE_CAS.with(|slot| slot.borrow_mut().take());
        recovery::AFTER_CAS.with(|slot| slot.borrow_mut().take());
        recovery::AFTER_FINAL_PROOF.with(|slot| slot.borrow_mut().take());
        recovery::CAS_ATTEMPTS.with(|count| count.set(0));
    }
}

// Same production executor and hook receiver as the shared turn fixture, using the boot endpoint
// alias for N2 as well as N1 recovery. The first launch's two sends remain in the rig's history.
fn fresh_turn(case: &Case, prompt: &str) -> (Arc<Launcher>, Started) {
    fresh_turn_in_fixture(case, prompt, &[PROVIDER], true)
}

/// `fresh_turn` whose first pane read, the attach's, lists `first` in the foreground.
fn fresh_turn_first_read(case: &Case, prompt: &str, first: &[u32]) -> (Arc<Launcher>, Started) {
    fresh_turn_in_fixture(case, prompt, first, false)
}

fn fresh_turn_in_fixture(
    case: &Case,
    prompt: &str,
    first: &[u32],
    wait_for_terminal: bool,
) -> (Arc<Launcher>, Started) {
    let fx = &case.fx;
    fx.rig.exists(SHELL, true);
    fx.rig.exists(PROVIDER, true);
    fx.rig.foreground_then(first, &[PROVIDER]);
    let endpoint = crate::config::session_hosts::herdr_endpoint(CHANNEL).unwrap();
    let endpoint = HerdrLaunchEndpoint {
        execution_node: endpoint.execution_node,
        config_key: endpoint.key,
        socket_addr: endpoint.socket_path.display().to_string(),
        herdr_session: endpoint.herdr_session,
    };
    let launcher = Arc::new(Launcher::default());
    let ports = fx.ports(&launcher);
    let row = fx.record();
    let log_root = crate::services::tui_prompt_dedupe::binding_events::test_root();
    let (runtime, rig, pool, finished) = (&fx.rt, &fx.rig, &fx.pool, &fx.finished);
    let owner = fx.owner.clone();
    let working_dir = fx.cwd.path();
    let started = Mutex::new(None);
    let cancel = Arc::new(CancelToken::new());
    fx.finished.store(false, Ordering::SeqCst);
    *fx.cancel.lock().unwrap() = cancel.clone();
    std::thread::scope(|scope| {
        let (completed, completion) = std::sync::mpsc::channel();
        let running_cancel = cancel.clone();
        let ports = &ports;
        scope.spawn(move || {
            let _runtime = runtime.enter();
            crate::services::tui_prompt_dedupe::binding_events::set_test_root(log_root.as_deref());
            let _registry = rig.registry_as_on_this_thread(
                &endpoint.execution_node,
                &endpoint.config_key,
                Path::new(&endpoint.socket_addr),
                &endpoint.herdr_session,
            );
            let _admission = open_admission();
            let (sender, receiver) = std::sync::mpsc::channel();
            let result = crate::services::tui_o::exact_submission::dispatch(|| {
                herdr_turn::execute(
                    HerdrTurn {
                        pool,
                        owner: owner.clone(),
                        channel_id: CHANNEL,
                        endpoint: endpoint.clone(),
                        row: Some(&row),
                        prompt,
                        working_dir: working_dir.to_str().unwrap(),
                        session_id: None,
                        force_fresh: false,
                        system_prompt: None,
                        model: None,
                        hook_endpoint: Some("http://127.0.0.1:1".into()),
                        cancel: Some(running_cancel),
                    },
                    ports,
                    sender,
                )
            });
            let _: Vec<_> = receiver.try_iter().collect();
            finished.store(true, Ordering::SeqCst);
            let _ = completed.send(result);
        });
        let played = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(next) = fx.start_provider(&launcher, true) {
                if wait_for(&fx.finished, "the fresh N2 prompt", || {
                    fx.rig.sends().len() == 4
                }) {
                    let session = &next.session;
                    let mut user = json!({"type":"user", "sessionId":session, "message":{"role":"user", "content":prompt}});
                    let terminal = if wait_for_terminal {
                        user["timestamp"] = json!(chrono::Utc::now().to_rfc3339());
                        "stop_hook_summary"
                    } else {
                        "turn_duration"
                    };
                    append(
                        &next.path,
                        &[
                            user,
                            json!({"type":"assistant", "sessionId":session, "message":{"role":"assistant", "stop_reason":"end_turn", "content":[{"type":"text", "text":"답"}]}}),
                            json!({"type":"system", "subtype":terminal, "sessionId":session}),
                        ],
                    );
                    *started.lock().unwrap() = Some(next);
                }
            }
            if !wait_for_terminal {
                // The clear fixture only needs the turn attached before stopping its reader.
                match completion.recv_timeout(LIMIT) {
                    Ok(result) => return result,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        cancel.cancelled.store(true, Ordering::SeqCst);
                    }
                    Err(error) => panic!("Herdr turn executor disconnected: {error}"),
                }
            }
            crate::test_support::wait::recv_within(&completion, LIMIT)
        }));
        if played.is_err() {
            cancel.cancelled.store(true, Ordering::SeqCst);
        }
        let result = played.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        assert_eq!(result, Ok(()));
    });
    assert_eq!(
        ports.attaches.lock().unwrap().len(),
        1,
        "fresh N2 actually attached"
    );
    (launcher, started.into_inner().unwrap().unwrap())
}

#[test]
fn rr_01_restart_retires_the_proven_old_execution_and_fresh_turn_binds_n2_once_pg() {
    let case = Case::launched("rr01");
    let intake = IntakeGate::configure(&case);
    let queued = queued_input();
    let channel = ChannelId::new(CHANNEL);
    let provider = ProviderKind::Claude;
    case.fx.rt.block_on(async {
        case.shared
            .mailbox(channel)
            .replace_queue(
                vec![queued.clone()],
                crate::services::discord::queue_persistence_context(
                    &case.shared,
                    &provider,
                    channel,
                ),
            )
            .await;
    });
    let before = case.effects();
    let old = case.fx.record();
    let after_cas = Arc::new(AtomicBool::new(false));
    let shared = case.shared.clone();
    let pool = case.fx.pool.clone();
    let key = super::super::session_key(&case.fx.owner);
    let target = case.target();
    recovery::BEFORE_CAS.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            Box::pin(async move {
                assert!(
                    shared
                        .session_transition_locks.lock(ChannelId::new(CHANNEL))
                        .try_lock_owned()
                        .is_err(),
                    "recovery holds the common session transition"
                );
                assert!(
                    matches!(
                        target.termination_fence(),
                        Err(crate::services::session_host::HerdrGateRefusal::MutationBusy)
                    ),
                    "recovery holds the captured N1 mutation fence"
                );
                assert!(
                    ATTACHES.with(|count| count.get() > 0),
                    "the real restart attach refused RootReplaced before the fenced stage"
                );
                let raw = canonical_fixture::raw_of(&pool, &key).await;
                assert!(matches!(HostedRecord::decode(raw.as_ref()), HostedRecord::Known(record) if record.state == HostedState::Bound));
                use crate::services::discord::turn_presence::activity::{Activity, activity_now};
                let before = tokio::time::timeout(
                    Duration::from_secs(15),
                    activity_now(&shared, &ProviderKind::Claude, channel),
                )
                .await
                .unwrap();
                assert_eq!(before.activity, Activity::Unknown, "Bound RootReplaced starts held");
                assert_eq!(before.reason, "session_identity_unresolved");
                let snapshot = crate::services::discord::mailbox_snapshot(&shared, channel).await;
                assert!(snapshot.pending_user_dispatch.is_none());
                assert_eq!(snapshot.intervention_queue.len(), 1);
            })
        }))
    });
    let reached = after_cas.clone();
    recovery::AFTER_CAS.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            Box::pin(async move {
                reached.store(true, Ordering::SeqCst);
            })
        }))
    });
    case.pass();
    assert!(
        ATTACHES.with(|count| count.get() > 0),
        "actual restart source attach attempted"
    );
    let HostedRecord::Known(retired) = case.fx.record() else {
        panic!("retired N1")
    };
    let HostedRecord::Known(original) = old else {
        unreachable!()
    };
    assert_eq!(retired.state, HostedState::Retired);
    assert!(
        after_cas.load(Ordering::SeqCst),
        "the production recovery CAS completed"
    );
    assert_eq!(retired.execution_nonce, case.nonce);
    assert_eq!(
        retired.expected, original.expected,
        "RootReplaced never restamps expected"
    );
    assert_eq!(case.cleanups(), 1);
    assert!(!case.hold_path().exists());
    assert_eq!(case.effects(), before, "recovery has no pane effects");
    let taken = case.fx.rt.block_on(async {
        use crate::services::discord::turn_presence::activity::{Activity, activity_now};
        let observed = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let observed = activity_now(&case.shared, &provider, channel).await;
                if observed.reason != "catching_up" {
                    break observed;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("Retired activity did not finish catching_up within 15 seconds");
        assert_eq!(
            observed.activity,
            Activity::Idle,
            "Retired must pass existing owner and absence checks: reason={}",
            observed.reason
        );
        assert_eq!(observed.reason, "no_session");
        let taken = tokio::time::timeout(
            Duration::from_secs(15),
            crate::services::discord::mailbox_take_next_automatic_intervention(
                &case.shared,
                &provider,
                channel,
            ),
        )
        .await
        .unwrap();
        assert!(taken.persistence_error.is_none());
        assert!(!taken.has_more);
        assert_eq!(
            taken.intervention.as_ref().map(|item| item.message_id),
            Some(queued.message_id)
        );
        assert!(
            taken.dispatch_lease.is_some(),
            "actual actor take reserves the dequeued input"
        );
        let snapshot = crate::services::discord::mailbox_snapshot(&case.shared, channel).await;
        assert_eq!(snapshot.pending_user_dispatch, Some(queued.message_id));
        assert!(snapshot.intervention_queue.is_empty());
        taken
    });
    assert!(
        intake.trace.calls() > 0,
        "the real absence inventory gate ran"
    );
    let (on_disk, _) = crate::services::turn_orchestrator::load_channel_pending_queue_for_tests(
        &provider,
        &case.shared.token_hash,
        channel,
    );
    assert!(
        on_disk.is_empty(),
        "the dequeued input is absent from the durable queue"
    );
    let dequeued = taken.intervention.as_ref().unwrap();
    assert_eq!(dequeued.text, queued.text);
    let (launcher, started) = fresh_turn(&case, &dequeued.text);
    let HostedRecord::Known(next) = case.fx.record() else {
        panic!("Bound N2")
    };
    assert_eq!(next.state, HostedState::Bound);
    assert_ne!(next.execution_nonce, case.nonce);
    assert_eq!(next.owner, case.fx.owner);
    assert_eq!(next.source_ref.execution_nonce, next.execution_nonce);
    assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
    let endpoint = crate::config::session_hosts::herdr_endpoint(CHANNEL).unwrap();
    let location = next.location.unwrap();
    assert_eq!(location.endpoint_config_key, endpoint.key);
    assert_eq!(Path::new(&location.socket_addr), endpoint.socket_path);
    assert_eq!(location.named_session, endpoint.herdr_session);
    let source =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(case.fx.logical())
            .unwrap();
    assert_eq!(source.session_id.as_deref(), Some(started.session.as_str()));
    assert_eq!(Path::new(&source.output_path), started.path);
    let exact = crate::services::tui_o::shadow::binding_reader::source_id_for(
        &started.session,
        &started.path,
    )
    .unwrap();
    assert!(crate::services::tui_prompt_dedupe::binding_events::binding_events_since(CHANNEL, 0)
        .unwrap().iter().any(|event| {
            use crate::services::tui_prompt_dedupe::binding_events::BindingTarget;
            event.execution_nonce.as_deref() == Some(next.execution_nonce.as_str())
                && matches!(&event.new, BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } if source == &exact)
        }), "Bound N2 published its exact physical native source under its own nonce");
    assert_eq!(
        case.fx.rig.sends().len(),
        4,
        "N2 takes one paste and one Enter"
    );
    assert_eq!(
        case.fx.rig.sends()[2]["text"],
        format!("\u{1b}[200~{}\u{1b}[201~", dequeued.text)
    );
    assert_eq!(case.fx.rig.sends()[3]["keys"], json!(["enter"]));
}

#[derive(Clone, Copy)]
enum Change {
    ProviderAlive,
    Nonce,
}

fn refuses_change(change: Change, tag: &str) {
    let case = Case::launched(tag);
    let before = case.effects();
    let old = case.fx.record();
    let reached = Arc::new(AtomicBool::new(false));
    let after_cas = Arc::new(AtomicBool::new(false));
    let (stage_tx, stage_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
    let probe_shared = case.shared.clone();
    let target = case.target();
    recovery::BEFORE_CAS.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            Box::pin(async move {
                stage_tx.send(()).unwrap();
                assert!(
                    probe_shared
                        .session_transition_locks
                        .lock(ChannelId::new(CHANNEL))
                        .try_lock_owned()
                        .is_err(),
                    "recovery holds the common session transition before CAS"
                );
                assert!(
                    matches!(
                        target.termination_fence(),
                        Err(crate::services::session_host::HerdrGateRefusal::MutationBusy)
                    ),
                    "recovery holds the captured N1 mutation fence before CAS"
                );
                tokio::time::timeout(Duration::from_secs(5), resume_rx)
                    .await
                    .unwrap()
                    .unwrap();
            })
        }))
    });
    let after = after_cas.clone();
    recovery::AFTER_CAS.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            Box::pin(async move {
                after.store(true, Ordering::SeqCst);
            })
        }))
    });
    let rig = &case.fx.rig;
    let pool = case.fx.pool.clone();
    let key = super::super::session_key(&case.fx.owner);
    let runtime = case.fx.rt.handle().clone();
    let HostedRecord::Known(mut changed) = old.clone() else {
        unreachable!()
    };
    let mutation_reached = reached.clone();
    let changed = std::thread::scope(|scope| {
        let mutation = scope.spawn(move || {
            stage_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("strict first proof reached the fenced production stage");
            mutation_reached.store(true, Ordering::SeqCst);
            match change {
                Change::ProviderAlive => rig.exists(PROVIDER, true),
                Change::Nonce => {
                    changed.execution_nonce = "rr-concurrent-n2".into();
                    changed.source_ref.execution_nonce = changed.execution_nonce.clone();
                    changed.expected.as_mut().unwrap().binding_nonce =
                        changed.execution_nonce.clone();
                    runtime.block_on(async {
                        canonical_fixture::set_raw(
                            &pool,
                            &key,
                            Some(serde_json::to_value(&changed).unwrap()),
                        )
                        .await;
                    });
                }
            }
            let _ = resume_tx.send(());
            changed
        });
        case.pass();
        mutation.join().unwrap()
    });
    assert!(reached.load(Ordering::SeqCst));
    if matches!(change, Change::Nonce) {
        assert_eq!(case.fx.record(), HostedRecord::Known(changed));
    } else {
        assert_eq!(
            case.fx.record(),
            old,
            "the failed final proof must leave N1 Bound"
        );
    }
    assert!(
        !after_cas.load(Ordering::SeqCst),
        "a rejected final proof must not reach successful CAS"
    );
    assert_eq!(case.cleanups(), 0);
    assert!(case.hold_path().exists());
    assert_eq!(case.effects(), before);
}

#[test]
fn rr_provider_alive_after_first_proof_holds_without_cleanup_pg() {
    refuses_change(Change::ProviderAlive, "rr-provider-alive");
}
#[test]
fn rr_nonce_replacement_before_cas_preserves_n2_and_old_hold_pg() {
    refuses_change(Change::Nonce, "rr-nonce-race");
}
#[path = "root_replaced_recovery_tests/clear_tests.rs"]
mod clear_tests;
#[path = "root_replaced_recovery_tests/policy_tests.rs"]
mod policy_tests;
#[path = "root_replaced_recovery_tests/wake_tests.rs"]
mod wake_tests;

#[test]
fn rr_missing_pane_requires_a_prior_root_replaced_candidate_pg() {
    std::thread::spawn(|| {
        let case = Case::launched("rr-initial-missing");
        let HostedRecord::Known(mut retired) = case.fx.record() else {
            panic!("the original execution is Bound");
        };
        retired.state = HostedState::Retired;
        let effects = case.effects();
        case.fx.rig.show_panes(&[]);
        case.pass();
        assert!(ATTACHES.with(|count| count.get() > 0));
        assert_eq!(
            case.fx.record(),
            HostedRecord::Known(retired),
            "a complete Missing read retires the exact execution without root recovery"
        );
        assert_eq!(case.cleanups(), 0);
        assert!(!case.hold_path().exists());
        assert_eq!(case.effects(), effects);
    })
    .join()
    .unwrap();
    std::thread::spawn(|| {
        let case = Case::launched("rr-cached-root-missing");
        case.fx.rig.exists(PROVIDER, true);
        case.pass();
        assert_eq!(case.fx.row(), Some(HostedState::Bound));
        assert!(ATTACHES.with(|count| count.get() > 0));
        let attached = ATTACHES.with(std::cell::Cell::get);
        case.fx.rig.exists(PROVIDER, false);
        case.fx.rig.show_panes(&[]);
        let effects = case.effects();
        case.pass();
        assert_eq!(
            case.fx.row(),
            Some(HostedState::Retired),
            "cached RootReplaced can converge after pane disappearance"
        );
        assert_eq!(ATTACHES.with(std::cell::Cell::get), attached);
        assert_eq!(case.cleanups(), 1);
        assert!(!case.hold_path().exists());
        assert_eq!(case.effects(), effects);
    })
    .join()
    .unwrap();
}
