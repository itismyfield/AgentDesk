//! The automatic end of a never-started Pending execution, asked by the front that waited a due
//! on it: one close, no turn settled, the original and its claim kept for the turn that follows.
use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    ExpectedExecution, HostedExecution, HostedOwner, HostedRecord,
};
use crate::services::claude::herdr_turn::{self, AttachRequest, HerdrTurn, HerdrTurnPorts};
use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
use crate::services::discord::queue_io::input_owner::drive::{Front, FrontClaim, claim_turn};
use crate::services::discord::queue_io::input_owner::pending_recovery::recover;
use crate::services::discord::router::message_handler::{
    OwnerTurn, install_root_recovery_launch, start_idle_for_test,
};
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use crate::services::herdr_launch::{
    EvidenceProbe, HerdrCreateOutcome, HerdrLaunchEndpoint, HerdrLaunchHost, OwnerPort,
};
use crate::services::provider::ProviderKind;
use crate::services::session_host::{EvidenceGap, ServerWitness, execution_closing};
use crate::services::tui_prompt_dedupe::{binding_context, binding_events as events};
use crate::services::turn_orchestrator::{
    PendingQueueItem, RetryWaitCause, assert_original_and_ticket_kept, v2_queue,
};
use futures::FutureExt;
use herdr::HostedState::{Pending, Retired};
use poise::serenity_prelude::ChannelId;
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

const SESSION: &str = "4d8f6f0e-6a53-4f0b-9c55-1d2f3a4b5c6d";

fn channel() -> ChannelId {
    ChannelId::new(CHANNEL)
}

/// Runs `body` in test `name`'s child process, on a node storing `stored` whose channel holds one
/// original that waited its first due on the rig's execution and is claimed again.
fn with_waited(
    name: &str,
    stored: Stored,
    body: impl AsyncFnOnce(&herdr::P11TerminationRig, &Node, &FrontClaim),
) {
    let path = format!("never_started_tests::{name}");
    with_node(&path, stored, async move |rig, node| {
        waited(node).await;
        let claim = claim(node).await;
        body(rig, node, &claim).await;
    });
}

/// The owner's front, granted as the drive grants it before a start.
async fn grant(node: &Node) -> Front {
    let mailbox = node.shared.mailbox(channel());
    let granted = mailbox.v2_request(|slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        let front = owner.front().ok_or("no front")?;
        owner.grant_front(&front).map(|_| front)
    });
    granted.await.unwrap()
}

async fn claim(node: &Node) -> FrontClaim {
    let (front, mailbox) = (grant(node).await, node.shared.mailbox(channel()));
    let claimed = claim_turn(&mailbox, front.1.message_id, &front).await;
    claimed.unwrap().expect("the granted front is claimed")
}

/// One original of `node`'s channel whose wait on the rig's execution consumed its first due; the
/// launch context names the session a logged start would carry.
async fn waited(node: &Node) {
    let context = binding_context::BindingContext {
        schema: 1,
        provider: "claude".into(),
        created_at: chrono::Utc::now(),
        execution_nonce: herdr::EXECUTION.into(),
        tmux_session: node.key.rsplit_once(':').unwrap().1.into(),
        channel_id: Some(CHANNEL),
        owner_runtime_root: "/root".into(),
        host: None,
        expected_native_session_id: Some(SESSION.into()),
        launch_mode: "fresh".into(),
        provider_root: None,
        first_prompt_digest: None,
        source_policy: None,
        resume_start: None,
    };
    let own = binding_context::context_path("claude", herdr::EXECUTION).unwrap();
    std::fs::create_dir_all(own.parent().unwrap()).unwrap();
    std::fs::write(&own, serde_json::to_vec(&context).unwrap()).unwrap();
    queue_original(node).await;
    consume_wait(
        node,
        RetryWaitCause::PendingUnstarted {
            nonce: herdr::EXECUTION.into(),
        },
        30_000,
    )
    .await;
}

