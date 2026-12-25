//! A prepared native frame registry and ticket the upper-crate native input tests start from.

use super::native::{
    Disposition, Episode, EvidenceRegistration, Intent, Outcome, RestoredRecord, Settlement,
    Shared, Ticket,
    barrier::{Barrier, Supersession},
};
use super::*;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

struct Row {
    registration: Registration,
    entry: Option<Entry>,
}

impl Row {
    fn is(&self, namespace: &str, key: &Key) -> bool {
        self.registration.namespace == namespace && self.registration.key == *key
    }
}

type Rows = Vec<Row>;
type Item<'a> = (&'a Registration, Option<&'a Entry>, &'a Settlement);

fn located<'a>(rows: &'a Rows, namespace: &str, key: &Key) -> Result<&'a Row, String> {
    rows.iter()
        .find(|row| row.is(namespace, key))
        .ok_or_else(|| "native registration missing".into())
}

fn settlement_items(rows: &Rows) -> impl Iterator<Item = Item<'_>> {
    rows.iter().filter_map(|row| {
        let settlement = row.registration.native_settlement.as_ref()?;
        Some((&row.registration, row.entry.as_ref(), settlement))
    })
}

fn matches_key_witness(settlement: &Settlement, captured: &Ticket) -> bool {
    let current = &settlement.ticket;
    current.key == captured.key
        && current.channel_id == captured.channel_id
        && current.owning_episode == captured.owning_episode
        && current.extra == captured.extra
        && (captured.source.is_none() || current.source == captured.source)
}

fn evidence_item((registration, entry, settlement): Item<'_>) -> Result<Shared, String> {
    settlement.validate_for_activation(registration)?;
    let open =
        settlement.outcome.is_none() && !settlement.cleanup_complete && !settlement.not_sent();
    Ok(Arc::new(EvidenceRegistration {
        devices: Vec::new(),
        namespace: registration.namespace.clone(),
        absorbed_membership: None,
        candidate: open && !settlement.extra.contains_key("foreign_prompt_barrier"),
        not_sent: settlement.not_sent(),
        barrier: match open {
            true => settlement.known_barrier(&registration.namespace)?,
            false => None,
        },
        ticket: settlement.ticket.clone(),
        frame_hash: registration.frame.class_hash.clone(),
        exact_frame_hash: registration.frame.hash.clone(),
        receipts: entry
            .into_iter()
            .flat_map(|e| e.events.iter())
            .filter(|e| matches!(e.kind.as_str(), "user" | "command"))
            .filter_map(|e| e.row.clone())
            .collect(),
    }))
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
    candidate.validate_for_activation(registration)?;
    if let Some(existing) = &registration.native_settlement {
        return (existing.ticket == *ticket)
            .then_some(())
            .ok_or("native ticket changed".into());
    }
    registration.native_settlement = Some(candidate);
    Ok(())
}

/// Prepared native registrations held in memory; handles opened at one path share them.
#[derive(Clone)]
pub struct Registry(Arc<Mutex<Rows>>);

impl Registry {
    pub fn at(path: PathBuf) -> Self {
        static OPEN: LazyLock<Mutex<HashMap<PathBuf, Registry>>> = LazyLock::new(Default::default);
        let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
        open.entry(path)
            .or_insert_with(|| Self(Arc::default()))
            .clone()
    }

