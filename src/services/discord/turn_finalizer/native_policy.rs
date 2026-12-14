//! Exact actor custody grants an explicit close; its durable intent survives the existing tail.
use super::*;
use crate::services::discord::inflight::GuardedClearOutcome;
use crate::services::tui_input::human_frame::history::v2::{
    Registry,
    native::{Disposition, Outcome, Ticket, control::Intent},
};
use crate::services::turn_orchestrator::policy_close::{ClearRowPin, ControlCustody};

struct Custody {
    input: String,
    namespace: String,
    ticket: Ticket,
    key: TurnKey,
    actor: std::sync::Weak<CancelToken>,
    history: Registry,
}

impl ControlCustody for Custody {
    fn input(&self) -> &str {
        &self.input
    }
    fn owns(
        &self,
        channel: ChannelId,
        actor: Option<&Arc<CancelToken>>,
        message: Option<serenity::model::id::MessageId>,
        nonce: Option<&str>,
    ) -> bool {
        channel == self.key.channel_id
            && message.map(|m| m.get()) == Some(self.key.user_msg_id)
            && self.key.matches_episode_nonce(nonce)
            && self
                .actor
                .upgrade()
                .as_ref()
                .zip(actor)
                .is_some_and(|(expected, current)| Arc::ptr_eq(expected, current))
    }

    fn admit(&self, operator: bool) -> Result<(), String> {
        self.admit_release(operator, None)
    }

    fn admit_clear(&self) -> Result<Option<ClearRowPin>, String> {
        let intent = self
            .history
            .try_native_clear(&self.namespace, &self.ticket, self.row()?)?;
        if !intent.validates_clear(&self.namespace, &intent.ticket) {
            return Ok(None);
        }
        let row = intent.row.clone().ok_or("native clear row missing")?;
        let row = serde_json::from_value(row).map_err(|error| error.to_string())?;
        let owner = intent
            .ticket
            .owning_episode
            .as_ref()
            .ok_or("native clear owner missing")?;
        let source = intent
            .ticket
            .source
            .as_ref()
            .ok_or("native clear source missing")?;
        Ok(Some(ClearRowPin {
            message: owner.user_message_id,
            generation: owner.generation,
            turn_nonce: owner.turn_nonce.clone(),
            execution_nonce: source.target["execution_nonce"]
                .as_str()
                .ok_or("native clear execution missing")?
                .into(),
            receipt_signature: clear_receipt_signature(&row)?,
        }))
    }

    fn admit_hold_bound(&self, notice_id: uuid::Uuid) -> Result<(), String> {
        self.admit_release(true, Some(notice_id))
    }
}

