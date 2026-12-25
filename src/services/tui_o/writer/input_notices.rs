//! Native input identity and provenance; the writer owns Claude terminal-input notices.

// Test builds open it to the admission tests mounted in the discord-layer test host.
#[cfg(unix)]
pub(super) mod absorption;
#[cfg(not(any(test, feature = "test-support")))]
pub(super) mod admission;
#[cfg(any(test, feature = "test-support"))]
pub mod admission;
pub(super) mod evidence;
pub(super) mod ownership;

pub(super) type NativeNoticeLookup = ownership::Lookup<NoticeOrigin>;

use std::collections::HashMap;

use sha2::{Digest, Sha256};

use super::pieces::PieceWork;
use crate::services::discord::session_notice::input_notice;
use crate::services::tui_input::human_frame::history::{self, ObservedAttempt};
use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider, UnitKey, UnitKind};
pub use crate::services::tui_o::store::ledger::input_notices::NoticeOrigin;
use crate::services::tui_o::store::ledger::input_notices::RecordId;
use crate::services::tui_prompt_dedupe;
pub(crate) use crate::services::tui_prompt_dedupe::ClaudeWriterInput as NativeInput;

// Entries deduplicate logs. Only an active ownership wait has a start time.
pub(super) type NoticePending = HashMap<RecordId, (String, Option<tokio::time::Instant>)>;

/// The writer derives Claude terminal-input notices only where the channel's transcript turns
/// were confirmed; other channels keep their live owner.
pub(crate) fn writer_owns(channel: u64, provider: ShadowProvider) -> bool {
    provider == ShadowProvider::Claude
        && crate::services::tui_o::turn_mode::transcript_turns(channel)
}

/// The live relay leaves a notice to the writer only once the writer's frozen legacy cohort is
/// durable, so every input it still announced before that stays inside the cohort.
pub fn writer_posts(channel: u64, provider: ShadowProvider) -> bool {
    writer_owns(channel, provider) && handed_over(channel)
}

fn handed_over(channel: u64) -> bool {
    use std::sync::{Mutex, OnceLock, PoisonError};
    static RECORDED: OnceLock<Mutex<std::collections::HashSet<(std::path::PathBuf, u64)>>> =
        OnceLock::new();
    let Some(root) = crate::config::runtime_root() else {
        return false;
    };
    let recorded = RECORDED.get_or_init(Default::default);
    let key = (root, channel);
    if (recorded.lock().unwrap_or_else(PoisonError::into_inner)).contains(&key) {
        return true;
    }
    let found =
        crate::services::tui_o::store::input_notice_floor::migration_recorded(&key.0, channel);
    if found {
        (recorded.lock().unwrap_or_else(PoisonError::into_inner)).insert(key);
    }
    found
}

/// Discord input by its frame.
pub(crate) fn discord_input(prompt: &str) -> bool {
    tui_prompt_dedupe::is_discord_relayed_user_prompt(prompt)
}

pub(crate) fn native_input(row: &serde_json::Value) -> Option<NativeInput> {
    tui_prompt_dedupe::extract_claude_writer_input_with_entry_id(row)
}

impl NativeInput {
    /// The notice of an input of the class the writer owns, headed by where it came from.
    pub(crate) fn notice(&self) -> Option<String> {
        if self.scheduled {
            input_notice::scheduled_input_notice_content(&self.prompt)
        } else {
            input_notice::input_notice_content(&self.prompt)
        }
    }

    /// The typed-header notice the hook path posted for a scheduled fire whose row it could
    /// not read in time, while it was the live owner.
    pub(crate) fn legacy_typed_notice(&self) -> Option<String> {
        (self
            .scheduled
            .then(|| input_notice::input_notice_content(&self.prompt)))
        .flatten()
    }
}

/// These native rows carry a type token. Other rows can skip the notice parse.
fn may_be_input(line: &[u8]) -> bool {
    line.split(|&byte| byte == b'"')
        .any(|token| matches!(token, b"user" | b"queued_command" | b"absorbed_mid_turn"))
}

/// Only a row that may become a notice needs its binding origin, which reads the whole binding log.
pub(crate) fn needs_origin(record: &CapturedRecord) -> bool {
    may_be_input(&record.line)
        && serde_json::from_slice(&record.line)
            .ok()
            .and_then(|value| native_input(&value))
            .is_some_and(|input| !discord_input(&input.prompt) && input.notice().is_some())
}

enum NoticeOwnership {
    Known,
    KnownCommand,
    Pending,
    Unowned,
}

