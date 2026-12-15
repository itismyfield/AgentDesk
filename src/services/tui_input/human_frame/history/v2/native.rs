//! Native input evidence stays attached to its original registration through projection.
use super::*;
pub use crate::domain::human_input::native_source::{Episode, Ticket};
#[cfg(unix)]
use crate::services::tui_o::shadow::capture::Fingerprint;
#[cfg(unix)]
#[path = "native_barrier.rs"]
pub(crate) mod barrier;

#[cfg(unix)]
pub struct NativeRegistryStamp {
    channel: u64,
    file: Option<Fingerprint>,
    revision: u64,
}

#[cfg(unix)]
#[path = "native_control.rs"]
pub mod control;
#[cfg(unix)]
#[path = "native_proof.rs"]
pub mod proof;
#[cfg(unix)]
#[path = "native_receipt.rs"]
mod receipt;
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
    pub not_sent: bool,
    /// The unsettled registration's stored barrier, read-only input to a supersession candidate.
    #[serde(skip)]
    pub barrier: Option<barrier::Barrier>,
}

/// Whether two identities read at one path name one file: a reboot may renumber the volume's
/// device, never the inode.
pub(in super::super) fn same_file_at_path(a: [u64; 2], b: [u64; 2]) -> bool {
    a[1] == b[1]
}

#[cfg(unix)]
pub(crate) fn same_registered_file(a: [u64; 2], b: [u64; 2], devices: &[u64]) -> bool {
    same_file_at_path(a, b)
        && (a[0] == b[0] || (devices.contains(&a[0]) && devices.contains(&b[0])))
}

#[cfg(unix)]
fn scoped_registrations(
    state: &Snapshot,
    ticket: &Ticket,
    devices: &[u64],
) -> Result<Vec<Shared>, String> {
    let source = ticket.source.as_ref().ok_or("native source missing")?;
    (settlement_items(state, false))
        .filter(|(_, _, r)| {
            r.ticket.channel_id == ticket.channel_id
                && r.ticket.source.as_ref().is_none_or(|s| {
                    s.provider == source.provider
                        && s.session_id == source.session_id
                        && s.transcript == source.transcript
                        && same_registered_file(s.file, source.file, devices)
                })
        })
        .map(evidence_item)
        .collect()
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
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub disposition: Disposition,
    pub range: Option<[u64; 2]>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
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
    pub extra: serde_json::Map<String, Value>,
}

impl Outcome {
    fn valid(&self) -> bool {
        self.range.map_or_else(
            || {
                !matches!(
                    self.disposition,
                    Disposition::Executed | Disposition::WithdrawnNotExecuted
                )
            },
            |range| range[0] < range[1],
        )
    }
}

impl Settlement {
    pub fn not_sent(&self) -> bool {
        self.extra.get("not_sent") == Some(&Value::Bool(true))
    }

    #[cfg(unix)]
    pub(super) fn matches_key_witness(&self, captured: &Ticket) -> bool {
        let current = &self.ticket;
        current.key == captured.key
            && current.channel_id == captured.channel_id
            && current.owning_episode == captured.owning_episode
            && current.extra == captured.extra
            && (captured.source.is_none() || current.source == captured.source)
    }
}

#[derive(Serialize)]
struct BootRecord<'a> {
    namespace: &'a str,
    settlement: &'a Settlement,
    registration: &'a Registration,
    entry: Option<&'a Entry>,
}

#[cfg(unix)]
#[derive(Clone, Serialize, Deserialize)]
pub struct RestoredRecord {
    pub namespace: String,
    pub settlement: Settlement,
    registration: Registration,
    #[serde(default)]
    entry: Option<Entry>,
}

#[cfg(unix)]
impl RestoredRecord {
    pub fn decode(value: Value) -> Result<Self, String> {
        let record: Self = serde_json::from_value(value).map_err(|e| e.to_string())?;
        record.settlement.validate(&record.registration)?;
        if record.namespace.is_empty()
            || record.namespace != record.registration.namespace
            || record.registration.native_settlement.as_ref() != Some(&record.settlement)
            || (record.settlement.cleanup_complete && record.settlement.outcome.is_none())
        {
            return Err("native custody registration mismatch".into());
        }
        if let Some(entry) = &record.entry {
            let source = record
                .registration
                .source
                .as_ref()
                .ok_or("native receipt source absent")?;
            let expected = record
                .registration
                .frame
                .bind(&record.registration.key, source);
            same_entry(&expected, entry)?;
            merge_entry(None, Some(entry))?;
        }
        Ok(record)
    }
}