pub fn clear_receipt_signature(
    row: &crate::services::discord::inflight::InflightTurnState,
) -> Result<String, String> {
    let bytes = serde_json::to_vec(&(
        &row.started_at,
        row.turn_start_offset,
        &row.session_id,
        &row.output_path,
        row.logical_channel_id,
        &row.session_key,
        &row.input_origin_ids,
        &row.source_message_ids,
        &row.terminal_receipt,
        row.silent_turn,
    ))
    .map_err(|error| error.to_string())?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

impl Custody {
    fn row(&self) -> Result<Option<serde_json::Value>, String> {
        crate::services::discord::inflight::load_inflight_state_read_only_result(
            &ProviderKind::Claude,
            self.key.channel_id.get(),
        )?
        .map(serde_json::to_value)
        .transpose()
        .map_err(|error| error.to_string())
    }

    fn admit_release(&self, operator: bool, notice_id: Option<uuid::Uuid>) -> Result<(), String> {
        self.history.try_native_control_with_notice(
            &self.namespace,
            &self.ticket,
            if operator {
                Disposition::OperatorReleased
            } else {
                Disposition::Cancelled
            },
            self.row()?,
            notice_id,
        )
    }
}

impl NativePrepared {
    pub(in crate::services::discord::turn_finalizer) fn same_control_scope(
        &self,
        other: &Self,
    ) -> bool {
        self.key.exact_key() == other.key.exact_key()
            && self.history.same_control_registry(&other.history)
            && self.namespace == other.namespace
            && self.ticket.key == other.ticket.key
            && self.ticket.extra == other.ticket.extra
            && self.ticket.owning_episode == other.ticket.owning_episode
            && (self.ticket.source.is_none() || self.ticket.source == other.ticket.source)
            && match (&self.actor, &other.actor) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }

    pub async fn install_control(
        &self,
        history: &Registry,
        shared: &Arc<SharedData>,
    ) -> Result<(), String> {
        let Some(actor) = &self.actor else {
            return Ok(());
        };
        let custody = Arc::new(Custody {
            input: serde_json::to_string(&(&self.namespace, &self.ticket.key))
                .map_err(|e| e.to_string())?,
            namespace: self.namespace.clone(),
            ticket: self.ticket.clone(),
            key: self.key,
            actor: Arc::downgrade(actor),
            history: history.clone(),
        });
        let mailbox = shared
            .mailbox_peek(self.key.channel_id)
            .ok_or("native control actor missing")?;
        if !mailbox.install_control_custody(custody).await {
            return Err("native control custody registration refused".into());
        }
        Ok(())
    }

    pub(in crate::services::discord::turn_finalizer) async fn remove_control(
        &self,
        history: &Registry,
        shared: &Arc<SharedData>,
    ) -> Result<(), String> {
        // The leaf proved no key left, so custody goes even when the no-key record could not land.
        let recorded = history.native_not_sent(&self.namespace, &self.ticket).await;
        if recorded.is_err() {
            self.record_not_sent_later(history.clone(), shared.clone());
        }
        if self.actor.is_some() {
            let input = serde_json::to_string(&(&self.namespace, &self.ticket.key))
                .map_err(|e| e.to_string())?;
            let mailbox = shared
                .mailbox_peek(self.key.channel_id)
                .ok_or("native no-key actor missing")?;
            if !mailbox.remove_control_custody(input).await {
                return Err("native no-key custody removal unconfirmed".into());
            }
        }
        recorded
    }

    /// The leaf's no-key proof still owes its record and cold source ACK; both land once the
    /// registry lock frees, on a blocking thread, and a restart before that settles at boot.
    fn record_not_sent_later(&self, history: Registry, shared: Arc<SharedData>) {
        let (namespace, ticket) = (self.namespace.clone(), self.ticket.clone());
        tokio::spawn(async move {
            let (h, n, t) = (history.clone(), namespace.clone(), ticket.clone());
            let recorded = tokio::task::spawn_blocking(move || h.native_not_sent_blocking(&n, &t))
                .await
                .map_err(|e| e.to_string())
                .and_then(|recorded| recorded);
            let release =
                crate::services::discord::turn_finalizer::native_prepare::release_unkeyed_source;
            let acked = match recorded {
                Ok(()) => release(&shared, &history, &namespace, &ticket).await,
                Err(error) => Err(error),
            };
            if let Err(error) = acked {
                tracing::warn!(%error, "native no-key record left for boot reconciliation");
            }
        });
    }

    fn control_settlement(&self) -> Result<Option<(super::Settlement, Intent)>, String> {
        self.history
            .try_native_control_settlement(&self.namespace, &self.ticket, |ticket| {
                self.check_bound_ticket(ticket)
            })
    }

    async fn settle_control(
        &self,
        shared: &Arc<SharedData>,
        history: &Registry,
    ) -> Result<Option<bool>, String> {
        let Some((settlement, intent)) = self.control_settlement()? else {
            return Ok(None);
        };
        let ticket = settlement.ticket;
        if intent.namespace != self.namespace || intent.ticket != ticket {
            return Err("native control settlement identity changed".into());
        }
        let outcome = match settlement.outcome {
            Some(outcome) => outcome,
            None => {
                let Some(outcome) = resolve_pending_clear(history, &intent).await? else {
                    return Ok(None);
                };
                outcome
            }
        };
        let outcome = &outcome;
        if !outcome.extra.contains_key("native_proof")
            && !intent.validates(&self.namespace, &ticket, outcome)
        {
            return Err("native control proof invalid".into());
        }
        history.try_native_control_with_notice(
            &self.namespace,
            &ticket,
            intent.disposition.clone(),
            intent.row.clone(),
            intent.hold_bound_notice,
        )?;
        let committed = if outcome.disposition == Disposition::Executed || intent.clear.is_some() {
            let record = history.try_native_boot_record(&self.namespace, &ticket)?;
            let Some(committed) =
                super::native_supply::native_completion::settle_controlled_outcome(
                    shared,
                    &record,
                    &intent,
                    self.key,
                    self.row_witness.as_ref(),
                )
                .await?
            else {
                return Ok(None);
            };
            Some(committed)
        } else {
            None
        };
        let slot = shared.mailbox(self.key.channel_id).snapshot().await;
        if slot
            .cancel_token
            .as_ref()
            .zip(self.actor.as_ref())
            .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
        {
            let actor = self.actor.as_ref().ok_or("native control actor missing")?;
            let finish = super::super::super::mailbox_finish::mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
                shared, &ProviderKind::Claude, self.key.channel_id, serenity::model::id::MessageId::new(self.key.user_msg_id),
                ticket.owning_episode.as_ref().map(|e| e.turn_nonce.clone()), self.started_before, Some(actor.clone())
            ).await;
            if finish.removed_token.is_none() {
                return Ok(None);
            }
            super::super::super::saturating_decrement_global_active(shared);
            if finish.persistence_error.is_some() {
                return Ok(None);
            }
        }
        let slot = shared.mailbox(self.key.channel_id).snapshot().await;
        let row = crate::services::discord::inflight::load_inflight_state_read_only_result(
            &ProviderKind::Claude,
            self.key.channel_id.get(),
        )?;
        let mut wake = slot.cancel_token.is_none();
        if let Some(row) = row {
            let value = serde_json::to_value(&row).map_err(|e| e.to_string())?;
            if intent.runtime_matches(&value) {
                if slot.cancel_token.is_some() {
                    return Err("native control row authority changed".into());
                }
                let committed = match committed {
                    Some(committed) => committed,
                    None => {
                        if super::record_native_terminal(shared, &row, &outcome.disposition)
                            .await
                            .is_none()
                        {
                            return Ok(None);
                        }
                        false
                    }
                };
                let (clear, detail) = GuardedClearOutcome::for_native_snapshot_with_detail(
                    &ProviderKind::Claude,
                    &row,
                    committed,
                );
                if !matches!(
                    (clear, detail.reason),
                    (GuardedClearOutcome::Cleared, _) | (GuardedClearOutcome::Missing, "not_found")
                ) {
                    return Ok(None);
                }
            } else {
                wake = false;
            }
        }
        if wake {
            wake = !shared
                .mailbox(self.key.channel_id)
                .has_active_turn()
                .await
                .unwrap_or(true);
        }
        publish_hold_bound_notice(&intent.namespace, outcome)?;
        history.try_ack_native_cleanup(&self.namespace, &ticket, outcome)?;
        let record = history.try_native_boot_record(&self.namespace, &ticket)?;
        let root = crate::services::discord::runtime_store::runtime_root()
            .ok_or("native control root unavailable")?;
        crate::services::discord::inflight::persist_native_boot_record_off_worker(root, record)
            .await?;
        Ok(Some(wake))
    }
}