async fn queue_original(node: &Node) {
    let mailbox = node.shared.mailbox(channel());
    let provider = ProviderKind::Claude;
    let persistence =
        crate::services::discord::queue_persistence_context(&node.shared, &provider, channel());
    let (path, namespace) = v2_queue(&persistence, channel()).unwrap();
    mailbox.v2_adopt(path, namespace).await.unwrap();
    let original: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
        "message_id":71,"channel_id":CHANNEL,"source_message_ids":[71],
        "queued_generation":1,"text":"original input"}))
    .unwrap();
    let _ = admit(&mailbox, &original, AdmissionTicket::new()).await;
}

async fn consume_wait(node: &Node, cause: RetryWaitCause, delay: u64) {
    let first = claim(node).await;
    consume_claimed_wait(node, first, cause, delay).await;
}

async fn consume_claimed_wait(node: &Node, first: FrontClaim, cause: RetryWaitCause, delay: u64) {
    let mailbox = node.shared.mailbox(channel());
    let entered = mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        owner.enter_retry_wait_claimed((first.front(), first.number()), cause, 0)?;
        owner.tick(delay)
    });
    entered.await.unwrap();
}

#[derive(Default)]
struct UnprovenLaunch(
    AtomicUsize,
    crate::services::herdr_launch::policy::fixture::Grants,
);

impl HerdrLaunchHost for UnprovenLaunch {
    fn create_permit<'a>(
        &'a self,
        endpoint: &'a HerdrLaunchEndpoint,
    ) -> crate::services::herdr_launch::policy::PermitFuture<'a> {
        crate::services::herdr_launch::policy::fixture::permit(endpoint, 1)
    }
    fn current_witness(&self, endpoint: &HerdrLaunchEndpoint) -> Result<ServerWitness, String> {
        Ok(crate::services::herdr_launch::policy::fixture::witness(
            endpoint, 1,
        ))
    }
    fn grants(&self) -> &dyn crate::services::herdr_launch::policy::LaunchGrantStore {
        &self.1
    }

    fn create_user_default(
        &self,
        _: &crate::services::herdr_launch::policy::UserDefaultCreateRequest,
    ) -> HerdrCreateOutcome {
        self.0.fetch_add(1, Ordering::SeqCst);
        HerdrCreateOutcome::Created {
            pane_id: PANE.into(),
        }
    }

    fn launch_evidence(&self, _: &EvidenceProbe) -> Result<ExpectedExecution, EvidenceGap> {
        Err(EvidenceGap::NoneYet)
    }
}

struct LaunchPorts(Arc<UnprovenLaunch>);

impl HerdrTurnPorts for LaunchPorts {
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

    fn launch_host(&self) -> Option<Arc<dyn HerdrLaunchHost>> {
        Some(self.0.clone())
    }

    fn hook_events(
        &self,
    ) -> tokio::sync::broadcast::Receiver<crate::services::claude_tui::hook_server::HookEvent> {
        tokio::sync::broadcast::channel(1).1
    }

    fn attach(&self, _: &AttachRequest<'_>) -> Result<bool, String> {
        panic!("attachment requires SessionStart")
    }

    fn confirm_bound(
        &self,
        _: &HostedOwner,
        _: &HostedExecution,
        _: crate::services::claude::herdr_turn::Confirmed<'_>,
    ) -> Result<(), String> {
        panic!("binding requires launch evidence")
    }

    fn auth_overlay(
        &self,
        _: &str,
    ) -> Result<crate::domain::provider_auth_profile::ProviderAuthOverlay, String> {
        Ok(
            crate::domain::provider_auth_profile::ProviderAuthOverlay::default_for(
                ProviderKind::Claude,
            ),
        )
    }

    fn owner_port(&self) -> OwnerPort {
        crate::services::discord::HERDR_OWNER_PORT
    }
}

fn launch_unproven(
    pool: &sqlx::PgPool,
    owner: &HostedOwner,
    host: Arc<UnprovenLaunch>,
    text: &str,
) -> String {
    let configured = crate::config::session_hosts::herdr_endpoint(CHANNEL).unwrap();
    let root = crate::config::runtime_root().unwrap();
    let turn = HerdrTurn {
        pool,
        owner: owner.clone(),
        channel_id: CHANNEL,
        endpoint: HerdrLaunchEndpoint {
            execution_node: configured.execution_node,
            config_key: configured.key,
            socket_addr: configured.socket_path.display().to_string(),
            herdr_session: configured.herdr_session,
        },
        row: None,
        prompt: text,
        working_dir: root.to_str().unwrap(),
        session_id: None,
        force_fresh: true,
        system_prompt: None,
        model: None,
        effort: None,
        fast_mode: None,
        hook_endpoint: Some("http://127.0.0.1:1".into()),
        cancel: None,
    };
    let runtime = tokio::runtime::Handle::current();
    tokio::task::block_in_place(|| {
        herdr_turn::launched_source_for_test(&turn, &runtime, &LaunchPorts(host))
    })
    .err()
    .expect("the launch has no provider evidence")
}

