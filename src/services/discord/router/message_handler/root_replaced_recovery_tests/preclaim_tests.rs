use super::*;
use crate::services::discord::queue_io::cancel_backstop_test_support as wakes;
use crate::services::discord::queue_io::input_owner::drive::{Front, Handoff};
use crate::services::discord::queue_io::input_owner::ingress;
use crate::services::discord::queue_io::input_owner::origin::InputOrigin;

use crate::services::discord::router::message_handler::provider_dispatch::owner_input as owner;
use crate::services::discord::router::message_handler::start_idle_for_test;
use crate::services::herdr_launch::policy::{PermitFuture, UserDefaultCreateRequest};
use std::cell::RefCell;
use std::rc::Rc;
use tower::ServiceExt;

struct PolicyLauncher {
    io: Arc<Launcher>,
    policy: Arc<dyn HerdrLaunchHost>,
    source: Arc<dyn PeerSource>,
}

impl HerdrLaunchHost for PolicyLauncher {
    fn create_permit<'a>(&'a self, endpoint: &'a HerdrLaunchEndpoint) -> PermitFuture<'a> {
        self.policy.create_permit(endpoint)
    }
    fn current_witness(&self, endpoint: &HerdrLaunchEndpoint) -> Result<ServerWitness, String> {
        self.policy.current_witness(endpoint)
    }
    fn grants(&self) -> &dyn LaunchGrantStore {
        self.policy.grants()
    }
    fn remember_grant(
        &self,
        grant: crate::services::session_host::policy::permit::LaunchAdmissionGrant,
    ) {
        self.policy.remember_grant(grant);
    }
    fn create_user_default(&self, request: &UserDefaultCreateRequest) -> HerdrCreateOutcome {
        if let Err(error) = request
            .permit
            .fence_for_test(&request.endpoint, self.source.as_ref())
        {
            return HerdrCreateOutcome::NotSent(format!("{error:?}"));
        }
        self.io.create_user_default(request)
    }
    fn launch_evidence(&self, probe: &EvidenceProbe) -> Result<ExpectedExecution, EvidenceGap> {
        self.io.launch_evidence(probe)
    }
}

struct ClaimedPorts<'a> {
    inner: Ports<'a>,
    host: Arc<dyn HerdrLaunchHost>,
}

impl HerdrTurnPorts for ClaimedPorts<'_> {
    fn child(
        &self,
        turn: &crate::services::claude::herdr_turn::HerdrTurn<'_>,
        nonce: &str,
    ) -> Result<
        Option<std::sync::Arc<dyn crate::services::claude::herdr_turn::ChildExecution>>,
        String,
    > {
        crate::services::claude::herdr_turn::child::of(turn, nonce)
    }

    fn owner_port(&self) -> crate::services::herdr_launch::OwnerPort {
        crate::services::discord::HERDR_OWNER_PORT
    }
    fn launch_host(&self) -> Option<Arc<dyn HerdrLaunchHost>> {
        Some(self.host.clone())
    }
    fn hook_events(&self) -> tokio::sync::broadcast::Receiver<HookEvent> {
        self.inner.hook_events()
    }
    fn attach(&self, request: &AttachRequest<'_>) -> Result<bool, String> {
        self.inner.attach(request)
    }
    fn confirm_bound(
        &self,
        expected: &HostedOwner,
        record: &HostedExecution,
        target: crate::services::claude::herdr_turn::Confirmed<'_>,
    ) -> Result<(), String> {
        self.inner.confirm_bound(expected, record, target)
    }
    fn auth_overlay(&self, logical: &str) -> Result<ProviderAuthOverlay, String> {
        self.inner.auth_overlay(logical)
    }
}