pub(in crate::services::discord::turn_finalizer) async fn resolve_pending_clear(
    history: &Registry,
    intent: &Intent,
) -> Result<Option<Outcome>, String> {
    if !intent.validates_clear(&intent.namespace, &intent.ticket) {
        return Err("native clear settlement identity changed".into());
    }
    let history = history.clone();
    let intent = intent.clone();
    tokio::task::spawn_blocking(move || resolve_clear_blocking(&history, &intent))
        .await
        .map_err(|error| error.to_string())?
}

fn resolve_clear_blocking(history: &Registry, intent: &Intent) -> Result<Option<Outcome>, String> {
    use crate::services::discord::outbound::completed_turn_ledger::o_pending;
    use crate::services::tui_input::human_frame::history::v2::native::{
        Shared, registrations_fingerprint,
    };

    let ticket = &intent.ticket;
    let current = history.try_native_settlement(&intent.namespace, ticket)?;
    if current.outcome.is_some() {
        return Ok(current.outcome);
    }
    let through = intent
        .clear
        .as_ref()
        .ok_or("native clear boundary missing")?
        .through;
    let source = ticket
        .source
        .as_ref()
        .ok_or("native clear source missing")?;
    let start = intent
        .row
        .as_ref()
        .and_then(|row| row["turn_start_offset"].as_u64())
        .map_or(source.offset, |start| start.min(source.offset));
    let Some(replay) = o_pending::clear_projection(ticket, start, through)? else {
        return Ok(None);
    };
    let scoped = || -> Result<Vec<Shared>, String> {
        Ok(history
            .native_classification_for_channel(ticket.channel_id)?
            .registrations
            .into_iter()
            .filter(|registration| {
                registration.ticket.source.is_none() || registration.matches(&replay.binding)
            })
            .collect())
    };
    let exact = |scoped: &[Shared]| {
        let mut evidence = replay
            .projection
            .analyze(scoped)?
            .evidence
            .into_iter()
            .filter(|evidence| {
                evidence.namespace == intent.namespace && evidence.ticket == *ticket
            });
        match (evidence.next(), evidence.next()) {
            (first, None) => Ok(first),
            _ => Err("native clear completion evidence ambiguous".to_string()),
        }
    };
    let mut scoped_rows = scoped()?;
    let mut evidence = exact(&scoped_rows)?;
    let receipt_needed = match &evidence {
        Some(proof) if proof.disposition == Disposition::Executed => {
            proof.membership_row.as_ref().is_some_and(|row| {
                !scoped_rows.iter().any(|known| {
                    known.namespace == intent.namespace
                        && known.ticket == *ticket
                        && known.receipts.contains(row)
                })
            })
        }
        None => !replay.no_closer,
        _ => false,
    };
    if receipt_needed {
        let mut receipts =
            replay
                .projection
                .receipts(&scoped_rows)
                .into_iter()
                .filter(|candidate| {
                    let (namespace, owner) = candidate.identity();
                    let (_, row, range, _) = candidate.record();
                    namespace == intent.namespace
                        && owner == ticket
                        && range.1 <= through
                        && evidence.as_ref().is_none_or(|proof| {
                            proof.membership_row.as_deref() == Some(row)
                                && proof.membership_range == Some(range)
                        })
                });
        if let Some(receipt) = receipts.next() {
            if receipts.next().is_some() {
                return Err("native clear membership evidence ambiguous".into());
            }
            drop(receipts);
            let (kind, row, range, hash) = receipt.record();
            let stamp = registrations_fingerprint(&scoped_rows)?;
            history.try_scoped_native_receipt(
                &intent.namespace,
                ticket,
                (kind, row, range, through, hash),
                (&stamp, &[]),
                &mut None,
            )?;
            scoped_rows = scoped()?;
            evidence = exact(&scoped_rows)?;
        }
    }
    match evidence {
        Some(evidence) if evidence.disposition == Disposition::Executed => {
            let outcome = Outcome {
                disposition: Disposition::Executed,
                range: Some([evidence.range.0, evidence.range.1]),
                extra: serde_json::Map::from_iter([(
                    "native_proof".into(),
                    serde_json::to_value(evidence).map_err(|error| error.to_string())?,
                )]),
            };
            let fingerprint = registrations_fingerprint(&scoped_rows)?;
            history.record_scoped_native_outcome_at_stamp(
                &intent.namespace,
                ticket,
                &outcome,
                (&fingerprint, &[]),
            )?;
        }
        Some(_) => history.finish_native_clear(intent)?,
        None if replay.no_closer => history.finish_native_clear(intent)?,
        None => return Ok(None),
    }
    Ok(history
        .try_native_settlement(&intent.namespace, ticket)?
        .outcome)
}

