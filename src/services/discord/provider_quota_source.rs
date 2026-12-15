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

pub(super) fn admitted_rollout_reset(
    row: &super::inflight::InflightTurnState,
    generation: i64,
) -> Option<DateTime<Utc>> {
    use crate::services::tui_prompt_dedupe::binding_context::{
        SpawnNonceMarker, observe_spawn_nonce_marker,
    };

    let logical = row.tmux_session_name.as_deref()?;
    let SpawnNonceMarker::Known(nonce) = observe_spawn_nonce_marker(logical) else {
        return None;
    };
    if generation != super::turn_stop::tmux_generation_file_mtime_ns(logical) {
        return None;
    }
    let started = super::inflight::parse_started_at_unix(&row.started_at)?;
    verified_codex_execution_reset(
        row.channel_id,
        Path::new(row.output_path.as_deref()?),
        (logical, &nonce),
        DateTime::from_timestamp(started, 0)?,
        Utc::now(),
    )
}
