use std::io::Read;

use crate::services::codex_tui::rollout_index::strict_parent_session;
use crate::services::tui_o::shadow::capture::{file_identity, stat};
use crate::services::tui_o::shadow::{MAX_READ_BYTES, SourceId};
use crate::services::tui_o::writer::codex_adoption::Parse;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::services::tui_o::writer::late_adopt) enum Verdict {
    /// Every byte is a complete record O may read from offset 0 with no Legacy body before it.
    Eligible(Prefix),
    /// The file ends inside a record or could not be read; the same rollout is judged again.
    Wait(String),
    /// The rollout holds output, a turn end, another turn, or an unjudgeable record.
    Refuse(String),
}

/// The judged bytes, so a later judgement can tell whether anything changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::services::tui_o::writer::late_adopt) struct Prefix {
    pub(in crate::services::tui_o::writer::late_adopt) len: u64,
    pub(in crate::services::tui_o::writer::late_adopt) sha256: String,
    /// End of the first user prompt's record, once one is written.
    pub(in crate::services::tui_o::writer::late_adopt) prompt_end: Option<u64>,
}

pub(super) fn judge(source: &SourceId) -> Verdict {
    let shown = source.path.display();
    if stat::path(&source.path).is_ok_and(|meta| meta.len() > MAX_READ_BYTES) {
        return Verdict::Refuse(format!(
            "source {shown} holds more than {MAX_READ_BYTES} bytes"
        ));
    }
    let scanned = match source.scan_rollout(MAX_READ_BYTES) {
        Ok(scanned) => scanned,
        Err(detail) => return Verdict::Wait(detail),
    };
    if scanned.file.1 != source.ino {
        return Verdict::Refuse(format!("source {shown} was replaced"));
    }
    let prompt_end = match scanned.unanswered_prompt_end() {
        Ok(prompt_end) => prompt_end,
        Err(detail) => return Verdict::Refuse(detail),
    };
    if scanned.len == 0 || scanned.prefix != Parse::Strict {
        return Verdict::Wait("the rollout has no session_meta or ends inside a record".into());
    }
    match strict_parent_session(&source.path, &source.session_id) {
        Ok(()) => Verdict::Eligible(Prefix {
            len: scanned.len,
            sha256: scanned.hash,
            prompt_end,
        }),
        Err(error) if error.kind() == std::io::ErrorKind::Other => {
            Verdict::Refuse(error.to_string())
        }
        Err(error) => Verdict::Wait(error.to_string()),
    }
}

pub(in crate::services::tui_o::writer::late_adopt) fn read(
    source: &SourceId,
) -> Result<Vec<u8>, Verdict> {
    read_identity(source, false)
}

pub(in crate::services::tui_o::writer::late_adopt) fn read_identity(
    source: &SourceId,
    strict: bool,
) -> Result<Vec<u8>, Verdict> {
    let shown = source.path.display();
    let wait = |error: std::io::Error| Verdict::Wait(format!("source {shown}: {error}"));
    let file = std::fs::File::open(&source.path).map_err(wait)?;
    let meta = stat::file(&file).map_err(wait)?;
    if file_identity(&meta).1 != source.ino || (strict && file_identity(&meta).0 != source.dev) {
        return Err(Verdict::Refuse(format!("source {shown} was replaced")));
    }
    let mut bytes = Vec::new();
    file.take(MAX_READ_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(wait)?;
    match bytes.len() as u64 {
        len if len > MAX_READ_BYTES => Err(Verdict::Refuse(format!(
            "source {shown} holds more than {MAX_READ_BYTES} bytes"
        ))),
        _ => Ok(bytes),
    }
}

#[cfg(test)]
#[path = "prefix_tests.rs"]
mod tests;