    fn rows(&self) -> MutexGuard<'_, Rows> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn inspect<T>(&self, read: impl FnOnce(&Rows) -> Result<T, String>) -> Result<T, String> {
        read(&self.rows())
    }

    fn edit<T>(&self, edit: impl FnOnce(&mut Rows) -> Result<T, String>) -> Result<T, String> {
        edit(&mut self.rows())
    }

    pub fn prepare(&self, namespace: &str, input: &Value) -> Result<(), String> {
        let key = json!({"identity":input["identity"],"attempt":input["attempt"]});
        let frame = input["payload"]["frame"]
            .as_str()
            .filter(|frame| !frame.is_empty())
            .ok_or("unprepared frame")?;
        let author = input["original"]["author_id"]
            .as_u64()
            .ok_or("missing author")?
            .to_string();
        let expected = &key["attempt"]["source"];
        let source = match (input.get("resolved_source"), &expected["kind"]) {
            (Some(source), _) if !source.is_null() => Some(source.clone()),
            (_, kind) if kind == "existing" => Some(json!({
                "target": key["attempt"]["target"], "provider": key["attempt"]["provider"],
                "session_id": expected["session_id"], "transcript": expected["transcript"],
                "file": expected["file"], "offset": expected["offset"], "binding_watermark": null,
            })),
            _ => None,
        };
        let source = source
            .map(serde_json::from_value::<Source>)
            .transpose()
            .map_err(|e| e.to_string())?;
        let key = Key::from(key);
        if let Some(source) = &source {
            source.validate(&key)?;
        }
        let bind = self.edit(|rows| {
            if let Some(row) = rows.iter().find(|row| row.is(namespace, &key)) {
                return Ok(row.registration.source.is_none() && source.is_some());
            }
            let registration = Registration {
                namespace: namespace.into(),
                key: key.clone(),
                frame: Frame::new(&author, frame),
                source: source.clone(),
                native_settlement: None,
            };
            let entry = source
                .as_ref()
                .map(|source| registration.frame.bind(&key, source));
            rows.push(Row {
                registration,
                entry,
            });
            Ok(false)
        })?;
        match source {
            Some(source) if bind => self.bind(namespace, &key, &source),
            _ => Ok(()),
        }
    }

    pub fn bind(
        &self,
        namespace: &str,
        key: impl Into<Key>,
        source: &Source,
    ) -> Result<(), String> {
        let key = &key.into();
        source.validate(key)?;
        self.edit(|rows| {
            let row = rows
                .iter_mut()
                .find(|row| row.is(namespace, key))
                .ok_or("attempt registration missing")?;
            if let Some(old) = &row.registration.source {
                return (old == source)
                    .then_some(())
                    .ok_or_else(|| "source already bound".into());
            }
            row.registration.source = Some(source.clone());
            if let Some(native) = &mut row.registration.native_settlement {
                native.ticket.source = Some(source.clone());
            }
            row.entry = Some(row.registration.frame.bind(key, source));
            Ok(())
        })
    }

    pub fn source(&self, namespace: &str, key: impl Into<Key>) -> Result<Source, String> {
        let key = &key.into();
        self.inspect(|rows| {
            located(rows, namespace, key)?
                .registration
                .source
                .clone()
                .ok_or_else(|| "source not bound".into())
        })
    }

    fn push_receipt(
        &self,
        namespace: &str,
        key: &Key,
        (kind, row): (&str, &str),
        frame_hash: &str,
    ) -> Result<(), String> {
        self.edit(|rows| {
            let kept = rows
                .iter_mut()
                .find(|kept| kept.is(namespace, key))
                .ok_or("native receipt fixture missing")?;
            if kept.registration.frame.hash != frame_hash {
                return Err("native fixture receipt mismatch".into());
            }
            let entry = kept
                .entry
                .as_mut()
                .ok_or("native receipt fixture unbound")?;
            let key = format!("{kind}:{row}");
            if !entry.events.iter().any(|event| event.key == key) {
                entry.events.push(Event {
                    key,
                    row: Some(row.into()),
                    kind: kind.into(),
                });
            }
            Ok(())
        })
    }

    pub fn receipt(
        &self,
        namespace: &str,
        key: impl Into<Key>,
        (path, offset, kind, row, frame): (&Path, u64, &str, Option<&str>, &str),
    ) -> Option<bool> {
        let key = &key.into();
        let row = row.map_or_else(|| offset.to_string(), str::to_owned);
        let source = self.source(namespace, key.clone()).ok()?;
        if source.transcript != path || source.offset > offset {
            return None;
        }
        self.push_receipt(namespace, key, (kind, &row), &hash(frame))
            .ok()
            .map(|()| true)
    }
}

