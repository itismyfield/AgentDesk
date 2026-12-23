use crate::services::maintenance::runtime_retention;
use crate::services::provider::ProviderKind;
use crate::services::tui_prompt_dedupe::{TuiPromptAnchor, clear_prompt_anchor_for_response};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::{fs, io, path::Path};

mod state;
#[cfg(unix)]
pub(in crate::services::discord) use state::no_pending_channel_start;
#[cfg(any(test, feature = "test-support"))]
pub use state::{
    PENDING_START_MAX_CLAIM_ATTEMPTS, PendingStartState, delete, mark_absent,
    pending_synthetic_start_abandoned, persist, records_for_channel, reset_present_for_tests, root,
};
pub use state::{
    TuiDirectPendingStart, discard_legacy_waiting, load_all,
    pending_synthetic_start_blocks_idle_kickoff, pending_synthetic_start_present, turn_retirement,
};

pub fn holds_for_retention(
    provider: &ProviderKind,
    channel: u64,
    anchor: Option<u64>,
) -> io::Result<bool> {
    let root = state::root().ok_or_else(|| io::Error::other("pending-start root unavailable"))?;
    let provider = provider.as_str();
    let prefix = format!("{provider}_{channel}_");
    let checked = |path: &Path| {
        runtime_retention::checked_owner_file(path, |record: &TuiDirectPendingStart| {
            record.provider == provider
                && record.channel_id == channel
                && path.file_name().is_some_and(|name| {
                    name == format!("{prefix}{}.json", record.anchor_message_id).as_str()
                })
        })
    };
    if let Some(anchor) = anchor {
        return checked(&root.join(format!("{prefix}{anchor}.json")));
    }

    // An episode without an anchor ID can only be checked at channel scope.
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(".json"))
            && checked(&entry.path())?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn release_prompt_anchor_slot(record: &TuiDirectPendingStart) -> bool {
    clear_prompt_anchor_for_response(
        &record.provider,
        &record.tmux_session_name,
        TuiPromptAnchor {
            channel_id: record.channel_id,
            message_id: record.anchor_message_id,
        },
    )
}

#[cfg(test)]
mod tests;
