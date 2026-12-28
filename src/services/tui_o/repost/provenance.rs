use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::identity::{PieceKey, marker, payload_sha256, piece_of};
use super::send::RepostIds;
use crate::domain::file_sync::fsync_parent_dir;
use crate::services::tui_o::shadow::UnitKey;
use crate::services::tui_o::store::ledger::{LedgerState, PieceOutcome, PieceRecord};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProvenanceEntry {
    Activated {
        generation: u64,
        frontier: u64,
    },
    Intent {
        serial: u64,
        unit_key: UnitKey,
        piece_index: u32,
        payload_sha256: String,
        generation: u64,
        nonce: String,
    },
    AdmissionPending {
        serial: u64,
    },
    Admitted {
        serial: u64,
    },
    BacklogReported {
        generation: u64,
        serials: Vec<u64>,
    },
}

impl ProvenanceEntry {
    pub fn intent(serial: u64, record: &PieceRecord, generation: u64) -> Option<Self> {
        let key = piece_of(record)?;
        let ids = RepostIds::for_piece(&marker(&key))?;
        Some(Self::Intent {
            serial,
            unit_key: key.unit().clone(),
            piece_index: key.piece_index(),
            payload_sha256: payload_sha256(&record.payload),
            generation,
            nonce: ids.nonce().to_owned(),
        })
    }
}

#[derive(Serialize, Deserialize)]
struct ProvenanceLine {
    at: DateTime<Utc>,
    entry: ProvenanceEntry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Activation {
    pub generation: u64,
    pub(crate) frontier: u64,
}

mod intent {
    use super::PieceKey;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Intent {
        pub(crate) key: Option<PieceKey>,
        pub(crate) payload_sha256: String,
        pub(crate) generation: u64,
    }
}

pub(crate) use intent::Intent;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Provenance {
    activations: BTreeMap<u64, u64>,
    intents: BTreeMap<u64, Intent>,
    pending: BTreeSet<u64>,
    admitted: BTreeSet<u64>,
    reported: BTreeSet<u64>,
}

impl Provenance {
    pub(crate) fn activation(&self) -> Option<Activation> {
        let (&generation, &frontier) = self.activations.last_key_value()?;
        Some(Activation {
            generation,
            frontier,
        })
    }

    pub(crate) fn sent_while_on(&self, serial: u64, generation: u64) -> bool {
        self.activations
            .get(&generation)
            .is_some_and(|&frontier| serial >= frontier)
    }

    pub(crate) fn intent(&self, serial: u64) -> Option<&Intent> {
        self.intents.get(&serial)
    }

    pub fn pending(&self) -> impl Iterator<Item = u64> + '_ {
        self.pending.difference(&self.admitted).copied()
    }

    pub(crate) fn started(&self, serial: u64) -> bool {
        self.pending.contains(&serial) || self.admitted.contains(&serial)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn reported_for_test(&self, serial: u64) -> bool {
        self.reported(serial)
    }

    pub(crate) fn reported(&self, serial: u64) -> bool {
        self.reported.contains(&serial)
    }

    fn apply(&mut self, entry: ProvenanceEntry) {
        match entry {
            ProvenanceEntry::Activated {
                generation,
                frontier,
            } => {
                self.activations.entry(generation).or_insert(frontier);
            }
            ProvenanceEntry::Intent {
                serial,
                unit_key,
                piece_index,
                payload_sha256,
                generation,
                ..
            } => {
                let key = PieceKey::new(unit_key, piece_index);
                let intent = Intent {
                    key,
                    payload_sha256,
                    generation,
                };
                self.intents.insert(serial, intent);
            }
            ProvenanceEntry::AdmissionPending { serial } => {
                self.pending.insert(serial);
            }
            ProvenanceEntry::Admitted { serial } => {
                self.admitted.insert(serial);
            }
            ProvenanceEntry::BacklogReported { serials, .. } => self.reported.extend(serials),
        }
    }
}

#[derive(Debug)]
pub struct ProvenanceLog {
    path: PathBuf,
    state: Provenance,
    poisoned: bool,
}

impl ProvenanceLog {
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::open_with_ledger(path, None)
    }

    pub(super) fn open_with_ledger(path: &Path, ledger: Option<&LedgerState>) -> io::Result<Self> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        fsync_parent_dir(path)?;
        let state = replay(&mut file, ledger)?;
        Ok(Self {
            path: path.to_owned(),
            state,
            poisoned: false,
        })
    }

    pub fn state(&self) -> &Provenance {
        &self.state
    }

    pub(super) fn posted(&mut self, serial: u64) {
        self.state.intents.remove(&serial);
    }

    pub fn append(&mut self, entry: ProvenanceEntry) -> io::Result<()> {
        let line = ProvenanceLine {
            at: Utc::now(),
            entry: entry.clone(),
        };
        let mut bytes = serde_json::to_vec(&line).map_err(io::Error::other)?;
        bytes.push(b'\n');
        if self.poisoned {
            let detail = "an earlier append failed; reopen the sidecar first";
            return Err(io::Error::other(detail));
        }
        let written = self.write(&bytes);
        self.poisoned = written.is_err();
        written?;
        self.state.apply(entry);
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut file = OpenOptions::new().append(true).open(&self.path)?;
        file.write_all(bytes)?;
        file.sync_data()
    }

    pub fn activate(&mut self, frontier: u64) -> io::Result<Activation> {
        let generation = self
            .state
            .activation()
            .map_or(1, |last| last.generation + 1);
        self.append(ProvenanceEntry::Activated {
            generation,
            frontier,
        })?;
        Ok(Activation {
            generation,
            frontier,
        })
    }
}

fn replay(file: &mut File, ledger: Option<&LedgerState>) -> io::Result<Provenance> {
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let complete = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |end| end + 1);
    if complete < bytes.len() {
        file.set_len(complete as u64)?;
        file.sync_all()?;
    }
    let mut state = Provenance::default();
    for (number, line) in bytes[..complete]
        .split_inclusive(|byte| *byte == b'\n')
        .enumerate()
    {
        let line: ProvenanceLine = serde_json::from_slice(line).map_err(|error| {
            let detail = format!("re-post provenance line {}: {error}", number + 1);
            io::Error::new(io::ErrorKind::InvalidData, detail)
        })?;
        if let ProvenanceEntry::Intent { serial, .. } = &line.entry
            && let Some(piece) = ledger.and_then(|ledger| ledger.piece(*serial))
            && matches!(piece.outcome, Some(PieceOutcome::Posted(_)))
        {
            continue;
        }
        state.apply(line.entry);
    }
    Ok(state)
}