fn claimed_turn(
    case: &Case,
    text: &str,
    force_fresh: bool,
    launch: crate::services::claude_tui::owner_input::LaunchHook,
    source: Option<Arc<dyn PeerSource>>,
) -> usize {
    let fx = &case.fx;
    let endpoint = crate::config::session_hosts::herdr_endpoint(CHANNEL).unwrap();
    let endpoint = HerdrLaunchEndpoint {
        execution_node: endpoint.execution_node,
        config_key: endpoint.key,
        socket_addr: endpoint.socket_path.display().to_string(),
        herdr_session: endpoint.herdr_session,
    };
    let _registry = source.is_none().then(|| fx.rig.registry_on_this_thread());
    let launcher = Arc::new(Launcher::default());
    let host: Arc<dyn HerdrLaunchHost> = match source {
        Some(source) => Arc::new(PolicyLauncher {
            io: launcher.clone(),
            policy: herdr_turn::boot_launch_host().unwrap(),
            source,
        }),
        None => launcher.clone(),
    };
    let ports = ClaimedPorts {
        inner: fx.ports(&launcher),
        host,
    };
    let row = fx.record();
    let app = crate::services::claude_tui::hook_server::hook_receiver_router_with_state(
        fx.ingress.state.clone(),
    );
    let (rig, finished, started) = (&fx.rig, &fx.finished, &fx.started);
    let (cwd, home) = (fx.cwd.path().to_path_buf(), fx.home());
    let log_root = crate::services::tui_prompt_dedupe::binding_events::test_root();
    let text = text.to_string();
    let _admission = open_admission();
    fx.finished.store(false, Ordering::SeqCst);
    let provider = std::thread::scope(|scope| {
        let launcher = launcher.clone();
        let prompt = text.clone();
        let player = scope.spawn(move || {
            crate::services::tui_prompt_dedupe::binding_events::set_test_root(log_root.as_deref());
            if !wait_for(finished, "the claimed launch evidence", || {
                !launcher.nonces.lock().unwrap().is_empty()
            }) {
                return;
            }
            let nonce = launcher.nonces.lock().unwrap()[0].clone();
            let context = context_of(&nonce);
            rig.exists(SHELL, true);
            rig.exists(PROVIDER, true);
            rig.foreground(&[PROVIDER]);
            rig.run_provider(&context, false);
            let launched = crate::services::tui_prompt_dedupe::binding_context::execution_context(
                "claude", &nonce,
            )
            .unwrap();
            let session = launched.expected_native_session_id.unwrap();
            let transcript = crate::services::claude_tui::transcript_tail::claude_transcript_path(
                &cwd,
                &session,
                home.as_deref(),
            )
            .unwrap();
            let envelope = HookBindingEnvelope::capture_from_env("claude", |name| {
                (name == "AGENTDESK_BINDING_CONTEXT").then(|| context.clone().into_os_string())
            })
            .encode()
            .unwrap();
            let payload = json!({"session_id":session,"source":"startup",
                "transcript_path":transcript});
            use crate::services::claude_tui::hook_server::relay_receipts as relay;
            let published = chrono::Utc::now();
            let request = axum::http::Request::post(format!(
                "/hooks/claude/SessionStart?session_id={session}"
            ))
            .header(
                relay::RELAY_REQUEST_ID_HEADER,
                uuid::Uuid::new_v4().to_string(),
            )
            .header(relay::RELAY_PUBLISHED_AT_HEADER, published.to_rfc3339())
            .header(
                relay::RELAY_DEADLINE_HEADER,
                (published + chrono::Duration::minutes(5)).to_rfc3339(),
            )
            .header(
                relay::RELAY_RESPOND_BY_HEADER,
                (published + chrono::Duration::minutes(4)).to_rfc3339(),
            )
            .header("content-type", "application/json")
            .header(
                crate::services::tui_prompt_dedupe::binding_context::BINDING_HEADER,
                envelope,
            )
            .body(axum::body::Body::from(payload.to_string()))
            .unwrap();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            started.store(true, Ordering::SeqCst);
            let response = runtime.block_on(app.oneshot(request)).unwrap();
            assert_eq!(response.status(), 202);
            if wait_for(finished, "the claimed prompt", || rig.sends().len() == 4) {
                append(
                    &transcript,
                    &[
                        json!({"type":"user","sessionId":session,
                            "message":{"role":"user","content":prompt}}),
                        json!({"type":"assistant","sessionId":session,
                            "message":{"role":"assistant","stop_reason":"end_turn",
                            "content":[{"type":"text","text":"recovered answer"}]}}),
                        json!({"type":"system","subtype":"turn_duration","sessionId":session}),
                    ],
                );
            }
        });
        let _launch = crate::services::claude_tui::owner_input::install_launch(launch);
        let (sender, receiver) = std::sync::mpsc::channel();
        let result = herdr_turn::dispatch::execute(
            HerdrTurn {
                pool: &fx.pool,
                owner: fx.owner.clone(),
                channel_id: CHANNEL,
                endpoint,
                row: Some(&row),
                prompt: &text,
                working_dir: fx.cwd.path().to_str().unwrap(),
                session_id: None,
                force_fresh,
                system_prompt: None,
                model: None,
                effort: None,
                fast_mode: None,
                hook_endpoint: Some("http://127.0.0.1:1".into()),
                cancel: Some(Arc::new(CancelToken::new())),
            },
            &ports,
            sender,
        );
        fx.finished.store(true, Ordering::SeqCst);
        let _: Vec<_> = receiver.try_iter().collect();
        player.join().unwrap();
        result
    });
    assert_eq!(provider, Ok(()));
    assert_eq!(ports.inner.attaches.lock().unwrap().len(), 1);
    assert_eq!(fx.rig.sends().len(), 4, "one prompt paste and one Enter");
    assert_eq!(
        fx.rig.sends()[2]["text"],
        format!("\u{1b}[200~{text}\u{1b}[201~")
    );
    launcher.creates.load(Ordering::SeqCst)
}