#[test]
fn placed_unproven_pending_recovery_pg() {
    use crate::services::discord::commands::control::clear_channel_session_state;
    use std::os::unix::fs::PermissionsExt;
    let Some((rig, _)) = rig_child("never_started_tests::placed_unproven_pending_recovery_pg")
    else {
        return;
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(rig.thread_installer())
        .build()
        .unwrap();
    enum Name {
        Legacy,
        Current,
        Foreign,
    }
    for (name, clear, live) in [
        (Name::Current, false, false),
        (Name::Current, true, false),
        (Name::Foreign, true, false),
        (Name::Legacy, false, false),
        (Name::Legacy, true, false),
        (Name::Legacy, false, true),
    ] {
        let root = crate::config::TestRuntimeRootGuard::new();
        let bin = root.path().join("claude");
        std::fs::write(&bin, "#!/bin/bash\necho '2.1.0 (Claude Code)'\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _bin = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CLAUDE_PATH",
            &bin,
        );
        let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "CLAUDE_CONFIG_DIR",
            root.path(),
        );
        runtime.block_on(async {
            let before = closes(&rig);
            let node = Node::store(&rig, Stored::Legacy).await;
            let owner = rig.record(&node.shared.token_hash, &node.key).owner;
            let launcher = Arc::new(UnprovenLaunch::default());
            let refused = launch_unproven(&node.pool, &owner, launcher.clone(), "original input");
            let hosted = crate::services::discord::herdr_terminate::load(&node.pool, &node.key)
                .await
                .unwrap();
            let HostedRecord::Known(placed) = hosted.record else {
                panic!("first launch left no hosted execution: {refused}")
            };
            assert_eq!(placed.state, Pending);
            assert_eq!(placed.location.as_ref().unwrap().pane_id, PANE);
            assert_eq!(placed.expected, None);
            let nonce = placed.execution_nonce;
            let cause = RetryWaitCause::from_refusal(&refused);
            assert_eq!(
                cause,
                Some(RetryWaitCause::PendingUnproven {
                    nonce: nonce.clone()
                }),
                "{refused}"
            );
            let cause = cause.unwrap();
            let token = match name {
                Name::Legacy => None,
                Name::Current => Some(nonce.as_str()),
                Name::Foreign => Some("00000000000000000000000000000000"),
            };
            let foreign = matches!(name, Name::Foreign);
            rig.show_placed(&owner.logical_key, &nonce, token, live);
            queue_original(&node).await;
            consume_wait(&node, cause.clone(), 30_000).await;

            if live {
                for delay in [60_000, 120_000, 240_000, 300_000] {
                    consume_wait(&node, cause.clone(), delay).await;
                }
                let first = claim(&node).await;
                recover(&node.shared, channel(), &first).await;
                consume_claimed_wait(&node, first, cause, 300_000).await;
                let second = claim(&node).await;
                recover(&node.shared, channel(), &second).await;
                assert_eq!(kept(&node, &second).await, (true, true));
                assert_eq!(node.row().await, Some((Pending, nonce.clone())));
            } else {
                let (proxy, gateway, _discord) =
                    discord_mock::start(discord_mock::DiscordMockState::new()).await;
                let context = discord_mock::serenity_context(proxy, gateway).await;
                let http = context.http.clone();
                crate::services::discord::ready_gateway_for_test(&node.shared, context);
                if clear {
                    crate::services::discord::host_defer_gate::tests::map_channel(
                        &node.shared,
                        channel(),
                        "act",
                    )
                    .await;
                    let report = clear_channel_session_state(
                        &http,
                        &node.shared,
                        &ProviderKind::Claude,
                        channel(),
                        "!clear",
                    )
                    .await
                    .unwrap();
                    assert_eq!(
                        report.warning().is_some(),
                        foreign,
                        "{:?}",
                        report.warning()
                    );
                    let expected = if foreign { Pending } else { Retired };
                    assert_eq!(node.row().await, Some((expected, nonce.clone())));
                } else {
                    let (pool, successor, key, predecessor) = (
                        node.pool.clone(),
                        launcher.clone(),
                        node.key.clone(),
                        nonce.clone(),
                    );
                    let next = Box::new(move |turn: OwnerTurn, text: &str| {
                        assert_eq!((turn.front().1.message_id, text), (71, "original input"));
                        let runtime = tokio::runtime::Handle::current();
                        let row = tokio::task::block_in_place(|| {
                            runtime.block_on(herdr::row(&pool, &key))
                        });
                        assert_eq!(row, Some((Retired, predecessor)));
                        let refused = launch_unproven(&pool, &owner, successor, text);
                        turn.defer_before_submit("fixture_stop");
                        Err(refused)
                    });
                    let _launch = install_root_recovery_launch(channel(), next);
                    let front = grant(&node).await;
                    let refused = start_idle_for_test(node.shared.clone(), channel(), front)
                        .await
                        .unwrap_err();
                    let (state, successor) = node.row().await.unwrap();
                    assert_eq!(state, Pending);
                    assert_ne!(successor, nonce);
                    assert_eq!(
                        RetryWaitCause::from_refusal(refused.as_str()),
                        Some(RetryWaitCause::PendingUnproven { nonce: successor })
                    );
                }
            }
            assert_eq!(closes(&rig) - before, usize::from(!live && !foreign));
            assert_eq!(
                launcher.0.load(Ordering::SeqCst),
                1 + usize::from(!clear && !live)
            );
            let notices: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM message_outbox WHERE reason_code = 'pending.unproven'",
            )
            .fetch_one(&node.pool)
            .await
            .unwrap();
            assert_eq!(notices, i64::from(live));
            node.finish().await;
        });
    }
}

