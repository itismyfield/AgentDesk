//! A release admission never waits for another registry owner or loses an unflushed candidate.
use super::super::publication::{
    CACHE_BUSY, CONTROL_CANDIDATE_UNCONFIRMED, HISTORY_BUSY, PUBLICATION_BUSY, lock_mutex,
};
use super::*;

const CONTROL_UNCONFIRMED: &str = "native control durability unconfirmed";
use crate::services::discord::runtime_store::{
    AtomicWriteContext,
    durable_publish::{self, FlushStatus},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Intent {
    pub namespace: String,
    pub ticket: Ticket,
    pub disposition: Disposition,
    pub row: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_bound_notice: Option<uuid::Uuid>,
}

impl Intent {
    pub fn owns_row(&self, row: &Value) -> bool {
        let Some(source) = &self.ticket.source else {
            return false;
        };
        let Some(episode) = &self.ticket.owning_episode else {
            return false;
        };
        row["provider"] == "claude"
            && row["channel_id"] == self.ticket.channel_id
            && row["user_msg_id"] == episode.user_message_id
            && row["born_generation"] == episode.generation
            && row["turn_nonce"] == episode.turn_nonce
            && row["session_id"] == source.session_id
            && row["output_path"].as_str() == source.transcript.to_str()
            && row["hosted_execution_nonce"] == source.target["execution_nonce"]
    }

    pub fn runtime_matches(&self, row: &Value) -> bool {
        self.owns_row(row)
            && self.row.as_ref().is_some_and(|saved| {
                saved["started_at"] == row["started_at"]
                    && saved["turn_start_offset"] == row["turn_start_offset"]
            })
    }

    pub fn validates(&self, namespace: &str, ticket: &Ticket, outcome: &Outcome) -> bool {
        self.namespace == namespace
            && self.ticket == *ticket
            && ticket.source.as_ref().is_some_and(|source| {
                source.provider == "claude"
                    && !source.session_id.is_empty()
                    && source.file != [0, 0]
                    && source.target == ticket.key["attempt"]["target"]
            })
            && ticket.owning_episode.is_some()
            && self.row.as_ref().is_none_or(|row| self.owns_row(row))
            && ticket.source.is_some()
            && matches!(
                self.disposition,
                Disposition::Cancelled | Disposition::OperatorReleased
            )
            && (self.hold_bound_notice.is_none()
                || self.disposition == Disposition::OperatorReleased)
            && outcome.disposition == self.disposition
            && outcome.range.is_none()
            && outcome.extra.get("control_proof") == serde_json::to_value(self).ok().as_ref()
    }
}

impl Registry {
    /// A nonblocking control operation can be tried again when the contended lock is free.
    pub fn is_native_control_busy(error: &str) -> bool {
        matches!(error, CACHE_BUSY | HISTORY_BUSY | PUBLICATION_BUSY)
    }

    /// A candidate can become durable at the same read revision.
    pub fn is_native_publication_unconfirmed(error: &str) -> bool {
        matches!(
            error,
            CANDIDATE_UNCONFIRMED
                | PUBLICATION_UNCONFIRMED
                | CONTROL_CANDIDATE_UNCONFIRMED
                | CONTROL_UNCONFIRMED
        )
    }

    pub fn same_control_registry(&self, other: &Self) -> bool {
        self.path == other.path
    }
    #[track_caller]
    pub fn try_native_settlement(
        &self,
        namespace: &str,
        ticket: &Ticket,
    ) -> Result<Settlement, String> {
        self.try_inspect_native_settlement(namespace, ticket, true, |current| {
            if current.ticket != *ticket {
                return Err("native settlement ticket mismatch".into());
            }
            Ok(current.clone())
        })
    }

    #[track_caller]
    pub fn try_native_control_settlement(
        &self,
        namespace: &str,
        ticket: &Ticket,
        check: impl FnOnce(&Ticket) -> Result<(), String>,
    ) -> Result<Option<(Settlement, Intent)>, String> {
        self.try_inspect_native_settlement(namespace, ticket, false, |current| {
            check(&current.ticket)?;
            let Some(value) = current.extra.get("control_intent") else {
                return Ok(None);
            };
            let intent = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
            Ok(Some((current.clone(), intent)))
        })
    }

    #[track_caller]
    fn try_inspect_native_settlement<T>(
        &self,
        namespace: &str,
        ticket: &Ticket,
        confirm: bool,
        inspect: impl FnOnce(&Settlement) -> Result<T, String>,
    ) -> Result<T, String> {
        self.try_read_cache(ticket, confirm, |cache| {
            let snapshot = cache.state().ok_or("history cache unavailable")?;
            let (registration, _) = snapshot
                .locate(namespace, &ticket.key)
                .ok_or("native registration missing")?;
            let current = registration
                .native_settlement
                .as_ref()
                .ok_or("native ticket missing")?;
            current.validate(registration)?;
            inspect(current)
        })
    }

    #[track_caller]
    pub fn try_ack_native_cleanup(
        &self,
        namespace: &str,
        ticket: &Ticket,
        outcome: &Outcome,
    ) -> Result<bool, String> {
        self.try_control_transaction_checked(
            ticket,
            |snapshot| {
                let (registration, _) = snapshot
                    .locate(namespace, &ticket.key)
                    .ok_or("native registration missing")?;
                let current = registration
                    .native_settlement
                    .as_ref()
                    .ok_or("native ticket missing")?;
                current.validate(registration)?;
                if current.ticket != *ticket
                    || current.outcome.as_ref() != Some(outcome)
                    || (outcome.disposition == Disposition::WithdrawnNotExecuted
                        && !current.withdrawal_notice)
                {
                    return Err("native cleanup admission missing".into());
                }
                Ok(())
            },
            |snapshot, ()| {
                let first = with_settlement(snapshot, namespace, &ticket.key, |current| {
                    !std::mem::replace(&mut current.cleanup_complete, true)
                })?;
                snapshot.version = 3;
                Ok(first)
            },
        )
    }
    #[track_caller]
    pub fn try_native_boot_record(
        &self,
        namespace: &str,
        ticket: &Ticket,
    ) -> Result<RestoredRecord, String> {
        self.try_read_cache(ticket, true, |cache| {
            let snapshot = cache.state().ok_or("history cache unavailable")?;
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

    #[cfg(any(test, feature = "test-support"))]
    pub fn try_native_not_sent_for_test(
        &self,
        namespace: &str,
        ticket: &Ticket,
    ) -> Result<(), String> {
        self.try_native_not_sent(namespace, ticket)
    }

    #[track_caller]
    pub(crate) fn try_native_not_sent(
        &self,
        namespace: &str,
        ticket: &Ticket,
    ) -> Result<(), String> {
        self.try_control_transaction_checked(
            ticket,
            |state| check_not_sent(state, namespace, ticket),
            |state, ()| mark_not_sent(state, namespace, ticket),
        )
    }

    /// The same no-key record, waiting for the registry lock; only off the async workers.
    pub fn native_not_sent_blocking(&self, namespace: &str, ticket: &Ticket) -> Result<(), String> {
        self.transaction_checked(
            |state| check_not_sent(state, namespace, ticket),
            |state| mark_not_sent(state, namespace, ticket),
        )
    }

    /// The no-key record outlasts a brief registry contention by awaiting between tries, so it
    /// never parks a worker; past the bound the busy refusal stands.
    pub async fn native_not_sent(&self, namespace: &str, ticket: &Ticket) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(1500);
        loop {
            let (history, namespace, ticket) = (self.clone(), namespace.to_owned(), ticket.clone());
            let result = tokio::task::spawn_blocking(move || {
                history.try_native_not_sent(&namespace, &ticket)
            })
            .await
            .map_err(|error| error.to_string())?;
            match result {
                Err(error)
                    if Self::is_native_control_busy(&error)
                        && tokio::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                }
                done => return done,
            }
        }
    }

    #[track_caller]
    pub fn try_native_control(
        &self,
        namespace: &str,
        ticket: &Ticket,
        disposition: Disposition,
        row: Option<Value>,
    ) -> Result<(), String> {
        self.try_native_control_with_notice(namespace, ticket, disposition, row, None)
    }

    #[track_caller]
    pub fn try_native_control_with_notice(
        &self,
        namespace: &str,
        ticket: &Ticket,
        disposition: Disposition,
        row: Option<Value>,
        hold_bound_notice: Option<uuid::Uuid>,
    ) -> Result<(), String> {
        if hold_bound_notice.is_some() && disposition != Disposition::OperatorReleased {
            return Err("hold-bound notice requires operator release".into());
        }
        if !matches!(
            disposition,
            Disposition::Cancelled | Disposition::OperatorReleased
        ) {
            return Err("native control disposition invalid".into());
        }
        self.try_control_transaction_checked(
            ticket,
            |state| {
                let (registration, _) = state
                    .locate(namespace, &ticket.key)
                    .ok_or("native control registration missing")?;
                let current = registration
                    .native_settlement
                    .as_ref()
                    .ok_or("native control ticket missing")?;
                current.validate(registration)?;
                let mut expected = ticket.clone();
                if expected.source.is_none() {
                    expected.source =
                        merge_source(&expected.key, None, current.ticket.source.as_ref())?;
                }
                if current.ticket != expected
                    || expected.owning_episode.is_none()
                    || expected.source.is_none()
                    || current.extra.get("any_key") != Some(&Value::Bool(true))
                    || current.extra.get("not_sent") == Some(&Value::Bool(true))
                {
                    return Err("native control ownership/key evidence missing".into());
                }
                let intent = Intent {
                    namespace: namespace.into(),
                    ticket: expected,
                    disposition,
                    row,
                    hold_bound_notice,
                };
                merge_source(&intent.ticket.key, None, intent.ticket.source.as_ref())?;
                let control_intent = if let Some(saved) = current.extra.get("control_intent") {
                    let saved: Intent =
                        serde_json::from_value(saved.clone()).map_err(|e| e.to_string())?;
                    if saved.namespace != namespace
                        || saved.ticket != intent.ticket
                        || saved.row.as_ref().is_some_and(|row| !saved.owns_row(row))
                    {
                        return Err("native control intent changed".into());
                    }
                    if hold_bound_notice.is_some()
                        && (saved.hold_bound_notice != hold_bound_notice
                            || !current.outcome.as_ref().is_some_and(|outcome| {
                                saved.validates(namespace, &intent.ticket, outcome)
                            }))
                    {
                        return Err("native hold-bound control proof changed".into());
                    }
                    None
                } else {
                    if hold_bound_notice.is_some() && current.outcome.is_some() {
                        return Err(
                            "native outcome already committed without this hold-bound notice"
                                .into(),
                        );
                    }
                    if intent.row.as_ref().is_some_and(|row| !intent.owns_row(row)) {
                        return Err("native control row belongs to another execution".into());
                    }
                    Some(serde_json::to_value(&intent).map_err(|e| e.to_string())?)
                };
                let outcome = if current.outcome.is_none() {
                    Some(Outcome {
                        disposition: intent.disposition.clone(),
                        range: None,
                        extra: serde_json::Map::from_iter([(
                            "control_proof".into(),
                            serde_json::to_value(&intent).map_err(|e| e.to_string())?,
                        )]),
                    })
                } else {
                    None
                };
                Ok((control_intent, outcome))
            },
            |state, (control_intent, outcome)| {
                with_settlement(state, namespace, &ticket.key, |native| {
                    if let Some(control_intent) = control_intent {
                        native.extra.insert("control_intent".into(), control_intent);
                    }
                    if let Some(outcome) = outcome {
                        native.outcome = Some(outcome);
                    }
                })?;
                state.version = 3;
                Ok(())
            },
        )
    }

    /// A rejected check leaves the decoded history and its generation reusable.
    #[track_caller]
    pub(in crate::services::tui_input::human_frame::history::v2) fn try_control_transaction_checked<
        T,
        C,
    >(
        &self,
        ticket: &Ticket,
        check: impl FnOnce(&Snapshot) -> Result<C, String>,
        apply: impl FnOnce(&mut Snapshot, C) -> Result<T, String>,
    ) -> Result<T, String> {
        self.write_history(Some(ticket), false, check, |ledger, checked| match ledger {
            Ledger::V2(state) => apply(state, checked),
            Ledger::V1 => Err("native control requires V2 history".into()),
        })
    }

    #[track_caller]
    fn try_read_cache<T>(
        &self,
        ticket: &Ticket,
        confirm: bool,
        apply: impl FnOnce(&read_stamp::Cache) -> Result<T, String>,
    ) -> Result<T, String> {
        let ticket = Some(ticket);
        let mut observation = self.state.locks.observe(ticket);
        let mut pending = lock_mutex(
            &self.state.pending,
            &mut observation.publication,
            ticket,
            PUBLICATION_BUSY,
        )?;
        self.recover_publication(&mut pending, ticket)?;
        let mut cache = lock_mutex(
            &self.state.cached,
            &mut observation.cache,
            ticket,
            CACHE_BUSY,
        )?;
        cache.settle(Some(&mut pending));
        let stamp = if cache.publishing() {
            cache.disk.clone()
        } else {
            let stamp = self.stamp()?;
            cache.refresh_for_write(&self.path)?;
            if stamp != self.stamp()? {
                return Err(CONTROL_UNCONFIRMED.into());
            }
            stamp
        };
        let result = apply(&cache)?;
        drop(cache);
        drop(pending);
        if confirm {
            self.confirm_native_durability(stamp)?;
        }
        Ok(result)
    }

    pub(in crate::services::tui_input::human_frame::history::v2) fn confirm_native_durability(
        &self,
        stamp: Option<crate::services::tui_o::shadow::capture::Fingerprint>,
    ) -> Result<(), String> {
        let confirmed = self
            .state
            .confirmed
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if stamp.is_some() && *confirmed == stamp {
            return Ok(());
        }
        drop(confirmed);
        let context = AtomicWriteContext::new("injected_frames_v2");
        if durable_publish::retry_published_status(&self.path, context) != FlushStatus::Flushed {
            return Err(CONTROL_UNCONFIRMED.into());
        }
        *self
            .state
            .confirmed
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = stamp;
        Ok(())
    }
}

fn check_not_sent(state: &Snapshot, namespace: &str, ticket: &Ticket) -> Result<(), String> {
    let (registration, _) = state
        .locate(namespace, &ticket.key)
        .ok_or("native no-key registration missing")?;
    let native = registration
        .native_settlement
        .as_ref()
        .ok_or("native no-key ticket missing")?;
    native.validate(registration)?;
    if !native.matches_key_witness(ticket)
        || native.outcome.is_some()
        || native.extra.get("any_key") == Some(&Value::Bool(true))
    {
        return Err("native no-key witness superseded".into());
    }
    Ok(())
}

fn mark_not_sent(state: &mut Snapshot, namespace: &str, ticket: &Ticket) -> Result<(), String> {
    with_settlement(state, namespace, &ticket.key, |native| {
        native.extra.insert("not_sent".into(), Value::Bool(true));
    })?;
    state.version = 3;
    Ok(())
}

fn with_settlement<T>(
    state: &mut Snapshot,
    namespace: &str,
    key: &Value,
    apply: impl FnOnce(&mut Settlement) -> T,
) -> Result<T, String> {
    let missing = "native control registration missing";
    if let Some(at) = state.live.find(namespace, key) {
        let mut bound = state.live.item_mut(at);
        return Ok(apply(
            bound
                .registration
                .native_settlement
                .as_mut()
                .ok_or(missing)?,
        ));
    }
    if let Some(at) = state.planned.find(namespace, key) {
        let mut registration = state.planned.item_mut(at);
        return Ok(apply(
            registration.native_settlement.as_mut().ok_or(missing)?,
        ));
    }
    let at = state.passive.find(namespace, key).ok_or(missing)?;
    let mut passive = state.passive.item_mut(at);
    let registration = passive.registration.as_mut().ok_or(missing)?;
    Ok(apply(
        registration.native_settlement.as_mut().ok_or(missing)?,
    ))
}
