//! An execution on a session core, ended by the requests that end one on Herdr: its own host ends
//! it, its process proves it, and no Herdr pane is closed.
use super::*;
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::services::discord::herdr_terminate::{root_replaced::close_expired_bound, test_turn};
use crate::services::provider::ProviderKind;
use session_host::herdr_host::{HostedIdlePolicy, confirm_idle_cleanup_key_pg};
use session_host::registry::CoreExecution;
use session_host::session_core_rig_tests::FakeCore;
use session_host::{HostKey, HostKind, HostMutation};

/// Runs `body` in test `name`'s child process, once for each session core that runs the bound
/// execution of a node.
fn on_each_core(name: &str, body: impl AsyncFn(&Node, &FakeCore, &HostedExecution)) {
    let Some((rig, runtime)) = rig_child(&format!("session_core_tests::{name}")) else {
        return;
    };
    for kind in [HostKind::HerdrCore, HostKind::Rex] {
        let _root = crate::config::TestRuntimeRootGuard::new();
        runtime.block_on(async {
            let node = Node::store(&rig, Stored::Bound).await;
            let core = FakeCore::start(kind);
            let mut record = rig.record_as(
                (&node.shared.token_hash, &node.key),
                herdr::HostedState::Bound,
                "claude",
            );
            let _hosts = core.take_over_stored(&node.pool, &mut record, &[]).await;
            body(&node, &core, &record).await;
            assert_eq!(closes(&rig), 0, "{kind:?}");
            node.finish().await;
        });
    }
}

fn live(core: &FakeCore) -> bool {
    core.world().sessions[0].live
}

fn takes_input(record: &HostedExecution) -> bool {
    let pressed = CoreExecution::of(record).unwrap().press(&[HostKey::Escape]);
    matches!(pressed, Ok(HostMutation::Confirmed))
}

async fn assert_retired(node: &Node, core: &FakeCore) {
    let retired = (herdr::HostedState::Retired, herdr::EXECUTION.to_string());
    assert_eq!(node.row().await, Some(retired), "{:?}", core.kind());
    assert!(!live(core), "{:?}", core.kind());
}

#[test]
fn an_operator_ends_a_core_session_only_once_its_core_answers_pg() {
    let name = "an_operator_ends_a_core_session_only_once_its_core_answers_pg";
    on_each_core(name, async |node, core, record| {
        core.reachable(false);
        let (status, reply) = node.terminate(herdr::EXECUTION).await;
        assert_eq!(status, StatusCode::CONFLICT, "{reply}");
        assert_eq!(reply["detail"], "session host did not answer", "{reply}");
        core.reachable(true);
        assert_eq!((node.row().await, live(core)), (node.bound(), true));
        assert!(herdr::held() && takes_input(record), "{:?}", core.kind());

        let (status, reply) = node.terminate(herdr::EXECUTION).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_retired(node, core).await;
        assert!(!herdr::held() && !takes_input(record), "{:?}", core.kind());
    });
}

#[test]
fn a_clear_ends_a_core_session_and_settles_its_turn_pg() {
    let name = "a_clear_ends_a_core_session_and_settles_its_turn_pg";
    on_each_core(name, async |node, core, _| {
        let (channel, claude) = (ChannelId::new(CHANNEL), ProviderKind::Claude);
        test_turn::start_without_inflight(&node.shared, claude, channel, 51, "core-clear").await;
        let request = OperatorTerminate {
            session_key: node.key.clone(),
            execution_nonce: herdr::EXECUTION.into(),
        };
        let request = request
            .after_retire(|_| async { TerminationResult::Retired })
            .for_clear();
        let cleared = terminate_explicit_herdr_for_test(request, node.shared.clone(), &node.pool);
        assert_eq!(cleared.await, TerminationResult::Retired);
        assert_retired(node, core).await;
        assert!(test_turn::active(&node.shared, channel).await.is_none());
    });
}

#[test]
fn an_idle_cleanup_leaves_a_core_session_running_pg() {
    let name = "an_idle_cleanup_leaves_a_core_session_running_pg";
    on_each_core(name, async |node, core, _| {
        let aged = "UPDATE sessions SET last_heartbeat = NOW() - interval '7 hours'";
        sqlx::query(aged).execute(&node.pool).await.unwrap();
        let policy = HostedIdlePolicy {
            local_owner_enabled: |owner| owner == herdr::NODE,
            minimum_idle_minutes: || 360,
        };
        let confirmed = confirm_idle_cleanup_key_pg(&node.pool, &node.key, Some(360), policy);
        assert!(confirmed.await.is_err(), "{:?}", core.kind());
        assert_eq!((node.row().await, live(core)), (node.bound(), true));
    });
}

#[test]
fn an_expired_core_session_closes_unless_terminations_are_turned_off_pg() {
    let name = "an_expired_core_session_closes_unless_terminations_are_turned_off_pg";
    on_each_core(name, async |node, core, record| {
        let channel = ChannelId::new(CHANNEL);
        let row = load(&node.pool, &node.key).await.unwrap();
        let locks = &node.shared.session_transition_locks;
        let transition = locks.acquire(channel).await.unwrap();
        let close = async |holds| {
            let holds = async move { holds };
            close_expired_bound(&node.shared, channel, &row, &transition, holds).await
        };
        node._switches.set_terminate(Some(false));
        assert_eq!(close(true).await, Err("expired_herdr_termination_disabled"));
        node._switches.set_terminate(None);
        assert_eq!(close(false).await, Err("expired_herdr_not_closed"));
        assert_eq!((node.row().await, live(core)), (node.bound(), true));
        assert!(takes_input(record), "{:?}", core.kind());
        assert_eq!(close(true).await, Ok(()), "{:?}", core.kind());
        assert_retired(node, core).await;
    });
}
