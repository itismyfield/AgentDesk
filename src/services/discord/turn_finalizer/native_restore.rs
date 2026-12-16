//! Boot custody proves cleanup authority without recreating a live actor or a monotonic cutoff.
use super::*;
use crate::services::discord::inflight::{self, InflightTurnState};
use crate::services::discord::recovery_engine::host_reconcile as host;
use crate::services::tui_input::human_frame::history::v2::{
    Registry,
    native::{Disposition, RestoredRecord},
};
use crate::services::tui_o::writer::input_facts::native::Evidence;
use adk_failure_policy::{Failure, resolve};
use serde::Deserialize;

pub struct BootInputs {
    inputs: Vec<RestoredInput>,
    /// Channels whose boot record was refused, with the refusal; each stays unready alone.
    held: std::collections::BTreeMap<u64, String>,
}

#[derive(Clone)]
pub struct RestoredInput {
    record: RestoredRecord,
    row: Option<InflightTurnState>,
    key: TurnKey,
    pub(in crate::services::discord::turn_finalizer) settled: bool,
}

#[derive(Clone, Copy)]
pub enum RestoreStep {
    Register,
    Settle,
    Abstain(bool),
}

impl RestoredInput {
    fn capture(record: RestoredRecord, generation: u64) -> Result<Self, String> {
        let ticket = &record.settlement.ticket;
        let episode = ticket.owning_episode.as_ref();
        let message = episode
            .map(|e| e.user_message_id)
            .or_else(|| ticket.key["identity"]["primary"].as_u64())
            .ok_or("native boot identity missing")?;
        if ticket.channel_id == 0
            || message == 0
            || ticket.key["attempt"]["provider"] != "claude"
            || episode.is_some_and(|e| e.generation == 0 || e.generation >= generation)
        {
            return Err("native boot generation mismatch".into());
        }
        let key = TurnKey::new(
            ChannelId::new(ticket.channel_id),
            message,
            episode.map_or(generation, |e| e.generation),
        )
        .with_episode_nonce(episode.map(|e| e.turn_nonce.as_str()));
        let row = inflight::load_inflight_state_read_only_result(
            &ProviderKind::Claude,
            ticket.channel_id,
        )?;
        let input = Self {
            settled: false,
            record,
            row,
            key,
        };
        input.proof()?;
        Ok(input)
    }

    /// Whether an earlier process of this runtime took the attempt; `capture` read its episode's.
    fn earlier(&self, shared: &SharedData) -> bool {
        let identity = &self.record.settlement.ticket.key["identity"];
        let past = Some(0)..Some(shared.restart.current_generation);
        let earlier = |at: &serde_json::Value| past.contains(&at["queued_generation"].as_u64());
        self.record.namespace.strip_prefix("claude/") == Some(shared.token_hash.as_str())
            && earlier(identity)
            && (identity["sources"].as_array()).is_some_and(|all| all.iter().all(&earlier))
    }

    pub(in crate::services::discord::turn_finalizer) fn identity(
        &self,
    ) -> (
        &str,
        &crate::services::tui_input::human_frame::history::v2::native::Ticket,
    ) {
        (&self.record.namespace, &self.record.settlement.ticket)
    }

    pub(in crate::services::discord::turn_finalizer) fn refreshed(
        &self,
        history: &Registry,
    ) -> Result<Self, String> {
        let (namespace, original) = self.identity();
        let ticket = history.native_ticket(namespace, &original.key)?;
        if ticket.key != original.key
            || ticket.owning_episode != original.owning_episode
            || ticket.extra != original.extra
            || (original.source.is_some() && original.source != ticket.source)
        {
            return Err("native boot identity changed".into());
        }
        let record = history.native_boot_record(namespace, &ticket)?;
        if let Some(source) = &ticket.source {
            if record.settlement.closed_episode_proof().is_some() {
                source.validate_stored_identity(&ticket.key)?;
            } else {
                source.validate(&ticket.key)?;
            }
        }
        let current = Self {
            record,
            row: self.row.clone(),
            key: self.key,
            settled: self.settled,
        };
        current.proof()?;
        Ok(current)
    }