/// Returns no work for historical envelopes; a v3 read must succeed before any boot deletion.
pub fn boot_records(path: &Path, provider: &str) -> Result<Vec<Value>, String> {
    reader::view(path, |s| {
        s.map_or(Ok(vec![]), |s| boot_records_in(s, provider))
    })?
}

pub(super) fn boot_records_in(snapshot: &Snapshot, provider: &str) -> Result<Vec<Value>, String> {
    let mut registrations = snapshot
        .live
        .iter()
        .map(|bound| (&bound.registration, Some(&bound.entry)))
        .chain(snapshot.planned.iter().map(|r| (r, None)))
        .chain(
            snapshot
                .passive
                .iter()
                .filter_map(|p| p.registration.as_ref().map(|r| (r, p.entry.as_ref()))),
        );
    if snapshot.version == 2 {
        return match registrations.any(|(r, _)| r.native_settlement.is_some()) {
            true => Err("native frame history requires a v3 envelope".into()),
            false => Ok(vec![]),
        };
    }
    registrations
        .filter(|(r, _)| r.key["attempt"]["provider"] == provider)
        .filter_map(|(registration, entry)| {
            registration
                .native_settlement
                .as_ref()
                .filter(|s| !s.cleanup_complete)
                .map(|s| (registration, s, entry))
        })
        .map(|(registration, settlement, entry)| {
            settlement.validate(registration)?;
            serde_json::to_value(BootRecord {
                namespace: &registration.namespace,
                settlement,
                registration,
                entry,
            })
            .map_err(|error| error.to_string())
        })
        .collect()
}

#[cfg(unix)]
use super::channel_views::{evidence_item, settlement_items};

#[cfg(unix)]
pub use receipt::{ChannelClassification, ReceiptDecision, ReceiptProbe};

impl Registry {
    #[cfg(unix)]
    pub fn native_boot_record(
        &self,
        namespace: &str,
        ticket: &Ticket,
    ) -> Result<RestoredRecord, String> {
        self.inspect(|snapshot| {
            let (registration, entry) = snapshot
                .locate(namespace, &ticket.key)
                .ok_or("native registration missing")?;
            let settlement = registration
                .native_settlement
                .clone()
                .ok_or("native ticket missing")?;
            settlement.validate(registration)?;
            if settlement.ticket != *ticket {
                return Err("native boot record ticket changed".into());
            }
            Ok(RestoredRecord {
                namespace: namespace.into(),
                settlement,
                registration: registration.clone(),
                entry: entry.cloned(),
            })
        })
    }

