use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::inflight;

pub(crate) struct PendingCodexTuiRebindRelay {
    pub(crate) rollout_path: String,
    pub(crate) raw_start_offset: u64,
    pub(crate) truncate_relay_output: bool,
    pub(crate) session_id: Option<String>,
    pub(crate) already_relayed_response: String,
    pub(crate) already_normalized_replay_events: Vec<serde_json::Value>,
}
pub(crate) fn codex_tui_existing_normalized_relay_resume_path(
    tmux_session_name: &str,
    existing_inflight: Option<&inflight::InflightTurnState>,
) -> Option<String> {
    let existing = existing_inflight?;
    if existing.runtime_kind != Some(RuntimeHandoffKind::CodexTui) {
        return None;
    }
    let relay_path = crate::services::tmux_common::session_temp_path(tmux_session_name, "jsonl");
    if existing
        .output_path
        .as_deref()
        .is_none_or(|path| std::path::Path::new(path) != std::path::Path::new(&relay_path))
    {
        return None;
    }
    let relay_len = std::fs::metadata(&relay_path).ok()?.len();
    (relay_len > 0).then_some(relay_path)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CodexTuiRebindPromptReplayEvidence {
    pub(crate) replay_start_offset: Option<u64>,
    pub(crate) persisted_prompt_offset: Option<u64>,
    pub(crate) latest_matching_prompt_offset: Option<u64>,
    pub(crate) latest_user_prompt_offset: Option<u64>,
}

impl CodexTuiRebindPromptReplayEvidence {
    pub(crate) fn later_user_prompt_after_match(self) -> bool {
        matches!(
            (
                self.persisted_prompt_offset,
                self.latest_user_prompt_offset
            ),
            (Some(matching), Some(latest)) if latest > matching
        )
    }
}

/// Detect that an existing normalized-relay inflight belongs to an earlier
/// Codex provider turn than the latest user prompt in the live rollout.
///
/// The Codex rollout marker is a monotonic cursor and can advance to EOF after
/// the *same* turn completes. It therefore cannot prove a turn transition by
/// itself. A later user-prompt entry after the persisted row's matching prompt
/// is the conservative boundary proof used here (#4455).
pub(crate) fn codex_tui_rebind_crossed_provider_turn(
    tmux_session_name: &str,
    existing_inflight: Option<&inflight::InflightTurnState>,
    prompt_replay_evidence: CodexTuiRebindPromptReplayEvidence,
) -> bool {
    let Some(existing) = existing_inflight else {
        return false;
    };
    if existing.runtime_kind != Some(RuntimeHandoffKind::CodexTui) {
        return false;
    }
    let normalized_relay =
        crate::services::tmux_common::session_temp_path(tmux_session_name, "jsonl");
    if existing
        .output_path
        .as_deref()
        .is_none_or(|path| std::path::Path::new(path) != std::path::Path::new(&normalized_relay))
    {
        return false;
    }
    prompt_replay_evidence.later_user_prompt_after_match()
}

pub(crate) fn codex_tui_rebind_start_after_crossed_provider_turn(
    raw_start_offset: u64,
    discard_restored_render_seed: bool,
    prompt_replay_evidence: CodexTuiRebindPromptReplayEvidence,
) -> u64 {
    if !discard_restored_render_seed {
        return raw_start_offset;
    }
    raw_start_offset.max(
        prompt_replay_evidence
            .latest_user_prompt_offset
            .unwrap_or(raw_start_offset),
    )
}
pub(crate) fn codex_tui_rebind_raw_start_offset(
    tmux_session_name: &str,
    rollout_path: &str,
    codex_rollout_resume_offset: Option<u64>,
    codex_rollout_resume_offset_from_marker: bool,
    existing_inflight: Option<&inflight::InflightTurnState>,
    synthetic_initial_offset: u64,
    normalized_relay_prompt_replay_start_offset: Option<u64>,
) -> u64 {
    if let Some(existing) = existing_inflight {
        let existing_raw_cursor =
            codex_tui_existing_inflight_raw_cursor(tmux_session_name, rollout_path, existing);
        if codex_rollout_resume_offset_from_marker {
            let marker_offset = codex_rollout_resume_offset
                .or(existing_raw_cursor)
                .unwrap_or(0);
            if let Some(existing_raw_cursor) = existing_raw_cursor {
                return marker_offset.max(existing_raw_cursor);
            }
            return normalized_relay_prompt_replay_start_offset
                .map(|prompt_offset| marker_offset.max(prompt_offset))
                .unwrap_or(marker_offset);
        }
        if let Some(existing_raw_cursor) = existing_raw_cursor {
            return existing_raw_cursor;
        }
        if let Some(resume_offset) = codex_rollout_resume_offset {
            return normalized_relay_prompt_replay_start_offset
                .map(|prompt_offset| resume_offset.max(prompt_offset))
                .unwrap_or(resume_offset);
        }
        return normalized_relay_prompt_replay_start_offset.unwrap_or(0);
    }
    synthetic_initial_offset
}
pub(crate) fn codex_tui_existing_inflight_raw_cursor(
    tmux_session_name: &str,
    rollout_path: &str,
    existing: &inflight::InflightTurnState,
) -> Option<u64> {
    let normalized_relay =
        crate::services::tmux_common::session_temp_path(tmux_session_name, "jsonl");
    let output_path = existing.output_path.as_deref()?;
    if std::path::Path::new(output_path) == std::path::Path::new(&normalized_relay) {
        return None;
    }
    if std::path::Path::new(output_path) != std::path::Path::new(rollout_path) {
        return None;
    }
    Some(
        existing
            .last_offset
            .max(existing.turn_start_offset.unwrap_or(0)),
    )
}
pub(crate) fn codex_tui_rebind_prompt_replay_evidence(
    rollout_path: &str,
    prompt_text: &str,
    persisted_started_at: Option<&str>,
    persisted_turn_source: Option<inflight::TurnSource>,
) -> CodexTuiRebindPromptReplayEvidence {
    use std::io::BufRead;

    let prompt_text = prompt_text.trim();
    let Ok(file) = std::fs::File::open(rollout_path) else {
        return CodexTuiRebindPromptReplayEvidence::default();
    };
    let mut reader = std::io::BufReader::new(file);
    let mut offset = 0_u64;
    let mut latest_user_prompt_offset = None;
    let mut latest_matching_prompt_offset = None;
    let mut latest_matching_prompt_before_persisted_start = None;
    let mut first_matching_prompt_after_persisted_start = None;
    let persisted_start_second_begin_ms = persisted_started_at
        .and_then(inflight::parse_started_at_unix)
        .and_then(|unix_secs| unix_secs.checked_mul(1_000));
    let persisted_start_second_end_ms =
        persisted_start_second_begin_ms.and_then(|unix_ms| unix_ms.checked_add(999));
    loop {
        let mut line = Vec::new();
        let Ok(read) = reader.read_until(b'\n', &mut line) else {
            return CodexTuiRebindPromptReplayEvidence::default();
        };
        if read == 0 {
            break;
        }
        offset = offset.saturating_add(read as u64);
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&line) else {
            continue;
        };
        let Some((candidate, _entry_id)) =
            crate::services::tui_prompt_dedupe::extract_codex_rollout_user_prompt_with_entry_id(
                &value,
            )
        else {
            continue;
        };
        latest_user_prompt_offset = Some(offset);
        if !prompt_text.is_empty()
            && crate::services::tui_prompt_dedupe::prompts_match(prompt_text, &candidate)
        {
            latest_matching_prompt_offset = Some(offset);
            let rollout_timestamp_ms = value
                .get("timestamp")
                .and_then(serde_json::Value::as_str)
                .and_then(|timestamp| chrono::DateTime::parse_from_rfc3339(timestamp).ok())
                .map(|timestamp| timestamp.timestamp_millis());
            if matches!(
                (rollout_timestamp_ms, persisted_start_second_end_ms),
                (Some(prompt_ms), Some(start_ms)) if prompt_ms <= start_ms
            ) {
                latest_matching_prompt_before_persisted_start = Some(offset);
            }
            if first_matching_prompt_after_persisted_start.is_none()
                && matches!(
                    (rollout_timestamp_ms, persisted_start_second_begin_ms),
                    (Some(prompt_ms), Some(start_ms)) if prompt_ms >= start_ms
                )
            {
                first_matching_prompt_after_persisted_start = Some(offset);
            }
        }
    }
    // Managed/monitor rows are born before their prompt is injected, whereas
    // external-input/adopted rows are observed after the rollout prompt exists.
    // Anchor the first matching prompt after row birth for the former and the
    // last matching prompt before row birth for the latter. This preserves the
    // original turn even when a later prompt repeats identical text (#4455).
    // If timestamps are absent or malformed, do not jump a normalized relay to
    // a content-only guess: replay from its durable cursor with its seed intact.
    let persisted_prompt_offset = match persisted_turn_source {
        Some(inflight::TurnSource::Managed | inflight::TurnSource::MonitorTriggered) => {
            first_matching_prompt_after_persisted_start
        }
        Some(inflight::TurnSource::ExternalInput | inflight::TurnSource::ExternalAdopted) => {
            latest_matching_prompt_before_persisted_start
        }
        None => latest_matching_prompt_offset,
    };
    CodexTuiRebindPromptReplayEvidence {
        replay_start_offset: if persisted_turn_source.is_none() {
            persisted_prompt_offset.or(latest_user_prompt_offset)
        } else {
            persisted_prompt_offset
        },
        persisted_prompt_offset,
        latest_matching_prompt_offset,
        latest_user_prompt_offset,
    }
}
pub(crate) fn codex_tui_existing_inflight_cursor_is_raw_rollout(
    tmux_session_name: &str,
    existing: &inflight::InflightTurnState,
) -> bool {
    let normalized_relay =
        crate::services::tmux_common::session_temp_path(tmux_session_name, "jsonl");
    existing
        .output_path
        .as_deref()
        .is_none_or(|path| std::path::Path::new(path) != std::path::Path::new(&normalized_relay))
}
pub(crate) fn codex_tui_rebind_replays_existing_raw_bytes(
    raw_start_offset: u64,
    codex_rollout_resume_offset: Option<u64>,
    synthetic_initial_offset: u64,
) -> bool {
    let replay_boundary = match codex_rollout_resume_offset {
        Some(resume_offset) if resume_offset < raw_start_offset => synthetic_initial_offset,
        Some(resume_offset) => resume_offset,
        None => synthetic_initial_offset,
    };
    raw_start_offset < replay_boundary
}
pub(crate) fn codex_tui_rebind_should_load_existing_normalized_replay_events(
    raw_start_offset: u64,
    replays_existing_raw_bytes: bool,
    normalized_relay_prompt_replay_start_offset: Option<u64>,
    synthetic_initial_offset: u64,
) -> bool {
    if replays_existing_raw_bytes {
        return true;
    }
    if raw_start_offset >= synthetic_initial_offset {
        return false;
    }
    normalized_relay_prompt_replay_start_offset
        .map(|prompt_offset| raw_start_offset <= prompt_offset)
        .unwrap_or(raw_start_offset == 0)
}
pub(crate) fn codex_tui_rebind_already_relayed_response_prefix(
    tmux_session_name: &str,
    rollout_path: &str,
    existing_inflight: Option<&inflight::InflightTurnState>,
    raw_start_offset: u64,
    should_suppress_existing_normalized_replay: bool,
    normalized_replay_events_available: bool,
) -> String {
    let Some(existing) = existing_inflight else {
        return String::new();
    };
    if existing.full_response.is_empty() {
        return String::new();
    }

    if let Some(raw_cursor) =
        codex_tui_existing_inflight_raw_cursor(tmux_session_name, rollout_path, existing)
    {
        return if raw_start_offset < raw_cursor {
            existing.full_response.clone()
        } else {
            String::new()
        };
    }

    let normalized_relay =
        crate::services::tmux_common::session_temp_path(tmux_session_name, "jsonl");
    let tracks_normalized_relay = existing
        .output_path
        .as_deref()
        .is_some_and(|path| std::path::Path::new(path) == std::path::Path::new(&normalized_relay));
    if tracks_normalized_relay
        && should_suppress_existing_normalized_replay
        && !normalized_replay_events_available
    {
        return existing.full_response.clone();
    }

    String::new()
}
pub(crate) fn codex_tui_existing_normalized_relay_replay_events(
    relay_path: &str,
    turn_start_offset: Option<u64>,
) -> Vec<serde_json::Value> {
    use std::io::{BufRead, Seek};

    let Some(turn_start_offset) = turn_start_offset else {
        return Vec::new();
    };
    let Ok(file) = std::fs::File::open(relay_path) else {
        return Vec::new();
    };
    let mut reader = std::io::BufReader::new(file);
    if reader
        .seek(std::io::SeekFrom::Start(turn_start_offset))
        .is_err()
    {
        return Vec::new();
    }
    reader
        .lines()
        .filter_map(|line| {
            let line = line.ok()?;
            let line = line.trim();
            (!line.is_empty())
                .then(|| serde_json::from_str::<serde_json::Value>(line).ok())
                .flatten()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::discord::inflight;
    use crate::services::provider::ProviderKind;
    use std::ffi::OsString;
    use std::path::Path;

    struct EnvGuard {
        key: &'static str,
        previous: Option<OsString>,
    }

    impl EnvGuard {
        fn set_path(key: &'static str, value: &Path) -> Self {
            let previous = std::env::var_os(key);
            unsafe { std::env::set_var(key, value) };
            Self { key, previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => unsafe { std::env::set_var(self.key, value) },
                None => unsafe { std::env::remove_var(self.key) },
            }
        }
    }

    fn lock_test_env() -> std::sync::MutexGuard<'static, ()> {
        crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Production shape from #4455: a long-lived normalized relay row still
    /// points at the prior Discord card while the rollout contains a later
    /// warm-followup prompt. The reattach must not restore the old card/body
    /// seed. A same-turn completion after the old prompt is not enough proof.
    #[test]
    fn normalized_rebind_detects_later_rollout_user_prompt() {
        let _guard = lock_test_env();
        let tmp = tempfile::tempdir().expect("tempdir");
        let _root = EnvGuard::set_path("AGENTDESK_ROOT_DIR", tmp.path());
        let tmux = "AgentDesk-codex-adk-cdx-4455";
        let normalized_relay = crate::services::tmux_common::session_temp_path(tmux, "jsonl");
        let mut state = inflight::InflightTurnState::new(
            ProviderKind::Codex,
            1_479_671_301_387_059_200,
            Some("adk-cdx".to_string()),
            343_742_347_365_974_026,
            1_525_345_488_264_499_270,
            1_525_358_225_392_664_636,
            "initial external prompt".to_string(),
            Some("provider-session".to_string()),
            Some(tmux.to_string()),
            Some(normalized_relay),
            None,
            0,
        );
        state.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
        state.turn_source = inflight::TurnSource::ExternalInput;
        state.full_response = "old card body plus timeout".to_string();
        state.started_at = chrono::DateTime::parse_from_rfc3339("2026-07-11T03:38:39Z")
            .expect("fixed UTC timestamp")
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();

        let rollout = tmp.path().join("rollout.jsonl");
        let old_prompt = serde_json::json!({
            "timestamp": "2026-07-11T03:38:38.800Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "initial external prompt"}],
                "id": "old-user"
            }
        });
        let completion = serde_json::json!({
            "timestamp": "2026-07-11T03:39:10.000Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "old response"}],
                "id": "old-assistant"
            }
        });
        let later_prompt = serde_json::json!({
            "timestamp": "2026-07-11T04:21:00.000Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "continue with the next issue"}],
                "id": "later-user"
            }
        });
        std::fs::write(
            &rollout,
            format!("{old_prompt}\n{completion}\n{later_prompt}\n"),
        )
        .expect("write multi-turn rollout");
        let evidence = codex_tui_rebind_prompt_replay_evidence(
            rollout.to_str().unwrap(),
            "initial external prompt",
            Some(&state.started_at),
            Some(state.turn_source),
        );
        assert!(evidence.later_user_prompt_after_match());
        assert_eq!(
            codex_tui_rebind_start_after_crossed_provider_turn(0, true, evidence),
            evidence.latest_user_prompt_offset.unwrap(),
            "a stale marker must not replay the already-posted old response into the replacement surface"
        );
        assert_eq!(
            codex_tui_rebind_start_after_crossed_provider_turn(0, false, evidence),
            0,
            "same-turn normalized resume keeps its original replay frontier"
        );
        assert!(codex_tui_rebind_crossed_provider_turn(
            tmux,
            Some(&state),
            evidence,
        ));
        let repeated_prompt = serde_json::json!({
            "timestamp": "2026-07-11T04:22:00.000Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "initial external prompt"}],
                "id": "repeated-user"
            }
        });
        std::fs::write(
            &rollout,
            format!("{old_prompt}\n{completion}\n{repeated_prompt}\n"),
        )
        .expect("write repeated-prompt rollout");
        let repeated_evidence = codex_tui_rebind_prompt_replay_evidence(
            rollout.to_str().unwrap(),
            "initial external prompt",
            Some(&state.started_at),
            Some(state.turn_source),
        );
        assert!(
            repeated_evidence.later_user_prompt_after_match(),
            "the persisted row timestamp keeps a repeated later prompt from replacing the original matching boundary"
        );
        assert_ne!(
            repeated_evidence.persisted_prompt_offset,
            repeated_evidence.latest_user_prompt_offset
        );

        let unmatched_evidence = codex_tui_rebind_prompt_replay_evidence(
            rollout.to_str().unwrap(),
            "missing prompt",
            Some(&state.started_at),
            Some(state.turn_source),
        );
        assert!(
            !codex_tui_rebind_crossed_provider_turn(tmux, Some(&state), unmatched_evidence),
            "a later user entry without a matching persisted prompt is not enough proof to discard an existing render seed"
        );

        std::fs::write(&rollout, format!("{old_prompt}\n{completion}\n"))
            .expect("write same-turn rollout");
        let same_turn_evidence = codex_tui_rebind_prompt_replay_evidence(
            rollout.to_str().unwrap(),
            "initial external prompt",
            Some(&state.started_at),
            Some(state.turn_source),
        );
        assert!(
            !codex_tui_rebind_crossed_provider_turn(tmux, Some(&state), same_turn_evidence,),
            "a same-turn completion and advanced EOF cursor must preserve its render seed"
        );

        state.output_path = Some("/tmp/raw-codex-rollout.jsonl".to_string());
        assert!(
            !codex_tui_rebind_crossed_provider_turn(tmux, Some(&state), evidence,),
            "raw-rollout rows already carry their own monotonic cursor and do not restore a normalized render seed"
        );
    }

    #[test]
    fn managed_rebind_anchors_first_matching_prompt_after_row_birth() {
        let _guard = lock_test_env();
        let tmp = tempfile::tempdir().expect("tempdir");
        let _root = EnvGuard::set_path("AGENTDESK_ROOT_DIR", tmp.path());
        let tmux = "AgentDesk-codex-adk-cdx-4455-managed";
        let normalized_relay = crate::services::tmux_common::session_temp_path(tmux, "jsonl");
        let mut state = inflight::InflightTurnState::new(
            ProviderKind::Codex,
            1_479_671_301_387_059_200,
            Some("adk-cdx".to_string()),
            343_742_347_365_974_026,
            1_525_345_488_264_499_270,
            1_525_358_225_392_664_636,
            "repeat me".to_string(),
            Some("provider-session".to_string()),
            Some(tmux.to_string()),
            Some(normalized_relay),
            None,
            0,
        );
        state.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
        state.turn_source = inflight::TurnSource::Managed;
        state.started_at = chrono::DateTime::parse_from_rfc3339("2026-07-11T03:38:39Z")
            .expect("fixed UTC timestamp")
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();

        let earlier_same = serde_json::json!({
            "timestamp": "2026-07-11T03:00:00.000Z",
            "type": "response_item",
            "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "repeat me"}], "id": "earlier"}
        });
        let own_prompt = serde_json::json!({
            "timestamp": "2026-07-11T03:38:40.000Z",
            "type": "response_item",
            "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "repeat me"}], "id": "own"}
        });
        let completion = serde_json::json!({
            "timestamp": "2026-07-11T03:39:10.000Z",
            "type": "response_item",
            "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "done"}], "id": "assistant"}
        });
        let later_different = serde_json::json!({
            "timestamp": "2026-07-11T04:21:00.000Z",
            "type": "response_item",
            "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "next turn"}], "id": "later"}
        });
        let later_same = serde_json::json!({
            "timestamp": "2026-07-11T04:22:00.000Z",
            "type": "response_item",
            "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "repeat me"}], "id": "repeated"}
        });
        let rollout = tmp.path().join("managed-rollout.jsonl");

        std::fs::write(
            &rollout,
            format!("{earlier_same}\n{own_prompt}\n{completion}\n{later_different}\n"),
        )
        .expect("write later managed turn");
        let evidence = codex_tui_rebind_prompt_replay_evidence(
            rollout.to_str().unwrap(),
            &state.user_text,
            Some(&state.started_at),
            Some(state.turn_source),
        );
        assert!(codex_tui_rebind_crossed_provider_turn(
            tmux,
            Some(&state),
            evidence
        ));
        let own_prompt_end = (serde_json::to_string(&earlier_same).unwrap().len()
            + 1
            + serde_json::to_string(&own_prompt).unwrap().len()
            + 1) as u64;
        assert_eq!(
            evidence.persisted_prompt_offset,
            Some(own_prompt_end),
            "a managed row is born before prompt injection, so the first matching post-birth prompt owns the row"
        );

        std::fs::write(
            &rollout,
            format!("{earlier_same}\n{own_prompt}\n{completion}\n{later_same}\n"),
        )
        .expect("write repeated later managed prompt");
        let repeated = codex_tui_rebind_prompt_replay_evidence(
            rollout.to_str().unwrap(),
            &state.user_text,
            Some(&state.started_at),
            Some(state.turn_source),
        );
        assert!(
            repeated.later_user_prompt_after_match(),
            "the first matching prompt after row birth remains the persisted managed prompt"
        );
        assert_ne!(
            repeated.persisted_prompt_offset,
            repeated.latest_user_prompt_offset
        );

        std::fs::write(
            &rollout,
            format!("{earlier_same}\n{own_prompt}\n{completion}\n"),
        )
        .expect("write same managed turn");
        let same_turn = codex_tui_rebind_prompt_replay_evidence(
            rollout.to_str().unwrap(),
            &state.user_text,
            Some(&state.started_at),
            Some(state.turn_source),
        );
        assert!(!same_turn.later_user_prompt_after_match());

        let untimed_own = serde_json::json!({
            "type": "response_item",
            "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "repeat me"}], "id": "untimed-own"}
        });
        std::fs::write(&rollout, format!("{earlier_same}\n{untimed_own}\n"))
            .expect("write untimed managed prompt");
        let untimed = codex_tui_rebind_prompt_replay_evidence(
            rollout.to_str().unwrap(),
            &state.user_text,
            Some(&state.started_at),
            Some(state.turn_source),
        );
        assert_eq!(untimed.persisted_prompt_offset, None);
        assert_eq!(untimed.replay_start_offset, None);
        assert!(
            !codex_tui_rebind_crossed_provider_turn(tmux, Some(&state), untimed),
            "missing prompt timestamps must preserve the seed and durable cursor instead of guessing"
        );
    }
}