struct WakeCapture(ChannelId);

impl WakeCapture {
    fn install(channel: ChannelId) -> Self {
        assert!(wakes::set_owner_wake_for_tests(channel, Some(Arc::new(|| {}))).is_none());
        Self(channel)
    }
}

impl Drop for WakeCapture {
    fn drop(&mut self) {
        wakes::set_owner_wake_for_tests(self.0, None);
    }
}

fn owner_input<T: 'static>(
    fixture: T,
    expired_input: bool,
    case_of: fn(&T) -> &Case,
    source: Option<Arc<dyn PeerSource>>,
) -> T {
    let case = case_of(&fixture);
    let (runtime, shared) = (case.fx.rt.handle().clone(), case.shared.clone());
    let key = session_key(&case.fx.owner);
    let cwd = case.fx.cwd.path().display().to_string();
    let logical = case.fx.logical().to_owned();
    let effects_before = case.effects();
    let channel = ChannelId::new(CHANNEL);
    let _wake = WakeCapture::install(channel);
    let wakes_before = wakes::owner_wakes(channel);
    let fixture = Rc::new(RefCell::new(Some(fixture)));
    let queued = queued_input();
    let original = ingress::original(&ProviderKind::Claude, channel, None, &queued).unwrap();
    let (expected, ticket) = (original.item.clone(), original.ticket.clone());
    let observed = fixture.clone();
    let creates = Arc::new(AtomicUsize::new(0));
    let seen_creates = creates.clone();
    let callback_expected = expected.clone();
    let callback_ticket = ticket.clone();
    let expired = Rc::new(std::cell::Cell::new(false));
    let force_fresh = expired.clone();
    let _launch = owner::install_root_recovery_launch(
        channel,
        Box::new(move |claim, text| {
            tokio::task::block_in_place(|| {
                assert_eq!(claim.front().0.as_deref(), Some(callback_ticket.as_str()));
                assert_eq!(claim.front().1.message_id, callback_expected.message_id);
                assert_eq!(text, callback_expected.text);
                let owned = observed.borrow();
                let case = case_of(owned.as_ref().unwrap());
                let prelaunch_state = case.fx.row();
                assert_eq!(
                    case.effects(),
                    effects_before,
                    "preclaim recovery writes or closes no old pane"
                );
                let launch = owner::claimed_root_recovery_launch(claim, text, InputOrigin::Discord);
                let count = claimed_turn(case, text, force_fresh.get(), launch, source);
                assert_eq!(
                    prelaunch_state,
                    Some(HostedState::Retired),
                    "the real idle path recovered before claiming and launching the same Q"
                );
                seen_creates.store(count, Ordering::SeqCst);
                Ok(())
            })
        }),
    );
    runtime.block_on(ingress::ADOPTS.scope(true, async {
        let (_, _http) =
            crate::services::discord::shared_state::test_rest::recording_mock(900, CHANNEL).await;
        shared
            .http
            .cached_bot_token
            .set("root-preclaim-test".into())
            .unwrap();
        let mailbox = shared.mailbox(channel);
        assert_eq!(
            ingress::adopt(&shared, &ProviderKind::Claude, channel).await,
            Ok(true)
        );
        let outcome = ingress::enqueue(&shared, &ProviderKind::Claude, channel, &queued)
            .await
            .unwrap();
        assert!(outcome.enqueued, "{outcome:?}");
        assert!(outcome.persistence_error.is_none());
        assert_eq!(wakes::owner_wakes(channel), wakes_before + 1);
        if expired_input {
            let transition = shared
                .session_transition_locks
                .acquire(channel)
                .await
                .unwrap();
            let (mut session, mut memento, mut reason) = (None, true, "resume");
            use crate::services::discord::previous_provider_session::{
                ExpiryTarget, expire_before_resume,
            };
            expired.set(
                expire_before_resume(
                    &shared,
                    &ProviderKind::Claude,
                    channel,
                    ExpiryTarget {
                        mode: crate::services::turn_host::ExecutionMode::Interactive,
                        cwd: &cwd,
                        key: Some(&key),
                        logical: Some(&logical),
                        transition: &transition,
                        current: None,
                        queued: None,
                    },
                    (&mut session, &mut memento, &mut reason),
                )
                .await
                .unwrap(),
            );
            assert!(expired.get() && session.is_none());
        }
        let front = mailbox
            .v2_request(|slot| {
                let owner = slot.as_mut().ok_or("owner not installed")?;
                let front = owner.front().ok_or("original absent")?;
                owner.grant_front(&front)?;
                Ok(front)
            })
            .await
            .unwrap();
        let at = shared.clone();
        let idle: Handoff = Arc::new(move |front| start_idle_for_test(at.clone(), channel, front));
        let drive = owner::owner_drive(
            (
                mailbox.clone(),
                Some(shared.pg_pool.as_ref().unwrap().clone()),
            ),
            (ProviderKind::Claude, CHANNEL),
            idle,
            Some(shared.clone()),
        );
        let wake_count = wakes::owner_wakes(channel);
        assert_eq!((drive.handoff)(front).await, Ok(()));
        assert_eq!(creates.load(Ordering::SeqCst), 1);
        assert_eq!(
            wakes::owner_wakes(channel),
            wake_count,
            "no recovery wake is needed"
        );
        let state = mailbox
            .v2_request(|slot| slot.as_ref().ok_or("owner absent")?.json())
            .await
            .unwrap();
        assert_eq!(state["items"], json!([]));
        assert!(state["head_injection"].is_null());
        let held = state["retained_inputs"].as_array().unwrap();
        assert_eq!(held.len(), 1, "{state}");
        assert_eq!(held[0]["disposition"], "native_held", "{state}");
        assert_eq!(
            held[0]["input"]["identity"]["primary"], expected.message_id,
            "the channel owner alone keeps the submitted input"
        );
    }));
    drop(_launch);
    Rc::try_unwrap(fixture).ok().unwrap().into_inner().unwrap()
}

