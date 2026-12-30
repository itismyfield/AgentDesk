use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::domain::provider::ProviderKind;
use crate::services::provider_output_guard::{ProviderOutputVerdict, inspect_provider_output};
use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, execution_context};

pub(crate) const CLAUDE_HOOK_BLOCK_REASON: &str =
    "내부 제어 데이터가 섞인 응답입니다. 원문을 출력하지 말고 안전한 최종 답변을 다시 작성하세요.";
const MAX_TRANSCRIPT_TAIL_BYTES: usize = 4 * 1024 * 1024;

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum HookOutputGuardError {
        MissingProjectsRoot => "missing_projects_root",
        MissingTranscriptPath => "missing_transcript_path",
        InvalidProjectsRoot => "invalid_projects_root",
        InvalidTranscriptPath => "invalid_transcript_path",
        OutsideProjectsRoot => "outside_projects_root",
        ExecutionMismatch => "execution_mismatch",
        NotRegularFile => "not_regular_file",
        ReadFailed => "read_failed",
        OversizedTailRecord => "oversized_tail_record",
        InvalidUtf8 => "invalid_utf8",
        MalformedJsonl => "malformed_jsonl",
        MissingAssistantText => "missing_assistant_text",
    }
    pub(crate) fn as_str(self) -> &'static str
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HookOutputInspection {
    pub(crate) verdict: ProviderOutputVerdict,
    pub(crate) byte_len: usize,
    pub(crate) char_len: usize,
}

pub fn configured_claude_projects_root() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".claude")))
        .map(|root| root.join("projects"))
}

pub(crate) fn inspect_claude_hook_output(
    payload: &Value,
    projects_root: Option<&Path>,
    context: Option<&BindingContext>,
    routed: &str,
    native: &str,
) -> Result<HookOutputInspection, HookOutputGuardError> {
    let transcript_path = payload
        .get("transcript_path")
        .or_else(|| payload.get("transcriptPath"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or(HookOutputGuardError::MissingTranscriptPath)?;
    let path = Path::new(transcript_path);
    if let Some(claim) = context
        && let Ok(saved) = execution_context("claude", &claim.execution_nonce)
        && let Some(root) = saved.provider_root.as_deref()
    {
        if &saved != claim
            || saved.owner_runtime_root
                != crate::services::session_host::current_tmux_owner_marker()
            || !matches_session(&saved, routed, native)
        {
            return Err(HookOutputGuardError::ExecutionMismatch);
        }
        return inspect_claude_transcript(path, root, Some(native));
    }
    let root = projects_root.ok_or(HookOutputGuardError::MissingProjectsRoot)?;
    inspect_claude_transcript(path, root, None)
}

fn matches_session(saved: &BindingContext, routed: &str, native: &str) -> bool {
    let expected = saved.expected_native_session_id.as_deref();
    if routed != native && expected != Some(routed) {
        return false;
    }
    if expected == Some(native) {
        return true;
    }
    saved.channel_id.is_some_and(|channel| {
        crate::services::tui_prompt_dedupe::binding_events::claude_history(
            channel,
            &saved.tmux_session,
            Some(&saved.execution_nonce),
        )
        .is_ok_and(|(pin, history)| {
            history.complete
                && history.awaiting.is_none()
                && history.current.is_some_and(|visit| {
                    visit.session == native && pin.is_some() && visit.pin == pin
                })
        })
    })
}

pub(crate) fn inspect_claude_transcript(
    transcript_path: &Path,
    projects_root: &Path,
    native: Option<&str>,
) -> Result<HookOutputInspection, HookOutputGuardError> {
    let canonical_root = projects_root
        .canonicalize()
        .map_err(|_| HookOutputGuardError::InvalidProjectsRoot)?;
    let canonical_transcript = transcript_path
        .canonicalize()
        .map_err(|_| HookOutputGuardError::InvalidTranscriptPath)?;
    if !canonical_transcript.starts_with(&canonical_root) {
        return Err(HookOutputGuardError::OutsideProjectsRoot);
    }
    if let Some(native) = native
        && !super::source_verify::is_top_level_transcript(
            &canonical_root,
            &canonical_transcript,
            native,
        )
    {
        return Err(HookOutputGuardError::ExecutionMismatch);
    }

    let mut file =
        File::open(&canonical_transcript).map_err(|_| HookOutputGuardError::ReadFailed)?;
    let metadata = file
        .metadata()
        .map_err(|_| HookOutputGuardError::ReadFailed)?;
    if !metadata.file_type().is_file() {
        return Err(HookOutputGuardError::NotRegularFile);
    }
    let start = metadata
        .len()
        .saturating_sub(MAX_TRANSCRIPT_TAIL_BYTES as u64);
    file.seek(SeekFrom::Start(start))
        .map_err(|_| HookOutputGuardError::ReadFailed)?;
    let mut bytes = Vec::with_capacity(MAX_TRANSCRIPT_TAIL_BYTES);
    file.take(MAX_TRANSCRIPT_TAIL_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| HookOutputGuardError::ReadFailed)?;
    if bytes.len() > MAX_TRANSCRIPT_TAIL_BYTES {
        return Err(HookOutputGuardError::OversizedTailRecord);
    }
    if start > 0 {
        let first_newline = bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .ok_or(HookOutputGuardError::OversizedTailRecord)?;
        bytes.drain(..=first_newline);
    }
    let tail = std::str::from_utf8(&bytes).map_err(|_| HookOutputGuardError::InvalidUtf8)?;
    let assistant_text = latest_assistant_text(tail)?;
    Ok(HookOutputInspection {
        verdict: inspect_provider_output(&ProviderKind::Claude, &assistant_text),
        byte_len: assistant_text.len(),
        char_len: assistant_text.chars().count(),
    })
}

fn latest_assistant_text(tail: &str) -> Result<String, HookOutputGuardError> {
    let mut latest = None;
    for line in tail.lines().filter(|line| !line.trim().is_empty()) {
        let record: Value =
            serde_json::from_str(line).map_err(|_| HookOutputGuardError::MalformedJsonl)?;
        if record.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(message) = record.get("message") else {
            continue;
        };
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(blocks) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        let text = blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        if !text.is_empty() {
            latest = Some(text);
        }
    }
    latest.ok_or(HookOutputGuardError::MissingAssistantText)
}