/// Whether `claim` is still the owner's claim on its kept original and ticket, and whether its
/// retry wait remains.
async fn kept(node: &Node, claim: &FrontClaim) -> (bool, bool) {
    let (front, number, mailbox) = (
        claim.front().clone(),
        claim.number(),
        node.shared.mailbox(channel()),
    );
    let read = mailbox.v2_request(move |slot| {
        let owner = slot.as_ref().ok_or("no owner")?;
        assert_original_and_ticket_kept(owner, &front);
        let current = owner.claim_number() == number && owner.claimed(front.1.message_id, &front);
        Ok((current, owner.snapshot.retry_wait().is_some()))
    });
    read.await.unwrap()
}

async fn state(node: &Node) -> Option<herdr::HostedState> {
    node.row().await.map(|(state, _)| state)
}

#[test]
fn never_started_b_pending_is_closed_once_then_original_delivered_once() {
    let name = "never_started_b_pending_is_closed_once_then_original_delivered_once";
    with_waited(name, Stored::NeverAttached, async |rig, node, claim| {
        recover(&node.shared, channel(), claim).await;
        assert_eq!((closes(rig), state(node).await), (1, Some(Retired)));
        assert!(execution_closing(herdr::EXECUTION), "its nonce stays shut");
        // The same claim still holds the original for its fresh launch; its wait is gone.
        assert_eq!(kept(node, claim).await, (true, false));
        recover(&node.shared, channel(), claim).await;
        assert_eq!(closes(rig), 1, "closed once");
    });
}

/// Logs a start of `SESSION` by the rig's execution on `logical`'s pane, as its hook would.
fn log_start(logical: &str) -> std::path::PathBuf {
    events::set_test_root(crate::config::runtime_root().as_deref());
    let path = events::log_path(CHANNEL).unwrap().unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let (at, session) = (chrono::Utc::now(), SESSION.to_string());
    let event = events::BindingEvent {
        seq: 1,
        channel_id: CHANNEL,
        provider: "claude".into(),
        tmux_session: logical.into(),
        execution_nonce: Some(herdr::EXECUTION.into()),
        old: None,
        new: events::BindingTarget::Pending {
            payload_session_id: session,
            payload_transcript_path: None,
        },
        cause: events::BindingCause::Startup,
        parent_hint: None,
        evidence: events::BindingEvidence {
            hook_event: Some("session_start".into()),
            received_at: at,
        },
        committed_at: at,
    };
    let row = serde_json::to_string(&event).unwrap();
    std::fs::write(&path, format!("{row}\n")).unwrap();
    events::forget_channel_for_tests(CHANNEL);
    path
}