#[test]
fn rr_preclaim_first_ingress_before_reader_recovers_and_submits_the_same_q_pg() {
    let case = PolicyCase::new("rr-preclaim-race");
    assert!(case.evidence().startup.is_none());
    assert_eq!(ATTACHES.with(std::cell::Cell::get), 0);
    let runtime = case.case.fx.rt.handle().clone();
    let _entered = runtime.enter();
    let channel = ChannelId::new(CHANNEL);
    let mailbox = case.case.shared.mailbox(channel);
    let original =
        ingress::original(&ProviderKind::Claude, channel, None, &queued_input()).unwrap();
    let expected_ticket = original.ticket.as_str().to_string();
    let expected = original.item;
    let policy = herdr_endpoints().launch_host().unwrap();
    let endpoint = case.endpoint.clone();
    let nonce = case.case.nonce.clone();
    let before_cas_runs = Arc::new(AtomicUsize::new(0));
    let observed_cas = before_cas_runs.clone();
    recovery::BEFORE_CAS.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            Box::pin(async move {
                observed_cas.fetch_add(1, Ordering::SeqCst);
                assert!(
                    policy
                        .mutation_evidence_for_test(&endpoint, &nonce)
                        .unwrap()
                        .startup
                        .is_some(),
                    "the preclaim producer made startup proof before retirement or the fresh create"
                );
                let (front, claimed, claim_number): (Front, bool, u64) = mailbox
                    .v2_request(|slot| {
                        let owner = slot.as_ref().ok_or("owner absent at recovery CAS")?;
                        let front = owner.front().ok_or("original absent at recovery CAS")?;
                        let claimed = owner.claimed(front.1.message_id, &front);
                        Ok((front, claimed, owner.claim_number()))
                    })
                    .await
                    .unwrap();
                assert_eq!(front.0.as_deref(), Some(expected_ticket.as_str()));
                assert_eq!(front.1.message_id, expected.message_id);
                assert_eq!(front.1.author_id, expected.author_id);
                assert_eq!(front.1.queued_generation, expected.queued_generation);
                assert_eq!(front.1.source_message_ids, expected.source_message_ids);
                assert_eq!(front.1.text, expected.text);
                assert!(
                    !claimed,
                    "root recovery completes before the owner turn claim"
                );
                assert_eq!(
                    claim_number, 0,
                    "root recovery completes before the owner turn claim"
                );
            })
        }));
    });
    let source: Arc<dyn PeerSource> = case.source.clone();
    let case = owner_input(case, false, |case| &case.case, Some(source));
    assert_eq!(
        before_cas_runs.load(Ordering::SeqCst),
        1,
        "the live owner recovery checked actor custody at BEFORE_CAS exactly once"
    );
    assert_eq!(case.case.cleanups(), 1);
    assert!(case.evidence().startup.is_some());
    assert_eq!(
        case.evidence()
            .grant
            .map(|grant| grant.encode_for_test().unwrap()),
        case.original_grant
    );
    let HostedRecord::Known(record) = case.case.fx.record() else {
        unreachable!()
    };
    assert_eq!(record.state, HostedState::Bound);
    assert_ne!(record.execution_nonce, case.case.nonce);
}