    pub(in crate::services::discord::turn_finalizer) async fn settle_saved(
        &self,
        shared: &Arc<SharedData>,
    ) -> Result<bool, String> {
        let history = Registry::runtime()?;
        let current = self.refreshed(&history)?;
        if !current.prepare_completion(shared, &history).await? {
            return Ok(false);
        }
        let (namespace, ticket) = current.identity();
        let (ack, rx) = oneshot::channel();
        shared
            .turn_finalizer
            .tx
            .send(FinalizeMsg::NativeBoot {
                inputs: vec![current.clone()],
                step: RestoreStep::Settle,
                shared: shared.clone(),
                ack,
            })
            .map_err(|_| "native boot cleanup actor unavailable")?;
        rx.await.map_err(|_| "native boot cleanup reply lost")??;
        Ok(history
            .native_settlement(namespace, ticket)?
            .cleanup_complete)
    }

    pub(in crate::services::discord::turn_finalizer) async fn abstain_idle(
        mut self,
        shared: &Arc<SharedData>,
        history: &Registry,
    ) -> Result<(), String> {
        self.record.settlement =
            history.native_settlement(&self.record.namespace, &self.record.settlement.ticket)?;
        self.record
            .settlement
            .barrier(&self.record.namespace)?
            .ok_or("boot abstain barrier missing")?;
        if self.record.settlement.outcome.is_some() {
            return Ok(());
        }
        let mut wake = self.record.settlement.ticket.owning_episode.is_some();
        if wake {
            let slot = shared.mailbox(self.key.channel_id).snapshot().await;
            if slot.active_user_message_id.map(|m| m.get()) == Some(self.key.user_msg_id)
                && self
                    .key
                    .matches_episode_nonce(slot.active_turn_nonce.as_deref())
            {
                return Err("boot abstain cannot claim live actor".into());
            }
            if let Some(row) = inflight::load_inflight_state_read_only_result(
                &ProviderKind::Claude,
                self.key.channel_id.get(),
            )? {
                if self.owns_row(&row) {
                    let captured = self.row.as_ref().ok_or("boot abstain row appeared")?;
                    if slot.cancel_token.is_some()
                        || captured.started_at != row.started_at
                        || captured.turn_start_offset != row.turn_start_offset
                        || !self.owns_row(captured)
                    {
                        return Err("boot abstain row authority changed".into());
                    }
                    if !crate::services::discord::receipt_settle::record_or_stamp(
                        shared.pg_pool.as_ref(),
                        &row,
                        crate::db::turns::TerminalOutcome::Empty,
                    )
                    .await
                    {
                        return Err("boot abstain receipt pending".into());
                    }
                    if !super::super::terminal_handler::NativeCleanup::retire_row(
                        shared, &row, false,
                    ) {
                        return Err("boot abstain row CAS deferred".into());
                    }
                } else {
                    wake = false;
                }
            } else {
                wake = slot.cancel_token.is_none();
            }
        }
        self.preserve_terminal(history).await?;
        self.settled = true;
        let (ack, rx) = oneshot::channel();
        shared
            .turn_finalizer
            .tx
            .send(FinalizeMsg::NativeBoot {
                inputs: vec![self],
                step: RestoreStep::Abstain(wake),
                shared: shared.clone(),
                ack,
            })
            .map_err(|_| "boot abstain actor unavailable")?;
        rx.await.map_err(|_| "boot abstain acknowledgement lost")?
    }

    /// Record a proven result before Settle can remove its row.
    async fn prepare_completion(
        &self,
        shared: &Arc<SharedData>,
        history: &Registry,
    ) -> Result<bool, String> {
        if self.record.settlement.closed_episode_proof().is_some() {
            return Ok(true);
        }
        let (namespace, ticket) = self.identity();
        let settlement = super::super::terminal_handler::prepare_saved_notice(
            history, namespace, ticket, shared,
        )
        .await?;
        let mut current = self.record.clone();
        current.settlement = settlement;
        validate_record(&current)?;
        if let Some(proof) = current
            .settlement
            .outcome
            .as_ref()
            .and_then(|outcome| outcome.extra.get("native_proof"))
        {
            let evidence = Evidence::deserialize(proof).map_err(|error| error.to_string())?;
            super::super::terminal_handler::native_supply::native_completion::record(
                shared,
                &current.settlement,
                &evidence,
                self.key,
                self.row.as_ref(),
                None,
            )
            .await;
        }
        Ok(current.settlement.closed_episode_proof().is_some()
            || current.settlement.outcome.is_some())
    }

    fn proof(&self) -> Result<(), String> {
        validate_record(&self.record)
    }

