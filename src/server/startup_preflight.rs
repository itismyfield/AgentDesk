//! Startup checks that must run after runtime dependencies are published and
//! before cluster bootstrap begins.

/// Runs the non-blocking Codex hook trust-hash check during server startup, then starts
/// the process's one managed Herdr config upkeep task and the health tmux probe preflight.
///
/// This stage preserves the former `server::run` behavior: the check probes the
/// same resolved Codex executable that session launches use, and any failed
/// check only emits operator diagnostics rather than blocking boot.
pub(crate) fn run() {
    run_with(
        crate::services::codex::resolve_codex_path,
        crate::services::claude_tui::hook_bundle::probe_codex_cli_version,
        crate::services::claude_tui::hook_bundle::run_codex_hook_startup_self_check,
    );
    #[cfg(unix)]
    crate::services::session_host::managed_config::maintenance::spawn(
        crate::services::discord::health::observe_operator_notice,
    );
    crate::services::discord::health::spawn_tmux_probe_preflight();
}

macro_rules! __adk_probe_item_23_1 {
    ($__vis0:vis) => {
$__vis0 fn run_with<Resolve, Probe, Check>(resolve: Resolve, probe: Probe, check: Check)
where
    Resolve: FnOnce() -> Option<String>,
    Probe: FnOnce(&str) -> Option<String>,
    Check: FnOnce(bool, Option<&str>, Option<&str>) -> bool,
{
    let codex_cli_path = resolve();
    let codex_cli_present = codex_cli_path.is_some();
    let codex_cli_version = codex_cli_path.as_deref().and_then(probe);
    let _ = check(
        codex_cli_present,
        codex_cli_version.as_deref(),
        codex_cli_path.as_deref(),
    );
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_23_1!();
#[cfg(feature = "test-support")]
__adk_probe_item_23_1!(pub);

// The startup stage is diagnostics-only. Changing it to propagate a `Result`
// becomes a compile error instead of a runtime boot failure.
const _: fn() = run;

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", macro_export)]
macro_rules! __adk_upper_server_startup_preflight_tests {
    () => {
#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::run_with;

    #[test]
    fn startup_preflight_runs_the_resolved_check_without_propagating_failure() {
        let observed = RefCell::new(None);
        let check_calls = Cell::new(0);

        let () = run_with(
            || Some("/opt/agentdesk/codex".to_string()),
            |path| {
                assert_eq!(path, "/opt/agentdesk/codex");
                Some("codex-cli 9.99.99".to_string())
            },
            |present, version, path| {
                check_calls.set(check_calls.get() + 1);
                *observed.borrow_mut() =
                    Some((present, version.map(str::to_owned), path.map(str::to_owned)));
                false
            },
        );

        assert_eq!(check_calls.get(), 1);
        assert_eq!(
            observed.into_inner(),
            Some((
                true,
                Some("codex-cli 9.99.99".to_string()),
                Some("/opt/agentdesk/codex".to_string()),
            ))
        );
    }
}
    };
}
#[cfg(test)]
__adk_upper_server_startup_preflight_tests!();
