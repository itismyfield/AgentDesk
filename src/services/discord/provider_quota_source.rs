use std::path::Path;

use adk_runtime::services::provider_auth_profile::{
    codex_profile_for_sessions, queries::codex_subscription_profile,
};
use adk_runtime::services::tui_prompt_dedupe::binding_context::verified_codex_execution_root;
use adk_runtime::services::turn_summary_line::quota;
use chrono::{DateTime, Utc};

pub(super) fn verified_codex_execution_reset(
    channel: u64,
    source: &Path,
    execution: (&str, &str),
    started: DateTime<Utc>,
    observed: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let root = verified_codex_execution_root(channel, source, execution, started)?;
    let profile = codex_profile_for_sessions(&root)?;
    quota::codex_exhausted_reset(&profile, observed, codex_subscription_profile)
}