    fn owns_row(&self, row: &InflightTurnState) -> bool {
        let ticket = &self.record.settlement.ticket;
        ticket.source.as_ref().is_some_and(|source| {
            row.provider == "claude"
                && row.channel_id == ticket.channel_id
                && row.effective_finalizer_turn_id() == self.key.user_msg_id
                && row.born_generation == self.key.generation
                && self.key.matches_episode_nonce(row.turn_nonce.as_deref())
                && row.session_id.as_deref() == Some(source.session_id.as_str())
                && row.output_path.as_deref() == source.transcript.to_str()
                && row.hosted_execution_nonce.as_deref()
                    == source.target["execution_nonce"].as_str()
        })
    }

    async fn preserve_terminal(&self, history: &Registry) -> Result<(), String> {
        let root = crate::services::discord::runtime_store::runtime_root()
            .ok_or("native boot root unavailable")?;
        let record = history
            .try_native_boot_record(&self.record.namespace, &self.record.settlement.ticket)?;
        inflight::persist_native_boot_record_off_worker(root, record).await
    }

    async fn drive(&mut self, shared: &Arc<SharedData>, history: &Registry) -> Result<(), String> {
        self.record.settlement = history
            .try_native_settlement(&self.record.namespace, &self.record.settlement.ticket)?;
        self.proof()?;
        if let Some(proof) = self.record.settlement.closed_episode_proof() {
            if !self.record.settlement.closed_episode_acked() {
                let (namespace, ticket) = self.identity();
                shared
                    .settle_closed(history, namespace, ticket, proof)
                    .await?;
                self.record.settlement = history.try_native_settlement(namespace, ticket)?;
            }
            if self.record.settlement.closed_episode_acked() {
                self.preserve_terminal(history).await?;
                self.settled = true;
            }
            return Ok(());
        }
        let Some(outcome) = self.record.settlement.outcome.clone() else {
            return Ok(());
        };
        if self.record.settlement.cleanup_complete {
            self.preserve_terminal(history).await?;
            self.settled = true;
            return Ok(());
        }
        if outcome.disposition == Disposition::WithdrawnNotExecuted
            && !self.record.settlement.withdrawal_notice
        {
            return Err("native boot withdrawal notice pending".into());
        }
        let primary = self.record.settlement.ticket.owning_episode.is_some();
        let mut wake = primary;
        if primary {
            let snapshot = shared.mailbox(self.key.channel_id).snapshot().await;
            if snapshot.active_user_message_id.map(|id| id.get()) == Some(self.key.user_msg_id)
                && self
                    .key
                    .matches_episode_nonce(snapshot.active_turn_nonce.as_deref())
            {
                return Err("native boot cannot claim a live episode actor".into());
            }
            let current = inflight::load_inflight_state_read_only_result(
                &ProviderKind::Claude,
                self.key.channel_id.get(),
            )?;
            match current {
                Some(row) if self.owns_row(&row) => {
                    if let Some(value) = outcome.extra.get("control_proof") {
                        let intent: crate::services::tui_input::human_frame::history::v2::native::control::Intent = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
                        if !intent.runtime_matches(
                            &serde_json::to_value(&row).map_err(|e| e.to_string())?,
                        ) {
                            return Err("native boot control runtime changed".into());
                        }
                    }
                    let captured = self
                        .row
                        .as_ref()
                        .ok_or("native boot row appeared after preparation")?;
                    if snapshot.cancel_token.is_some()
                        || !self.owns_row(captured)
                        || captured.started_at != row.started_at
                        || captured.turn_start_offset != row.turn_start_offset
                    {
                        return Err("native boot row authority changed".into());
                    }
                    let Some(committed) = super::super::terminal_handler::record_native_terminal(
                        shared,
                        &row,
                        &outcome.disposition,
                    )
                    .await
                    else {
                        // The row stays marked and unsettled; boot goes on and the writer
                        // retries this debt once the receipt can commit.
                        return Ok(());
                    };
                    if !super::super::terminal_handler::NativeCleanup::retire_row(
                        shared, &row, committed,
                    ) {
                        return Err("native boot row CAS deferred".into());
                    }
                }
                Some(_) => wake = false,
                None => wake = snapshot.cancel_token.is_none(),
            }
        }
        super::super::terminal_handler::native_policy::publish_hold_bound_notice(
            &self.record.namespace,
            &outcome,
        )?;
        let first = history.try_ack_native_cleanup(
            &self.record.namespace,
            &self.record.settlement.ticket,
            &outcome,
        )?;
        self.preserve_terminal(history).await?;
        self.settled = true;
        if first && wake {
            super::super::super::turn_completion_events::publish_queue_eligible_completion_event(
                shared,
                self.key.channel_id,
                Some(self.key.user_msg_id),
            );
        }
        Ok(())
    }
}

