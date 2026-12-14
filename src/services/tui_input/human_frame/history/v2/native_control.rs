//! A release admission never waits for another registry owner or loses an unflushed candidate.
use super::super::lock_observation::{Guard, Lock};
use super::*;

const CACHE_BUSY: &str = "native control cache busy";
const HISTORY_BUSY: &str = "native control history busy";
const PUBLICATION_BUSY: &str = "native control publication busy";
const CONTROL_CANDIDATE_UNCONFIRMED: &str = "native control candidate durability unconfirmed";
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clear: Option<ClearBoundary>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearBoundary {
    pub through: u64,
}

impl ClearBoundary {
    const PREFIX_CAP: u64 = 64 * 1024 * 1024;

    fn capture(source: &Source) -> Result<Self, String> {
        let meta = std::fs::metadata(&source.transcript).map_err(|error| error.to_string())?;
        let through = meta.len();
        if !meta.is_file()
            || crate::services::tui_o::shadow::capture::file_identity(&meta)
                != (source.file[0], source.file[1])
            || !(source.offset..=Self::PREFIX_CAP).contains(&through)
        {
            return Err("native clear source boundary unavailable".into());
        }
        Ok(Self { through })
    }
}

#[derive(Clone, Copy)]
enum Control<'a> {
    Release(Option<uuid::Uuid>),
    Clear,
    FinishClear(&'a Intent),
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

    pub fn validates_clear(&self, namespace: &str, ticket: &Ticket) -> bool {
        self.namespace == namespace
            && self.ticket == *ticket
            && self.disposition == Disposition::Cancelled
            && self.hold_bound_notice.is_none()
            && self.clear.as_ref().is_some_and(|clear| {
                ticket.source.as_ref().is_some_and(|source| {
                    source.provider == "claude"
                        && source.validate_stored_identity(&ticket.key).is_ok()
                        && (source.offset..=ClearBoundary::PREFIX_CAP).contains(&clear.through)
                })
            })
            && self.row.as_ref().is_some_and(|row| self.owns_row(row))
    }

    fn admits_clear_outcome(&self, outcome: &Outcome) -> Result<(), String> {
        if let Some(clear) = &self.clear {
            let proof = outcome
                .extra
                .get("native_proof")
                .ok_or("native clear result proof missing")?;
            if outcome.disposition != Disposition::Executed
                || outcome.range.is_none_or(|range| range[1] > clear.through)
                || proof["range"] != serde_json::json!(outcome.range)
                || proof["disposition"] != serde_json::json!(Disposition::Executed)
            {
                return Err("native result exceeds retained clear execution boundary".into());
            }
        }
        Ok(())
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
            && (self.clear.is_none() || self.validates_clear(namespace, ticket))
            && outcome.disposition == self.disposition
            && outcome.range.is_none()
            && outcome.extra.get("control_proof") == serde_json::to_value(self).ok().as_ref()
    }
}

impl Settlement {
    pub fn clear_intent(&self, namespace: &str) -> Result<Option<Intent>, String> {
        let Some(raw) = self
            .extra
            .get("control_intent")
            .filter(|raw| !raw["clear"].is_null())
        else {
            return Ok(None);
        };
        let intent: Intent =
            serde_json::from_value(raw.clone()).map_err(|error| error.to_string())?;
        if !intent.validates_clear(namespace, &self.ticket)
            || self.extra.get("any_key") != Some(&Value::Bool(true))
        {
            return Err("native clear intent mismatch".into());
        }
        Ok(Some(intent))
    }

