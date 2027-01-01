use super::runtime_resolve::find_waiting_channel_shared;
use super::{Arc, ChannelId, HealthRegistry, ProviderKind, SharedData};
use crate::domain::bot_role::UtilityBotRole;
use crate::services::automation::list::{LiveInput, LiveInputKind, LiveInputs};
use crate::services::chat::queue::waiting_inputs::{
    WaitingInput, adopt_waiting_queue, list_waiting_inputs, load_waiting_queue,
    loaded_waiting_inputs,
};
use crate::services::chat::queue::{
    CancelledInput, cancel_queued_with_audit, mailbox_cancel_all_waiting,
};
use crate::services::turn_orchestrator::{
    QueuedCancelTarget, boot_queue_channels, live_origins, read_channel_queue,
};

fn nothing_kept(shared: &SharedData, channel_id: ChannelId) -> bool {
    let present = crate::services::turn_orchestrator::channel_queue_files_present(
        &shared.provider,
        &shared.token_hash,
        channel_id,
    );
    present == Some(0) && shared.mailboxes.peek(channel_id).is_none()
}

async fn holds_waiting_state(shared: &SharedData, channel_id: ChannelId) -> bool {
    if nothing_kept(shared, channel_id) {
        return false;
    }
    let inputs = loaded_waiting_inputs(shared, &shared.provider, channel_id).await;
    !matches!(inputs, Ok(inputs) if inputs.is_empty())
}

async fn holds_clear_targets(shared: &SharedData, channel_id: ChannelId) -> bool {
    if nothing_kept(shared, channel_id) {
        return false;
    }
    let Ok((mailbox, adopted)) = adopt_waiting_queue(shared, &shared.provider, channel_id).await
    else {
        return true;
    };
    if adopted {
        let owner =
            mailbox.v2_request(|slot| Ok(slot.as_ref().map(|owner| owner.clears_anything())));
        return !matches!(owner.await, Ok(Some(false)));
    }
    !matches!(
        read_channel_queue(&shared.provider, &shared.token_hash, channel_id),
        Ok(None)
    )
}

pub enum WaitingInputsError {
    Ambiguous(Vec<String>),
    RuntimeConflict(String),
    Unreadable(String),
}

#[derive(Debug, Default, serde::Serialize)]
pub struct WaitingCancelReport {
    pub outcome: &'static str,
    pub provider: Option<String>,
    pub removed: Vec<WaitingInput>,
    pub removed_count: usize,
    pub audit_missing: Vec<String>,
    pub continuation_cancelled: bool,
    pub unconfirmed_reservations: Vec<String>,
    pub remaining: Option<usize>,
    pub kept: usize,
    pub uncertain: usize,
    pub error: Option<String>,
}

const OBSERVE_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);
const SERVER_AUTHOR: u64 = 1;

pub(crate) struct InputOrigins {
    pub items: Vec<(u64, String)>,
    pub running: Option<u64>,
}

pub(crate) fn input_origins(provider: &str, channel: u64) -> Result<InputOrigins, String> {
    let entries = live_origins(provider, channel)?;
    let journal = journal_origins(provider, channel)?;
    let mut sent = entries
        .iter()
        .filter_map(|(id, _, sent)| sent.then_some(*id));
    let running = if let Some((id, _)) = journal.first() {
        journal.iter().all(|(other, _)| id == other).then_some(*id)
    } else {
        sent.next().filter(|id| sent.all(|other| *id == other))
    };
    let items = entries
        .into_iter()
        .map(|(id, origin, _)| (id, origin))
        .chain(journal)
        .collect();
    Ok(InputOrigins { items, running })
}

fn journal_origins(provider: &str, channel: u64) -> Result<Vec<(u64, String)>, String> {
    use crate::services::tui_o::store::agy_delivery::running_origins;
    if crate::services::agy_acp::dialect::Dialect::named(provider).is_none() {
        return Ok(Vec::new());
    }
    let root = crate::config::runtime_root().ok_or("runtime root unavailable")?;
    let running = running_origins(&root, channel)
        .map_err(|error| format!("agy delivery journal unreadable: {error:?}"))?;
    Ok(running
        .into_iter()
        .map(|(id, origin)| (id.get(), origin))
        .collect())
}