impl BootInputs {
    /// `prepare` for an async caller: the custody flock is awaited on the blocking pool.
    pub async fn prepare_off_worker(
        root: std::path::PathBuf,
        generation: u64,
    ) -> Result<Self, String> {
        tokio::task::spawn_blocking(move || Self::prepare(&root, generation))
            .await
            .map_err(|error| error.to_string())?
    }

    pub fn prepare(root: &std::path::Path, generation: u64) -> Result<Self, String> {
        let inventory =
            inflight::native_boot_records_held(root, &ProviderKind::Claude, |_, _| Ok(()));
        let (mut records, mut held, _) = inventory.map_err(boot_inventory_failed)?;
        for record in &records {
            let channel = record.settlement.ticket.channel_id;
            if !held.contains_key(&channel)
                && let Err(error) = RestoredInput::capture(record.clone(), generation)
            {
                if channel == 0 {
                    return Err(boot_inventory_failed(error));
                }
                held.insert(channel, error);
            }
        }
        records.retain(|record| !held.contains_key(&record.settlement.ticket.channel_id));
        for (channel, error) in &held {
            if *channel == 0 {
                return Err(boot_inventory_failed(error.clone()));
            }
            resolve(Failure::IsolatedItem, |alarm| {
                tracing::warn!(
                    channel_id = channel, %error, ?alarm,
                    "native boot record refused; channel held"
                )
            });
        }
        if records.is_empty() {
            return Ok(Self {
                inputs: Vec::new(),
                held,
            });
        }
        let history = Registry::at(root.join("injected_frames.json"));
        let adopted = history
            .adopt_native_records(&records)
            .map_err(boot_inventory_failed)?;
        let mut inputs = std::collections::BTreeMap::new();
        for record in adopted {
            if record.settlement.closed_episode_acked() {
                continue;
            }
            if record.settlement.closed_episode_proof().is_none()
                && record.settlement.extra.get("not_sent") == Some(&serde_json::Value::Bool(true))
            {
                if record.settlement.outcome.is_some()
                    || record.settlement.extra.get("any_key")
                        == Some(&serde_json::Value::Bool(true))
                {
                    return Err(boot_inventory_failed(
                        "native boot no-key proof conflicts".into(),
                    ));
                }
                continue;
            }
            if record.settlement.closed_episode_proof().is_none() && owner_proves_not_sent(&record)
            {
                // A refused record stays a boot input for this channel; no other channel waits on it.
                match history.native_not_sent_blocking(&record.namespace, &record.settlement.ticket)
                {
                    Ok(()) => continue,
                    Err(error) => tracing::warn!(%error, "native boot no-key settlement refused"),
                }
            }
            let id = serde_json::to_string(&(&record.namespace, &record.settlement.ticket.key))
                .map_err(|e| e.to_string())?;
            inputs.insert(
                id,
                RestoredInput::capture(record, generation).map_err(boot_inventory_failed)?,
            );
        }
        Ok(Self {
            inputs: inputs.into_values().collect(),
            held,
        })
    }

    /// The boot hold reason while any channel's record stays refused.
    pub fn held(&self) -> Option<String> {
        let channels: Vec<_> = self.held.keys().map(u64::to_string).collect();
        (!channels.is_empty())
            .then(|| format!("record refused for channels {}", channels.join(",")))
    }

    pub async fn restore(self, shared: &Arc<SharedData>) -> Result<(), String> {
        *shared
            .turn_finalizer
            .native_boot_held
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = self.held.keys().copied().collect();
        let history = Registry::runtime()?;
        let inputs = self
            .inputs
            .iter()
            .map(|input| input.refreshed(&history))
            .collect::<Result<Vec<_>, _>>()?;
        self.send(inputs.clone(), RestoreStep::Register, shared)
            .await?;
        // A result saved later must pass through its own recording attempt.
        let mut ready = Vec::new();
        for input in &inputs {
            if input.prepare_completion(shared, &history).await? {
                ready.push(input.clone());
            }
        }
        if !ready.is_empty() {
            self.send(ready, RestoreStep::Settle, shared).await?;
        }
        Ok(())
    }