    pub fn admits_native_outcome(&self, namespace: &str, outcome: &Outcome) -> Result<(), String> {
        if let Some(intent) = self.clear_intent(namespace)? {
            intent.admits_clear_outcome(outcome)?;
        }
        self.admits_native(namespace, outcome)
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
        self.try_inspect_native_settlement(namespace, ticket, |current| {
            if current.ticket != *ticket {
                return Err("native settlement ticket mismatch".into());
            }
            // A different process may have renamed this file without confirming the directory.
            self.confirm_native_durability()?;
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
        self.try_inspect_native_settlement(namespace, ticket, |current| {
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
        inspect: impl FnOnce(&Settlement) -> Result<T, String>,
    ) -> Result<T, String> {
        self.try_with_transaction_cache(ticket, |cache, _| {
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
        self.try_ack_cleanup(namespace, ticket, outcome, true)
    }

    #[track_caller]
    pub fn try_ack_uncontrolled_native_cleanup(
        &self,
        namespace: &str,
        ticket: &Ticket,
        outcome: &Outcome,
    ) -> Result<bool, String> {
        self.try_ack_cleanup(namespace, ticket, outcome, false)
    }

    fn try_ack_cleanup(
        &self,
        namespace: &str,
        ticket: &Ticket,
        outcome: &Outcome,
        allow_control: bool,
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
                    || (!allow_control && current.extra.contains_key("control_intent"))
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
        self.try_with_transaction_cache(ticket, |cache, _| {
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
            self.confirm_native_durability()?;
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
        self.try_control(
            namespace,
            ticket,
            disposition,
            row,
            Control::Release(hold_bound_notice),
        )
        .map(drop)
    }

    #[track_caller]
    pub fn try_native_clear(
        &self,
        namespace: &str,
        ticket: &Ticket,
        row: Option<Value>,
    ) -> Result<Intent, String> {
        self.try_control(
            namespace,
            ticket,
            Disposition::Cancelled,
            row,
            Control::Clear,
        )
    }

    #[track_caller]
    pub fn finish_native_clear(&self, intent: &Intent) -> Result<(), String> {
        self.try_control(
            &intent.namespace,
            &intent.ticket,
            Disposition::Cancelled,
            None,
            Control::FinishClear(intent),
        )
        .map(drop)
    }

    fn try_control(
        &self,
        namespace: &str,
        ticket: &Ticket,
        disposition: Disposition,
        row: Option<Value>,
        control: Control<'_>,
    ) -> Result<Intent, String> {
        let hold_bound_notice = match control {
            Control::Release(notice) => notice,
            _ => None,
        };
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
                let existing: Option<Intent> = current
                    .extra
                    .get("control_intent")
                    .cloned()
                    .map(serde_json::from_value)
                    .transpose()
                    .map_err(|error| error.to_string())?;
                let (intent, control_intent) = if let Some(saved) = existing {
                    if saved.namespace != namespace
                        || saved.ticket != expected
                        || saved.row.as_ref().is_some_and(|row| !saved.owns_row(row))
                        || (saved.clear.is_some() && !saved.validates_clear(namespace, &expected))
                    {
                        return Err("native control intent changed".into());
                    }
                    if hold_bound_notice.is_some()
                        && (saved.hold_bound_notice != hold_bound_notice
                            || !current.outcome.as_ref().is_some_and(|outcome| {
                                saved.validates(namespace, &expected, outcome)
                            }))
                    {
                        return Err("native hold-bound control proof changed".into());
                    }
                    if let Control::FinishClear(original) = control
                        && (&saved != original || !saved.validates_clear(namespace, &expected))
                    {
                        return Err("native clear intent changed".into());
                    }
                    (saved, None)
                } else {
                    if matches!(control, Control::FinishClear(_)) {
                        return Err("native clear intent missing".into());
                    }
                    if hold_bound_notice.is_some() && current.outcome.is_some() {
                        return Err(
                            "native outcome already committed without this hold-bound notice"
                                .into(),
                        );
                    }
                    let clear = if matches!(control, Control::Clear)
                        && row.is_some()
                        && current
                            .outcome
                            .as_ref()
                            .is_none_or(|outcome| outcome.disposition == Disposition::Executed)
                    {
                        let source = expected
                            .source
                            .as_ref()
                            .ok_or("native clear source missing")?;
                        Some(ClearBoundary::capture(source)?)
                    } else {
                        None
                    };
                    let intent = Intent {
                        namespace: namespace.into(),
                        ticket: expected,
                        disposition,
                        row,
                        hold_bound_notice,
                        clear,
                    };
                    merge_source(&intent.ticket.key, None, intent.ticket.source.as_ref())?;
                    if intent.row.as_ref().is_some_and(|row| !intent.owns_row(row))
                        || (intent.clear.is_some()
                            && !intent.validates_clear(namespace, &intent.ticket))
                    {
                        return Err("native control row belongs to another execution".into());
                    }
                    if let Some(outcome) = current.outcome.as_ref() {
                        intent.admits_clear_outcome(outcome)?;
                    }
                    let value = serde_json::to_value(&intent).map_err(|error| error.to_string())?;
                    (intent, Some(value))
                };
                let outcome = if current.outcome.is_none()
                    && (intent.clear.is_none() || matches!(control, Control::FinishClear(_)))
                {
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
                Ok((control_intent, outcome, intent))
            },
            |state, (control_intent, outcome, intent)| {
                with_settlement(state, namespace, &ticket.key, |native| {
                    if let Some(control_intent) = control_intent {
                        native.extra.insert("control_intent".into(), control_intent);
                    }
                    if let Some(outcome) = outcome {
                        native.outcome = Some(outcome);
                    }
                })?;
                state.version = 3;
                Ok(intent)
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
        self.try_control_transaction_at_cache(
            ticket,
            |cache| check(cache.state().ok_or("history cache unavailable")?),
            apply,
        )
    }

    #[track_caller]
    pub(super) fn try_control_transaction_at_cache<T, C>(
        &self,
        ticket: &Ticket,
        check: impl FnOnce(&mut read_stamp::Cache) -> Result<C, String>,
        apply: impl FnOnce(&mut Snapshot, C) -> Result<T, String>,
    ) -> Result<T, String> {
        self.try_with_transaction_cache(ticket, |cached, pending| {
            let checked = check(cached)?;
            let context = AtomicWriteContext::new("injected_frames_v2");
            let state = cached.state_mut().ok_or("history cache unavailable")?;
            let applied = apply(state, checked).and_then(|result| {
                if self.encode_fault.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err("history encoding failed".to_string());
                }
                Ok((result, cached.changed()?))
            });
            let (result, shape) = match applied {
                Ok(value) => value,
                Err(error) => {
                    cached.clear();
                    return Err(error);
                }
            };
            let Some(shape) = shape else {
                cached.measure();
                self.confirm_native_durability()?;
                return Ok(result);
            };
            match cached.publish(&self.path, context) {
                Ok((FlushStatus::Flushed, candidate)) => {
                    cached.published(candidate, shape)?;
                    self.note_confirmed();
                    Ok(result)
                }
                status => {
                    let old = cached.take_digest();
                    if let Ok((_, candidate)) = status {
                        *pending = old.map(|old| (old, candidate));
                    }
                    Err(PUBLICATION_UNCONFIRMED.into())
                }
            }
        })
    }

    #[track_caller]
    fn try_with_transaction_cache<T>(
        &self,
        ticket: &Ticket,
        apply: impl FnOnce(&mut read_stamp::Cache, &mut PendingPublication) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut observation = self.locks.observe(Some(ticket));
        let mut cached = try_mutex(&self.cached, &mut observation.cache, CACHE_BUSY)?;
        std::fs::create_dir_all(self.path.parent().ok_or("history parent missing")?)
            .map_err(|e| e.to_string())?;
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.with_extension("lock"))
            .map_err(|e| e.to_string())?;
        lock.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => observation.history.busy(HISTORY_BUSY),
            std::fs::TryLockError::Error(error) => error.to_string(),
        })?;
        let _lock = observation.history.hold(lock);
        let mut pending = try_mutex(
            &self.pending,
            &mut observation.publication,
            PUBLICATION_BUSY,
        )?;
        self.refresh_transaction_cache(&mut cached, &mut pending, CONTROL_CANDIDATE_UNCONFIRMED)?;
        apply(&mut cached, &mut pending)
    }

    /// A file still carrying the stamp this process confirmed durable needs no directory flush:
    /// another process's rename would have given it another inode or change time.
    fn confirm_native_durability(&self) -> Result<(), String> {
        let stamp = self.stamp();
        let confirmed = self.confirmed.lock().unwrap_or_else(|e| e.into_inner());
        if stamp.is_some() && *confirmed == stamp {
            return Ok(());
        }
        drop(confirmed);
        let context = AtomicWriteContext::new("injected_frames_v2");
        if durable_publish::retry_published_status(&self.path, context) != FlushStatus::Flushed {
            return Err(CONTROL_UNCONFIRMED.into());
        }
        *self.confirmed.lock().unwrap_or_else(|e| e.into_inner()) = stamp;
        Ok(())
    }

    /// Records the stamp of a publication confirmed durable under the history lock.
    pub(in crate::services::tui_input::human_frame::history::v2) fn note_confirmed(&self) {
        *self.confirmed.lock().unwrap_or_else(|e| e.into_inner()) = self.stamp();
    }

    fn stamp(&self) -> Option<crate::services::tui_o::shadow::capture::Fingerprint> {
        let meta = std::fs::metadata(&self.path).ok()?;
        crate::services::tui_o::shadow::capture::Fingerprint::of(&meta).ok()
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

fn try_mutex<'a, 'b, T>(
    lock: &'a std::sync::Mutex<T>,
    observation: &'a mut Lock<'b>,
    busy: &'static str,
) -> Result<Guard<'a, 'b, std::sync::MutexGuard<'a, T>>, String> {
    let guard = match lock.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return Err(observation.busy(busy)),
    };
    Ok(observation.hold(guard))
}
