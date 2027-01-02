use super::native_control::{
    Cancellation, IdleProof, active_hosted, ended_hosted, idle_attempt, settle_unreceived,
};
use super::native_effects::{EffectProgress, NativeEffectPorts, capture_evidence, drain_reactions};
use super::terminal_handler::native_supply::{
    check_origin, check_target,
    native_completion::persist_ticketless,
    native_terminal::{ended_rows, exact_tail, input_seen, source_id},
    source_binding::{bind_channel_pending, channel_attempt as attempt},
    source_evidence,
};
use super::{Arc, ChannelId, SharedData};
use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedRecord, HostedState};
use crate::domain::human_input::is_real_discord_message_id_value as is_discord_message;
use crate::domain::human_input::native_source::{Execution, Ticket};
use crate::domain::provider::ProviderKind;
use crate::services::chat::native_owners::ChannelOwner;
use crate::services::chat::session_canonical_identity::lookup_hosted;
use crate::services::chat::session_termination::ended_as;
use crate::services::tui_o::writer::{
    actor::native_input::{
        EvidencePort, NativePort, NoticeOwner, ReceiptReply, Snapshot, Terminal,
    },
    binding::BindingEvents,
    host::no_debt,
    input_facts::native::terminal::Tail,
    input_facts::native::{
        Barrier as ObservedBarrier, Evidence, Idle, Observation, Registration, receipt_note,
        registrations_fingerprint, with_devices,
    },
    input_notices::NoticeOrigin,
    progress::TurnInfo,
};
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, AttemptPhase, Barrier, ChannelSettlement, ChannelStore, Control, Disposition,
    EffectReason, NativeControlResult, Receipt, ReceiptKind, Refusal, StoreError,
};
use std::collections::{BTreeMap, HashSet};
use std::{future::Future, pin::Pin};

#[path = "provider_exit.rs"]
mod provider_exit;

type Reply<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
type Owner = Arc<ChannelOwner>;
type ProviderRow = (u64, HostedLookup);

const TICKETLESS_RETRY: std::time::Duration = std::time::Duration::from_secs(5);

fn launching(state: Option<HostedState>, no_ended: bool) -> bool {
    state == Some(HostedState::Pending) && no_ended
}

pub fn port(channel: u64, shared: Arc<SharedData>, bindings: Arc<dyn BindingEvents>) -> NativePort {
    NativePort {
        inner: Arc::new(Port {
            channel,
            shared,
            bindings,
            provider_row: Default::default(),
            mark_retry: Default::default(),
        }),
    }
}

fn logged_port(shared: Arc<SharedData>, channel: u64) -> Option<Port> {
    use crate::services::tui_o::{shadow::ShadowProvider, writer::binding::ChannelBindingLog};
    let provider = ShadowProvider::parse(shared.provider.as_str())?;
    Some(Port {
        channel,
        shared,
        bindings: Arc::new(ChannelBindingLog::new(channel, provider)),
        provider_row: Default::default(),
        mark_retry: Default::default(),
    })
}

pub fn resume_at_boot(shared: Arc<SharedData>, channel: u64) {
    if let Some(port) = logged_port(shared, channel) {
        tokio::spawn(async move { port.progress().await });
    }
}

pub fn drain_agy_at_boot(shared: &Arc<SharedData>) {
    if !shared.provider.stream_only() {
        return;
    }
    let shared = shared.clone();
    tokio::spawn(async move {
        let Some(owners) = shared.restart.native_channel_owners.get() else {
            return;
        };
        for channel in owners.recovery_channels() {
            if let Ok(owner) = owners.channel(channel).await {
                drain_reactions(&shared, &owner).await;
            }
        }
    });
}

struct Port {
    channel: u64,
    shared: Arc<SharedData>,
    bindings: Arc<dyn BindingEvents>,
    provider_row: Arc<tokio::sync::Mutex<Option<ProviderRow>>>,
    mark_retry: Arc<tokio::sync::Mutex<()>>,
}

impl Port {
    fn current_notice_registrations(
        &self,
        origin: &NoticeOrigin,
        input: &str,
        command: Option<&str>,
    ) -> Result<Vec<Registration>, NoticeOwner> {
        let owners = self
            .shared
            .restart
            .native_channel_owners
            .get()
            .ok_or(NoticeOwner::Pending)?;
        let Some(channel) = owners.opened(self.channel) else {
            return if owners.knows(self.channel) {
                Err(NoticeOwner::Pending)
            } else {
                Ok(Vec::new())
            };
        };
        let store = channel.try_lock().map_err(|_| NoticeOwner::Busy)?;
        if store
            .settlement()
            .closed_notice(origin, input, command)
            .map_err(|_| NoticeOwner::Pending)?
        {
            return Err(NoticeOwner::Injected);
        }
        let mut matches = Vec::new();
        for registration in store.native_evidence_registrations().iter() {
            let ticket = &registration.ticket;
            if registration.not_sent
                || ticket.key.owner() != Some(origin.logical_session.as_str())
                || ticket.key.execution_nonce() != Some(origin.execution_nonce.as_str())
            {
                continue;
            }
            if let Some(source) = &ticket.source {
                let current = &origin.record.source;
                if source.transcript != current.path || source.session_id != current.session_id {
                    continue;
                }
                if source.file != [current.dev, current.ino] {
                    return Err(NoticeOwner::Pending);
                }
            }
            matches.push(registration.clone());
        }
        Ok(matches)
    }
}

pub async fn canonical_host(
    shared: &SharedData,
    pool: &sqlx::PgPool,
    channel: ChannelId,
) -> HostedLookup {
    let channel_id = channel.get().to_string();
    lookup_hosted(
        pool,
        &shared.token_hash,
        shared.provider.as_str(),
        &channel_id,
    )
    .await
}

pub async fn recover_inputs(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    owner: &ChannelOwner,
    now: u64,
) -> Result<(), String> {
    recover_head(shared, channel, owner, now).await?;
    let restored = owner
        .lock()
        .await
        .recover_no_first_keys(&shared.mailbox(channel))
        .await
        .map_err(store_error)?;
    let ports = shared.native_effects();
    for id in restored {
        let ticket = owner.lock().await.native_ticket(&id);
        if let Some(ticket) = ticket.filter(|ticket| ticket.source.is_none())
            && let Some(port) = logged_port(shared.clone(), channel.get())
        {
            port.bind_pending(&id, &ticket).await;
        }
        ports.settle_if_answered(owner, &id).await;
    }
    Ok(())
}