    async fn send(
        &self,
        inputs: Vec<RestoredInput>,
        step: RestoreStep,
        shared: &Arc<SharedData>,
    ) -> Result<(), String> {
        let (ack, rx) = oneshot::channel();
        shared
            .turn_finalizer
            .tx
            .send(FinalizeMsg::NativeBoot {
                inputs,
                step,
                shared: shared.clone(),
                ack,
            })
            .map_err(|_| "native boot actor unavailable")?;
        rx.await.map_err(|_| "native boot acknowledgement lost")?
    }
}

/// A record whose no-key witness never landed settles only on the queue owner's retained proof for
/// its exact attempt; key evidence, a result or a missing proof leaves it a boot input.
fn owner_proves_not_sent(record: &RestoredRecord) -> bool {
    let settlement = &record.settlement;
    let pre_key_hold = crate::services::claude_tui::owner_input::pre_key_hold_enabled(
        settlement.ticket.channel_id,
    );
    let Some(token) = record.namespace.strip_prefix("claude/") else {
        return false;
    };
    let persistence = crate::services::turn_orchestrator::QueuePersistenceContext::new(
        &ProviderKind::Claude,
        token,
        None,
    );
    settlement.outcome.is_none()
        && settlement.extra.get("any_key") != Some(&serde_json::Value::Bool(true))
        && crate::services::turn_orchestrator::v2_queue(
            &persistence,
            ChannelId::new(settlement.ticket.channel_id),
        )
        .is_ok_and(|(path, namespace)| {
            namespace == record.namespace
                && crate::services::turn_orchestrator::proves_not_sent(
                    &path,
                    &namespace,
                    &settlement.ticket.key,
                    pre_key_hold,
                )
        })
}

pub(super) async fn restore(
    inputs: Vec<RestoredInput>,
    step: RestoreStep,
    shared: &Arc<SharedData>,
    ledger: &mut HashMap<LedgerKey, LedgerEntry>,
) -> Result<(), String> {
    let history = Registry::runtime()?;
    let mut failure = None;
    for mut input in inputs {
        let result = match step {
            RestoreStep::Register => Ok(()),
            RestoreStep::Settle => input.drive(shared, &history).await,
            RestoreStep::Abstain(_) => input.proof().and_then(|()| {
                if input.settled
                    && input.record.settlement.outcome.is_none()
                    && input
                        .record
                        .settlement
                        .barrier(&input.record.namespace)?
                        .is_some()
                {
                    Ok(())
                } else {
                    Err("boot abstain acknowledgement invalid".into())
                }
            }),
        };
        if let Err(error) = result {
            if input.record.settlement.closed_episode_proof().is_some() {
                tracing::warn!(%error, "closed episode boot acknowledgement deferred");
            } else {
                failure.get_or_insert(error);
            }
        }
        let key = input.key;
        let id =
            serde_json::to_string(&(&input.record.namespace, &input.record.settlement.ticket.key))
                .map_err(|e| e.to_string())?;
        let entry = ledger.entry(key.exact_key()).or_insert_with(|| {
            LedgerEntry::registered(
                key,
                ProviderKind::Claude,
                RelayOwnerKind::None,
                None,
                CompletionAdmissionPlan::Immediate,
                None,
            )
        });
        if let Some(known) = entry.native_boot_inputs.get(&id)
            && known.settled
            && known.record.settlement.ticket == input.record.settlement.ticket
            && known.record.settlement.closed_episode_proof()
                == input.record.settlement.closed_episode_proof()
            && known.record.settlement.barrier(&known.record.namespace)?
                == input.record.settlement.barrier(&input.record.namespace)?
        {
            input.settled = true;
        }
        let now_settled = input.settled;
        let previous = entry.native_boot_inputs.insert(id, Arc::new(input));
        let released = now_settled && previous.is_some_and(|known| !known.settled);
        let settled = entry.native_boot_inputs.values().all(|input| input.settled);
        entry.completion_admission.native_input = Some(settled);
        entry.phase = if settled {
            Phase::Finalized
        } else {
            Phase::Pending
        };
        if settled {
            entry.finalized_at = Some(Instant::now());
            entry.completion_admission.note_mailbox_released();
            if matches!(step, RestoreStep::Abstain(true)) {
                super::super::completion_admission::publish_claimed_queue_eligible(shared, entry);
            } else {
                entry.completion_admission.queue_eligible_published = true;
            }
        }
        if released {
            crate::services::discord::queue_io::input_owner::closed::wake_waiting_owner(
                shared,
                key.channel_id,
            )
            .await;
        }
    }
    failure.map_or(Ok(()), Err)
}