#[test]
fn start_log_racing_after_fence_row_check_is_ordered_by_source_authority() {
    let name = "start_log_racing_after_fence_row_check_is_ordered_by_source_authority";
    with_waited(name, Stored::NeverAttached, async |rig, node, claim| {
        // The start was logged first: the judgment reads it under the authority and shuts nothing.
        let logged = log_start(node.key.rsplit_once(':').unwrap().1);
        recover(&node.shared, channel(), claim).await;
        assert_eq!((closes(rig), state(node).await), (0, Some(Pending)));
        assert!(!execution_closing(herdr::EXECUTION));
        // The judgment came first: the fence is shut before any close, for every later start hook.
        std::fs::remove_file(logged).unwrap();
        events::forget_channel_for_tests(CHANNEL);
        probe_after_fence(Box::new(|| {
            Box::pin(async { assert!(execution_closing(herdr::EXECUTION)) })
        }));
        recover(&node.shared, channel(), claim).await;
        assert_eq!((closes(rig), state(node).await), (1, Some(Retired)));
    });
}

/// A never-started session of core `kind` is ended by that core, once.
fn never_started_on(kind: session_host::HostKind, name: &str) {
    use session_host::session_core_rig_tests::FakeCore;
    with_waited(name, Stored::NeverAttached, async |rig, node, claim| {
        let core = FakeCore::start(kind);
        let mut record = rig.record_as((&node.shared.token_hash, &node.key), Pending, "claude");
        let _hosts = core.take_over_stored(&node.pool, &mut record, &[]).await;
        let live = || core.world().sessions[0].live;
        let logged = log_start(&record.owner.logical_key);
        recover(&node.shared, channel(), claim).await;
        assert_eq!((live(), state(node).await), (true, Some(Pending)));
        std::fs::remove_file(logged).unwrap();
        events::forget_channel_for_tests(CHANNEL);
        for _ in 0..2 {
            recover(&node.shared, channel(), claim).await;
            assert_eq!((live(), state(node).await), (false, Some(Retired)));
        }
        let ends = ["terminal.kill", "session.destroy"];
        let calls = core.world().calls.clone();
        let ended = calls.iter().filter(|call| ends.contains(&call.as_str()));
        assert_eq!((ended.count(), closes(rig)), (1, 0), "{calls:?}");
        assert_eq!(kept(node, claim).await, (true, false));
    });
}

#[test]
fn a_never_started_hc_session_is_ended_once_by_hc() {
    let name = "a_never_started_hc_session_is_ended_once_by_hc";
    never_started_on(session_host::HostKind::HerdrCore, name);
}

#[test]
fn a_never_started_rex_session_is_ended_once_by_rex() {
    let name = "a_never_started_rex_session_is_ended_once_by_rex";
    never_started_on(session_host::HostKind::Rex, name);
}

#[test]
fn auto_terminate_crash_between_close_and_retire_recovers_by_read_end_then_retire() {
    let name = "auto_terminate_crash_between_close_and_retire_recovers_by_read_end_then_retire";
    with_waited(name, Stored::NeverAttached, async |rig, node, claim| {
        probe_after_close(Box::new(|| {
            Box::pin(async { panic!("stopped between the close and the retire") })
        }));
        let stopped = std::panic::AssertUnwindSafe(recover(&node.shared, channel(), claim));
        assert!(stopped.catch_unwind().await.is_err());
        assert_eq!((closes(rig), state(node).await), (1, Some(Pending)));
        assert_eq!(kept(node, claim).await, (true, true));
        // The wait and its consumed due are durable: the next look reads the end and retires.
        recover(&node.shared, channel(), claim).await;
        assert_eq!((closes(rig), state(node).await), (1, Some(Retired)));
        assert_eq!(kept(node, claim).await, (true, false));
    });
}

