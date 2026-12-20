//! The saved Codex inflight row fields absence checks read, through the inflight store's reader.

use std::sync::OnceLock;

/// The fields `InflightTurnIdentity` compares to name one turn.
#[derive(Clone, PartialEq, Eq)]
pub struct TurnIdentity {
    pub user_msg_id: u64,
    pub started_at: String,
    pub tmux_session_name: Option<String>,
    pub turn_start_offset: Option<u64>,
}

pub struct CodexRow {
    pub provider: String,
    pub channel_id: u64,
    pub request_owner_user_id: u64,
    pub turn_nonce: Option<String>,
    pub identity: TurnIdentity,
}

type Reader = fn(u64) -> Result<Option<CodexRow>, String>;

struct ChannelSource {
    read: Reader,
    writer_owned: fn(u64) -> bool,
}

static READER: OnceLock<ChannelSource> = OnceLock::new();

/// Installs the inflight store's read-only load; the first install wins.
pub fn install(read: Reader, writer_owned: fn(u64) -> bool) {
    let _ = READER.set(ChannelSource { read, writer_owned });
}

pub(super) fn writer_owned(channel: u64) -> bool {
    READER
        .get()
        .is_some_and(|source| (source.writer_owned)(channel))
}

/// Whether a reader is installed in this process, so entry tests can observe the install.
#[cfg(any(test, feature = "test-support"))]
pub fn installed_for_test() -> bool {
    READER.get().is_some()
}

/// The channel's saved Codex row, read without repair; an uninstalled reader reads as an error.
pub(super) fn load_read_only(channel: u64) -> Result<Option<CodexRow>, String> {
    load_read_only_with(channel, READER.get().map(|source| source.read))
}

pub(super) fn load_read_only_with(
    channel: u64,
    read: Option<Reader>,
) -> Result<Option<CodexRow>, String> {
    let read = read.ok_or("codex inflight reader not installed")?;
    read(channel)
}