impl Frame {
    fn new(author: &str, text: &str) -> Self {
        Self {
            author: author.into(),
            hash: hash(text),
            class_hash: hash(text.trim()),
            body_hash: hash(text.split_once(']').map_or("", |(_, tail)| {
                tail.strip_prefix(' ')
                    .or_else(|| tail.strip_prefix('\n'))
                    .unwrap_or(tail)
            })),
            header: text
                .split_once(']')
                .map_or(text, |(head, _)| head)
                .to_string()
                + "]",
            screen_prefix: text.into(),
        }
    }
}

impl Settlement {
    /// The stored barrier, only while its raw value is exactly the known shape.
    pub(crate) fn known_barrier(&self, namespace: &str) -> Result<Option<Barrier>, String> {
        let Some(barrier) = self.barrier(namespace)? else {
            return Ok(None);
        };
        let raw = serde_json::to_value(&barrier).map_err(|e| e.to_string())?;
        Ok((self.extra.get("foreign_prompt_barrier") == Some(raw)).then_some(barrier))
    }

    /// A native result crosses the barrier stored now only as its exact interrupt supersession.
    pub fn admits_native(&self, namespace: &str, outcome: &Outcome) -> Result<(), String> {
        let proof = outcome.extra.get("native_proof").unwrap_or_default();
        if !self.extra.contains_key("foreign_prompt_barrier") && proof["supersedes"].is_null() {
            return Ok(());
        }
        let refused = "native execution crosses foreign prompt barrier";
        let barrier = self
            .known_barrier(namespace)
            .ok()
            .flatten()
            .ok_or(refused)?;
        let digest = barrier.digest()?;
        let claim: Supersession =
            serde_json::from_value(proof["supersedes"].clone()).map_err(|_| refused)?;
        if outcome.disposition != Disposition::Cancelled
            || outcome.range != Some([barrier.membership_range[1], barrier.foreign_range[1]])
            || proof["range"] != json!(outcome.range)
            || proof["disposition"] != json!(outcome.disposition)
            || !proof["run"].is_object()
            || claim.barrier_digest != digest
            || claim.interrupt_row != barrier.foreign_row
            || proof["namespace"] != *namespace
            || proof["ticket"] != json!(self.ticket)
            || proof["membership_row"] != *barrier.membership_row
            || proof["membership_range"] != json!(barrier.membership_range)
            || proof["closer_range"] != json!(barrier.foreign_range)
        {
            return Err(refused.into());
        }
        Ok(())
    }
}

impl Registry {
    pub fn native_boot_record(
        &self,
        namespace: &str,
        ticket: &Ticket,
    ) -> Result<RestoredRecord, String> {
        self.inspect(|snapshot| {
            let row = located(snapshot, namespace, &ticket.key)?;
            let (registration, entry) = (&row.registration, &row.entry);
            let settlement = registration
                .native_settlement
                .clone()
                .ok_or("native ticket missing")?;
            settlement.validate_for_activation(registration)?;
            if settlement.ticket != *ticket {
                return Err("native boot record ticket changed".into());
            }
            Ok(RestoredRecord {
                namespace: namespace.into(),
                settlement,
                registration: registration.clone(),
                entry: entry.clone(),
            })
        })
    }

    pub fn native_evidence_registrations_for_test(&self) -> Result<Vec<Shared>, String> {
        self.inspect(|state| {
            settlement_items(state)
                .filter(|(_, _, item)| {
                    item.outcome.is_none() && !item.cleanup_complete && !item.not_sent()
                })
                .map(evidence_item)
                .collect()
        })
    }