async fn recover_head(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    owner: &ChannelOwner,
    now: u64,
) -> Result<(), String> {
    use crate::services::message_outbox::recovery_refusal::enqueue;
    use crate::services::tui_prompt_dedupe::binding_events::{BindingTarget, latest_logged_read};
    let mailbox = shared.mailbox(channel);
    let active = mailbox
        .v2_request(|slot| Ok(slot.as_ref().and_then(|queue| queue.interrupted())))
        .await?;
    let Some((key, bootstrap)) = active else {
        return Ok(());
    };
    let mut store = owner.lock().await;
    store
        .sweep_replays(&mailbox, now)
        .await
        .map_err(store_error)?;
    let id = AttemptId {
        namespace: store.namespace().into(),
        key: key.attempt.nonce.clone(),
    };
    let Some(attr) = store.restart_keyed(&id).filter(|a| a.key == key) else {
        return Ok(());
    };
    let pool = shared.pg_pool.as_ref().ok_or("missing outbox")?;
    let ticket = store.native_ticket(&id).ok_or("missing input")?;
    let hash = attr.frame_class_hash.clone();
    let target = &key.attempt.target;
    let current = latest_logged_read(channel.get(), &target.owner);
    let seen = if let (Some(source), Ok(Some(event))) = (ticket.source, current)
        && event.provider == source.provider
        && event.execution_nonce.as_ref() == Some(&target.execution_nonce)
        && let BindingTarget::Source(bound) | BindingTarget::Resolved { source: bound, .. } =
            event.new
        && bound == source_id(&source)
        && let HostedLookup::Found(row) = canonical_host(shared, pool, channel).await
        && let HostedRecord::Known(host) = row.record
        && host.state == HostedState::Bound
        && host.holds_target(&ticket.key.target())
    {
        let read = store.effect_io(move || input_seen(Some(source), &hash, false));
        read.await.ok().flatten()
    } else {
        None
    };
    if bootstrap && seen == Some(false) {
        return store
            .return_ended(&mailbox, id, None)
            .await
            .map_err(store_error);
    }
    let delivered = seen == Some(true);
    if !delivered
        && (!attr.followers.is_empty()
            || !super::native_effects::ops_episode(attr.owning_episode.as_ref()))
    {
        let body = "보낸 글이 전달됐는지 확인하지 못했어요. 안 갔다면 다시 보내 주세요.";
        let provider = shared.provider.as_str();
        for msg in attr.originals() {
            enqueue(pool, provider, channel, msg.into(), msg, body).await?;
        }
    }
    let (key, members) = attr.original_group();
    mailbox
        .v2_request(move |slot| {
            let queue = slot.as_mut().ok_or("native queue unavailable")?;
            if delivered {
                queue.settle_native(&key, &members, now)
            } else {
                queue.retain_native_custody(&key, &members, true)
            }
        })
        .await?;
    Ok(())
}

pub async fn settle_switched(
    shared: &Arc<SharedData>,
    channel: ChannelId,
) -> Result<HashSet<AttemptId>, String> {
    if crate::services::session_host::thread_host::switching(channel.get()).is_none() {
        return Ok(HashSet::new());
    }
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Ok(HashSet::new());
    };
    match canonical_host(shared, pool, channel).await {
        HostedLookup::Found(row) => match &row.record {
            HostedRecord::Known(record) if record.state == HostedState::Retired => {
                restart_inputs(shared, channel, &record.execution_nonce).await
            }
            _ => Ok(HashSet::new()),
        },
        HostedLookup::Missing => Ok(HashSet::new()),
        HostedLookup::Conflict(_) | HostedLookup::Unknown(_) => {
            Err("switched execution unconfirmed".into())
        }
    }
}

pub async fn restart_ended(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    nonce: &str,
) -> Result<(), String> {
    if restart_inputs(shared, channel, nonce).await?.is_empty() {
        Ok(())
    } else {
        Err("native resend notice pending".into())
    }
}

impl SharedData {
    async fn mark_returned(self: &Arc<Self>, channel: ChannelId, messages: Vec<u64>) {
        use crate::services::chat::marks::TurnViewState::Queued;
        if messages.is_empty() {
            return;
        }
        let view = &self.turn_view_reconciler;
        let markers = messages
            .into_iter()
            .map(|msg| view.native_marker(self, channel, msg.into(), Queued));
        futures::future::join_all(markers).await;
        self.owner_wake(channel);
    }
}

async fn restart_inputs(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    nonce: &str,
) -> Result<HashSet<AttemptId>, String> {
    let Some(owners) = shared.restart.native_channel_owners.get() else {
        return Ok(HashSet::new());
    };
    let Some(owner) = owners.existing(channel.get()).await? else {
        return Ok(HashSet::new());
    };
    let mailbox = shared.mailbox(channel);
    let ports = shared.native_effects();
    let inputs = ports.untold_inputs(channel, None).await?;
    let mut markers = Vec::new();
    let result = async {
        let mut failure = None;
        let mut deferred = HashSet::new();
        for (key, _) in inputs {
            let mut store = owner.lock().await;
            let id = AttemptId {
                namespace: store.namespace().into(),
                key,
            };
            if let Some((attr, pending)) = store.restart_group(&id, nonce) {
                let originals: Vec<_> = attr.originals().collect();
                let ticket = store.native_ticket(&id).ok_or("missing restart input")?;
                let (hash, source) = (attr.frame_class_hash.clone(), ticket.source.clone());
                if pending
                    || ticket.owning_episode.is_none()
                        && matches!(
                            store
                                .effect_io(move || input_seen(source, &hash, true))
                                .await,
                            Ok(Some(false))
                        )
                {
                    if pending {
                        store.finish_return(&mailbox, &id).await
                    } else {
                        store.return_ended(&mailbox, id, None).await
                    }
                    .map_err(store_error)?;
                    markers.extend(originals);
                    continue;
                }
                drop(store);
                ports
                    .resolve_ended(&owner, &id, |store| {
                        store
                            .restart_group(&id, nonce)
                            .map(|_| Cancellation::Switched)
                    })
                    .await?;
            } else {
                let state = store.settlement();
                let retry = state.attempt(&id).is_some_and(|input| {
                    matches!(input.phase.control(), Some(Control::Cancelled { .. }))
                        && input
                            .attribution
                            .as_ref()
                            .is_some_and(|attr| attr.key.attempt.target.execution_nonce == nonce)
                }) && state.pending_effects().any(|(attempt, _)| attempt == &id);
                if !retry {
                    continue;
                }
                drop(store);
            }
            let error = match ports.settle_ended(&owner, &id, None).await {
                Ok(EffectProgress::Settled) => continue,
                Ok(EffectProgress::NoticePending(_, detail)) => {
                    tracing::warn!(channel_id = channel.get(), attempt = %id.key, %detail, "native resend notice pending");
                    deferred.insert(id);
                    continue;
                }
                Ok(EffectProgress::Pending) => "native settlement pending".into(),
                Err(error) => error,
            };
            failure.get_or_insert(error);
        }
        failure.map_or(Ok(deferred), Err)
    }
    .await;
    shared.mark_returned(channel, markers).await;
    result
}

pub async fn interrupts_response(shared: &SharedData, channel: ChannelId, nonce: &str) -> bool {
    let token = shared.mailbox(channel).cancel_token().await.ok().flatten();
    let turn = token.as_ref().and_then(|t| t.turn_nonce());
    if let Some(owners) = shared.restart.native_channel_owners.get()
        && let Ok(Some(owner)) = owners.existing(channel.get()).await
    {
        let store = owner.lock().await;
        let active = active_hosted(&store, shared.provider.as_str(), false, true);
        let inputs = store.settlement().attempts();
        let mut episodes =
            inputs.filter_map(|(_, a)| a.attribution.as_ref()?.owning_episode.as_ref());
        let current = |ticket: &Ticket| ticket.key.execution_nonce() == Some(nonce);
        return active.iter().any(|(_, ticket)| current(ticket))
            || turn.is_some_and(|t| !episodes.any(|e| e.turn_nonce == t));
    }
    token.is_some()
}