#[test]
fn start_idle_closes_the_never_started_pending_before_the_launch_takes_the_original() {
    let name = "start_idle_closes_the_never_started_pending_before_the_launch_takes_the_original";
    let path = format!("never_started_tests::{name}");
    with_node(&path, Stored::NeverAttached, async |rig, node| {
        waited(node).await;
        let (proxy, gateway, _discord) =
            discord_mock::start(discord_mock::DiscordMockState::new()).await;
        let context = discord_mock::serenity_context(proxy, gateway).await;
        crate::services::discord::ready_gateway_for_test(&node.shared, context);
        // The launch is the handoff a user front reaches after its claim; it stops there unsent.
        let launched = Arc::new(Mutex::new(Vec::new()));
        let seen = launched.clone();
        let stop = Box::new(move |owner: OwnerTurn, text: &str| -> Result<(), String> {
            let front = owner.front();
            seen.lock()
                .unwrap()
                .push((front.0.clone(), front.1.message_id, text.to_string()));
            owner.defer_before_submit("fixture_stop");
            Err("NotSent(\"fixture_stop\")".to_string())
        });
        let _launch = install_root_recovery_launch(channel(), stop);
        let front = grant(node).await;
        let started = start_idle_for_test(node.shared.clone(), channel(), front.clone()).await;
        assert_eq!(started.unwrap_err().as_str(), "NotSent(\"fixture_stop\")");
        assert_eq!((closes(rig), state(node).await), (1, Some(Retired)));
        let original = (
            front.0.clone(),
            front.1.message_id,
            "original input".to_string(),
        );
        assert_eq!(*launched.lock().unwrap(), [original]);
        let mailbox = node.shared.mailbox(channel());
        let read = mailbox.v2_request(move |slot| {
            let owner = slot.as_ref().ok_or("no owner")?;
            assert_original_and_ticket_kept(owner, &front);
            Ok(owner.snapshot.retry_wait().is_none())
        });
        assert!(read.await.unwrap(), "the wait ended with the close");
    });
}

#[test]
fn codex_placed_pending_clear_requires_the_original_pane_pg() {
    use crate::services::discord::commands::control::clear_channel_session_state;
    let Some((rig, runtime)) =
        rig_child("never_started_tests::codex_placed_pending_clear_requires_the_original_pane_pg")
    else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        let node = Node::store_for(&rig, Stored::WithoutEvidence, "codex").await;
        let logical = node.key.rsplit_once(':').unwrap().1;
        let nonce = herdr::EXECUTION;
        let owner = rig.record(&node.shared.token_hash, &node.key).owner;
        let prepared = binding_context::PreparedIncarnation::create(
            serde_json::from_value(json!({
                "schema":1,"provider":"codex","created_at":chrono::Utc::now(),
                "execution_nonce":nonce,"tmux_session":logical,"channel_id":CHANNEL,
                "owner_runtime_root":owner.runtime_root,"launch_mode":"fresh"
            }))
            .unwrap(),
        )
        .unwrap();
        let stamped = crate::services::tmux_common::spawn_markers::stamp_spawn_markers(
            logical,
            Some(&prepared),
        );
        prepared.finish_spawn(stamped).unwrap();
        let (proxy, gateway, _discord) =
            discord_mock::start(discord_mock::DiscordMockState::new()).await;
        let context = discord_mock::serenity_context(proxy, gateway).await;
        let http = context.http.clone();
        crate::services::discord::ready_gateway_for_test(&node.shared, context);
        crate::services::discord::host_defer_gate::tests::map_channel(
            &node.shared,
            channel(),
            "act",
        )
        .await;
        for (token, state) in [
            ("00000000000000000000000000000000", Pending),
            (nonce, Retired),
        ] {
            rig.show_placed(logical, nonce, Some(token), false);
            let report = clear_channel_session_state(
                &http,
                &node.shared,
                &ProviderKind::Codex,
                channel(),
                "!clear",
            )
            .await
            .unwrap();
            assert_eq!(
                node.row().await,
                Some((state, nonce.into())),
                "{:?}",
                report.warning()
            );
            assert_eq!(rig.pane_gone(), state == Retired);
        }
        node.finish().await;
    });
}
