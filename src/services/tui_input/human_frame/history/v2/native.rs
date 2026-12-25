//! Native input evidence stays attached to its original registration through projection.
use super::*;
pub use crate::domain::human_input::native_source::{Episode, Ticket};
#[cfg(unix)]
#[path = "native_barrier.rs"]
pub(crate) mod barrier;
#[path = "native_closed_episode.rs"]
mod closed_episode;
#[cfg(unix)]
#[path = "native_control.rs"]
pub mod control;
#[cfg(unix)]
#[path = "native_proof.rs"]
pub mod proof;
#[path = "native_validation.rs"]
mod validation;

#[cfg(unix)]
#[derive(Clone, serde::Serialize)]
pub struct EvidenceRegistration {
    pub namespace: String,
    pub ticket: Ticket,
    pub frame_hash: String,
    #[serde(skip)]
    pub devices: Vec<u64>,
    #[serde(skip)]
    pub exact_frame_hash: String,
    pub receipts: Vec<String>,
    #[serde(skip)]
    pub candidate: bool,
    #[serde(skip)]
    pub absorbed_membership: Option<(u64, u64)>,
    #[serde(skip)]
    pub not_sent: bool,
    /// The unsettled registration's stored barrier, read-only input to a supersession candidate.
    #[serde(skip)]
    pub barrier: Option<barrier::Barrier>,
}

/// Whether two identities read at one path name one file: a reboot may renumber the volume's
/// device, never the inode.
pub(in super::super) fn same_file_at_path(a: [u64; 2], b: [u64; 2]) -> bool {
    use crate::services::tui_o::shadow::capture::FileMatch;
    FileMatch::between(a.into(), b.into()) != FileMatch::Other
}

#[cfg(unix)]
pub(crate) fn same_registered_file(a: [u64; 2], b: [u64; 2], devices: &[u64]) -> bool {
    same_file_at_path(a, b)
        && (a[0] == b[0] || (devices.contains(&a[0]) && devices.contains(&b[0])))
}

#[cfg(unix)]
#[path = "native_fingerprint.rs"]
mod fingerprint;
#[cfg(unix)]
pub use fingerprint::*;

#[cfg(unix)]
pub fn frame_hashes(text: &str) -> Vec<String> {
    super::super::class_hashes(text)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Intent {
    Primary(Episode),
    Follower,
}

impl Intent {
    pub fn attribution(&self, sources: &[String]) -> serde_json::Value {
        serde_json::json!({"sources": sources, "native_intent": self})
    }

    pub fn episode(&self, primary: u64) -> Result<Option<Episode>, String> {
        match self {
            Self::Primary(episode)
                if episode.user_message_id != primary
                    || primary == 0
                    || episode.turn_nonce.is_empty()
                    || episode.generation == 0 =>
            {
                Err("native primary intent mismatch".into())
            }
            Self::Primary(episode) => Ok(Some(episode.clone())),
            Self::Follower => Ok(None),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    Executed,
    WithdrawnNotExecuted,
    TransferredUnverified,
    Cancelled,
    OperatorReleased,
    Failed,
}

impl Disposition {
    pub fn ran(&self) -> bool {
        matches!(self, Self::Executed | Self::Failed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub disposition: Disposition,
    pub range: Option<[u64; 2]>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settlement {
    pub ticket: Ticket,
    pub outcome: Option<Outcome>,
    #[serde(default)]
    pub withdrawal_notice: bool,
    #[serde(default)]
    pub cleanup_complete: bool,
    #[serde(default)]
    pub(crate) warned: bool,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Outcome {
    pub(super) fn valid(&self) -> bool {
        self.range.map_or_else(
            || !self.disposition.ran() && self.disposition != Disposition::WithdrawnNotExecuted,
            |range| range[0] < range[1],
        )
    }
}

impl Settlement {
    pub fn not_sent(&self) -> bool {
        self.extra.is_true("not_sent")
    }
}

#[cfg(unix)]
#[derive(Clone, Serialize, Deserialize)]
pub struct RestoredRecord {
    pub namespace: String,
    pub settlement: Settlement,
    pub(super) registration: Registration,
    #[serde(default)]
    pub(super) entry: Option<Entry>,
}

#[cfg(unix)]
impl RestoredRecord {
    pub fn decode_for_activation(value: Value) -> Result<Self, String> {
        let record: Self = serde_json::from_value(value).map_err(|e| e.to_string())?;
        record
            .settlement
            .validate_for_activation(&record.registration)?;
        record.validate_registration()?;
        if !record
            .namespace
            .split_once('/')
            .is_some_and(|(provider, token)| {
                !provider.is_empty()
                    && !token.is_empty()
                    && !token.contains('/')
                    && record.settlement.ticket.key.provider() == Some(provider)
            })
        {
            return Err("native activation ticket scope invalid".into());
        }
        if let Some(source) = &record.settlement.ticket.source {
            source.validate_stored_identity(&record.settlement.ticket.key)?;
        }
        Ok(record)
    }

    fn validate_registration(&self) -> Result<(), String> {
        if self.namespace.is_empty()
            || self.namespace != self.registration.namespace
            || self.registration.native_settlement.as_ref() != Some(&self.settlement)
            || (self.settlement.cleanup_complete
                && self.settlement.outcome.is_none()
                && !self.settlement.closed_episode_acked())
        {
            return Err("native custody registration mismatch".into());
        }
        if let Some(entry) = &self.entry {
            let source = self
                .registration
                .source
                .as_ref()
                .ok_or("native receipt source absent")?;
            let expected = self.registration.frame.bind(&self.registration.key, source);
            same_entry(&expected, entry)?;
            validate_events(entry)?;
        }
        Ok(())
    }
}

#[cfg(unix)]
mod boot_merge;
#[cfg(unix)]
use boot_merge::same_entry;

#[cfg(unix)]
fn validate_events(entry: &Entry) -> Result<(), String> {
    let mut seen = std::collections::HashMap::new();
    for event in &entry.events {
        if event.kind.is_empty()
            || !event.key.starts_with(&format!("{}:", event.kind))
            || event
                .row
                .as_ref()
                .is_some_and(|row| row.is_empty() || event.key != format!("{}:{row}", event.kind))
        {
            return Err("native receipt event malformed".into());
        }
        let identity = (&event.kind, &event.row);
        if seen
            .insert(&event.key, identity)
            .is_some_and(|prior| prior != identity)
        {
            return Err("native receipt event conflicts".into());
        }
    }
    Ok(())
}