pub async fn recover_ended(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    owner: &ChannelOwner,
    clear: Option<(&HostedLookup, Option<&AttemptId>)>,
    observation: Option<(&ProviderRow, Option<&TurnInfo>)>,
) -> Result<Option<HashSet<AttemptId>>, String> {
    let (observed, turn) = observation.unzip();
    let mut deferred = if clear.is_none() && observed.is_none() {
        settle_switched(shared, channel).await?
    } else {
        HashSet::new()
    };
    let state = owner.lock().await;
    let settlement = state.settlement();
    if settlement
        .clear_fence()
        .is_some_and(|clear| !clear.confirmed())
        || observed.is_some_and(|(revision, _)| *revision != settlement.revision())
    {
        return Ok(None);
    }
    let provider = shared.provider.as_str();
    let mut candidates = settlement.held_recovery_candidates(provider);
    candidates.retain(|(id, ..)| !deferred.contains(id));
    let active = active_hosted(&state, provider, clear.is_none(), observed.is_some());
    if candidates.is_empty() && active.is_empty() {
        return Ok(Some(deferred));
    }
    let _driver = match clear {
        Some(_) => None,
        None => match owner.clear_driver.try_lock() {
            Ok(guard) => Some(guard),
            Err(_) => return Ok(None),
        },
    };
    drop(state);
    let pool = shared
        .pg_pool
        .as_ref()
        .ok_or("native recovery database unavailable")?;
    let lookup;
    let (host, protected) = match (clear, observed) {
        (Some((host, episode)), _) => (host, episode.cloned()),
        (None, Some((_, host))) => (host, None),
        (None, None) => {
            lookup = canonical_host(shared, pool, channel).await;
            (&lookup, None)
        }
    };
    let record = match host {
        HostedLookup::Missing => None,
        HostedLookup::Found(row) => match &row.record {
            HostedRecord::Known(record) => Some((row, record)),
            HostedRecord::Legacy => None,
            HostedRecord::Unknown(_) => return Err("native recovery host unknown".into()),
        },
        HostedLookup::Conflict(_) | HostedLookup::Unknown(_) => {
            return Err("native recovery selector unconfirmed".into());
        }
    };
    match record {
        Some((_, host)) if host.state != HostedState::Retired => {
            candidates.retain(|(_, group, _)| {
                group.0.attempt.target.execution_nonce != host.execution_nonce
            });
        }
        _ if clear.is_none() => {
            candidates.retain(|(id, group, _)| {
                let target = &group.0.attempt.target;
                if matches!(target.execution(), Some(Execution::Hosted(_))) {
                    return true;
                }
                deferred.insert(id.clone());
                false
            });
        }
        _ => {}
    }
    if let Some((row, host)) = record {
        let mut executions = BTreeMap::<String, Vec<(AttemptId, Ticket)>>::new();
        for (id, ticket) in active {
            if let Some(nonce) = ticket.key.execution_nonce().map(str::to_owned) {
                executions.entry(nonce).or_default().push((id, ticket));
            }
        }
        for (nonce, attempts) in executions {
            let current = (host.execution_nonce == nonce).then_some((row, &**host));
            if current.is_some_and(|(_, host)| {
                host.external().is_some()
                    || match host.state {
                        HostedState::Pending => true,
                        HostedState::Bound => observed.is_none(),
                        HostedState::Retired => false,
                    }
            }) {
                continue;
            }
            let ids: HashSet<_> = attempts.iter().map(|(id, _)| id.clone()).collect();
            candidates.retain(|(id, ..)| !ids.contains(id));
            let exited = provider_exit::Exited {
                turn: turn.flatten(),
                nonce: &nonce,
                current,
                attempts,
            };
            match exited.end(shared, pool, channel, owner).await {
                Ok(ended) => {
                    deferred.extend(ids);
                    for (id, group) in ended {
                        deferred.remove(&id);
                        candidates.push((id, group, false));
                    }
                }
                Err(detail) if observed.is_some() => return Err(detail),
                Err(detail) => {
                    tracing::warn!(channel_id = channel.get(), execution_nonce = nonce, %detail, "native execution recovery pending");
                    deferred.extend(ids);
                }
            }
        }
    }
    if candidates.is_empty() {
        return Ok(Some(deferred));
    }
    let mailbox = shared.mailbox(channel);
    let persistence = shared.queue_persistence_context(&shared.provider);
    mailbox.v2_ensure_channel(&persistence, channel).await?;
    let ordinary = clear.is_none();
    let restarting =
        crate::services::chat::queue::input_owner::restart_gate::held(shared, channel).is_some();
    let (ended, mut deferred) = mailbox
        .v2_request(move |slot| {
            let queue = slot.as_mut().ok_or("native queue unavailable")?;
            queue.recover()?;
            let mut ended = Vec::new();
            for (id, group, cancel) in candidates {
                if protected.as_ref() == Some(&id) || !queue.holds_native_group(&group) {
                    continue;
                }
                if cancel
                    && ordinary
                    && (restarting || queue.restarting(&group.0.attempt.target.execution_nonce))
                {
                    deferred.insert(id);
                } else {
                    ended.push((id, cancel));
                }
            }
            Ok((ended, deferred))
        })
        .await?;
    let ports = shared.native_effects();
    let mut complete = true;
    let mut failure = None;
    for (id, cancel) in ended {
        let reason = if ordinary {
            Cancellation::Recovered
        } else {
            Cancellation::Discard
        };
        match ports
            .settle_ended(owner, &id, cancel.then_some(reason))
            .await
        {
            Ok(EffectProgress::Settled) => {}
            Ok(EffectProgress::Pending) => complete = false,
            Ok(EffectProgress::NoticePending(_, detail)) | Err(detail) => {
                tracing::warn!(channel_id = channel.get(), attempt = %id.key, %detail, "native execution recovery pending");
                failure.get_or_insert(detail);
                deferred.insert(id);
            }
        }
    }
    match failure {
        Some(detail) if clear.is_some() => Err(detail),
        _ => Ok(complete.then_some(deferred)),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Run {
    Idle,
    Stop,
    Live,
    Ended,
}

impl NativeEffectPorts<'_> {
    pub async fn settle_clear_follower(
        &self,
        owner: &ChannelOwner,
        id: &AttemptId,
        cancel: bool,
    ) -> Result<bool, String> {
        let cause = cancel.then_some(Cancellation::Discard);
        Ok(matches!(
            self.settle_ended(owner, id, cause).await?,
            EffectProgress::Settled
        ))
    }

    async fn settle_ended(
        &self,
        owner: &ChannelOwner,
        id: &AttemptId,
        cancel: Option<Cancellation>,
    ) -> Result<EffectProgress, String> {
        if let Some(cause) = cancel {
            let clearing = owner
                .lock()
                .await
                .settlement()
                .clear_fence()
                .is_some_and(|fence| fence.covers(id));
            if clearing {
                cancel_captured(owner, id).await?;
            } else {
                self.resolve_ended(owner, id, |_| Some(cause)).await?;
            }
        }
        self.drive_effects(owner, id, true).await
    }

    pub async fn settle_idle(&self, channel: ChannelId, token: &Arc<super::CancelToken>) -> bool {
        self.settle_current(channel, token, Run::Idle).await
    }

    pub async fn settle_idle_stop(
        &self,
        channel: ChannelId,
        token: &Arc<super::CancelToken>,
    ) -> bool {
        self.settle_current(channel, token, Run::Stop).await
    }

    pub fn release_unanswered(
        &self,
        channel: ChannelId,
        id: AttemptId,
    ) -> crate::services::provider::cancel_token_claude_interrupt::ReleaseUnanswered {
        let shared = Arc::downgrade(self.shared);
        let handle = tokio::runtime::Handle::current();
        Box::new(move || {
            if let Some(shared) = shared.upgrade() {
                let ports = shared.native_effects();
                handle.block_on(ports.settle_unanswered_stop(channel, &id));
            }
        })
    }

    async fn settle_unanswered_stop(&self, channel: ChannelId, id: &AttemptId) {
        let settled = async {
            let owners = self.shared.restart.native_channel_owners.get();
            let owners = owners.ok_or("native channel owner not active")?;
            let owner = owners.existing(channel.get()).await?;
            let owner = owner.ok_or("native channel owner missing")?;
            cancel_captured(&owner, id).await?;
            self.drive(&owner, id).await
        };
        if let Err(detail) = settled.await {
            tracing::warn!(channel_id = channel.get(), %detail, "unanswered stop settlement held");
        }
    }

    async fn settle_current(
        &self,
        channel: ChannelId,
        token: &Arc<super::CancelToken>,
        run: Run,
    ) -> bool {
        let provider = self.shared.provider.as_str();
        if let Some(owners) = self.shared.restart.native_channel_owners.get()
            && let Some(mailbox) = self.shared.mailbox_peek(channel)
            && let Ok(Some(owner)) = owners.existing(channel.get()).await
            && let Some((id, _)) = idle_attempt(&owner, provider, &mailbox, token).await
        {
            self.settle_terminal(&owner, &id, run).await;
            return matches!(mailbox.has_active_turn().await, Ok(false));
        }
        false
    }

    pub async fn finish_termination(
        &self,
        owner: &ChannelOwner,
        id: &AttemptId,
    ) -> Result<bool, String> {
        self.resolve_ended(owner, id, |store| {
            (store.settlement().native_control_result(id) == Some(NativeControlResult::Ended))
                .then_some(Cancellation::Ended)
        })
        .await?;
        self.drive(owner, id).await
    }

    async fn resolve_ended(
        &self,
        owner: &ChannelOwner,
        id: &AttemptId,
        cancellation: impl FnOnce(&ChannelStore) -> Option<Cancellation>,
    ) -> Result<(), String> {
        self.settle_final_answer(owner, id).await;
        let mut store = owner.lock().await;
        let input = store
            .settlement()
            .attempt(id)
            .ok_or("ended input missing")?;
        if !input.phase.unresolved() {
            return Ok(());
        }
        let Some(reason) = cancellation(&store) else {
            return Ok(());
        };
        if store.native_ticket(id).is_none() {
            return Err("native control ticket missing".into());
        }
        settle_unreceived(&mut store, id, Some(reason)).await
    }

    async fn settle_final_answer(&self, owner: &ChannelOwner, id: &AttemptId) {
        self.settle_terminal(owner, id, Run::Ended).await;
    }

    pub async fn settle_if_answered(&self, owner: &ChannelOwner, id: &AttemptId) {
        self.settle_terminal(owner, id, Run::Live).await;
    }

    async fn settle_terminal(&self, owner: &ChannelOwner, id: &AttemptId, run: Run) {
        let (ticket, seq) = {
            let store = owner.lock().await;
            let bound = store
                .settlement()
                .attempt(id)
                .filter(|it| it.phase.unresolved());
            let seq = bound.and_then(|it| it.phase.source()).map(|it| it.ordinal);
            (store.native_ticket(id), seq)
        };
        let (Some(ticket), Some(seq)) = (ticket, seq) else {
            return;
        };
        let channel_id = ticket.channel_id;
        if let Some(port) = logged_port(self.shared.clone(), channel_id)
            && let Err(detail) = port.settle_terminal(owner, id, ticket, seq, run).await
        {
            tracing::debug!(channel_id, %detail, "ended input has no answer");
        }
    }
}

fn awaits_idle(state: &ChannelSettlement, id: &AttemptId, phase: &AttemptPhase) -> bool {
    matches!(phase, AttemptPhase::Barriered { .. })
        || matches!(phase, AttemptPhase::Keyed { .. })
            && phase.source().is_some()
            && state.native_control_result(id) == Some(NativeControlResult::InterruptAccepted)
}

pub async fn cancel_captured(owner: &ChannelOwner, id: &AttemptId) -> Result<(), String> {
    if owner.lock().await.native_ticket(id).is_none() {
        return Err("native control ticket missing".into());
    }
    owner.cancel_owned(id).await
}

fn store_error(error: StoreError) -> String {
    format!("{error:?}")
}

fn registered(owner: &ChannelStore, observed: &Observation) -> Vec<Registration> {
    let registrations = owner.native_evidence_registrations();
    let known = registrations.iter().cloned();
    known
        .map(|registration| with_devices(registration, &observed.devices))
        .filter(|registration| {
            registration.ticket.source.is_none() || registration.matches(&observed.binding)
        })
        .collect()
}

impl Port {
    async fn settle_terminal(
        &self,
        owner: &ChannelOwner,
        id: &AttemptId,
        ticket: Ticket,
        seq: u64,
        run: Run,
    ) -> Result<(), String> {
        use crate::services::tui_input::human_frame::history::v2::native::Disposition::{
            Cancelled, Executed, Failed,
        };
        let live = matches!(run, Run::Idle | Run::Stop).then_some(id);
        let (asked, generation) = (ticket.clone(), self.shared.restart.current_generation);
        let read = tokio::task::spawn_blocking(move || ended_rows(&asked, seq, generation));
        let (rows, mut seen, origin) = (read.await.map_err(|error| error.to_string())?)
            .ok_or("ended transcript unavailable")?;
        for round in 0.. {
            let registrations = registered(&*owner.lock().await, &seen);
            seen.registrations_fingerprint = registrations_fingerprint(&registrations)?;
            seen.receipts = rows.receipts(&registrations);
            if seen.receipts.is_empty() || round > registrations.len() {
                seen.evidence = match run {
                    Run::Idle | Run::Stop | Run::Live => {
                        rows.analyze_for_settlement(&registrations, None)?
                    }
                    Run::Ended => rows.analyze_ended(&registrations)?,
                }
                .evidence;
                break;
            }
            let recorded = self.record_receipt(seen.clone(), seen.clone(), origin.clone());
            if recorded.await? == ReceiptReply::Contested {
                return Err("ended receipt contested".into());
            }
        }
        let position = |found: &dyn Fn(&Evidence) -> bool| seen.evidence.iter().position(found);
        let Some(own) = position(&|it| {
            it.ticket == ticket
                && (it.disposition == Executed
                    || live.is_some() && matches!(it.disposition, Cancelled | Failed))
        }) else {
            if let Some(id) = live
                && let Some(idle) = rows.idle_proof()
            {
                let idle = match idle {
                    Idle::Codex { .. } => IdleProof::Observed(idle),
                    Idle::Source if run == Run::Stop => {
                        let start = ticket
                            .source
                            .as_ref()
                            .and_then(|source| rows.claude_stop_start(source.offset))
                            .ok_or("ended input has no unique Claude turn")?;
                        IdleProof::ClaudeStop(start)
                    }
                    Idle::Source => return Err("ended input was not answered".into()),
                };
                let proofs = Default::default();
                self.record_barriers(seen.clone(), seen, proofs, Some(idle), origin, live)
                    .await?;
                let ports = self.shared.native_effects();
                return ports.drive(owner, id).await.map(drop);
            }
            return Err("ended input was not answered".into());
        };
        let asked = &seen.evidence[own];
        let lead = position(&|it| {
            it.run == asked.run
                && it.disposition == asked.disposition
                && it.ticket.owning_episode.is_some()
        });
        self.publish(seen.clone(), seen, lead.unwrap_or(own), origin)
            .await
            .map(drop)
    }

    async fn owner(&self) -> Result<Owner, String> {
        self.shared
            .restart
            .native_channel_owners
            .get()
            .ok_or("native channel owner not active")?
            .channel(self.channel)
            .await
    }

    fn check(
        &self,
        owner: &ChannelStore,
        observed: &Observation,
        current: &Observation,
        origin: &NoticeOrigin,
    ) -> Result<Vec<u64>, String> {
        let ordinals = check_origin(
            self.bindings.as_ref(),
            &self.shared.provider,
            self.channel,
            origin,
        )?;
        if observed != current
            || observed.binding.channel_id != self.channel
            || observed.binding.source != origin.record.source
            || observed.binding_seq != origin.binding_seq
            || observed.generation != self.shared.restart.current_generation
            || observed.through != origin.record.end
        {
            return Err("native observation superseded".into());
        }
        if registrations_fingerprint(&registered(owner, observed))?
            != observed.registrations_fingerprint
        {
            return Err("native registrations superseded".into());
        }
        Ok(ordinals)
    }

    async fn snapshot_at(
        &self,
        origin: NoticeOrigin,
        known: Option<&[u64]>,
    ) -> Result<Option<Snapshot>, String> {
        check_origin(
            self.bindings.as_ref(),
            &self.shared.provider,
            self.channel,
            &origin,
        )?;
        let owner = self.owner().await?;
        let owner = owner.lock().await;
        let state = owner.settlement();
        if known == Some(&[state.revision()]) {
            return Ok(None);
        }
        Ok(Some(Snapshot {
            generation: self.shared.restart.current_generation,
            registrations: owner.native_evidence_registrations(),
            registry_revisions: vec![state.revision()],
            has_open_barrier: state.attempts().any(|(id, input)| {
                awaits_idle(state, id, &input.phase)
                    || self.shared.provider == ProviderKind::Codex
                        && matches!(input.phase, AttemptPhase::Keyed { .. })
                        && input
                            .attribution
                            .as_ref()
                            .is_some_and(|a| a.owning_episode.is_some())
            }),
        }))
    }

    async fn record_receipt(
        &self,
        observed: Observation,
        current: Observation,
        origin: NoticeOrigin,
    ) -> Result<ReceiptReply, String> {
        let owner = self.owner().await?;
        let mut owner = owner.lock().await;
        let ordinals = self.check(&owner, &observed, &current, &origin)?;
        let evidence = current
            .receipts
            .first()
            .ok_or("native receipt offer missing")?;
        let (namespace, ticket) = evidence.identity();
        let id = attempt(namespace, ticket)?;
        let source = ticket
            .source
            .as_ref()
            .ok_or("native receipt source missing")?;
        check_target(&source.target, &origin)?;
        let bound = owner
            .settlement()
            .attempt(&id)
            .and_then(|a| a.phase.source())
            .ok_or("native source unbound")?;
        if !ticket.matches_binding(&observed.binding, &observed.devices)
            || !ordinals.contains(&bound.ordinal)
        {
            return Err("native receipt source differs".into());
        }
        let (kind, row, (start, end), hash) = evidence.record();
        let kind = match kind {
            "user" => ReceiptKind::User,
            "command" => ReceiptKind::Command,
            _ => return Err("not a native membership receipt".into()),
        };
        let receipt = Receipt {
            source: bound.source.clone(),
            generation: bound.generation,
            kind,
            row: start,
            end,
        };
        match owner
            .record_exact_receipt(&id, ticket, receipt, row, hash, current.through)
            .await
        {
            Ok(_) => {}
            Err(StoreError::Refused(Refusal::Contested(_))) => {
                return Ok(ReceiptReply::Contested);
            }
            Err(error) => return Err(store_error(error)),
        }
        let messages: Vec<_> = owner
            .settlement()
            .attempt(&id)
            .and_then(|entry| entry.attribution.as_ref())
            .into_iter()
            .flat_map(|attr| attr.originals())
            .filter(|&m| {
                is_discord_message(m)
                    || crate::domain::human_input::is_synthetic_headless_message_id_raw(m)
            })
            .collect();
        drop(owner);
        if kind == ReceiptKind::User
            && let Some(pool) = &self.shared.pg_pool
        {
            let from_episode = ticket
                .owning_episode
                .as_ref()
                .and_then(|e| e.extra.get("execution"))
                .and_then(|e| e.get("input_origin_ids").cloned());
            let origins: Vec<_> = ticket
                .extra
                .get("input_origin_ids")
                .into_iter()
                .chain(from_episode)
                .filter_map(|ids| serde_json::from_value::<Vec<String>>(ids).ok())
                .flatten()
                .collect();
            crate::services::agents::delegation::observe_request_stage(
                pool,
                &origins,
                self.channel,
                crate::services::agents::delegation::RequestStage::Received,
            )
            .await;
            crate::db::agents::visible(
                pool,
                self.channel,
                self.shared.provider.as_str(),
                &messages,
                None,
            )
            .await
            .map_err(|e| e.to_string())?;
        }
        for message in messages
            .into_iter()
            .filter(|&m| evidence.joined && is_discord_message(m))
        {
            self.shared
                .turn_view_reconciler
                .confirm_joined(&self.shared, self.channel, message)
                .await;
        }
        Ok(ReceiptReply::Recorded)
    }

    async fn publish(
        &self,
        observed: Observation,
        current: Observation,
        index: usize,
        origin: NoticeOrigin,
    ) -> Result<bool, String> {
        let owner = self.owner().await?;
        let evidence = observed
            .evidence
            .get(index)
            .ok_or("native result missing")?;
        let id = attempt(&evidence.namespace, &evidence.ticket)?;
        let source = evidence
            .ticket
            .source
            .as_ref()
            .ok_or("native result source missing")?;
        check_target(&source.target, &origin)?;
        let proof = source_evidence(&observed, &current, index, &source.target)?;
        let mut returns = BTreeMap::new();
        let mut joined = Vec::new();
        use crate::services::tui_input::human_frame::history::v2::native::Disposition::Cancelled;
        let ran = proof.disposition.ran();
        if proof.run.is_some() && (ran || proof.disposition == Cancelled) {
            for (position, other) in observed.evidence.iter().enumerate() {
                if position == index
                    || other.namespace != proof.namespace
                    || other.run != proof.run
                    || other
                        .ticket
                        .source
                        .as_ref()
                        .is_none_or(|s| s.target != source.target)
                {
                    continue;
                }
                let peer = attempt(&other.namespace, &other.ticket)?;
                if other.stopped_before_generation && proof.ticket.owning_episode.is_some() {
                    source_evidence(&observed, &current, position, &source.target)?;
                    returns.insert(other.membership_range, peer.clone());
                }
                if other.closer_range != proof.closer_range
                    || other.disposition != proof.disposition
                {
                    continue;
                }
                if other.ticket.owning_episode.is_some() {
                    if proof.ticket.owning_episode.is_some() {
                        return Err("ambiguous native run owner".into());
                    }
                    if owner
                        .lock()
                        .await
                        .settlement()
                        .attempt(&peer)
                        .is_some_and(|entry| matches!(entry.phase, AttemptPhase::Receipted { .. }))
                    {
                        return Err("native run membership not committed".into());
                    }
                } else if proof
                    .ticket
                    .owning_episode
                    .as_ref()
                    .is_some_and(|episode| episode.extra.contains_key("execution"))
                {
                    let verified = source_evidence(&observed, &current, position, &source.target)?;
                    joined.push((peer, verified));
                }
            }
        }
        let transcript_version = if let Some(episode) = proof.ticket.owning_episode.as_ref() {
            let pool = self
                .shared
                .pg_pool
                .as_ref()
                .ok_or("native completion storage unavailable")?;
            let id = crate::db::turns::discord_turn_id(self.channel, episode.user_message_id);
            let revision = crate::db::session_transcripts::capture_native_transcript_revision(
                pool,
                &id,
                &self.channel.to_string(),
            )
            .await
            .map_err(|error| error.to_string())?;
            Some(revision)
        } else {
            None
        };
        let captured = {
            let mut state = owner.lock().await;
            let ordinals = self.check(&state, &observed, &current, &origin)?;
            if state.native_ticket(&id).as_ref() != Some(&proof.ticket) {
                return Err("native result original changed".into());
            }
            let bound = state
                .settlement()
                .attempt(&id)
                .and_then(|a| a.phase.source())
                .ok_or("native source unbound")?;
            if !ordinals.contains(&bound.ordinal) {
                return Err("native result source moved".into());
            }
            if let Some(episode) = &proof.ticket.owning_episode
                && !returns.is_empty()
                && state.settlement().native_stop_requested(&id)
            {
                let channel = ChannelId::new(self.channel);
                let mailbox = self.shared.mailbox(channel);
                let mut messages = Vec::new();
                for peer in returns.into_values().rev() {
                    if let Some((attr, false)) = state.restart_group(&peer, &origin.execution_nonce)
                    {
                        messages.extend(attr.originals());
                        state
                            .return_ended(&mailbox, peer, Some(episode.user_message_id))
                            .await
                            .map_err(store_error)?;
                    }
                }
                if !messages.is_empty() {
                    drop(state);
                    self.shared.mark_returned(channel, messages).await;
                    return Ok(false);
                }
            }
            state
                .advance_source(&id, &proof.ticket, current.through.max(proof.range.1))
                .await
                .map_err(store_error)?;
            state
                .settlement()
                .attempt(&id)
                .cloned()
                .ok_or("native effect attempt missing")?
        };
        let (command, mut capture, captured) = tokio::task::spawn_blocking({
            let id = id.clone();
            move || {
                let (command, capture) =
                    capture_evidence(&captured, &id, &proof, transcript_version, true)?;
                Ok::<_, String>((command, capture, captured))
            }
        })
        .await
        .map_err(|error| error.to_string())??;
        super::native_effects::pin_classifier_view(&self.shared, &mut capture).await?;
        let mut peers = Vec::new();
        let consumed;
        {
            let mut state = owner.lock().await;
            self.check(&state, &observed, &current, &origin)?;
            if state.settlement().attempt(&id) != Some(&captured) {
                return Err("native effect attempt changed during capture".into());
            }
            use crate::db::{decisions::event_of_origin, turns::discord_turn_id};
            use crate::services::chat::receipt_settle::delivery_origins;
            let decision = capture
                .origins
                .iter()
                .any(|id| event_of_origin(id).is_some());
            for (peer, evidence) in joined {
                let through = current.through.max(evidence.range.1);
                state
                    .advance_source(&peer, &evidence.ticket, through)
                    .await
                    .map_err(store_error)?;
                let entry = state
                    .settlement()
                    .attempt(&peer)
                    .ok_or("native joined attempt missing")?;
                let (peer_command, peer_capture) =
                    capture_evidence(entry, &peer, &evidence, None, false)?;
                if let Some(ids) = evidence.ticket.extra.get("input_origin_ids") {
                    capture.origins.extend(
                        serde_json::from_value::<Vec<String>>(ids)
                            .map_err(|error| error.to_string())?,
                    );
                }
                if !ran || capture.reason != EffectReason::Outcome {
                    continue;
                }
                peers.push((peer.clone(), peer_command, peer_capture));
                let attr = entry
                    .attribution
                    .as_ref()
                    .ok_or("native joined attribution missing")?;
                capture.origins.extend(delivery_origins(self.channel, attr));
                let message = attr.key.identity.primary;
                if decision && !crate::domain::human_input::is_discord_key(message) {
                    capture.origins.push(discord_turn_id(self.channel, message));
                }
                capture.joined.push(peer);
            }
            consumed = capture.joined.clone();
            state
                .publish_run(id.clone(), command, capture, peers)
                .await
                .map_err(store_error)?;
        }
        let ports = self.shared.native_effects();
        let done = ports.drive(&owner, &id).await?;
        for peer in consumed {
            ports.drive(&owner, &peer).await?;
        }
        Ok(done)
    }

    async fn record_barriers(
        &self,
        observed: Observation,
        current: Observation,
        proofs: (Vec<ObservedBarrier>, Vec<ObservedBarrier>),
        idle: Option<IdleProof>,
        origin: NoticeOrigin,
        live: Option<&AttemptId>,
    ) -> Result<(), String> {
        let owner = self.owner().await?;
        let observed_idle = idle.is_some();
        let mailbox = self.shared.mailbox_peek(ChannelId::new(self.channel));
        let hash = &self.shared.token_hash;
        let ended = ended_hosted(&owner, mailbox, hash, &origin, &current, idle).await;
        let mut state = owner.lock().await;
        let ordinals = self.check(&state, &observed, &current, &origin)?;
        if proofs.0 != proofs.1 {
            return Err("native barrier observation superseded".into());
        }
        for proof in proofs.0 {
            let id = attempt(&proof.namespace, &proof.ticket)?;
            let source = proof
                .ticket
                .source
                .as_ref()
                .ok_or("native barrier source missing")?;
            check_target(&source.target, &origin)?;
            let bound = state
                .settlement()
                .attempt(&id)
                .and_then(|a| a.phase.source())
                .ok_or("native source unbound")?;
            if !ordinals.contains(&bound.ordinal)
                || proof.through != observed.through
                || proof.registrations_fingerprint != observed.registrations_fingerprint
            {
                return Err("native barrier source moved".into());
            }
            state
                .commit_observed_barrier(&id, &proof.ticket.clone(), Barrier::foreign(proof)?)
                .await
                .map_err(store_error)?;
        }
        if !observed_idle {
            return Ok(());
        }
        use crate::services::tui_o::writer::binding::BindingRecord::Bound;
        let events = self.bindings.binding_events_since(self.channel, 0)?;
        let last = events.iter().rfind(|e| matches!(e.record, Bound { .. }));
        if last.map(|e| e.seq) != Some(origin.binding_seq) {
            return Err("native idle binding superseded".into());
        }
        let ledger = state.settlement();
        let ids: Vec<_> = ledger
            .attempts()
            .filter_map(|(id, a)| {
                let source = a.phase.source()?;
                let keyed = matches!(a.phase, AttemptPhase::Keyed { .. });
                let confirmed = keyed && ended.as_ref() == Some(id);
                (ordinals.contains(&source.ordinal)
                    && live.is_none_or(|asked| asked == id && confirmed)
                    && (confirmed || awaits_idle(ledger, id, &a.phase))
                    && (!keyed || current.through > source.range[0] && current.receipts.is_empty()))
                .then(|| (id.clone(), keyed))
            })
            .collect();
        for (id, keyed) in ids {
            settle_unreceived(&mut state, &id, keyed.then_some(Cancellation::Ended)).await?;
        }
        Ok(())
    }

    async fn progress(&self) {
        let Ok(owner) = self.owner().await else {
            return;
        };
        if owner.lock().await.resume_publication().await.is_err() {
            return;
        }
        if owner.lock().await.has_pending_reactions()
            && owner.reactions.try_lock().is_ok()
            && let Ok(retry) = self.mark_retry.clone().try_lock_owned()
        {
            let (shared, owner) = (self.shared.clone(), owner.clone());
            tokio::spawn(async move {
                drain_reactions(&shared, &owner).await;
                let owed = owner.lock().await.has_pending_reactions();
                drop((shared, owner));
                if owed {
                    tokio::time::sleep(TICKETLESS_RETRY).await;
                }
                drop(retry);
            });
        }
        if let Some(owners) = self.shared.restart.native_channel_owners.get()
            && let Err(detail) = owners.recover_source_grants(self.channel, &owner).await
        {
            tracing::debug!(channel_id = self.channel, %detail, "native source grant pending");
        }
        let deferred = match recover_ended(
            &self.shared,
            ChannelId::new(self.channel),
            &owner,
            None,
            None,
        )
        .await
        {
            Ok(Some(deferred)) => deferred,
            Ok(None) => {
                self.bind_clearing_turn(&owner).await;
                self.shared.resume_clear(ChannelId::new(self.channel)).await;
                return;
            }
            Err(detail) => {
                tracing::warn!(channel_id = self.channel, %detail, "native execution recovery pending");
                return;
            }
        };
        self.observe_exit(&owner).await;
        self.drive_pending(&owner, &deferred).await;
    }

    async fn drive_pending(&self, owner: &ChannelOwner, deferred: &HashSet<AttemptId>) {
        let (unbound, mut effects, terminated) = {
            let mut handle = owner.lock().await;
            let state = handle.settlement();
            let answered = state
                .attempts()
                .filter_map(|(_, input)| {
                    let AttemptPhase::Retired { disposition, .. } = input.phase else {
                        return None;
                    };
                    let id = input.ticket.input;
                    (disposition == Disposition::Executed && is_discord_message(id)).then_some(id)
                })
                .max()
                .unwrap_or_default();
            let (mut unbound, mut effects, mut cancel) = (Vec::new(), Vec::new(), Vec::new());
            let mut terminated = Vec::new();
            for (id, input) in state.attempts().filter(|(id, _)| !deferred.contains(*id)) {
                let phase = &input.phase;
                let keyed = matches!(phase, AttemptPhase::Keyed { .. });
                let message = input.ticket.input;
                let superseded = message < answered && is_discord_message(message);
                let ended = state.native_control_result(id) == Some(NativeControlResult::Ended);
                if phase.unresolved() && (ended || superseded && keyed) {
                    if handle.native_ticket(id).is_none() {
                        continue;
                    }
                    if ended {
                        terminated.push(id.clone());
                    } else {
                        cancel.push(id.clone());
                    }
                } else if keyed && let Some(ticket) = handle.native_ticket(id) {
                    unbound.push((id.clone(), ticket));
                } else if phase.outcome().is_some() {
                    let cancelled = matches!(phase.control(), Some(Control::Cancelled { .. }));
                    effects.push((id.clone(), (ended || superseded) && cancelled));
                }
            }
            for id in cancel {
                if let Err(detail) =
                    settle_unreceived(&mut handle, &id, Some(Cancellation::Ended)).await
                {
                    tracing::debug!(channel_id = self.channel, %detail, "native superseded input pending");
                } else {
                    effects.push((id, true));
                }
            }
            (unbound, effects, terminated)
        };
        let ports = self.shared.native_effects();
        for id in terminated {
            if let Err(detail) = ports.finish_termination(owner, &id).await {
                tracing::debug!(channel_id = self.channel, %detail, "native termination recovery pending");
            }
        }
        for (id, ticket) in unbound {
            self.bind_pending(&id, &ticket).await;
            match self.missing_input(owner, &id, &ticket).await {
                Ok(true) => effects.push((id, false)),
                Ok(false) => {}
                Err(detail) => {
                    tracing::debug!(channel_id = self.channel, %detail, "input confirmation pending")
                }
            }
        }
        for (id, ended) in effects {
            if let Err(detail) = ports.drive_execution(owner, &id, ended).await {
                tracing::debug!(channel_id = self.channel, %detail, "native effect pending");
            }
        }
    }

    async fn missing_input(
        &self,
        owner: &ChannelOwner,
        id: &AttemptId,
        ticket: &Ticket,
    ) -> Result<bool, String> {
        use crate::services::tui_o::writer::binding::BindingRecord;
        let (Some(episode), Some(source)) = (&ticket.owning_episode, &ticket.source) else {
            return Ok(false);
        };
        if episode.generation != self.shared.restart.current_generation
            || !is_discord_message(episode.user_message_id)
            || !self.shared.provider.supports_tui_hosting()
        {
            return Ok(false);
        }
        let Some(mailbox) = self.shared.mailbox_peek(ChannelId::new(self.channel)) else {
            return Ok(false);
        };
        let nonce = id.key.clone();
        let now = crate::services::chat::queue::input_owner::drive::wall_ms(self.channel);
        let due = mailbox
            .v2_request(move |slot| {
                Ok(slot.as_ref().is_some_and(|queue| {
                    queue.snapshot.retained_inputs.iter().any(|held| {
                        held.untold_native().as_ref() == Some(&nonce)
                            && !held.input.original.author_is_bot
                            && held
                                .input
                                .confirmation_deadline_ms
                                .is_some_and(|at| now >= at)
                    })
                }))
            })
            .await?;
        if !due {
            return Ok(false);
        }
        let Some(token) = mailbox.cancel_token().await.ok().flatten() else {
            return Ok(false);
        };
        if idle_attempt(owner, self.shared.provider.as_str(), &mailbox, &token)
            .await
            .is_none_or(|(current, live)| &current != id || &live != ticket)
        {
            return Ok(false);
        }
        let events = self.bindings.binding_events_since(self.channel, 0)?;
        let Some(bound) = events
            .iter()
            .rfind(|e| matches!(e.record, BindingRecord::Bound { .. }))
        else {
            return Ok(false);
        };
        if ticket.key.execution_nonce() != Some(bound.execution_nonce.as_str())
            || ticket.key.owner() != Some(bound.tmux_session.as_str())
            || bound.resolved_source(&events)?.map(|(s, _)| s) != Some(&source_id(source))
        {
            return Ok(false);
        }
        let mut store = owner.lock().await;
        let Some(attr) = store.unreceived_keyed(id).filter(|a| a.can_offer_resend()) else {
            return Ok(false);
        };
        if store.settlement().native_control_result(id).is_some()
            || store.native_ticket(id).as_ref() != Some(ticket)
        {
            return Ok(false);
        }
        let hash = attr.frame_class_hash.clone();
        let source = source.clone();
        if store
            .effect_io(move || input_seen(Some(source), &hash, false))
            .await
            .ok()
            != Some(Some(false))
        {
            return Ok(false);
        }
        settle_unreceived(&mut store, id, Some(Cancellation::Unconfirmed)).await?;
        Ok(true)
    }

    async fn observe_exit(&self, owner: &Owner) {
        let Ok(mut seen) = self.provider_row.clone().try_lock_owned() else {
            return;
        };
        let (active, revision) = {
            let state = owner.lock().await;
            let active = active_hosted(&state, self.shared.provider.as_str(), true, true);
            (active, state.settlement().revision())
        };
        if active.is_empty() {
            return;
        }
        let channel = ChannelId::new(self.channel);
        if seen.as_ref().is_none_or(|(at, _)| *at != revision) {
            let Some(pool) = self.shared.pg_pool.as_ref() else {
                return;
            };
            *seen = Some((revision, canonical_host(&self.shared, pool, channel).await));
        }
        let record = match seen.as_ref().map(|(_, host)| host) {
            Some(HostedLookup::Found(row)) => match &row.record {
                HostedRecord::Known(record) => Some(record),
                HostedRecord::Legacy => return,
                HostedRecord::Unknown(_) => None,
            },
            _ => None,
        };
        let state = record.map(|record| record.state);
        let unread = state.is_none();
        let ended: Vec<_> = if let Some(record) = record {
            let gone = record.external().is_none()
                && record.state != HostedState::Pending
                && ended_as(record).await.is_ok();
            let exited = |ticket: &Ticket| {
                let nonce = ticket.key.execution_nonce();
                nonce.is_some_and(|nonce| gone || nonce != record.execution_nonce)
            };
            let tickets = active.into_iter().map(|(_, ticket)| ticket);
            tickets.filter(exited).collect()
        } else {
            Vec::new()
        };
        if ended.is_empty() && !unread && !launching(state, true) {
            return;
        }
        let (shared, owner) = (self.shared.clone(), owner.clone());
        tokio::spawn(async move {
            let launching = launching(state, ended.is_empty());
            let checked = if ended.is_empty() {
                Err("native execution row unread".into())
            } else {
                let sources: Vec<_> = ended.into_iter().filter_map(|t| t.source).collect();
                let Ok((_, turn)) = no_debt(channel.get(), &sources).await else {
                    return;
                };
                let observed = seen.as_ref().map(|row| (row, turn.as_ref()));
                recover_ended(&shared, channel, &owner, None, observed).await
            };
            match checked {
                Ok(None) => return,
                Ok(Some(_)) => {}
                Err(detail) => {
                    if launching {
                        tracing::debug!(channel_id = channel.get(), %detail, "native execution launch pending");
                    } else {
                        tracing::warn!(channel_id = channel.get(), %detail, "native execution recovery pending");
                    }
                    *seen = None;
                }
            }
            drop((shared, owner));
            tokio::time::sleep(TICKETLESS_RETRY).await;
        });
    }

    async fn bind_clearing_turn(&self, owner: &ChannelOwner) {
        let Ok(_driver) = owner.clear_driver.try_lock() else {
            return;
        };
        let state = owner.lock().await;
        let settlement = state.settlement();
        let Some(clear) = settlement.clear_fence() else {
            return;
        };
        let fence = clear.fence();
        if !fence.cancel_after_host() || clear.host_result().is_some() {
            return;
        }
        if let Some(episode) = &fence.episode
            && settlement
                .attempt(&episode.attempt)
                .is_some_and(|input| matches!(input.phase, AttemptPhase::Keyed { .. }))
            && let Some(ticket) = state.native_ticket(&episode.attempt)
        {
            let id = episode.attempt.clone();
            drop(state);
            self.bind_pending(&id, &ticket).await;
        }
    }

    async fn bind_pending(&self, id: &AttemptId, ticket: &Ticket) {
        if let Err(detail) =
            bind_channel_pending(&self.shared, self.bindings.as_ref(), id, ticket, false).await
        {
            if ticket.key.primary().is_some_and(is_discord_message) {
                receipt_note::held(self.channel, (Some(ticket), 0), "source_binding", &detail);
            } else {
                tracing::debug!(channel_id = self.channel, %detail, "native source binding pending");
            }
        }
    }
}

impl EvidencePort for Port {
    fn running(&self, observed: &Observation) {
        super::live_turn::observed(&self.shared, self.channel, observed);
    }

    fn work_stamp(&self) -> std::task::Poll<Option<u64>> {
        use std::task::Poll;
        let Some(owner) = self
            .shared
            .restart
            .native_channel_owners
            .get()
            .and_then(|owners| owners.opened(self.channel))
        else {
            return Poll::Ready(None);
        };
        match owner.try_lock() {
            Ok(store) => Poll::Ready(Some(store.settlement().revision())),
            Err(_) => Poll::Pending,
        }
    }

    fn retry_pending(&self) -> bool {
        self.shared
            .restart
            .native_channel_owners
            .get()
            .and_then(|owners| owners.opened(self.channel))
            .is_none_or(|owner| {
                owner.try_lock().map_or(true, |store| {
                    store.settlement().native_retry_pending()
                        || (store.has_pending_reactions() && self.mark_retry.try_lock().is_ok())
                })
            })
    }

    fn notice_owner(
        &self,
        origin: &NoticeOrigin,
        prompt: &str,
        input_uuid: &str,
        command_uuid: Option<&str>,
    ) -> Result<NoticeOwner, String> {
        use crate::services::tui_input::human_frame::history;
        let prompt = history::transcript_frame(self.shared.provider.as_str(), prompt);
        let hashes = history::v2::native::frame_hashes(&prompt);
        let exact = history::receipt_hashes(&prompt, |s| s);
        let registrations =
            match self.current_notice_registrations(origin, input_uuid, command_uuid) {
                Ok(registrations) => registrations,
                Err(state) => return Ok(state),
            };
        let mut pending = false;
        for registration in registrations {
            let same_frame = exact.contains(&registration.exact_frame_hash);
            if let Some(source) = &registration.ticket.source {
                if origin.record.start < source.offset {
                    continue;
                }
                if registration
                    .receipts
                    .iter()
                    .any(|row| row == input_uuid || command_uuid == Some(row.as_str()))
                    || (registration.absorbed_membership
                        == Some((origin.record.start, origin.record.end))
                        && same_frame)
                {
                    return Ok(NoticeOwner::Injected);
                }
            }
            pending |= (registration.candidate || registration.barrier.is_some())
                && (same_frame || hashes.iter().any(|hash| hash == &registration.frame_hash));
        }
        Ok(if pending {
            NoticeOwner::Pending
        } else {
            NoticeOwner::Unowned
        })
    }

    fn snapshot(&self, origin: NoticeOrigin) -> Reply<'_, Result<Snapshot, String>> {
        Box::pin(async move {
            self.snapshot_at(origin, None)
                .await?
                .ok_or("native snapshot missing".into())
        })
    }

    fn snapshot_since<'a>(
        &'a self,
        origin: NoticeOrigin,
        known: Option<&'a [u64]>,
    ) -> Reply<'a, Result<Option<Snapshot>, String>> {
        Box::pin(self.snapshot_at(origin, known))
    }

    fn offer(
        &self,
        observed: Observation,
        current: Observation,
        index: usize,
        origin: NoticeOrigin,
    ) -> Reply<'_, Result<bool, String>> {
        Box::pin(self.publish(observed, current, index, origin))
    }

    fn receipt(
        &self,
        observed: Observation,
        current: Observation,
        origin: NoticeOrigin,
    ) -> Reply<'_, Result<ReceiptReply, String>> {
        Box::pin(self.record_receipt(observed, current, origin))
    }

    fn abstain(
        &self,
        observed: Observation,
        current: Observation,
        proofs: (Vec<ObservedBarrier>, Vec<ObservedBarrier>),
        idle: Option<Idle>,
        origin: NoticeOrigin,
    ) -> Reply<'_, Result<(), String>> {
        Box::pin(self.record_barriers(
            observed,
            current,
            proofs,
            idle.map(IdleProof::Observed),
            origin,
            None,
        ))
    }

    fn terminal(
        &self,
        observed: Observation,
        reg: Registration,
        tail: Tail,
        origin: NoticeOrigin,
    ) -> Reply<'_, Terminal> {
        Box::pin(async move {
            let owner = self.owner().await?;
            let id = attempt(&reg.namespace, &reg.ticket)?;
            let state = owner.lock().await;
            let ordinals = self.check(&state, &observed, &observed, &origin)?;
            let source = reg
                .ticket
                .source
                .as_ref()
                .ok_or("native terminal source missing")?;
            check_target(&source.target, &origin)?;
            if observed.through != tail.through
                || !reg.matches(&observed.binding)
                || state.native_ticket(&id).as_ref() != Some(&reg.ticket)
                || !state.settlement().attempt(&id).is_some_and(|a| {
                    a.phase.unresolved()
                        && a.phase.may_have_sent()
                        && a.phase
                            .source()
                            .is_some_and(|s| ordinals.contains(&s.ordinal))
                })
            {
                return Err("native terminal ticket changed".into());
            }
            drop(state);
            exact_tail(
                &self.shared,
                &observed,
                source,
                tail,
                origin.execution_nonce,
            )
            .await
        })
    }

    fn save_ticketless(
        &self,
        origin: &NoticeOrigin,
        mut runs: Vec<crate::domain::human_input::native_source::TranscriptRange>,
        saved: &Arc<tokio::sync::Mutex<u64>>,
    ) -> bool {
        let Some(pool) = self.shared.pg_pool.clone() else {
            return true;
        };
        let Ok(mut through) = saved.clone().try_lock_owned() else {
            return false;
        };
        runs.retain(|run| run.end > *through);
        if runs.is_empty() {
            return true;
        }
        let (shared, channel, origin) = (self.shared.clone(), self.channel, origin.clone());
        tokio::spawn(async move {
            for run in runs {
                let end = run.end;
                let saved = persist_ticketless(&shared, &pool, channel, &origin, run).await;
                if let Err(error) = saved {
                    tracing::warn!(channel_id = channel, %error, "ticketless run transcript pending");
                    tokio::time::sleep(TICKETLESS_RETRY).await;
                    return;
                }
                *through = end;
            }
        });
        false
    }

    fn retry(&self) -> Reply<'_, ()> {
        Box::pin(self.progress())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_launch_defers_only_the_missing_end_warning() {
        for (state, no_ended, expected) in [
            (Some(HostedState::Pending), true, true),
            (Some(HostedState::Pending), false, false),
            (None, true, false),
            (Some(HostedState::Bound), true, false),
            (Some(HostedState::Retired), true, false),
        ] {
            assert_eq!(launching(state, no_ended), expected);
        }
    }
}
