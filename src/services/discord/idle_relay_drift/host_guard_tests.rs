use std::time::Instant;

use crate::services::discord::idle_relay_drift::{
    DRIFT_TEST_LOCK, attempt_drift_repair, note_pending_emission_count,
    take_pending_emission_count, try_begin_repair,
};
use crate::services::provider::ProviderKind;

// A dead pane's pending emissions count as lost only for a session the host guard
// admits; a kept one is neither probed, repaired nor counted.
#[cfg(unix)]
#[tokio::test]
async fn drift_repair_counts_loss_only_for_what_the_host_guard_admits_pg() {
    use crate::services::discord::host_defer_gate::tests::{Case, ScriptedTmux};
    use crate::services::discord::host_teardown_fixture_test_host::shared_on;
    use crate::services::discord::host_teardown_gate::test_support::channel_key;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _drift = DRIFT_TEST_LOCK.lock().await;
    let tmux = ScriptedTmux::install();
    let (db, pool) = crate::services::discord::host_defer_gate::tests::postgres().await;
    let shared = shared_on(&pool).await;
    let repair = |name: String, channel: u64| {
        let shared = shared.clone();
        async move {
            crate::services::tui_prompt_dedupe::register_tmux_channel(&name, channel);
            note_pending_emission_count(&name, &ProviderKind::Claude, Some(channel), 3);
            let guard = try_begin_repair(&name, Instant::now()).expect("first attempt");
            attempt_drift_repair(&shared, ProviderKind::Claude, &name, guard).await;
            take_pending_emission_count(&name)
        }
    };
    let channel_of = |n: usize| 1_479_671_301_387_063_000 + n as u64;
    for (n, case) in Case::ALL.into_iter().enumerate() {
        let name = format!("AgentDesk-claude-p4c1-drift-{n}");
        let key = channel_key(&shared, &name);
        case.seed(&pool, &key, &name, channel_of(n)).await;
        let kept = repair(name, channel_of(n)).await;
        assert_eq!(kept, if case.admitted() { 0 } else { 3 }, "{case:?}");
        let probed = tmux
            .take_calls()
            .iter()
            .any(|c| c.starts_with("has-session"));
        assert_eq!(
            probed,
            case.admitted(),
            "{case:?}: probed only once admitted"
        );
    }

    let legacy =
        Case::Stored(crate::services::discord::host_teardown_gate::test_support::Stored::Legacy);
    let [probe_error, unread] =
        ["probe-error", "unread"].map(|tag| format!("AgentDesk-claude-p4c1-drift-{tag}"));
    for (name, n) in [(&probe_error, 80), (&unread, 81)] {
        let key = channel_key(&shared, name);
        legacy.seed(&pool, &key, name, channel_of(n)).await;
    }
    tmux.fail_probes(true);
    let kept = repair(probe_error, channel_of(80)).await;
    assert_eq!(kept, 3, "a failed probe is not death");
    tmux.fail_probes(false);
    pool.close().await;
    assert_eq!(
        repair(unread, channel_of(81)).await,
        3,
        "a failed row read defers"
    );
    db.drop().await;
}
