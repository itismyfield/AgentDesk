//! Which rows boot restore leaves to the end pass, and that the end pass's clear removes only the
//! turn it read; the end-to-end scenarios run in `rig`.
use super::row_end_hook_tests::{CURRENT, PRIOR};
use super::*;

const CHANNEL: u64 = 5_340_871_001;
const NONCE: &str = "turn-row-end";

/// A fresh runtime root whose process generation is `CURRENT`.
struct Root {
    _dir: tempfile::TempDir,
    _env: crate::config::test_env::TestEnvVarGuard,
}

fn root() -> Root {
    let dir = tempfile::tempdir().unwrap();
    let env = crate::config::set_agentdesk_root_for_test(dir.path());
    let generation = super::super::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(&generation, CURRENT.to_string()).unwrap();
    Root {
        _dir: dir,
        _env: env,
    }
}

/// A session name; `herdr` writes its Herdr host marker.
fn session(provider: &ProviderKind, tag: &str, herdr: bool) -> String {
    let name = provider.build_tmux_session_name(&format!("row-end-{tag}"));
    if herdr {
        let marker = crate::services::tmux_common::session_temp_path(&name, "host_kind");
        std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
        std::fs::write(marker, "herdr").unwrap();
    }
    name
}

/// A path-less turn row the prior process left on `name`.
fn row(provider: &ProviderKind, name: &str) -> inflight::InflightTurnState {
    let mut row = inflight::InflightTurnState::new(
        provider.clone(),
        CHANNEL,
        None,
        1,
        2,
        3,
        "restarted turn".to_string(),
        None,
        Some(name.to_string()),
        None,
        None,
        0,
    );
    row.runtime_kind = Some(match provider {
        ProviderKind::Codex => crate::services::agent_protocol::RuntimeHandoffKind::CodexTui,
        _ => crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    });
    row.born_generation = PRIOR;
    row.turn_nonce = Some(NONCE.to_string());
    row
}

type Change = dyn Fn(&mut serde_json::Value);

/// The clear removes only the turn the pass read, from a prior process, with no kind, receipt or
/// hot swap; a receipt written after the pass chose the row keeps it.
#[test]
fn the_exact_clear_removes_only_the_turn_the_pass_read() {
    let _root = root();
    let claude = ProviderKind::Claude;
    let base = row(&claude, &session(&claude, "clear", true));
    let path = || {
        inflight::inflight_state_path(
            &inflight::inflight_runtime_root().unwrap(),
            &claude,
            CHANNEL,
        )
    };
    let saved = || {
        let _ = std::fs::remove_file(path());
        inflight::save_inflight_state(&base).unwrap();
        inflight::load_inflight_state(&claude, CHANNEL).unwrap()
    };
    let rewrite = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path()).unwrap()).unwrap();
        change(&mut json);
        std::fs::write(path(), serde_json::to_vec(&json).unwrap()).unwrap();
    };
    let kept: [(&str, &Change); 6] = [
        ("successor turn", &|row| {
            row["turn_nonce"] = "successor".into()
        }),
        ("later save", &|row| {
            row["save_generation"] = (row["save_generation"].as_u64().unwrap() + 1).into()
        }),
        ("receipt", &|row| {
            row["herdr_before_start_stop"] = serde_json::json!({"protocol": 1})
        }),
        ("admitted kind", &|row| {
            row["tui_terminal_kind"] = serde_json::json!(NativeTerminalKind::Completed)
        }),
        ("hot swap", &|row| {
            row["restart_mode"] = "hot_swap_handoff".into()
        }),
        ("this process", &|row| {
            row["born_generation"] = CURRENT.into()
        }),
    ];
    for (case, change) in kept {
        let read = saved();
        rewrite(change);
        let outcome = read.clear_restarted_herdr_row(&claude, CURRENT, false);
        assert_ne!(outcome, inflight::GuardedClearOutcome::Cleared, "{case}");
        assert!(path().exists(), "{case} keeps the row");
    }
    // A silent clear stands on O owning the output, reread under the lock.
    let _no_o = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let read = saved();
    let silent = read.clear_restarted_herdr_row(&claude, CURRENT, true);
    assert_ne!(
        silent,
        inflight::GuardedClearOutcome::Cleared,
        "O no longer owns"
    );
    assert!(path().exists(), "a silent clear without O keeps the row");
    drop(_no_o);
    let _o = crate::services::tui_o::cutover::test_override::force_channels(&[(
        CHANNEL,
        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    )]);
    let read = saved();
    let silent = read.clear_restarted_herdr_row(&claude, CURRENT, true);
    assert_eq!(
        silent,
        inflight::GuardedClearOutcome::Cleared,
        "O still owns"
    );
    let read = saved();
    rewrite(&|row| row["restart_mode"] = "drain_restart".into());
    let mut drained = read.clone();
    drained.restart_mode = Some(InflightRestartMode::DrainRestart);
    assert_eq!(
        drained.clear_restarted_herdr_row(&claude, CURRENT, false),
        inflight::GuardedClearOutcome::Cleared,
        "a drain-restart mark is not a hand-off"
    );
    assert!(!path().exists());
}
