//! Startup checks that must run after runtime dependencies are published and
//! before cluster bootstrap begins.

use crate::services::claude_tui::hook_bundle::{
    probe_codex_cli_version, run_codex_hook_startup_self_check,
};

pub(crate) fn run() {
    let codex_cli_path = crate::services::codex::resolve_codex_path();
    let codex_cli_version = codex_cli_path.as_deref().and_then(probe_codex_cli_version);
    let _ = run_codex_hook_startup_self_check(
        codex_cli_path.is_some(),
        codex_cli_version.as_deref(),
        codex_cli_path.as_deref(),
    );
}

// The startup stage is diagnostics-only. Changing it to propagate a `Result`
// becomes a compile error instead of a runtime boot failure.
const _: fn() = run;
