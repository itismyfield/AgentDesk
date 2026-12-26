use super::*;
use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
use crate::services::discord::queue_io::input_owner::drive::{Front, FrontClaim, claim_turn};
use crate::services::discord::queue_io::input_owner::pending_recovery::recover;
use crate::services::discord::router::message_handler::{
    OwnerTurn, install_root_recovery_launch, start_idle_for_test,
};
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use crate::services::provider::ProviderKind;
use crate::services::session_host::execution_closing;
use crate::services::tui_prompt_dedupe::{binding_context, binding_events as events};
use crate::services::turn_orchestrator::{
    PendingQueueItem, RetryWaitCause, assert_original_and_ticket_kept, v2_queue,
};
use futures::FutureExt;
use herdr::HostedState::{Pending, Retired};
use poise::serenity_prelude::ChannelId;
use std::sync::Mutex;

const SESSION: &str = "4d8f6f0e-6a53-4f0b-9c55-1d2f3a4b5c6d";

fn channel() -> ChannelId {
    ChannelId::new(CHANNEL)
}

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
fn a_late_herdr_start_is_waited_for_and_retired_only_once_it_is_dead() {
    let name = "a_late_herdr_start_is_waited_for_and_retired_only_once_it_is_dead";
    with_waited(name, Stored::NeverAttached, async |rig, node, claim| {
        recover(&node.shared, channel(), claim).await;
        assert_eq!((closes(rig), state(node).await), (0, Some(Pending)));
        assert!(!execution_closing(herdr::EXECUTION), "it still starts");
        assert_eq!(kept(node, claim).await, (true, true));
        rig.restore_shell();
        for _ in 0..2 {
            recover(&node.shared, channel(), claim).await;
            assert_eq!((closes(rig), state(node).await), (0, Some(Retired)));
        }
        assert!(execution_closing(herdr::EXECUTION), "its nonce stays shut");
        assert_eq!(kept(node, claim).await, (true, false));
    });
}

fn log_start(logical: &str) -> std::path::PathBuf {
    events::set_test_root(crate::config::runtime_root().as_deref());
    let path = events::log_path(CHANNEL).unwrap();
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
        rig.restore_shell();
        let logged = log_start(node.key.rsplit_once(':').unwrap().1);
        recover(&node.shared, channel(), claim).await;
        assert_eq!((closes(rig), state(node).await), (0, Some(Pending)));
        assert!(!execution_closing(herdr::EXECUTION));
        std::fs::remove_file(logged).unwrap();
        events::forget_channel_for_tests(CHANNEL);
        probe_after_fence(Box::new(|| {
            Box::pin(async { assert!(execution_closing(herdr::EXECUTION)) })
        }));
        recover(&node.shared, channel(), claim).await;
        assert_eq!((closes(rig), state(node).await), (0, Some(Retired)));
    });
}

fn late_start_on(kind: session_host::HostKind, name: &str) {
    use session_host::registry::session_core_rig_tests::FakeCore;
    with_waited(name, Stored::NeverAttached, async |rig, node, claim| {
        let core = FakeCore::start(kind);
        let mut record = rig.record_as((&node.shared.token_hash, &node.key), Pending, "claude");
        let _hosts = core.take_over_stored(&node.pool, &mut record, &[]).await;
        let host = core.host();
        let handle = &record.location.as_ref().unwrap().pane_id;
        for _ in 0..2 {
            recover(&node.shared, channel(), claim).await;
            assert_eq!(host.sessions().unwrap(), std::slice::from_ref(handle));
            assert_eq!(state(node).await, Some(Pending));
            assert_eq!(kept(node, claim).await, (true, true));
        }
        core.world().sessions[0].end(Some(0));
        let logged = log_start(&record.owner.logical_key);
        recover(&node.shared, channel(), claim).await;
        assert_eq!(state(node).await, Some(Pending));
        assert_eq!(kept(node, claim).await, (true, true));
        if kind == session_host::HostKind::Rex {
            assert!(!core.world().rex_sessions().is_empty());
        }
        std::fs::remove_file(logged).unwrap();
        events::forget_channel_for_tests(CHANNEL);
        for _ in 0..2 {
            recover(&node.shared, channel(), claim).await;
            assert_eq!(state(node).await, Some(Retired));
            if kind == session_host::HostKind::Rex {
                assert!(core.world().rex_sessions().is_empty());
            }
            assert!(!rig.pane_gone());
            assert_eq!(kept(node, claim).await, (true, false));
        }
    });
}

#[test]
fn a_late_hc_start_is_waited_for_and_retired_only_once_it_is_dead() {
    let name = "a_late_hc_start_is_waited_for_and_retired_only_once_it_is_dead";
    late_start_on(session_host::HostKind::HerdrCore, name);
}

#[test]
fn a_late_rex_start_is_waited_for_and_retired_only_once_it_is_dead() {
    let name = "a_late_rex_start_is_waited_for_and_retired_only_once_it_is_dead";
    late_start_on(session_host::HostKind::Rex, name);
}

#[test]
fn a_crash_before_a_dead_start_is_retired_leaves_it_to_the_next_look() {
    let name = "a_crash_before_a_dead_start_is_retired_leaves_it_to_the_next_look";
    with_waited(name, Stored::NeverAttached, async |rig, node, claim| {
        rig.restore_shell();
        probe_after_close(Box::new(|| {
            Box::pin(async { panic!("stopped before the retire") })
        }));
        let stopped = std::panic::AssertUnwindSafe(recover(&node.shared, channel(), claim));
        assert!(stopped.catch_unwind().await.is_err());
        assert_eq!((closes(rig), state(node).await), (0, Some(Pending)));
        assert_eq!(kept(node, claim).await, (true, true));
        recover(&node.shared, channel(), claim).await;
        assert_eq!((closes(rig), state(node).await), (0, Some(Retired)));
        assert_eq!(kept(node, claim).await, (true, false));
    });
}

#[test]
fn start_idle_retires_the_dead_pending_before_the_launch_takes_the_original() {
    let name = "start_idle_retires_the_dead_pending_before_the_launch_takes_the_original";
    let path = format!("never_started_tests::{name}");
    with_node(&path, Stored::NeverAttached, async |rig, node| {
        waited(node).await;
        let (proxy, gateway, _discord) =
            discord_mock::start(discord_mock::DiscordMockState::new()).await;
        let context = discord_mock::serenity_context(proxy, gateway).await;
        crate::services::discord::ready_gateway_for_test(&node.shared, context);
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
        rig.restore_shell();
        let front = grant(node).await;
        let started = start_idle_for_test(node.shared.clone(), channel(), front.clone()).await;
        assert_eq!(started.unwrap_err().as_str(), "NotSent(\"fixture_stop\")");
        assert_eq!((closes(rig), state(node).await), (0, Some(Retired)));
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
        assert!(read.await.unwrap(), "the wait ended with the dead start");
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
