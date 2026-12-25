use super::herdr_host::UnconfiguredHerdrHost;
use super::model::HostKind;
use super::process_host::ProcessHost;
use super::traits::InteractiveSessionHost;
use crate::services::agent_protocol::RuntimeHandoffKind;

/// One host-location witness as its reader saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostWitness {
    /// The reader confirmed nothing is recorded.
    Absent,
    /// `target` is the host session id (pane id for Herdr) when the witness names one.
    Known {
        kind: HostKind,
        target: Option<String>,
    },
    /// Present but unparsable, truncated or naming a host this binary does not know.
    Unrecognized(String),
    /// Not read, or the read failed; never taken as absent.
    ReadFailed(String),
    /// Sessions record only: the row was found and has no hosted record.
    LegacyRow,
    /// Sessions record only: no row matched, which never proves a legacy session.
    NoRow,
    /// Sessions record only: the key matched diverging rows or a foreign owner.
    RowConflict(String),
    /// Sessions record only: a retired Herdr record, read as the Herdr witness it holds unless
    /// the host marker shows its session came back to tmux.
    Retired(Box<HostWitness>),
}

/// Evidence an injected source read for one target. Start from `unread()` so a
/// witness the source skipped stays fail-closed instead of reading as absent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTargetEvidence {
    /// Full key of the matched sessions row.
    pub session_key: Option<String>,
    /// Name the row records for a tmux/process host; never used for Herdr.
    pub session_name: Option<String>,
    pub session_record: HostWitness,
    pub host_marker: HostWitness,
    /// Turn-bound kind the caller read itself, such as a cancel token's.
    pub durable_runtime_kind: Option<RuntimeHandoffKind>,
    pub runtime_kind_marker: Option<RuntimeHandoffKind>,
    pub process_registry_hit: bool,
}

impl SessionTargetEvidence {
    pub fn unread() -> Self {
        let unread = || HostWitness::ReadFailed("not read".to_string());
        Self {
            session_key: None,
            session_name: None,
            session_record: unread(),
            host_marker: unread(),
            durable_runtime_kind: None,
            runtime_kind_marker: None,
            process_registry_hit: false,
        }
    }
}

static PROCESS_HOST: ProcessHost = ProcessHost;
static UNCONFIGURED_HERDR_HOST: UnconfiguredHerdrHost = UnconfiguredHerdrHost;

/// Herdr gets the boot registry's one local endpoint, read-only since input goes through its
/// gate; without exactly one it gets the fail-closed host, never a default socket.
pub fn host_for(kind: HostKind) -> &'static dyn InteractiveSessionHost {
    match kind {
        HostKind::Process => &PROCESS_HOST,
        HostKind::Herdr => super::herdr_registry::registry()
            .sole_host()
            .unwrap_or(&UNCONFIGURED_HERDR_HOST),
    }
}
