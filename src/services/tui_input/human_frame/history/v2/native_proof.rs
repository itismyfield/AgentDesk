use super::{Disposition, Ticket};
use crate::services::tui_o::shadow::capture::Fingerprint;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Run {
    pub start: u64,
    pub(crate) native_id: Option<String>,
    #[serde(skip)]
    pub(crate) classifier_task: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Evidence {
    pub namespace: String,
    pub ticket: Ticket,
    pub run: Option<Run>,
    pub range: (u64, u64),
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub absorbed_range: Option<(u64, u64)>,
    pub membership_range: Option<(u64, u64)>,
    pub membership_row: Option<String>,
    pub closer_range: Option<(u64, u64)>,
    pub disposition: Disposition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) supersedes: Option<super::barrier::Supersession>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<RawWitness>,
}

impl Run {
    pub(crate) fn task_opener(&self, start: u64) -> bool {
        self.classifier_task && self.start == start
    }
}

impl Evidence {
    pub fn task_refusal(&self) -> Option<[u64; 2]> {
        self.run
            .as_ref()?
            .task_opener(self.membership_range?.0)
            .then_some(self.closer_range?.into())
    }

    pub fn authenticates_interrupt(&self, digest: &str, row: &str) -> bool {
        self.supersedes
            .as_ref()
            .is_some_and(|proof| proof.barrier_digest == digest && proof.interrupt_row == row)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tail {
    pub through: u64,
    pub prefix_hash: String,
    pub fingerprint: Fingerprint,
    pub digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawWitness {
    pub version: u32,
    pub tail: Tail,
    pub aborted: bool,
    pub execution_nonce: String,
    pub registrations_fingerprint: String,
}

impl RawWitness {
    pub(crate) fn range(&self) -> (u64, u64) {
        (self.tail.through, self.tail.fingerprint.len)
    }

    pub fn seals(&self, evidence: &Evidence) -> bool {
        let kind = match self.aborted {
            true => Disposition::Cancelled,
            false => Disposition::Executed,
        };
        self.version == 1
            && self.tail.through < self.tail.fingerprint.len
            && self.tail.digest.len() == 64
            && evidence.closer_range == Some(self.range())
            && evidence.disposition == kind
            && evidence.ticket.source.as_ref().is_some_and(|source| {
                source.file[1] == self.tail.fingerprint.ino
                    && source.target["execution_nonce"] == self.execution_nonce
            })
    }
}