fn exact_notice_owner(
    native: Option<&NativeNoticeLookup>,
    origin: &NoticeOrigin,
    prompt: &str,
    input_uuid: &str,
    command_uuid: Option<&str>,
    absorbed: bool,
) -> Result<NoticeOwnership, String> {
    if let Some(lookup) = native {
        use ownership::NoticeOwner;
        match lookup(origin, prompt, input_uuid, command_uuid)? {
            NoticeOwner::Injected => return Ok(NoticeOwnership::Known),
            NoticeOwner::Pending | NoticeOwner::Busy => return Ok(NoticeOwnership::Pending),
            NoticeOwner::Unowned => return Ok(NoticeOwnership::Unowned),
            NoticeOwner::Other => {}
        }
    }
    observed_notice_attempt(
        &origin.logical_session,
        std::slice::from_ref(&prompt.to_owned()),
        input_uuid,
        command_uuid,
        absorbed,
    )
}

fn observed_notice_attempt(
    session: &str,
    prompts: &[String],
    input_uuid: &str,
    command_row_uuid: Option<&str>,
    absorbed: bool,
) -> Result<NoticeOwnership, String> {
    let row = command_row_uuid.unwrap_or(input_uuid);
    let observed = |uuid| history::observed_attempt_checked("claude", session, prompts, Some(uuid));
    let attempt = if absorbed {
        history::observed_attempt_checked("claude", session, prompts, None)?
    } else {
        observed(row)?
    };
    Ok(match attempt {
        ObservedAttempt::Known(_) if command_row_uuid.is_some() => NoticeOwnership::KnownCommand,
        ObservedAttempt::Known(_) => NoticeOwnership::Known,
        ObservedAttempt::Pending
            if row != input_uuid && matches!(observed(input_uuid)?, ObservedAttempt::Known(_)) =>
        {
            NoticeOwnership::Known
        }
        ObservedAttempt::Pending => NoticeOwnership::Pending,
        ObservedAttempt::None => NoticeOwnership::Unowned,
    })
}

#[derive(Default)]
pub struct Projection {
    enabled: bool,
    pub(super) native: Option<NativeNoticeLookup>,
    seals: HashMap<UnitKey, [u8; 32]>,
    pending: Vec<crate::services::tui_o::store::ledger::input_notices::NoticeEvidence>,
}

impl Projection {
    pub(crate) fn enabled(&self) -> bool {
        self.enabled
    }

    pub(crate) fn for_provider(channel: u64, provider: ShadowProvider) -> Self {
        Self {
            enabled: writer_owns(channel, provider),
            ..Self::default()
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn for_tests() -> Self {
        Self {
            enabled: true,
            ..Self::default()
        }
    }

    pub(crate) fn project(
        &mut self,
        channel: u64,
        provider: ShadowProvider,
        record: &CapturedRecord,
        origin: Result<NoticeOrigin, String>,
    ) -> Result<Option<PieceWork>, String> {
        if !self.enabled || provider != ShadowProvider::Claude || !may_be_input(&record.line) {
            return Ok(None);
        }
        let value = serde_json::from_slice(&record.line)
            .map_err(|error| format!("input notice record at {}: {error}", record.start))?;
        let Some(input) = native_input(&value) else {
            return Ok(None);
        };
        if discord_input(&input.prompt) {
            return Ok(None);
        }
        let Some(payload) = input.notice() else {
            return Ok(None);
        };
        let NativeInput {
            prompt,
            uuid,
            command_row_uuid,
            ..
        } = input;
        let native_key = uuid.ok_or("input notice has no native user UUID")?;
        let origin = origin?;
        if origin.record.start != record.start
            || origin.record.end != record.end
            || origin.logical_session.trim().is_empty()
            || origin.binding_seq == 0
            || origin.execution_nonce.trim().is_empty()
        {
            return Err("input notice has incomplete original provenance".into());
        }
        match exact_notice_owner(
            self.native.as_ref(),
            &origin,
            &prompt,
            &native_key,
            command_row_uuid.as_deref(),
            tui_prompt_dedupe::is_claude_absorbed_remove(&value),
        )? {
            NoticeOwnership::Known => return Ok(None),
            // Keep the physical receipt row until ownership settles the original input key.
            NoticeOwnership::KnownCommand => {
                return Err("input notice awaiting ownership settlement".into());
            }
            NoticeOwnership::Pending => {
                return Err("input notice injection ownership pending".into());
            }
            NoticeOwnership::Unowned => {}
        }
        let unit_key = UnitKey {
            channel_id: channel,
            provider,
            native_key,
            kind: UnitKind::InputNotice,
        };
        // Display splitting consumes boundary newlines, so identity seals the extracted bytes.
        let digest: [u8; 32] = Sha256::digest(prompt.as_bytes()).into();
        match self.seals.get(&unit_key) {
            Some(sealed) if sealed == &digest => return Ok(None),
            Some(_) => return Err("input notice UUID changed its content".into()),
            None => {
                self.seals.insert(unit_key.clone(), digest);
            }
        }
        Ok(Some(PieceWork {
            tool_card_members: Vec::new(),
            output_origin: None,
            unit_key,
            index: 0,
            payload,
            notice_origin: Some(Box::new(origin)),
            reply: None,
        }))
    }
}

#[cfg(test)]
mod tests;
