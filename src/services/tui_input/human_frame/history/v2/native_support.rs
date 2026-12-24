//! A prepared native frame registry and ticket the upper-crate native input tests start from.

use super::native::{Disposition, Episode, Outcome, Ticket};
use super::*;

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
    pub fn scope_ticket(&self, namespace: &str, key: impl Into<Key>) -> Ticket {
        let key = key.into();
        Ticket {
            source: Some(self.source(namespace, key.clone()).unwrap()),
            key,
            channel_id: 1,
            extra: Default::default(),
            owning_episode: None,
        }
    }

    fn edit_native_fixture(
        &self,
        namespace: &str,
        ticket: &Ticket,
        edit: impl FnOnce(&mut super::native::Settlement) -> Result<(), String>,
    ) -> Result<(), String> {
        self.fixture_settlement_mut(namespace, ticket, "native fixture missing", |saved| {
            if !saved.matches_key_witness(ticket) {
                return Err("native fixture ticket changed".into());
            }
            edit(saved)
        })
    }

    pub fn try_native_settlement(
        &self,
        namespace: &str,
        ticket: &Ticket,
    ) -> Result<super::native::Settlement, String> {
        self.native_settlement(namespace, ticket)
    }

    pub fn try_ack_native_cleanup(
        &self,
        namespace: &str,
        ticket: &Ticket,
        outcome: &Outcome,
    ) -> Result<bool, String> {
        self.ack_native_cleanup(namespace, ticket, outcome)
    }

    pub fn try_native_not_sent_for_test(
        &self,
        namespace: &str,
        ticket: &Ticket,
    ) -> Result<(), String> {
        self.native_not_sent_blocking(namespace, ticket)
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

    pub fn bind_native_source(
        &self,
        namespace: &str,
        ticket: &Ticket,
        source: &Source,
    ) -> Result<(), String> {
        source.validate(&ticket.key)?;
        self.transaction(|state| {
            let (registration, _) = state
                .locate(namespace, &ticket.key)
                .ok_or("native fixture missing")?;
            let saved = registration
                .native_settlement
                .as_ref()
                .ok_or("native fixture missing")?;
            if !saved.matches_key_witness(ticket) {
                return Err("native fixture ticket changed".into());
            }
            if let Some(old) = registration.source.as_ref() {
                return (old == source)
                    .then_some(())
                    .ok_or("native fixture source changed".into());
            }
            if saved.outcome.is_some() || saved.not_sent() {
                return Err("native fixture terminal".into());
            }
            if let Some(at) = state.planned.find(namespace, &ticket.key) {
                let mut registration = state.planned.remove(at);
                registration.source = Some(source.clone());
                registration
                    .native_settlement
                    .as_mut()
                    .unwrap()
                    .ticket
                    .source = Some(source.clone());
                state.live.push(Bound {
                    entry: registration.frame.bind(&ticket.key, source),
                    registration,
                });
            } else {
                let at = state
                    .passive
                    .find(namespace, &ticket.key)
                    .ok_or("unbound native fixture missing")?;
                let mut passive = state.passive.item_mut(at);
                let registration = passive
                    .registration
                    .as_mut()
                    .ok_or("native fixture missing")?;
                registration.source = Some(source.clone());
                registration
                    .native_settlement
                    .as_mut()
                    .unwrap()
                    .ticket
                    .source = Some(source.clone());
                passive.entry = Some(registration.frame.bind(&ticket.key, source));
            }
            Ok(())
        })
    }

    pub fn try_native_control(
        &self,
        namespace: &str,
        ticket: &Ticket,
        disposition: Disposition,
        row: Option<Value>,
    ) -> Result<(), String> {
        self.try_native_control_with_notice(namespace, ticket, disposition, row, None)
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
            let intent = super::native::control::Intent {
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
        self.transaction(|state| {
            let (registration, entry) = state
                .locate(namespace, &ticket.key)
                .ok_or("native fixture missing")?;
            let saved = registration
                .native_settlement
                .as_ref()
                .ok_or("native fixture missing")?;
            if saved.ticket != *ticket
                || !saved.extra.is_true("any_key")
                || saved.not_sent()
                || registration.frame.hash != observed_hash
            {
                return Err("native fixture receipt mismatch".into());
            }
            let key = format!("{kind}:{row}");
            if entry.is_some_and(|entry| entry.events.iter().any(|event| event.key == key)) {
                return Ok(());
            }
            let event = Event {
                key,
                row: Some(row.into()),
                kind: kind.into(),
            };
            if let Some(at) = state.live.find(namespace, &ticket.key) {
                state.live.item_mut(at).entry.events.push(event);
            } else {
                let at = state
                    .passive
                    .find(namespace, &ticket.key)
                    .ok_or("native receipt fixture missing")?;
                state
                    .passive
                    .item_mut(at)
                    .entry
                    .as_mut()
                    .ok_or("native receipt fixture unbound")?
                    .events
                    .push(event);
            }
            Ok(())
        })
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
        (super::native::registrations_fingerprint(&registrations)? == expected)
            .then_some(())
            .ok_or("native fixture stamp changed".into())
    }

    pub fn record_native_barrier(
        &self,
        proof: &super::native::barrier::Barrier,
    ) -> Result<bool, String> {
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