pub(in crate::services::discord::turn_finalizer) fn publish_hold_bound_notice(
    namespace: &str,
    outcome: &Outcome,
) -> Result<(), String> {
    if outcome.disposition == Disposition::OperatorReleased
        && let Some(id) = outcome
            .extra
            .get("control_proof")
            .and_then(|proof| proof.get("hold_bound_notice"))
    {
        let id = serde_json::from_value(id.clone()).map_err(|error| error.to_string())?;
        let token_hash = namespace
            .strip_prefix("claude/")
            .filter(|token| {
                std::path::Path::new(token).file_name() == Some(std::ffi::OsStr::new(token))
            })
            .ok_or("invalid native hold-bound notice namespace")?;
        crate::services::discord::queue_io::retained_notice::confirm_native_hold_bound(
            token_hash, id,
        )?;
    }
    Ok(())
}

pub async fn reconcile(entry: &mut LedgerEntry, shared: &Arc<SharedData>) {
    if entry.completion_admission.native_input != Some(false) || entry.native_inputs.is_empty() {
        return;
    }
    let wake = match &entry.native_control {
        Some(task) if !task.is_finished() => return,
        Some(_) => match entry
            .native_control
            .take()
            .expect("native control task")
            .await
        {
            Ok(Some(wake)) => wake,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(%error, "native control task failed; durable work retained");
                return;
            }
        },
        None => {
            if !entry
                .native_inputs
                .values()
                .any(|input| matches!(input.control_settlement(), Ok(Some(_))))
            {
                return;
            }
            let shared = shared.clone();
            let inputs: Vec<_> = entry.native_inputs.values().cloned().collect();
            entry.native_control = Some(tokio::spawn(async move {
                settle_controls(&shared, &inputs).await
            }));
            return;
        }
    };
    entry.completion_admission.native_input = Some(true);
    entry.completion_admission.note_mailbox_released();
    entry.phase = Phase::Finalized;
    entry.finalized_at = Some(Instant::now());
    if wake {
        super::super::completion_admission::publish_claimed_queue_eligible(shared, entry);
    } else {
        entry.completion_admission.queue_eligible_published = true;
    }
}

async fn settle_controls(shared: &Arc<SharedData>, inputs: &[NativePrepared]) -> Option<bool> {
    let mut wake = true;
    for input in inputs {
        match input.settle_control(shared, &input.history).await {
            Ok(Some(allowed)) => wake &= allowed,
            Ok(None) => return None,
            Err(error) if Registry::is_native_control_busy(&error) => return None,
            Err(error) => {
                tracing::warn!(%error, "native control debt retained");
                return None;
            }
        }
    }
    Some(wake)
}