    #[cfg(unix)]
    pub fn adopt_native_records(
        &self,
        records: &[RestoredRecord],
    ) -> Result<Vec<RestoredRecord>, String> {
        self.transaction(|snapshot| {
            let mut adopted = Vec::new();
            for record in records {
                let mut incoming = record.registration.clone();
                let mut receipts = record.entry.clone();
                let original = snapshot.locate(&record.namespace, &incoming.key);
                incoming.source = merge_source(
                    &incoming.key,
                    original.and_then(|(r, _)| r.source.as_ref()),
                    incoming.source.as_ref(),
                )?;
                incoming
                    .native_settlement
                    .as_mut()
                    .ok_or("native ticket missing")?
                    .ticket
                    .source = incoming.source.clone();
                if let Some((current, entry)) = original {
                    receipts = merge_entry(entry, receipts.as_ref())?;
                    let mut normalized = current.clone();
                    normalized.source = incoming.source.clone();
                    let mut a = serde_json::to_value(&normalized).map_err(|e| e.to_string())?;
                    let mut b = serde_json::to_value(&incoming).map_err(|e| e.to_string())?;
                    // Accept only the display compaction already performed by Passive::compact.
                    let display = ["author", "body_hash", "header", "screen_prefix"];
                    let compacted = [&a, &b].iter().any(|value| {
                        display
                            .iter()
                            .all(|key| value["frame"][*key].as_str() == Some(""))
                    });
                    for value in [&mut a, &mut b] {
                        value
                            .as_object_mut()
                            .ok_or("native registration object missing")?
                            .remove("native_settlement");
                        if compacted {
                            for key in display {
                                value["frame"]
                                    .as_object_mut()
                                    .ok_or("native frame missing")?
                                    .remove(key);
                            }
                        }
                    }
                    if a != b {
                        return Err("native custody conflicts with current registration".into());
                    }
                    let mut settled = current
                        .native_settlement
                        .clone()
                        .ok_or("native ticket missing")?;
                    settled.ticket.source = incoming.source.clone();
                    if settled.ticket
                        != incoming
                            .native_settlement
                            .as_ref()
                            .ok_or("native ticket missing")?
                            .ticket
                        || settled
                            .outcome
                            .as_ref()
                            .zip(record.settlement.outcome.as_ref())
                            .is_some_and(|(a, b)| a != b)
                    {
                        return Err("native custody conflicts with current result".into());
                    }
                    if settled.outcome.is_none() {
                        settled.outcome = record.settlement.outcome.clone();
                    }
                    settled.cleanup_complete |= record.settlement.cleanup_complete;
                    settled.withdrawal_notice |= record.settlement.withdrawal_notice;
                    settled.warned |= record.settlement.warned;
                    for (key, value) in &record.settlement.extra {
                        if settled
                            .extra
                            .get(key)
                            .is_some_and(|current| current != value)
                        {
                            return Err("native custody extension changed".into());
                        }
                        settled.extra.insert(key.clone(), value.clone());
                    }
                    normalized.native_settlement = Some(settled);
                    incoming = normalized;
                }
                let key = &incoming.key;
                if let Some(entry) = &receipts {
                    same_entry(
                        &incoming.frame.bind(
                            key,
                            incoming
                                .source
                                .as_ref()
                                .ok_or("native receipt source absent")?,
                        ),
                        entry,
                    )?;
                    for (owner, other) in snapshot.entries() {
                        if owner.is_some_and(|r| r.namespace == record.namespace && r.key == *key) {
                            continue;
                        }
                        if other.path == entry.path
                            && other.file == entry.file
                            && entry
                                .events
                                .iter()
                                .any(|event| other.events.iter().any(|old| old.key == event.key))
                        {
                            return Err("native receipt belongs to another registration".into());
                        }
                    }
                }
                let recovered_entry = || {
                    receipts.clone().or_else(|| {
                        incoming
                            .source
                            .as_ref()
                            .map(|source| incoming.frame.bind(key, source))
                    })
                };
                if let Some(at) = snapshot.live.find(&record.namespace, key) {
                    let mut bound = snapshot.live.item_mut(at);
                    bound.registration = incoming.clone();
                    if let Some(entry) = recovered_entry() {
                        bound.entry = entry;
                    }
                } else if let Some(at) = snapshot.planned.find(&record.namespace, key) {
                    *snapshot.planned.item_mut(at) = incoming.clone();
                    if incoming.source.is_some() {
                        snapshot
                            .planned
                            .retain(|r| !(r.namespace == record.namespace && r.key == *key));
                        snapshot.passive.push(
                            Passive {
                                registration: Some(incoming.clone()),
                                entry: recovered_entry(),
                                state: "retained".into(),
                                retired_at: None,
                            }
                            .into(),
                        );
                    }
                } else if let Some(at) = snapshot.passive.find(&record.namespace, key) {
                    let mut passive = snapshot.passive.item_mut(at);
                    passive.entry = recovered_entry();
                    passive.registration = Some(incoming.clone());
                } else {
                    snapshot.passive.push(
                        Passive {
                            registration: Some(incoming.clone()),
                            entry: recovered_entry(),
                            state: if incoming
                                .native_settlement
                                .as_ref()
                                .is_some_and(|s| s.cleanup_complete)
                            {
                                "settled"
                            } else {
                                "retained"
                            }
                            .into(),
                            retired_at: None,
                        }
                        .into(),
                    );
                }
                adopted.push(RestoredRecord {
                    namespace: record.namespace.clone(),
                    settlement: incoming
                        .native_settlement
                        .clone()
                        .ok_or("native ticket missing")?,
                    entry: snapshot
                        .locate(&record.namespace, key)
                        .and_then(|(_, entry)| entry.cloned()),
                    registration: incoming,
                });
            }
            if !records.is_empty() {
                snapshot.version = 3;
            }
            Ok(adopted)
        })
    }