impl SharedData {
    pub(in crate::services::discord::turn_finalizer) async fn settle_closed(
        self: &Arc<Self>,
        history: &Registry,
        namespace: &str,
        ticket: &Ticket,
        proof: &serde_json::Value,
    ) -> Result<bool, String> {
        use super::super::super::{inflight::GuardedClearOutcome, receipt_settle, runtime_store};
        use crate::db::turns::TerminalOutcome;
        let settlement = history.try_native_settlement(namespace, ticket)?;
        if namespace.strip_prefix("claude/") != Some(self.token_hash.as_str())
            || settlement.closed_episode_proof() != Some(proof)
        {
            return Err("closed episode proof ownership changed".into());
        }
        let channel = ChannelId::new(ticket.channel_id);
        let mailbox = self.mailbox(channel);
        let idle = || async { matches!(mailbox.has_active_turn().await, Ok(false)) };
        let current_row = || {
            inflight::load_inflight_state_read_only_result(&ProviderKind::Claude, ticket.channel_id)
        };
        let mut wake = true;
        if !settlement.closed_episode_acked() {
            if !idle().await {
                return Err("closed episode still has a live actor".into());
            }
            let row: InflightTurnState =
                serde_json::from_value(proof["row"].clone()).map_err(|e| e.to_string())?;
            let pool = self
                .pg_pool
                .as_ref()
                .ok_or("closed episode receipt pool missing")?;
            receipt_settle::commit_native_receipt(
                pool,
                &row,
                &row.input_origin_ids,
                chrono::Utc::now(),
                TerminalOutcome::Completed,
            )
            .await?;
            if let Some(current) = current_row()? {
                wake = current.provider == row.provider
                    && current.channel_id == row.channel_id
                    && current.user_msg_id == row.user_msg_id
                    && current.born_generation == row.born_generation
                    && current.turn_nonce == row.turn_nonce
                    && current.started_at == row.started_at;
                if wake {
                    if current.session_id != row.session_id
                        || current.output_path != row.output_path
                        || current.hosted_execution_nonce != row.hosted_execution_nonce
                        || current.tmux_session_name != row.tmux_session_name
                        || current.turn_start_offset != row.turn_start_offset
                        || current.session_key != row.session_key
                        || current.logical_channel_id != row.logical_channel_id
                        || current.hosted_record_id != row.hosted_record_id
                        || current.herdr_turn_start != row.herdr_turn_start
                        || current.runtime_kind != row.runtime_kind
                        || current.runtime_kind_unknown_on_disk
                        || current.effective_finalizer_turn_id()
                            != row.effective_finalizer_turn_id()
                        || !current.tui_terminal_kind.unwrap_or_default().is_completed()
                        || current
                            .terminal_receipt
                            .is_some_and(|stamp| stamp.outcome != TerminalOutcome::Completed)
                    {
                        return Err("closed episode projection identity changed".into());
                    }
                    let (clear, reason) =
                        self.retire_native_row(&ProviderKind::Claude, &current, true);
                    if !matches!(
                        (clear, reason),
                        (GuardedClearOutcome::Cleared, _)
                            | (GuardedClearOutcome::Missing, "not_found")
                    ) {
                        return Err(format!("closed episode projection retained: {reason}"));
                    }
                }
            }
            history.try_ack_closed_episode(namespace, ticket, proof)?;
        }
        let root = runtime_store::runtime_root().ok_or("closed episode boot root missing")?;
        let record = history.try_native_boot_record(namespace, ticket)?;
        inflight::persist_native_boot_record_off_worker(root, record).await?;
        Ok(wake && idle().await && current_row()?.is_none())
    }