#[async_trait::async_trait]
impl LiveInputs for HealthRegistry {
    async fn live_inputs(&self, only: Option<u64>) -> Result<Vec<LiveInput>, String> {
        let command = self.utility_bot_user_id(UtilityBotRole::Command).await;
        let notify = self.utility_bot_user_id(UtilityBotRole::Notify).await;
        let mut found: Vec<LiveInput> = Vec::new();
        for shared in self.provider_runtimes().await {
            let provider = shared.provider.as_str();
            let bots = shared.settings.read().await.allowed_bot_ids.clone();
            let person = |id: u64| {
                let bot = id == SERVER_AUTHOR
                    || bots.contains(&id)
                    || [command, notify].contains(&Some(id));
                (!bot).then(|| id.to_string())
            };
            let deadline = tokio::time::Instant::now() + OBSERVE_LIMIT;
            let observed = match only {
                Some(channel) => {
                    let channel = ChannelId::new(channel);
                    let snapshot = match shared.mailbox_peek(channel) {
                        Some(mailbox) => mailbox.try_snapshot().await.map_err(|_| ()),
                        None => Ok(Default::default()),
                    };
                    std::iter::once((channel, snapshot)).collect()
                }
                None => {
                    let (queues, owners) =
                        boot_queue_channels(&shared.provider, &shared.token_hash);
                    for channel in queues.into_iter().chain(owners) {
                        let load = load_waiting_queue(&shared, &shared.provider, channel);
                        let loaded = tokio::time::timeout_at(deadline, load).await;
                        loaded.map_err(|_| format!("channel {channel} queue load timed out"))??;
                    }
                    let all = shared.mailboxes.try_snapshot_all_for_health([], deadline);
                    let all = all.await.into_iter();
                    all.map(|(channel, snapshot)| (channel, snapshot.map_err(|_| ())))
                        .collect::<std::collections::HashMap<_, _>>()
                }
            };
            for (channel, snapshot) in observed {
                let unreachable = || format!("channel {channel} mailbox unreachable");
                let snapshot = snapshot.map_err(|()| unreachable())?;
                let mut inputs = Vec::new();
                let active = snapshot.active_user_message_id;
                let mut turn = active.map(|message| (message, snapshot.active_request_owner));
                #[cfg(unix)]
                if turn.is_none() {
                    use crate::services::chat::finish::live_turn::restarted;
                    let restarted = restarted(&shared, channel.get(), &snapshot);
                    let restarted = tokio::time::timeout_at(deadline, restarted).await;
                    turn = (restarted.map_err(|_| unreachable())?)
                        .and_then(|turn| Some((turn.message()?, turn.requester())));
                }
                if let Some((message, requester)) = turn {
                    let user = requester.and_then(|id| person(id.get()));
                    inputs.push((LiveInputKind::Turn, message.get(), user));
                }
                if snapshot.v2_queue.is_some()
                    && let Some(mailbox) = shared.mailbox_peek(channel)
                {
                    let waiting = list_waiting_inputs(&mailbox);
                    let waiting = tokio::time::timeout_at(deadline, waiting).await;
                    for input in waiting.map_err(|_| unreachable())?? {
                        let user = person(input.author_id);
                        inputs.push((LiveInputKind::QueuedInput, input.message_id, user));
                    }
                }
                if inputs.is_empty() {
                    continue;
                }
                let origins = input_origins(provider, channel.get())?.items;
                for (kind, message_id, user_id) in inputs {
                    let named = origins.iter().filter(|(id, _)| *id == message_id);
                    let seen = |input: &LiveInput| {
                        input.channel_id == channel.get() && input.message_id == message_id
                    };
                    if found.iter().any(seen) {
                        continue;
                    }
                    found.push(LiveInput {
                        kind,
                        provider: provider.to_string(),
                        channel_id: channel.get(),
                        parent_channel_id:
                            crate::services::chat::session_runtime::known_thread_parent(channel),
                        message_id,
                        user_id,
                        origins: named.map(|(_, origin)| origin.clone()).collect(),
                    });
                }
            }
        }
        Ok(found)
    }

    async fn bot_owners(&self) -> Vec<u64> {
        let mut owners = Vec::new();
        for shared in self.provider_runtimes().await {
            owners.extend(shared.settings.read().await.owner_user_id);
        }
        owners
    }
}

impl HealthRegistry {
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
            let shared = find_waiting_channel_shared(self, channel_id, &kind)
                .await
                .map_err(|_| WaitingInputsError::RuntimeConflict(name.clone()))?;
            let Some(shared) = shared else {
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

    pub async fn waiting_inputs(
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

    pub async fn cancel_waiting_inputs(
        &self,
        channel_id: ChannelId,
        provider: Option<&str>,
        target: Option<QueuedCancelTarget>,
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
            Some(target) => {
                let (result, audit_missing) =
                    cancel_queued_with_audit(&shared, &kind, channel_id, target).await;
                report.audit_missing = audit_missing.iter().map(u64::to_string).collect();
                report.error = result.refused.map(Into::into).or(result.persistence_error);
                report.removed = (result.removed.into_iter())
                    .map(|item| {
                        let author = item.author_id.get();
                        WaitingInput::new(author, item.message_id.get(), None, item.text, false)
                    })
                    .collect();
            }
            None => {
                let cleared = mailbox_cancel_all_waiting(&shared, &kind, channel_id).await;
                let input = |item: CancelledInput, retained| {
                    WaitingInput::new(item.author, item.id, None, item.text, retained)
                };
                report.removed = cleared
                    .queued
                    .into_iter()
                    .filter(|item| !cleared.unconfirmed_reservations.contains(&item.id))
                    .map(|item| input(item, false))
                    .chain(cleared.retained.into_iter().map(|item| input(item, true)))
                    .collect();
                report.kept = cleared.kept;
                report.uncertain = cleared.uncertain;
                report.audit_missing = cleared.audit_missing.iter().map(u64::to_string).collect();
                report.continuation_cancelled = cleared.continuation_cancelled;
                report.unconfirmed_reservations = cleared
                    .unconfirmed_reservations
                    .iter()
                    .map(u64::to_string)
                    .collect();
                report.error = cleared.error.or_else(|| {
                    (cleared.count_unknown).then(|| "waiting input count is unknown".to_owned())
                });
            }
        }
        report.removed_count = report.removed.len();
        report.outcome = match (&report.error, report.removed_count) {
            (Some(_), _) => "unconfirmed",
            (None, 0) if !report.continuation_cancelled => "not_waiting",
            (None, _) => "cancelled",
        };
        let remaining = loaded_waiting_inputs(&shared, &kind, channel_id).await;
        report.remaining = remaining.ok().map(|inputs| inputs.len());
        report.provider = Some(name);
        Ok(report)
    }
}