    pub(crate) fn native_evidence_registrations(&self) -> Result<Vec<Shared>, String> {
        self.native_evidence_registrations_for_test()
    }

    pub fn native_classification_registrations(&self) -> Result<Vec<Shared>, String> {
        self.inspect(|state| settlement_items(state).map(evidence_item).collect())
    }

    pub fn native_notice_registrations(
        &self,
        channel: u64,
        source_matches: impl Fn(&Ticket) -> bool,
    ) -> Result<Vec<(Shared, Settlement)>, String> {
        self.inspect(|state| {
            settlement_items(state)
                .filter(|(_, _, owner)| {
                    owner.ticket.channel_id == channel && source_matches(&owner.ticket)
                })
                .map(|item| Ok((evidence_item(item)?, item.2.clone())))
                .collect()
        })
    }

    pub fn prepare_native_intent(
        &self,
        namespace: &str,
        key: impl Into<Key>,
        channel: u64,
        intent: &Intent,
    ) -> Result<(), String> {
        let key = &key.into();
        let episode = intent.episode(key.primary().ok_or("missing primary")?)?;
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

    pub fn prepare_native(&self, namespace: &str, ticket: &Ticket) -> Result<(), String> {
        self.fixture_registration(namespace, &ticket.key, |registration| {
            prepare_ticket(registration, ticket)
        })
    }

    pub fn record_native_outcome(
        &self,
        namespace: &str,
        ticket: &Ticket,
        outcome: &Outcome,
    ) -> Result<bool, String> {
        self.fixture_settlement_mut(namespace, ticket, "native ticket missing", |current| {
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

    fn inspect_settlement<T>(
        &self,
        namespace: &str,
        key: &Key,
        op: impl FnOnce(&Settlement) -> Result<T, String>,
    ) -> Result<T, String> {
        self.inspect(|snapshot| {
            let registration = &located(snapshot, namespace, key)?.registration;
            let current = registration
                .native_settlement
                .as_ref()
                .ok_or("native ticket missing")?;
            current.validate_for_activation(registration)?;
            op(current)
        })
    }
    fn fixture_settlement_mut<T>(
        &self,
        namespace: &str,
        ticket: &Ticket,
        missing: &str,
        op: impl FnOnce(&mut Settlement) -> Result<T, String>,
    ) -> Result<T, String> {
        self.fixture_registration(namespace, &ticket.key, |registration| {
            op(registration.native_settlement.as_mut().ok_or(missing)?)
        })
    }
    pub fn native_ticket(&self, namespace: &str, key: impl Into<Key>) -> Result<Ticket, String> {
        self.inspect_settlement(namespace, &key.into(), |current| Ok(current.ticket.clone()))
    }

    pub fn note_native_any_key(&self, namespace: &str, ticket: &Ticket) -> Result<(), String> {
        self.fixture_registration(namespace, &ticket.key, |registration| {
            let current = registration
                .native_settlement
                .as_ref()
                .ok_or("native ticket missing")?;
            current.validate_for_activation(registration)?;
            if !matches_key_witness(current, ticket) || current.outcome.is_some() {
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

    pub fn native_settlement(
        &self,
        namespace: &str,
        ticket: &Ticket,
    ) -> Result<Settlement, String> {
        self.inspect_settlement(namespace, &ticket.key, |current| {
            if current.ticket != *ticket {
                return Err("native settlement ticket mismatch".into());
            }
            Ok(current.clone())
        })
    }

    pub fn ack_native_cleanup(
        &self,
        namespace: &str,
        ticket: &Ticket,
        outcome: &Outcome,
    ) -> Result<bool, String> {
        self.fixture_settlement_mut(namespace, ticket, "native ticket missing", |current| {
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

    fn fixture_registration<T>(
        &self,
        namespace: &str,
        key: &Key,
        edit: impl FnOnce(&mut Registration) -> Result<T, String>,
    ) -> Result<T, String> {
        self.edit(|state| {
            let row = state
                .iter_mut()
                .find(|row| row.is(namespace, key))
                .ok_or("native fixture missing")?;
            edit(&mut row.registration)
        })
    }
}

pub struct Fixture {
    pub history: Registry,
    pub ticket: Ticket,
    pub input: Value,
}

impl Fixture {
    pub fn at(path: PathBuf, channel: u64, primary: bool) -> Self {
        Self::at_execution(path, channel, primary, "incarnation-1")
    }
    pub fn at_execution(path: PathBuf, channel: u64, primary: bool, execution: &str) -> Self {
        let target = json!({
            "host": "herdr", "owner": "fixture-pane", "root": path.parent().unwrap(),
            "execution_nonce": execution
        });
        Self::at_target(path, channel, primary, target)
    }

    pub fn at_target(path: PathBuf, channel: u64, primary: bool, target: Value) -> Self {
        Self::at_message(path, channel, channel + 1, primary, target)
    }

    pub fn at_message(
        path: PathBuf,
        channel: u64,
        message: u64,
        primary: bool,
        target: Value,
    ) -> Self {
        Self::at_namespace(path, channel, message, primary, target, "native-fixture")
    }

    pub fn at_namespace(
        path: PathBuf,
        channel: u64,
        message: u64,
        primary: bool,
        target: Value,
        namespace: &str,
    ) -> Self {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let transcript = path.with_extension("jsonl");
        std::fs::write(&transcript, "native input\n").unwrap();
        let key = json!({"identity":{"primary":message,"sources":[{"message_id":message,"queued_generation":1}]},
            "attempt":{"nonce":format!("attempt-{channel}"),"provider":"claude",
                "target":target,
                "source":{"kind":"existing","session_id":"native","transcript":transcript,
                    "file":file_id(&std::fs::metadata(&transcript).unwrap()),"offset":0}}});
        let input = json!({"identity":key["identity"],"attempt":key["attempt"],
            "original":{"author_id":7},"payload":{"frame":"한국어 원본 입력"}});
        let history = Registry::at(path);
        history.prepare(namespace, &input).unwrap();
        let ticket = Ticket {
            key: Key::from(&key),
            channel_id: channel,
            source: Some(history.source(namespace, &key).unwrap()),
            extra: Default::default(),
            owning_episode: primary.then(|| Episode {
                user_message_id: message,
                turn_nonce: format!("episode-{channel}"),
                generation: 1,
                extra: Default::default(),
            }),
        };
        history.prepare_native(namespace, &ticket).unwrap();
        Self {
            history,
            ticket,
            input,
        }
    }
    pub fn outcome(disposition: Disposition) -> Outcome {
        Outcome {
            disposition,
            range: Some([0, 1]),
            extra: Default::default(),
        }
    }
}

impl Registry {
    fn edit_native_fixture(
        &self,
        namespace: &str,
        ticket: &Ticket,
        edit: impl FnOnce(&mut Settlement) -> Result<(), String>,
    ) -> Result<(), String> {
        self.fixture_settlement_mut(namespace, ticket, "native fixture missing", |saved| {
            if !matches_key_witness(saved, ticket) {
                return Err("native fixture ticket changed".into());
            }
            edit(saved)
        })
    }

    pub fn native_not_sent_blocking(&self, namespace: &str, ticket: &Ticket) -> Result<(), String> {
        self.edit_native_fixture(namespace, ticket, |saved| {
            if saved.outcome.is_some() || saved.extra.is_true("any_key") {
                return Err("native fixture already keyed or settled".into());
            }
            saved.extra.insert("not_sent".into(), Value::Bool(true));
            Ok(())
        })
    }

    pub fn try_native_control_with_notice(
        &self,
        namespace: &str,
        ticket: &Ticket,
        disposition: Disposition,
        row: Option<Value>,
        hold_bound_notice: Option<uuid::Uuid>,
    ) -> Result<(), String> {
        self.edit_native_fixture(namespace, ticket, |saved| {
            if !saved.extra.is_true("any_key") || saved.not_sent() {
                return Err("native fixture not keyed".into());
            }
            let intent = native::control::Intent {
                namespace: namespace.into(),
                ticket: saved.ticket.clone(),
                disposition: disposition.clone(),
                row,
                hold_bound_notice,
            };
            let proof = serde_json::to_value(&intent).map_err(|error| error.to_string())?;
            let outcome = Outcome {
                disposition,
                range: None,
                extra: Extra::from_iter([("control_proof".into(), proof.clone())]),
            };
            if !intent.validates(namespace, &saved.ticket, &outcome) {
                return Err("native fixture control proof invalid".into());
            }
            if saved.outcome.is_some() {
                return Ok(());
            }
            saved.extra.insert("control_intent".into(), proof);
            saved.outcome = Some(outcome);
            Ok(())
        })
    }

    pub fn try_native_receipt(
        &self,
        namespace: &str,
        ticket: &Ticket,
        (kind, row, range, through, observed_hash): (&str, &str, (u64, u64), u64, &str),
        expected: &str,
    ) -> Result<(), String> {
        self.check_fixture_stamp(ticket, expected)?;
        let source = ticket
            .source
            .as_ref()
            .ok_or("native fixture source missing")?;
        if !matches!(kind, "user" | "command")
            || row.is_empty()
            || range.0 < source.offset
            || range.0 >= range.1
            || range.1 > through
        {
            return Err("native fixture receipt invalid".into());
        }
        let saved = self.native_settlement(namespace, ticket)?;
        if !saved.extra.is_true("any_key") || saved.not_sent() {
            return Err("native fixture receipt mismatch".into());
        }
        self.push_receipt(namespace, &ticket.key, (kind, row), observed_hash)
    }

    pub fn record_native_outcome_at_stamp(
        &self,
        namespace: &str,
        ticket: &Ticket,
        outcome: &Outcome,
        expected: &str,
    ) -> Result<bool, String> {
        self.check_fixture_stamp(ticket, expected)?;
        let saved = self.native_settlement(namespace, ticket)?;
        if saved.not_sent() {
            return Err("native fixture proven not sent".into());
        }
        if outcome.extra.contains_key("native_proof") {
            saved.admits_native(namespace, outcome)?;
        }
        self.record_native_outcome(namespace, ticket, outcome)
    }

    fn check_fixture_stamp(&self, ticket: &Ticket, expected: &str) -> Result<(), String> {
        let registrations = self.native_notice_registrations(ticket.channel_id, |candidate| {
            candidate.source.as_ref().is_none_or(|candidate| {
                ticket.source.as_ref().is_some_and(|source| {
                    source.file == candidate.file
                        && source.transcript == candidate.transcript
                        && source.session_id == candidate.session_id
                        && source.provider == candidate.provider
                })
            })
        })?;
        let registrations = registrations
            .into_iter()
            .map(|(item, _)| item)
            .collect::<Vec<_>>();
        (native::registrations_fingerprint(&registrations)? == expected)
            .then_some(())
            .ok_or("native fixture stamp changed".into())
    }

    pub fn record_native_barrier(&self, proof: &Barrier) -> Result<bool, String> {
        proof.validate(&proof.namespace, &proof.ticket)?;
        self.fixture_settlement_mut(
            &proof.namespace,
            &proof.ticket,
            "native fixture missing",
            |saved| {
                if saved.ticket != proof.ticket
                    || !saved.extra.is_true("any_key")
                    || saved.outcome.is_some()
                {
                    return Err("native fixture barrier mismatch".into());
                }
                let value = serde_json::to_value(proof).map_err(|error| error.to_string())?;
                Ok(saved
                    .extra
                    .insert("foreign_prompt_barrier".into(), value.clone())
                    != Some(value))
            },
        )
    }
}