    pub(in crate::services::discord::turn_finalizer) async fn reconcile_closed_boot(
        self: &Arc<Self>,
        ledger: &mut HashMap<LedgerKey, LedgerEntry>,
    ) {
        let pending: Vec<_> = ledger
            .values()
            .flat_map(|entry| entry.native_boot_inputs.values())
            .filter(|input| {
                !input.settled && input.record.settlement.closed_episode_proof().is_some()
            })
            .map(|input| (**input).clone())
            .collect();
        if !pending.is_empty()
            && let Err(error) = restore(pending, RestoreStep::Settle, self, ledger).await
        {
            tracing::warn!(%error, "closed episode boot retry deferred");
        }
    }
}

fn boot_inventory_failed(error: String) -> String {
    resolve(Failure::IntegrityUnproved, |alarm| {
        tracing::warn!(
            %error, ?alarm, "native boot inventory cannot be safely adopted"
        )
    });
    error
}

pub async fn boot_ready(shared: &Arc<SharedData>, channel: ChannelId) -> bool {
    if !super::enabled() {
        return true;
    }
    if shared.turn_finalizer.native_boot_held(channel) {
        return false;
    }
    let settled = shared.turn_finalizer.native_boot_ready(channel).await;
    if settled {
        note_gate(shared, channel, (0, 0), None);
    }
    settled || Box::pin(unsettled_ended(shared, channel)).await
}

/// Whether every unsettled record of `channel` names an earlier execution that ended. It is read at
/// each query and nothing is written, so O's late proof still settles the record.
async fn unsettled_ended(shared: &Arc<SharedData>, channel: ChannelId) -> bool {
    let (ack, rx) = oneshot::channel();
    let asked = FinalizeMsg::NativeInputs { channel, ack };
    let _ = shared.turn_finalizer.tx.send(asked);
    let Ok((live, mut unsettled)) = rx.await else {
        note_gate(shared, channel, (0, 0), Some("finalizer_unavailable"));
        return false;
    };
    unsettled.retain(|input| !input.settled);
    if live.iter().any(|input| input.awaiting_closed_ack())
        || unsettled
            .iter()
            .any(|input| input.record.settlement.closed_episode_proof().is_some())
    {
        return false;
    }
    let Some(pool) = shared.pg_pool.as_ref() else {
        if !unsettled.is_empty() {
            note_gate(
                shared,
                channel,
                (unsettled.len(), 0),
                Some("pool_unavailable"),
            );
        }
        return unsettled.is_empty();
    };
    let lookup = host::claude_row(pool, &shared.token_hash, channel.get()).await;
    let mut read: Vec<(&serde_json::Value, host::EarlierExecution)> = Vec::new();
    let mut ended = 0;
    for input in unsettled.iter().filter(|input| input.earlier(shared)) {
        let target = &input.record.settlement.ticket.key["attempt"]["target"];
        let now = match read.iter().find(|(seen, _)| *seen == target) {
            Some((_, now)) => *now,
            None => host::earlier_execution(pool, &lookup, target).await,
        };
        read.push((target, now));
        ended += usize::from(now == host::EarlierExecution::Ended);
    }
    let holding = unsettled.len() - ended;
    let unproved = match (&lookup, holding) {
        (_, 0) => None,
        (crate::db::dispatched_sessions::hosted_execution::HostedLookup::Unknown(_), _) => {
            Some("hosted_row_unreadable")
        }
        (crate::db::dispatched_sessions::hosted_execution::HostedLookup::Conflict(_), _) => {
            Some("hosted_row_conflicting")
        }
        _ if read
            .iter()
            .any(|(_, now)| *now == host::EarlierExecution::RowGone) =>
        {
            Some("hosted_row_gone")
        }
        _ if read
            .iter()
            .any(|(_, now)| *now == host::EarlierExecution::Unproved) =>
        {
            Some("hosted_execution_unproved")
        }
        _ => None,
    };
    note_gate(shared, channel, (holding, ended), unproved);
    holding == 0
}