    #[cfg(unix)]
    #[cfg(any(test, feature = "test-support"))]
    pub fn native_evidence_registrations_for_test(&self) -> Result<Vec<Shared>, String> {
        self.native_evidence_registrations()
    }

    #[cfg(unix)]
    pub(crate) fn native_evidence_registrations(&self) -> Result<Vec<Shared>, String> {
        self.inspect_cache(|cache| cache.evidence(false, None))
    }

    #[cfg(unix)]
    #[track_caller]
    pub fn native_classification_registrations(&self) -> Result<Vec<Shared>, String> {
        self.inspect_cache(|cache| cache.evidence(true, None))
    }

    #[cfg(unix)]
    #[track_caller]
    pub fn native_classification_revision(&self) -> Result<u64, String> {
        self.inspect_cache(|cache| cache.revision())
    }

    /// The revision `native_classification_for_channel` reports for `channel`.
    #[cfg(unix)]
    #[track_caller]
    pub fn native_classification_revision_for_channel(&self, channel: u64) -> Result<u64, String> {
        self.inspect_cache(|cache| cache.channel_revision(channel))
    }

    #[cfg(unix)]
    pub fn try_native_classification_revision_since(
        &self,
        channel: u64,
        observed: &mut Option<NativeRegistryStamp>,
    ) -> Result<Option<u64>, String> {
        let stamp = || -> Result<Option<Fingerprint>, String> {
            match std::fs::metadata(&self.path) {
                Ok(meta) => Fingerprint::of(&meta).map(Some).map_err(|e| e.to_string()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.to_string()),
            }
        };
        let before = stamp()?;
        if let Some(known) = observed
            .as_ref()
            .filter(|known| known.channel == channel && known.file == before)
        {
            return Ok(Some(known.revision));
        }
        let revision = if before.is_some() {
            let mut cache = match self.cached.try_lock() {
                Ok(cache) => cache,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            };
            let lock = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(self.path.with_extension("lock"))
                .map_err(|e| e.to_string())?;
            match lock.try_lock() {
                Ok(()) => {}
                Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
                Err(std::fs::TryLockError::Error(e)) => return Err(e.to_string()),
            }
            cache.refresh(&self.path, std::time::SystemTime::now(), read_stamp::fstat)?;
            let revision = cache.channel_revision(channel)?;
            if stamp()? != before {
                return Ok(None);
            }
            revision
        } else {
            0
        };
        *observed = Some(NativeRegistryStamp {
            channel,
            file: before,
            revision,
        });
        Ok(Some(revision))
    }

