//! Native input evidence stays attached to its original registration through projection.
use super::*;
pub use crate::domain::human_input::native_source::{Episode, Ticket};
#[cfg(unix)]
#[path = "native_barrier.rs"]
pub(crate) mod barrier;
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

    #[cfg(all(unix, any(test, feature = "test-support")))]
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
        Self::decode_with(value, Settlement::validate)
    }

    pub fn decode_for_activation(value: Value) -> Result<Self, String> {
        let record = Self::decode_with(value, Settlement::validate_for_other_channel)?;
        if !record
            .namespace
            .split_once('/')
            .is_some_and(|(provider, token)| {
                !provider.is_empty()
                    && !token.is_empty()
                    && !token.contains('/')
                    && record.settlement.ticket.key["attempt"]["provider"] == provider
            })
        {
            return Err("native activation ticket scope invalid".into());
        }
        if let Some(source) = &record.settlement.ticket.source {
            source.validate_stored_identity(&record.settlement.ticket.key)?;
        }
        Ok(record)
    }

    fn decode_with(
        value: Value,
        validate: impl FnOnce(&Settlement, &Registration) -> Result<(), String>,
    ) -> Result<Self, String> {
        let record: Self = serde_json::from_value(value).map_err(|e| e.to_string())?;
        validate(&record.settlement, &record.registration)?;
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
            validate_events(entry)?;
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

#[cfg(unix)]
pub fn legacy_activation_records(
    path: &Path,
    provider: &str,
) -> Result<Vec<RestoredRecord>, String> {
    let records = reader::view(path, |state| {
        state.map_or(Ok(Vec::new()), |state| {
            boot_records_for(state, provider, true)
        })
    })??;
    records
        .into_iter()
        .map(RestoredRecord::decode_for_activation)
        .collect()
}

pub(super) fn boot_records_in(snapshot: &Snapshot, provider: &str) -> Result<Vec<Value>, String> {
    boot_records_for(snapshot, provider, false)
}

fn boot_records_for(
    snapshot: &Snapshot,
    provider: &str,
    include_complete: bool,
) -> Result<Vec<Value>, String> {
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
        .filter_map(|(registration, entry)| {
            let settlement = registration.native_settlement.as_ref()?;
            let key_provider = registration.key["attempt"]["provider"].as_str();
            let namespace_provider = registration.namespace.split_once('/').map(|(name, _)| name);
            let must_validate = if include_complete {
                key_provider == Some(provider)
                    || namespace_provider == Some(provider)
                    || key_provider.is_none()
                    || namespace_provider.is_none()
            } else {
                key_provider == Some(provider) && !settlement.cleanup_complete
            };
            must_validate.then_some((registration, settlement, entry))
        })
        .map(|(registration, settlement, entry)| {
            #[cfg(unix)]
            if include_complete {
                settlement.validate_for_other_channel(registration)?;
            } else {
                settlement.validate(registration)?;
            }
            #[cfg(not(unix))]
            settlement.validate(registration)?;
            if include_complete
                && (registration.key["attempt"]["provider"] != provider
                    || registration
                        .namespace
                        .split_once('/')
                        .is_none_or(|(name, token)| name != provider || token.is_empty()))
            {
                return Err("native history namespace mismatch".into());
            }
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

impl Registry {
    #[cfg(all(unix, any(test, feature = "test-support")))]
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

    #[cfg(all(unix, any(test, feature = "test-support")))]
    pub fn seed_native_custody_fixture(&self, record: &RestoredRecord) -> Result<(), String> {
        self.transaction(|state| {
            let registration = &record.registration;
            if state
                .locate(&registration.namespace, &registration.key)
                .is_some()
            {
                return Err("native custody fixture key already seeded".into());
            }
            state.passive.push(
                Passive {
                    registration: Some(registration.clone()),
                    entry: record.entry.clone(),
                    state: if record.settlement.cleanup_complete {
                        "settled"
                    } else {
                        "retained"
                    }
                    .into(),
                    retired_at: None,
                }
                .into(),
            );
            state.version = 3;
            Ok(())
        })
    }

    #[cfg(all(unix, any(test, feature = "test-support")))]
    pub fn native_evidence_registrations_for_test(&self) -> Result<Vec<Shared>, String> {
        self.inspect(|state| {
            settlement_items(state, false)
                .filter(|(_, _, item)| {
                    item.outcome.is_none() && !item.cleanup_complete && !item.not_sent()
                })
                .map(evidence_item)
                .collect()
        })
    }

    #[cfg(all(unix, any(test, feature = "test-support")))]
    pub(crate) fn native_evidence_registrations(&self) -> Result<Vec<Shared>, String> {
        self.native_evidence_registrations_for_test()
    }

    #[cfg(all(unix, any(test, feature = "test-support")))]
    pub fn native_classification_registrations(&self) -> Result<Vec<Shared>, String> {
        self.inspect(|state| settlement_items(state, false).map(evidence_item).collect())
    }

    #[cfg(unix)]
    pub fn native_notice_registrations(
        &self,
        channel: u64,
        source_matches: impl Fn(&Ticket) -> bool,
    ) -> Result<Vec<(Shared, Settlement)>, String> {
        self.inspect(|state| {
            settlement_items(state, false)
                .filter(|(_, _, owner)| {
                    owner.ticket.channel_id == channel && source_matches(&owner.ticket)
                })
                .map(|item| Ok((evidence_item(item)?, item.2.clone())))
                .collect()
        })
    }

    #[cfg(any(test, feature = "test-support"))]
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
        self.fixture_registration(namespace, key, |registration| {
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
        self.fixture_registration(namespace, &ticket.key, |registration| {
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
        self.fixture_registration(namespace, &ticket.key, |registration| {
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

    #[cfg(all(unix, any(test, feature = "test-support")))]
    pub fn ack_native_withdrawal_notice(
        &self,
        namespace: &str,
        ticket: &Ticket,
    ) -> Result<bool, String> {
        self.fixture_registration(namespace, &ticket.key, |registration| {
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

    #[cfg(all(unix, any(test, feature = "test-support")))]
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

    #[cfg(all(unix, any(test, feature = "test-support")))]
    pub fn note_native_any_key(&self, namespace: &str, ticket: &Ticket) -> Result<(), String> {
        self.fixture_registration(namespace, &ticket.key, |registration| {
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

    #[cfg(all(unix, any(test, feature = "test-support")))]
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

    #[cfg(all(unix, any(test, feature = "test-support")))]
    pub fn ack_native_cleanup(
        &self,
        namespace: &str,
        ticket: &Ticket,
        outcome: &Outcome,
    ) -> Result<bool, String> {
        self.fixture_registration(namespace, &ticket.key, |registration| {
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

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn fixture_registration<T>(
        &self,
        namespace: &str,
        key: &Value,
        edit: impl FnOnce(&mut Registration) -> Result<T, String>,
    ) -> Result<T, String> {
        self.transaction(|state| {
            let result = if let Some(at) = state.live.find(namespace, key) {
                edit(&mut state.live.item_mut(at).registration)
            } else if let Some(at) = state.planned.find(namespace, key) {
                edit(&mut state.planned.item_mut(at))
            } else {
                let at = state
                    .passive
                    .find(namespace, key)
                    .ok_or("native fixture missing")?;
                edit(
                    state
                        .passive
                        .item_mut(at)
                        .registration
                        .as_mut()
                        .ok_or("native fixture missing")?,
                )
            }?;
            state.version = 3;
            Ok(result)
        })
    }
}

#[cfg(any(test, feature = "test-support"))]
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

#[cfg(all(unix, any(test, feature = "test-support")))]
pub fn scoped_ticket() -> Result<(Registry, String, Ticket), String> {
    let context = super::context().ok_or("native attempt scope missing")?;
    if context.receipt_only {
        return Err("native receipt scope cannot prepare input".into());
    }
    let ScopedAttempt::Ledger(registry) = context.attempt else {
        return Err("native channel attempt does not use shared history".into());
    };
    let ticket = registry.native_ticket(&context.namespace, &context.key)?;
    Ok((registry, context.namespace, ticket))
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