#[test]
fn expired_thirty_day_binding_on_replaced_server_delivers_first_input_once_pg() {
    use crate::services::discord::recovery_engine::herdr_server_replaced::canonical_row;
    use crate::services::session_host::autostart::{Environment, spawn};
    let fixture = PolicyCase::new("rr-expired");
    let case = &fixture.case;
    let fx = &case.fx;
    let runtime = fx.rt.handle().clone();
    let _entered = runtime.enter();
    let _context = spawn::scoped_context(
        fx.rig.socket(),
        spawn::Context {
            env: Environment {
                home: None,
                path: None,
                excluded: vec![],
            },
            local_node: Some(NODE.into()),
            records: None,
            grace_rounds: 0,
            lock_wait: Duration::ZERO,
            ready_wait: Duration::ZERO,
            supported: false,
        },
    );
    let provider = ProviderKind::Claude;
    let row = runtime
        .block_on(canonical_row(
            &fx.pool,
            TOKEN,
            &provider,
            ChannelId::new(CHANNEL),
        ))
        .unwrap();
    assert!(recovery::result_for_test(&row).is_none());
    assert!(fixture.evidence().startup.is_none());
    let old = &case.original;
    std::fs::File::open(&old.path)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(30 * 86400))
        .unwrap();
    assert_eq!(
        runtime
            .block_on(
                sqlx::query(
                    "UPDATE sessions
                     SET cwd = $2,
                         claude_session_id = $3,
                         raw_provider_session_id = $3,
                         claude_session_id_recorded_at = CASE
                           WHEN claude_session_id IS DISTINCT FROM $3 THEN NOW()
                           ELSE COALESCE(claude_session_id_recorded_at, NOW())
                         END
                     WHERE id = $1",
                )
                .bind(row.session_id())
                .bind(fx.cwd.path().to_str().unwrap())
                .bind(&old.session)
                .execute(&fx.pool),
            )
            .unwrap()
            .rows_affected(),
        1
    );
    let source = fixture.source.clone();
    let fixture = owner_input(fixture, true, |fixture| &fixture.case, Some(source));
    let case = &fixture.case;
    let HostedRecord::Known(next) = case.fx.record() else {
        panic!("missing successor")
    };
    assert_eq!(next.state, HostedState::Bound);
    assert_ne!(next.execution_nonce, case.nonce);
    let launched = crate::services::tui_prompt_dedupe::binding_context::execution_context(
        "claude",
        &next.execution_nonce,
    )
    .unwrap();
    assert_eq!(launched.launch_mode, "fresh");
    assert_ne!(
        launched.expected_native_session_id.unwrap(),
        case.original.session
    );
    assert!(case.original.path.exists());
}
