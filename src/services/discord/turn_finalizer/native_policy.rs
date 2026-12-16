//! Exact actor custody grants an explicit close; its durable intent survives the existing tail.
use super::*;
use crate::services::tui_input::human_frame::history::v2::{
    Registry,
    native::{Disposition, Outcome, Ticket, control::Intent},
};
use crate::services::turn_orchestrator::policy_close::ControlCustody;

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

    fn admit_hold_bound(&self, notice_id: uuid::Uuid) -> Result<(), String> {
        self.admit_release(true, Some(notice_id))
    }
}

impl Custody {
    fn admit_release(&self, operator: bool, notice_id: Option<uuid::Uuid>) -> Result<(), String> {
        let row = crate::services::discord::inflight::load_inflight_state_read_only_result(
            &ProviderKind::Claude,
            self.key.channel_id.get(),
        )?;
        self.history.try_native_control_with_notice(
            &self.namespace,
            &self.ticket,
            if operator {
                Disposition::OperatorReleased
            } else {
                Disposition::Cancelled
            },
            row.map(serde_json::to_value)
                .transpose()
                .map_err(|e| e.to_string())?,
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

    pub(in crate::services::discord::turn_finalizer) fn closed_identity(
        &self,
    ) -> Option<(Registry, String, Ticket)> {
        Some((
            self.history.clone(),
            self.namespace.clone(),
            self.bound_ticket(&self.history).ok()?,
        ))
    }

    pub(in crate::services::discord::turn_finalizer) fn awaiting_closed_ack(&self) -> bool {
        self.actor
            .as_ref()
            .is_some_and(|actor| actor.is_completion_cleanup())
            && self.closed_settlement().map_or(true, |settlement| {
                settlement.is_some_and(|s| !s.closed_episode_acked())
            })
    }

    fn closed_settlement(&self) -> Result<Option<super::Settlement>, String> {
        self.history
            .try_closed_episode(&self.namespace, &self.ticket, |ticket| {
                self.check_bound_ticket(ticket)
            })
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
        let outcome = settlement
            .outcome
            .as_ref()
            .ok_or("native control outcome absent")?;
        if intent.namespace != self.namespace || intent.ticket != ticket {
            return Err("native control settlement identity changed".into());
        }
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
                if super::record_native_terminal(shared, &row, &outcome.disposition)
                    .await
                    .is_none()
                {
                    return Ok(None);
                }
                if !NativeCleanup::retire_row(shared, &row, false) {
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

pub fn control_pending(entry: &LedgerEntry) -> bool {
    entry
        .native_control
        .as_ref()
        .is_some_and(|task| !task.is_finished())
}

pub async fn reconcile(entry: &mut LedgerEntry, shared: &Arc<SharedData>) {
    if control_pending(entry) {
        return;
    }
    let completed = if let Some(task) = entry.native_control.take() {
        task.await.unwrap_or_else(|error| {
            tracing::warn!(%error, "native control task failed; durable work retained");
            None
        })
    } else {
        None
    };
    if entry.completion_admission.native_input != Some(false) {
        return;
    }
    if entry.native_inputs.is_empty() {
        if let Some(input) = entry
            .native_boot_inputs
            .values()
            .find(|input| !input.settled && input.retry_closed)
        {
            let input = input.clone();
            let shared = shared.clone();
            entry.native_control = Some(tokio::spawn(async move {
                if let Err(error) = input.settle_saved(&shared).await {
                    tracing::warn!(%error, "closed episode boot retry deferred");
                }
                None
            }));
        }
        return;
    }
    let Some(wake) = completed else {
        let mut primaries = entry
            .native_inputs
            .values()
            .filter(|input| input.actor.is_some());
        if let Some(primary) = primaries.next()
            && primaries.next().is_none()
            && let Ok(Some(closed)) = primary.closed_settlement()
        {
            let shared = shared.clone();
            let input = Arc::clone(primary);
            entry.native_control = Some(tokio::spawn(async move {
                let proof = closed.closed_episode_proof()?;
                match shared
                    .settle_closed(&input.history, &input.namespace, &closed.ticket, proof)
                    .await
                {
                    Ok(wake) => Some(wake),
                    Err(error) => {
                        tracing::warn!(%error, "closed episode settlement deferred");
                        None
                    }
                }
            }));
            return;
        }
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

async fn settle_controls(shared: &Arc<SharedData>, inputs: &[Arc<NativePrepared>]) -> Option<bool> {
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