fn note_gate(
    shared: &SharedData,
    channel: ChannelId,
    counts: (usize, usize),
    unproved: Option<&'static str>,
) {
    use std::sync::{LazyLock, Mutex};
    type Told = HashMap<(String, u64), ((usize, usize), Option<&'static str>)>;
    static TOLD: LazyLock<Mutex<Told>> = LazyLock::new(Default::default);
    let key = (shared.token_hash.clone(), channel.get());
    let mut told = TOLD.lock().unwrap_or_else(|poison| poison.into_inner());
    let (last, last_unproved) = told.entry(key).or_default();
    let (channel_id, (holding, ended)) = (channel.get(), counts);
    if std::mem::replace(last, counts) != counts {
        tracing::info!(channel_id, holding, ended, "native boot gate");
    }
    if let Some(reason) = unproved.filter(|_| *last_unproved != unproved) {
        resolve(Failure::IntegrityUnproved, |alarm| {
            tracing::warn!(channel_id, holding, reason, ?alarm, "native boot gate held")
        });
    }
    *last_unproved = unproved;
}

impl TurnFinalizer {
    /// Whether `channel`'s boot record was refused; no settlement or ended row releases it.
    pub fn native_boot_held(&self, channel: ChannelId) -> bool {
        (self
            .native_boot_held
            .lock()
            .unwrap_or_else(|p| p.into_inner()))
        .contains(&channel.get())
    }

    pub async fn native_boot_ready(&self, channel: ChannelId) -> bool {
        if self.native_boot_held(channel) {
            return false;
        }
        let (ack, rx) = oneshot::channel();
        if self
            .tx
            .send(FinalizeMsg::NativeBootReady { channel, ack })
            .is_err()
        {
            return false;
        }
        rx.await.unwrap_or(false)
    }
}

#[cfg(test)]
#[path = "native_restore_gc_tests.rs"]
mod gc_tests;

pub fn validate_record(record: &RestoredRecord) -> Result<(), String> {
    let Some(outcome) = record.settlement.outcome.as_ref() else {
        record.settlement.barrier(&record.namespace)?;
        return Ok(());
    };
    if let Some(value) = outcome.extra.get("control_proof") {
        let intent: crate::services::tui_input::human_frame::history::v2::native::control::Intent =
            serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
        if !intent.validates(&record.namespace, &record.settlement.ticket, outcome)
            || record.settlement.extra.get("any_key") != Some(&serde_json::Value::Bool(true))
            || intent.row.as_ref().is_some_and(|row| !intent.owns_row(row))
        {
            return Err("native boot control proof mismatch".into());
        }
        return Ok(());
    }
    let evidence: Evidence = serde_json::from_value(
        outcome
            .extra
            .get("native_proof")
            .ok_or("native boot result proof missing")?
            .clone(),
    )
    .map_err(|e| e.to_string())?;
    let source = evidence
        .ticket
        .source
        .as_ref()
        .ok_or("native boot source missing")?;
    if source.provider != "claude"
        || source.session_id.is_empty()
        || source.file == [0, 0]
        || (outcome.disposition == Disposition::Executed
            && evidence.membership_row.as_deref().is_none_or(str::is_empty))
        || evidence.namespace != record.namespace
        || evidence.ticket != record.settlement.ticket
        || evidence.disposition != outcome.disposition
        || outcome.range != Some([evidence.range.0, evidence.range.1])
        || evidence.range.0 < source.offset
        || evidence.range.0 >= evidence.range.1
        || source.target != evidence.ticket.key["attempt"]["target"]
        || source.target["execution_nonce"]
            .as_str()
            .is_none_or(str::is_empty)
        || record.settlement.extra.get("any_key") != Some(&serde_json::Value::Bool(true))
        || evidence
            .raw
            .as_ref()
            .is_some_and(|raw| !raw.seals(&evidence))
    {
        return Err("native boot result proof mismatch".into());
    }
    record
        .settlement
        .admits_native(&record.namespace, outcome)?;
    match outcome.disposition {
        Disposition::Executed | Disposition::Cancelled => {
            let member = evidence
                .membership_range
                .ok_or("native boot membership missing")?;
            let closer = evidence.closer_range.ok_or("native boot closer missing")?;
            if evidence.run.is_none()
                || member.0 < source.offset
                || member.0 >= member.1
                || member.1 != evidence.range.0
                || closer.0 < member.1
                || closer.0 >= closer.1
                || closer.1 != evidence.range.1
            {
                return Err("native boot run proof mismatch".into());
            }
        }
        Disposition::WithdrawnNotExecuted | Disposition::TransferredUnverified => {
            if evidence.run.is_some()
                || evidence.membership_range.is_some()
                || evidence.closer_range.is_some()
                || evidence.membership_row.is_some()
            {
                return Err("native boot withdrawal carries run proof".into());
            }
        }
        Disposition::OperatorReleased => {
            return Err("native boot control proof unavailable".into());
        }
    }
    Ok(())
}