    /// The cold effect calls this before arming only when its payload carries explicit intent.
    pub fn prepare_native_intent(
        &self,
        namespace: &str,
        key: &Value,
        channel: u64,
        intent: &Intent,
    ) -> Result<(), String> {
        let episode = intent.episode(
            key["identity"]["primary"]
                .as_u64()
                .ok_or("missing primary")?,
        )?;
        self.native_transaction(namespace, key, |registration| {
            let ticket = Ticket {
                key: key.clone(),
                channel_id: channel,
                source: registration.source.clone(),
                owning_episode: episode,
                extra: Default::default(),
            };
            prepare_ticket(registration, &ticket)
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn prepare_native(&self, namespace: &str, ticket: &Ticket) -> Result<(), String> {
        self.native_transaction(namespace, &ticket.key, |registration| {
            prepare_ticket(registration, ticket)
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn record_native_outcome(
        &self,
        namespace: &str,
        ticket: &Ticket,
        outcome: &Outcome,
    ) -> Result<bool, String> {
        self.native_transaction(namespace, &ticket.key, |registration| {
            let current = registration
                .native_settlement
                .as_mut()
                .ok_or("native ticket missing")?;
            if current.ticket != *ticket || !outcome.valid() {
                return Err("native result ticket mismatch".into());
            }
            match &current.outcome {
                Some(existing) if existing == outcome => Ok(false),
                Some(_) => Err("native result already settled".into()),
                None => {
                    current.outcome = Some(outcome.clone());
                    Ok(true)
                }
            }
        })
    }

    #[cfg(unix)]
    #[cfg(any(test, feature = "test-support"))]
    pub fn record_native_outcome_at_stamp(
        &self,
        namespace: &str,
        ticket: &Ticket,
        outcome: &Outcome,
        expected: &str,
    ) -> Result<bool, String> {
        self.record_scoped_native_outcome_at_stamp(namespace, ticket, outcome, (expected, &[]))
    }

    #[cfg(unix)]
    pub fn record_scoped_native_outcome_at_stamp(
        &self,
        namespace: &str,
        ticket: &Ticket,
        outcome: &Outcome,
        (expected, devices): (&str, &[u64]),
    ) -> Result<bool, String> {
        self.native_transaction_checked(
            namespace,
            &ticket.key,
            |snapshot| {
                let current = snapshot
                    .locate(namespace, &ticket.key)
                    .and_then(|(r, _)| r.native_settlement.as_ref())
                    .ok_or("native ticket missing")?;
                if current.ticket != *ticket {
                    return Err("native result ticket mismatch".into());
                }
                if current.not_sent() {
                    return Err("native result follows confirmed NotSent".into());
                }
                let native = outcome.extra.contains_key("native_proof");
                if native {
                    current.admits_native(namespace, outcome)?;
                }
                let barred = native && current.extra.contains_key("foreign_prompt_barrier");
                if current.outcome.as_ref() == Some(outcome) {
                    return Ok(());
                }
                let registrations = scoped_registrations(snapshot, ticket, devices)?;
                let fingerprint = registrations_fingerprint(&registrations)?;
                if fingerprint != expected {
                    return Err("native registrations superseded".into());
                }
                // A raw EOF closer never stands in for the member's own durable receipt.
                let raw = native && !outcome.extra["native_proof"]["raw"].is_null();
                if outcome.disposition == Disposition::Executed || barred || raw {
                    let row = outcome
                        .extra
                        .get("native_proof")
                        .and_then(|p| p["membership_row"].as_str())
                        .ok_or("native executed receipt missing")?;
                    if !registrations.iter().any(|r| {
                        r.namespace == namespace
                            && r.ticket == *ticket
                            && r.receipts.iter().any(|known| known == row)
                    }) {
                        return Err("native executed receipt unconfirmed".into());
                    }
                }
                Ok(())
            },
            |registration| {
                let current = registration
                    .native_settlement
                    .as_mut()
                    .ok_or("native ticket missing")?;
                if current.ticket != *ticket || !outcome.valid() {
                    return Err("native result ticket mismatch".into());
                }
                match &current.outcome {
                    Some(existing) if existing == outcome => Ok(false),
                    Some(_) => Err("native result already settled".into()),
                    None => {
                        current.outcome = Some(outcome.clone());
                        Ok(true)
                    }
                }
            },
        )
    }

    #[cfg(unix)]
    pub fn ack_native_withdrawal_notice(
        &self,
        namespace: &str,
        ticket: &Ticket,
    ) -> Result<bool, String> {
        self.native_transaction(namespace, &ticket.key, |registration| {
            let current = registration
                .native_settlement
                .as_mut()
                .ok_or("native ticket missing")?;
            if current.ticket != *ticket {
                return Err("native notice ticket mismatch".into());
            }
            let withdrawn = current
                .outcome
                .as_ref()
                .is_some_and(|o| o.disposition == Disposition::WithdrawnNotExecuted);
            let first = withdrawn && !current.withdrawal_notice;
            current.withdrawal_notice |= first;
            Ok(first)
        })
    }

    #[cfg(unix)]
    pub fn native_ticket(&self, namespace: &str, key: &Value) -> Result<Ticket, String> {
        self.inspect(|snapshot| {
            let (registration, _) = snapshot
                .locate(namespace, key)
                .ok_or("native registration missing")?;
            let current = registration
                .native_settlement
                .as_ref()
                .ok_or("native ticket missing")?;
            current.validate(registration)?;
            Ok(current.ticket.clone())
        })
    }

    #[cfg(unix)]
    pub fn awaits_native_no_key(&self, namespace: &str, key: &Value) -> bool {
        reader::view(&self.path, |snapshot| {
            snapshot
                .and_then(|snapshot| snapshot.locate(namespace, key))
                .and_then(|(registration, _)| registration.native_settlement.as_ref())
                .is_some_and(|settlement| {
                    !settlement.cleanup_complete
                        && settlement.outcome.is_none()
                        && !settlement.not_sent()
                        && settlement.extra.get("any_key") != Some(&Value::Bool(true))
                })
        })
        .unwrap_or(true)
    }

    #[cfg(unix)]
    pub fn note_native_any_key(&self, namespace: &str, ticket: &Ticket) -> Result<(), String> {
        self.native_transaction(namespace, &ticket.key, |registration| {
            let current = registration
                .native_settlement
                .as_ref()
                .ok_or("native ticket missing")?;
            current.validate(registration)?;
            if !current.matches_key_witness(ticket) || current.outcome.is_some() {
                return Err("native key receipt ticket mismatch".into());
            }
            if current.not_sent() {
                return Err("native key follows confirmed NotSent".into());
            }
            registration
                .native_settlement
                .as_mut()
                .ok_or("native ticket missing")?
                .extra
                .insert("any_key".into(), Value::Bool(true));
            Ok(())
        })
    }

    #[cfg(unix)]
    pub fn native_settlement(
        &self,
        namespace: &str,
        ticket: &Ticket,
    ) -> Result<Settlement, String> {
        self.inspect(|snapshot| {
            let (registration, _) = snapshot
                .locate(namespace, &ticket.key)
                .ok_or("native registration missing")?;
            let current = registration
                .native_settlement
                .as_ref()
                .ok_or("native ticket missing")?;
            current.validate(registration)?;
            if current.ticket != *ticket {
                return Err("native settlement ticket mismatch".into());
            }
            Ok(current.clone())
        })
    }

    #[cfg(unix)]
    pub fn ack_native_cleanup(
        &self,
        namespace: &str,
        ticket: &Ticket,
        outcome: &Outcome,
    ) -> Result<bool, String> {
        self.native_transaction(namespace, &ticket.key, |registration| {
            let current = registration
                .native_settlement
                .as_mut()
                .ok_or("native ticket missing")?;
            if current.ticket != *ticket
                || current.outcome.as_ref() != Some(outcome)
                || (outcome.disposition == Disposition::WithdrawnNotExecuted
                    && !current.withdrawal_notice)
            {
                return Err("native cleanup admission missing".into());
            }
            let first = !current.cleanup_complete;
            current.cleanup_complete = true;
            Ok(first)
        })
    }

    #[track_caller]
    fn native_transaction<T>(
        &self,
        namespace: &str,
        key: &Value,
        apply: impl FnOnce(&mut Registration) -> Result<T, String>,
    ) -> Result<T, String> {
        self.native_transaction_checked(namespace, key, |_| Ok(()), apply)
    }

    #[track_caller]
    fn native_transaction_checked<T>(
        &self,
        namespace: &str,
        key: &Value,
        check: impl FnOnce(&Snapshot) -> Result<(), String>,
        apply: impl FnOnce(&mut Registration) -> Result<T, String>,
    ) -> Result<T, String> {
        let (result, channel) = self.transaction_checked(check, |snapshot| {
            let (result, channel) = if let Some(at) = snapshot.live.find(namespace, key) {
                let mut bound = snapshot.live.item_mut(at);
                let result = apply(&mut bound.registration)?;
                (result, native_channel(&bound.registration))
            } else if let Some(at) = snapshot.planned.find(namespace, key) {
                let mut registration = snapshot.planned.item_mut(at);
                let result = apply(&mut registration)?;
                (result, native_channel(&registration))
            } else {
                let at =
                    (snapshot.passive.find(namespace, key)).ok_or("native registration missing")?;
                let mut passive = snapshot.passive.item_mut(at);
                let registration = passive
                    .registration
                    .as_mut()
                    .ok_or("native registration missing")?;
                let result = apply(registration)?;
                let channel = native_channel(registration);
                (result, channel)
            };
            snapshot.version = 3;
            Ok((result, channel))
        })?;
        if let Some(channel) = channel {
            crate::services::tui_o::store::wake::wake(channel);
        }
        Ok(result)
    }
}

fn native_channel(registration: &Registration) -> Option<u64> {
    Some(registration.native_settlement.as_ref()?.ticket.channel_id)
}

fn prepare_ticket(registration: &mut Registration, ticket: &Ticket) -> Result<(), String> {
    let candidate = Settlement {
        ticket: ticket.clone(),
        outcome: None,
        withdrawal_notice: false,
        cleanup_complete: false,
        warned: false,
        extra: Default::default(),
    };
    candidate.validate(registration)?;
    if let Some(existing) = &registration.native_settlement {
        return (existing.ticket == *ticket)
            .then_some(())
            .ok_or("native ticket changed".into());
    }
    registration.native_settlement = Some(candidate);
    Ok(())
}

#[cfg(unix)]
pub fn scoped_ticket() -> Result<(Registry, String, Ticket), String> {
    let context = super::context().ok_or("native attempt scope missing")?;
    if context.receipt_only {
        return Err("native receipt scope cannot prepare input".into());
    }
    let ticket = context
        .registry
        .native_ticket(&context.namespace, &context.key)?;
    Ok((context.registry, context.namespace, ticket))
}

#[cfg(unix)]
fn merge_source(
    key: &Value,
    a: Option<&Source>,
    b: Option<&Source>,
) -> Result<Option<Source>, String> {
    if a.zip(b).is_some_and(|(a, b)| a != b) {
        return Err("native bound source conflicts".into());
    }
    let Some(source) = a.or(b) else {
        return Ok(None);
    };
    let expected = &key["attempt"]["source"];
    let valid = match expected["kind"].as_str() {
        Some("existing") => {
            expected["session_id"] == source.session_id
                && expected["transcript"] == json!(source.transcript)
                && expected["file"] == json!(source.file)
                && expected["offset"] == source.offset
        }
        Some("pre_source") => [
            (&expected["expected_session_id"], json!(source.session_id)),
            (&expected["expected_transcript"], json!(source.transcript)),
            (
                &expected["binding_watermark"],
                json!(source.binding_watermark),
            ),
        ]
        .iter()
        .all(|(wanted, actual)| wanted.is_null() || *wanted == actual),
        _ => false,
    };
    if !valid
        || source.target != key["attempt"]["target"]
        || source.provider != key["attempt"]["provider"]
        || source.session_id.is_empty()
        || source.file == [0, 0]
        || source.target["execution_nonce"]
            .as_str()
            .is_none_or(str::is_empty)
    {
        return Err("native source expectation mismatch".into());
    }
    Ok(Some(source.clone()))
}

#[cfg(unix)]
fn same_entry(a: &Entry, b: &Entry) -> Result<(), String> {
    let mut a = serde_json::to_value(a).map_err(|e| e.to_string())?;
    let mut b = serde_json::to_value(b).map_err(|e| e.to_string())?;
    let display = ["author", "body_hash", "header", "screen_prefix"];
    let compact = [&a, &b]
        .iter()
        .any(|v| display.iter().all(|k| v[*k].as_str() == Some("")));
    for v in [&mut a, &mut b] {
        let object = v.as_object_mut().ok_or("native receipt object missing")?;
        object.remove("events");
        object.remove("append");
        if compact {
            for key in display {
                object.remove(key);
            }
        }
    }
    if a != b {
        return Err("native receipt identity mismatch".into());
    }
    Ok(())
}

#[cfg(unix)]
fn merge_entry(a: Option<&Entry>, b: Option<&Entry>) -> Result<Option<Entry>, String> {
    let Some(mut entry) = a.or(b).cloned() else {
        return Ok(None);
    };
    if let Some(other) = b {
        same_entry(&entry, other)?;
        for event in &other.events {
            if event.kind.is_empty()
                || !event.key.starts_with(&format!("{}:", event.kind))
                || event.row.as_ref().is_some_and(|row| {
                    row.is_empty() || event.key != format!("{}:{row}", event.kind)
                })
            {
                return Err("native receipt event malformed".into());
            }
            if let Some(old) = entry.events.iter().find(|old| old.key == event.key) {
                if serde_json::to_value(old).map_err(|e| e.to_string())?
                    != serde_json::to_value(event).map_err(|e| e.to_string())?
                {
                    return Err("native receipt event conflicts".into());
                }
            } else {
                entry.events.push(event.clone());
            }
        }
        if entry.append.is_none() {
            entry.append = other.append.clone();
        } else if other.append.is_some()
            && serde_json::to_value(&entry.append).map_err(|e| e.to_string())?
                != serde_json::to_value(&other.append).map_err(|e| e.to_string())?
        {
            return Err("native receipt append conflicts".into());
        }
    }
    Ok(Some(entry))
}
