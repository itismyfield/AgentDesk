use super::{Arc, ChannelId, HealthRegistry, ProviderKind, SharedData};
use crate::services::discord::queue_io::waiting_inputs::{
    WaitingInput, load_waiting_queue, loaded_waiting_inputs,
};
use crate::services::discord::queue_io::{
    CancelledInput, mailbox_cancel_all_waiting, mailbox_cancel_queued_primary_message,
};
use poise::serenity_prelude::MessageId;

/// No queue file on disk and no mailbox in memory: the runtime has nothing for the channel.
fn nothing_kept(shared: &SharedData, channel_id: ChannelId) -> bool {
    let present =
        crate::services::turn_orchestrator::pending_queue_persistence::channel_queue_files_present(
            &shared.provider,
            &shared.token_hash,
            channel_id,
        );
    present == Some(0) && shared.mailboxes.peek(channel_id).is_none()
}

/// Whether the runtime holds an input waiting in the channel, read the way the cancel reads it; a
/// queue file left empty does not count, and an unreadable queue does so the cancel can report it.
async fn holds_waiting_state(shared: &SharedData, channel_id: ChannelId) -> bool {
    if nothing_kept(shared, channel_id) {
        return false;
    }
    let inputs = loaded_waiting_inputs(shared, &shared.provider, channel_id).await;
    !matches!(inputs, Ok(inputs) if inputs.is_empty())
}

/// Whether a clear of the channel takes anything, judged as the clear judges it: the V2 owner's
/// own clear targets, else the queue and dispatch reservation a `Preserve` clear discards.
async fn holds_clear_targets(shared: &SharedData, channel_id: ChannelId) -> bool {
    if nothing_kept(shared, channel_id) {
        return false;
    }
    let Ok(mailbox) = load_waiting_queue(shared, &shared.provider, channel_id).await else {
        return true;
    };
    let owner = mailbox.v2_request(|slot| Ok(slot.as_ref().map(|owner| owner.clears_anything())));
    match owner.await {
        Ok(Some(takes)) => takes,
        Ok(None) => {
            let snapshot = mailbox.try_snapshot().await;
            !matches!(snapshot, Ok(snapshot) if !snapshot.preserve_clear_takes_anything())
        }
        Err(_) => true,
    }
}

/// Why no single runtime answered for a channel's waiting inputs.
pub(crate) enum WaitingInputsError {
    /// Several providers hold waiting state for the channel; the caller names one by provider.
    Ambiguous(Vec<String>),
    Unreadable(String),
}

/// What one HTTP cancel removed, judged by the same functions `/cancel-queued` calls.
#[derive(Debug, Default, serde::Serialize)]
pub(crate) struct WaitingCancelReport {
    /// `cancelled`, `not_waiting` (nothing removed) or `unconfirmed` (persistence unproven).
    pub(crate) outcome: &'static str,
    pub(crate) provider: Option<String>,
    pub(crate) removed: Vec<WaitingInput>,
    pub(crate) removed_count: usize,
    /// Waiting inputs read after the cancel and a load of any queue kept only on disk; `None` when
    /// the queue could not be read.
    pub(crate) remaining: Option<usize>,
    /// Inputs already on their way into a turn, which a clear leaves alone.
    pub(crate) kept: usize,
    pub(crate) error: Option<String>,
}

impl HealthRegistry {
    /// Per provider name, the runtime owning the channel as `/api/turns` picks it, kept when it holds
    /// waiting state (for `clear_all`, anything the clear takes); several are the caller's to name.
    async fn waiting_input_runtime(
        &self,
        channel_id: ChannelId,
        provider: Option<&str>,
        clear_all: bool,
    ) -> Result<Option<(String, Arc<SharedData>)>, WaitingInputsError> {
        let mut names: Vec<String> = (self.provider_entries_snapshot().await)
            .into_iter()
            .map(|entry| entry.name)
            .filter(|name| provider.is_none_or(|wanted| name.eq_ignore_ascii_case(wanted)))
            .collect();
        names.sort_unstable_by_key(|name| name.to_ascii_lowercase());
        names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        let mut holders = Vec::new();
        for name in names {
            let Some(kind) = ProviderKind::from_str(&name) else {
                continue;
            };
            let Some(shared) = self.shared_for_provider_on_channel(&kind, channel_id).await else {
                continue;
            };
            let holds = if clear_all {
                holds_clear_targets(&shared, channel_id).await
            } else {
                holds_waiting_state(&shared, channel_id).await
            };
            if holds {
                holders.push((name, shared));
            }
        }
        if holders.len() > 1 {
            return Err(WaitingInputsError::Ambiguous(
                holders.into_iter().map(|(name, _)| name).collect(),
            ));
        }
        Ok(holders.pop())
    }

    /// The channel's waiting inputs and the provider whose mailbox holds them.
    pub(crate) async fn waiting_inputs(
        &self,
        channel_id: ChannelId,
        provider: Option<&str>,
    ) -> Result<(Option<String>, Vec<WaitingInput>), WaitingInputsError> {
        let runtime = self
            .waiting_input_runtime(channel_id, provider, false)
            .await?;
        let Some((name, shared)) = runtime else {
            return Ok((None, Vec::new()));
        };
        let inputs = loaded_waiting_inputs(&shared, &shared.provider, channel_id).await;
        let inputs = inputs.map_err(WaitingInputsError::Unreadable)?;
        Ok((Some(name), inputs))
    }

    /// Cancels `target`, or every waiting input without one, through the `/cancel-queued` functions.
    pub(crate) async fn cancel_waiting_inputs(
        &self,
        channel_id: ChannelId,
        provider: Option<&str>,
        target: Option<MessageId>,
    ) -> Result<WaitingCancelReport, WaitingInputsError> {
        let clear_all = target.is_none();
        let runtime = self
            .waiting_input_runtime(channel_id, provider, clear_all)
            .await?;
        let Some((name, shared)) = runtime else {
            return Ok(WaitingCancelReport {
                outcome: "not_waiting",
                remaining: Some(0),
                ..Default::default()
            });
        };
        let kind = shared.provider.clone();
        let mut report = WaitingCancelReport::default();
        match target {
            Some(id) => {
                let result = mailbox_cancel_queued_primary_message(&shared, &kind, channel_id, id);
                let result = result.await;
                report.error = result.persistence_error;
                report.removed = (result.removed.into_iter())
                    .map(|item| {
                        let author = (item.author_id.get(), item.author_is_bot);
                        WaitingInput::new(author, item.message_id.get(), None, item.text, false)
                    })
                    .collect();
            }
            None => {
                let cleared = mailbox_cancel_all_waiting(&shared, &kind, channel_id).await;
                let input = |item: CancelledInput, retained| {
                    WaitingInput::new((item.author, item.bot), item.id, None, item.text, retained)
                };
                report.removed = (cleared.queued.into_iter().map(|item| input(item, false)))
                    .chain(cleared.retained.into_iter().map(|item| input(item, true)))
                    .collect();
                report.kept = cleared.kept;
                report.error = cleared.error.or_else(|| {
                    (cleared.count_unknown).then(|| "waiting input count is unknown".to_owned())
                });
            }
        }
        report.removed_count = report.removed.len();
        report.outcome = match (&report.error, report.removed_count) {
            (Some(_), _) => "unconfirmed",
            (None, 0) => "not_waiting",
            (None, _) => "cancelled",
        };
        let remaining = loaded_waiting_inputs(&shared, &kind, channel_id).await;
        report.remaining = remaining.ok().map(|inputs| inputs.len());
        report.provider = Some(name);
        Ok(report)
    }
}
