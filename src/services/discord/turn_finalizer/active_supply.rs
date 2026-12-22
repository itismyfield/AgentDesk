use super::native_effects::{NativeEffectPorts, capture_evidence, drain_reactions};
use super::terminal_handler::{
    native_row_matches,
    native_supply::{
        check_origin, check_target,
        native_terminal::exact_tail,
        source_binding::{bind_channel_pending, channel_attempt as attempt},
        source_evidence,
    },
};
use super::{Arc, ChannelId, SharedData, TurnKey};
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, HostedRecord, HostedState, load_hosted_execution_pg,
};
use crate::domain::human_input::native_source::Ticket;
use crate::domain::provider::ProviderKind;
use crate::services::discord::inflight::{self, InflightTurnState};
use crate::services::discord::native_owners::ChannelOwner;
use crate::services::tui_o::writer::{
    actor::native_input::{
        EvidencePort, NativePort, NoticeOwner, SafetyEpoch, SafetyObservation, Snapshot, Terminal,
    },
    binding::BindingEvents,
    input_facts::native::terminal::Tail,
    input_facts::native::{
        Barrier as ObservedBarrier, Observation, Registration, registrations_fingerprint,
        with_devices,
    },
    input_notices::NoticeOrigin,
};
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, AttemptPhase, Barrier, ChannelStore, Command, EffectCapture, EffectReason,
    NativeControlResult, Receipt, ReceiptKind, Refusal, StoreError,
};
use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::{future::Future, pin::Pin};

type Reply<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
type Owner = Arc<ChannelOwner>;

pub fn port(channel: u64, shared: Arc<SharedData>, bindings: Arc<dyn BindingEvents>) -> NativePort {
    NativePort {
        inner: Arc::new(Port {
            channel,
            shared,
            bindings,
        }),
    }
}

pub fn resume_at_boot(shared: Arc<SharedData>, channel: u64) {
    use crate::services::tui_o::{shadow::ShadowProvider, writer::binding::ChannelBindingLog};
    let provider = match shared.provider {
        ProviderKind::Claude => ShadowProvider::Claude,
        ProviderKind::Codex => ShadowProvider::Codex,
        _ => return,
    };
    let port = Port {
        channel,
        shared,
        bindings: Arc::new(ChannelBindingLog::new(channel, provider)),
    };
    tokio::spawn(async move {
        port.progress().await;
    });
}

struct Port {
    channel: u64,
    shared: Arc<SharedData>,
    bindings: Arc<dyn BindingEvents>,
}

impl Port {
    fn current_notice_registrations(
        &self,
        origin: &NoticeOrigin,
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
        let mut matches = Vec::new();
        for registration in store.native_evidence_registrations().iter() {
            let ticket = &registration.ticket;
            let target = &ticket.key["attempt"]["target"];
            if registration.not_sent
                || target["owner"] != origin.logical_session
                || target["execution_nonce"] != origin.execution_nonce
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
    load_hosted_execution_pg(
        pool,
        HostedLookupKey::Canonical {
            provider: shared.provider.as_str(),
            identity: CanonicalSessionIdentity {
                kind: SessionIdentityKind::DiscordChannel,
                discord_token_hash: &shared.token_hash,
                channel_id: &channel_id,
            },
        },
    )
    .await
}

enum TmuxExecution {
    Running(String),
    Ended,
    Unknown,
}

fn observe_tmux(owner: &str) -> TmuxExecution {
    use crate::services::claude::session_handoff::{EarlierExecution, LegacyTmux, Liveness};
    use crate::services::tui_prompt_dedupe::binding_context::{
        SpawnNonceMarker, observe_spawn_nonce_marker,
    };

    match (
        observe_spawn_nonce_marker(owner),
        LegacyTmux(owner).liveness(),
    ) {
        (SpawnNonceMarker::Unreadable, _) | (_, Liveness::Unknown(_)) => TmuxExecution::Unknown,
        (_, Liveness::Ended) => TmuxExecution::Ended,
        (SpawnNonceMarker::Known(nonce), Liveness::Running) => TmuxExecution::Running(nonce),
        (SpawnNonceMarker::Absent, Liveness::Running) => TmuxExecution::Unknown,
    }
}

pub async fn recover_ended(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    owner: &ChannelOwner,
    clear: Option<(&HostedLookup, Option<&AttemptId>)>,
) -> Result<Option<HashSet<AttemptId>>, String> {
    let mut deferred = HashSet::new();
    let state = owner.lock().await;
    let settlement = state.settlement();
    if settlement
        .clear_fence()
        .is_some_and(|clear| !clear.confirmed())
    {
        return Ok(None);
    }
    let mut candidates = settlement.held_recovery_candidates(shared.provider.as_str());
    if candidates.is_empty() {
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
    let (host, protected) = match clear {
        Some((host, episode)) => (host, episode.cloned()),
        None => {
            lookup = canonical_host(shared, pool, channel).await;
            (&lookup, None)
        }
    };
    let record = match host {
        HostedLookup::Missing => None,
        HostedLookup::Found(row) => Some(&row.record),
        HostedLookup::Conflict(_) | HostedLookup::Unknown(_) => {
            return Err("native recovery selector unconfirmed".into());
        }
    };
    match record {
        Some(HostedRecord::Known(host)) if host.state != HostedState::Retired => {
            candidates.retain(|(_, group, _)| {
                group.0.attempt.target.execution_nonce != host.execution_nonce
            });
        }
        Some(HostedRecord::Unknown(_)) => return Err("native recovery host unknown".into()),
        _ if clear.is_none() => {
            let mut sessions = HashMap::new();
            for (_, group, _) in &candidates {
                let target = &group.0.attempt.target;
                if target.host == "tmux"
                    && let Entry::Vacant(slot) = sessions.entry(target.owner.clone())
                {
                    let name = target.owner.clone();
                    let status = tokio::task::spawn_blocking(move || observe_tmux(&name))
                        .await
                        .unwrap_or(TmuxExecution::Unknown);
                    slot.insert(status);
                }
            }
            candidates.retain(|(id, group, _)| {
                let target = &group.0.attempt.target;
                if target.host == "herdr" {
                    return true;
                }
                match sessions.get(&target.owner) {
                    Some(TmuxExecution::Running(nonce)) => *nonce != target.execution_nonce,
                    Some(TmuxExecution::Ended) => true,
                    Some(TmuxExecution::Unknown) | None => {
                        deferred.insert(id.clone());
                        false
                    }
                }
            });
        }
        _ => {}
    }
    if candidates.is_empty() {
        return Ok(Some(deferred));
    }
    let mailbox = shared.mailbox(channel);
    let persistence = shared.queue_persistence_context(&shared.provider, channel);
    mailbox.v2_ensure_channel(&persistence, channel).await?;
    let ended = mailbox
        .v2_request(move |slot| {
            let queue = slot.as_mut().ok_or("native queue unavailable")?;
            queue.recover()?;
            Ok(candidates
                .into_iter()
                .filter_map(|(id, group, keyed)| {
                    (protected.as_ref() != Some(&id) && queue.holds_native_group(&group))
                        .then_some((id, keyed))
                })
                .collect::<Vec<_>>())
        })
        .await?;
    let mut complete = true;
    let mut failure = None;
    for (id, keyed) in ended {
        match settle_ended(shared, channel, owner, &id, keyed).await {
            Ok(settled) => complete &= settled,
            Err(detail) => {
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

async fn settle_ended(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    owner: &ChannelOwner,
    id: &AttemptId,
    keyed: bool,
) -> Result<bool, String> {
    if keyed {
        cancel_captured(owner, &shared.provider, channel.get(), id, true).await?;
    }
    NativeEffectPorts::new(shared)
        .drive_execution(owner, id, true)
        .await
}

pub async fn retry_channels(shared: &Arc<SharedData>) {
    let Some(owners) = shared.restart.native_channel_owners.get() else {
        return;
    };
    for channel in owners.delivery_channels() {
        if let Ok(Some(owner)) = owners.existing(channel).await {
            drain_reactions(shared, &owner).await;
            if let Err(detail) = recover_ended(shared, ChannelId::new(channel), &owner, None).await
            {
                tracing::warn!(channel_id = channel, %detail, "native execution recovery pending");
            }
        }
    }
}

async fn recover_terminated(
    owner: &ChannelOwner,
    deferred: &HashSet<AttemptId>,
    provider: &ProviderKind,
    channel: u64,
) -> Result<(), String> {
    let attempts = {
        let state = owner.lock().await;
        state
            .settlement()
            .attempts()
            .filter(|(id, attempt)| {
                !deferred.contains(*id)
                    && attempt.phase.unresolved()
                    && state.settlement().native_control_result(id)
                        == Some(NativeControlResult::Ended)
            })
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>()
    };
    for id in attempts {
        cancel_captured(owner, provider, channel, &id, false).await?;
    }
    Ok(())
}

pub async fn cancel_captured(
    store: &ChannelOwner,
    provider: &ProviderKind,
    channel: u64,
    id: &AttemptId,
    ended: bool,
) -> Result<(), String> {
    let ticket = store
        .lock()
        .await
        .native_ticket(id)
        .ok_or("native control ticket missing")?;
    let row = if ended
        && let Some(episode) = ticket
            .owning_episode
            .as_ref()
            .filter(|e| !e.extra.contains_key("execution"))
    {
        let target = &ticket.key["attempt"]["target"];
        let source = ticket.source.as_ref();
        let mut row = InflightTurnState::new(
            provider.clone(),
            channel,
            None,
            0,
            episode.user_message_id,
            0,
            String::new(),
            source.map(|s| s.session_id.clone()),
            target["owner"].as_str().map(str::to_owned),
            source.map(|s| s.transcript.display().to_string()),
            None,
            0,
        );
        row.born_generation = episode.generation;
        row.turn_nonce = Some(episode.turn_nonce.clone());
        let nonce = target["execution_nonce"]
            .as_str()
            .ok_or("native execution missing")?
            .to_owned();
        match target["host"].as_str() {
            Some("herdr") => row.hosted_execution_nonce = Some(nonce),
            Some("tmux") => row.tmux_execution_nonce = Some(nonce),
            _ => return Err("native execution unknown".into()),
        }
        Some(row)
    } else {
        capture_row(provider, channel, &ticket)?
    };
    super::native_control::cancel_owned(store, id, row.as_ref()).await
}

pub(super) fn capture_row(
    provider: &ProviderKind,
    channel: u64,
    ticket: &Ticket,
) -> Result<Option<InflightTurnState>, String> {
    let Some(episode) = &ticket.owning_episode else {
        return Ok(None);
    };
    if episode.extra.contains_key("execution") {
        return Ok(None);
    }
    let key = TurnKey::new(
        ChannelId::new(channel),
        episode.user_message_id,
        episode.generation,
    )
    .with_episode_nonce(Some(&episode.turn_nonce));
    let source = ticket
        .source
        .as_ref()
        .ok_or("native result source missing")?;
    let row = inflight::load_inflight_state_read_only_result(provider, channel)?
        .ok_or("native result row not exact")?;
    let from_pin = row.native_execution().is_none();
    let row = row.native_projection();
    if !native_row_matches(&row, key, source)
        || from_pin && !inflight::historical_input_verified(&row)
    {
        return Err("native result row not exact".into());
    }
    Ok(Some(row))
}

fn store_error(error: StoreError) -> String {
    format!("{error:?}")
}

impl Port {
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
        let registrations: Vec<_> = owner
            .native_evidence_registrations()
            .iter()
            .cloned()
            .map(|registration| with_devices(registration, &observed.devices))
            .filter(|registration| {
                registration.ticket.source.is_none() || registration.matches(&observed.binding)
            })
            .collect();
        if registrations_fingerprint(&registrations)? != observed.registrations_fingerprint {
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
            has_open_barrier: state
                .attempts()
                .any(|(_, input)| matches!(input.phase, AttemptPhase::Barriered { .. })),
        }))
    }

    async fn record_receipt(
        &self,
        observed: Observation,
        current: Observation,
        origin: NoticeOrigin,
    ) -> Result<bool, String> {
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
            Err(StoreError::Refused(Refusal::Contested(_))) => return Ok(false),
            Err(error) => return Err(store_error(error)),
        }
        let messages: Vec<_> = owner
            .settlement()
            .attempt(&id)
            .and_then(|entry| entry.attribution.as_ref())
            .filter(|_| evidence.joined)
            .into_iter()
            .flat_map(|attr| attr.original_group().1)
            .flat_map(|item| item.sources)
            .map(|source| source.message_id)
            .collect();
        drop(owner);
        for message in messages {
            self.shared
                .turn_view_reconciler
                .confirm_joined(&self.shared, self.channel, message)
                .await;
        }
        Ok(true)
    }

    async fn publish(
        &self,
        observed: Observation,
        current: Observation,
        index: usize,
        origin: NoticeOrigin,
    ) -> Result<bool, String> {
        let owner = self.owner().await?;
        let Some(evidence) = observed.evidence.get(index) else {
            return Err("native result missing".into());
        };
        let id = attempt(&evidence.namespace, &evidence.ticket)?;
        let source = evidence
            .ticket
            .source
            .as_ref()
            .ok_or("native result source missing")?;
        check_target(&source.target, &origin)?;
        let proof = source_evidence(&observed, &current, index, &source.target)?;
        use crate::services::tui_input::human_frame::history::v2::native::Disposition;
        let mut joined = Vec::new();
        if proof.run.is_some() && proof.disposition == Disposition::Executed {
            for (position, other) in observed.evidence.iter().enumerate() {
                if position == index
                    || other.namespace != proof.namespace
                    || other.run != proof.run
                    || other.closer_range != proof.closer_range
                    || other.disposition != proof.disposition
                    || other
                        .ticket
                        .source
                        .as_ref()
                        .is_none_or(|s| s.target != source.target)
                {
                    continue;
                }
                let peer = attempt(&other.namespace, &other.ticket)?;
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
        let row = capture_row(&self.shared.provider, self.channel, &proof.ticket)?;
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
                    capture_evidence(&captured, &id, &proof, row, None, transcript_version, true)?;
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
            if matches!(capture.reason, EffectReason::Outcome) {
                for (peer, evidence) in joined {
                    state
                        .advance_source(
                            &peer,
                            &evidence.ticket,
                            current.through.max(evidence.range.1),
                        )
                        .await
                        .map_err(store_error)?;
                    let entry = state
                        .settlement()
                        .attempt(&peer)
                        .ok_or("native joined attempt missing")?;
                    let (peer_command, peer_capture) =
                        capture_evidence(entry, &peer, &evidence, None, None, None, false)?;
                    peers.push((peer.clone(), peer_command, peer_capture));
                    let attr = entry
                        .attribution
                        .as_ref()
                        .ok_or("native joined attribution missing")?;
                    let sources: Vec<_> = std::iter::once(&attr.key.identity)
                        .chain(&attr.followers)
                        .flat_map(|item| &item.sources)
                        .map(|s| s.message_id)
                        .collect();
                    capture.origins.extend(
                        crate::services::discord::receipt_settle::delivery_origins(
                            self.channel,
                            attr.key.identity.primary,
                            &sources,
                        ),
                    );
                    capture.joined.push(peer);
                }
            }
            consumed = capture.joined.clone();
            state
                .publish_run(id.clone(), command, capture, peers)
                .await
                .map_err(store_error)?;
        }
        let ports = NativeEffectPorts::new(&self.shared);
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
        idle: bool,
        origin: NoticeOrigin,
    ) -> Result<(), String> {
        let owner = self.owner().await?;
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
        if !idle {
            return Ok(());
        }
        let events = self.bindings.binding_events_since(self.channel, 0)?;
        if events
            .iter()
            .rev()
            .find(|e| {
                matches!(
                    e.record,
                    crate::services::tui_o::writer::binding::BindingRecord::Bound { .. }
                )
            })
            .is_none_or(|e| e.seq != origin.binding_seq)
        {
            return Err("native idle binding superseded".into());
        }
        let ids: Vec<_> = state.settlement().attempts().filter_map(|(id, a)| {
            matches!(&a.phase, AttemptPhase::Barriered { source, .. } if ordinals.contains(&source.ordinal))
                .then_some(id.clone())
        }).collect();
        for id in ids {
            let ticket = state
                .native_ticket(&id)
                .ok_or("native abstention original missing")?;
            let row = capture_row(&self.shared.provider, self.channel, &ticket)?;
            let capture = EffectCapture {
                joined: Vec::new(),
                origins: row
                    .as_ref()
                    .map(|row| {
                        crate::services::discord::receipt_settle::receipt_origins(
                            row,
                            &self.shared.provider,
                            crate::db::turns::TerminalOutcome::Empty,
                        )
                    })
                    .unwrap_or_default(),
                row: row
                    .map(super::native_control::capture_effect_row)
                    .transpose()
                    .map_err(|error| error.to_string())?,
                confirmed_at: chrono::Utc::now(),
                proof: None,
                reason: EffectReason::Outcome,
            };
            state
                .publish_effect(id, Command::CommitAbstain { source_idle: true }, capture)
                .await
                .map_err(store_error)?;
        }
        Ok(())
    }

    async fn progress(&self) {
        let Ok(owner) = self.owner().await else {
            return;
        };
        if let Err(detail) = owner.lock().await.resume_publication().await {
            tracing::debug!(
                channel_id = self.channel,
                ?detail,
                "native publication pending"
            );
            return;
        }
        if let Some(owners) = self.shared.restart.native_channel_owners.get()
            && let Err(detail) = owners.recover_source_grants(self.channel, &owner).await
        {
            tracing::debug!(channel_id = self.channel, %detail, "native source grant pending");
        }
        let deferred = match recover_ended(&self.shared, ChannelId::new(self.channel), &owner, None)
            .await
        {
            Ok(Some(deferred)) => deferred,
            Ok(None) => {
                if let Some(ports) = self
                    .shared
                    .restart
                    .native_channel_owners
                    .get()
                    .and_then(|owners| owners.clear_ports())
                {
                    (ports.resume)(&self.shared, ChannelId::new(self.channel)).await;
                }
                return;
            }
            Err(detail) => {
                tracing::warn!(channel_id = self.channel, %detail, "native execution recovery pending");
                return;
            }
        };
        if let Err(detail) =
            recover_terminated(&owner, &deferred, &self.shared.provider, self.channel).await
        {
            tracing::debug!(channel_id = self.channel, %detail, "native termination recovery pending");
        }
        let (unbound, effects) = {
            let handle = owner.lock().await;
            let state = handle.settlement();
            let unbound: Vec<_> = state
                .attempts()
                .filter(|(id, _)| !deferred.contains(*id))
                .filter(|(_, input)| matches!(input.phase, AttemptPhase::Keyed { .. }))
                .filter_map(|(id, _)| Some((id.clone(), handle.native_ticket(id)?)))
                .collect();
            let effects: Vec<_> = state
                .attempts()
                .filter(|(id, _)| !deferred.contains(*id))
                .filter(|(_, a)| {
                    matches!(
                        a.phase,
                        AttemptPhase::OutcomeCommitted { .. } | AttemptPhase::CleanupDone { .. }
                    )
                })
                .map(|(id, _)| id.clone())
                .collect();
            (unbound, effects)
        };
        for (id, ticket) in unbound {
            if let Err(detail) =
                bind_channel_pending(&self.shared, self.bindings.as_ref(), &id, &ticket, false)
                    .await
            {
                tracing::debug!(channel_id = self.channel, %detail, "native source binding pending");
            }
        }
        for id in effects {
            if let Err(detail) = NativeEffectPorts::new(&self.shared)
                .drive(&owner, &id)
                .await
            {
                tracing::debug!(channel_id = self.channel, %detail, "native effect pending");
            }
        }
    }
}

fn current_safety_binding(
    channel: u64,
    events: &[crate::services::tui_o::writer::binding::BindingEvent],
    origin: &NoticeOrigin,
) -> bool {
    use crate::services::tui_o::{shadow::ShadowProvider, writer::binding::BindingRecord};
    events
        .iter()
        .rev()
        .find(|event| matches!(event.record, BindingRecord::Bound { .. }))
        .is_some_and(|event| {
            event.channel_id == channel
                && event.provider == ShadowProvider::Claude
                && event.seq >= origin.binding_seq
                && event.tmux_session == origin.logical_session
                && event.execution_nonce == origin.execution_nonce
                && event
                    .resolved_source(events)
                    .ok()
                    .flatten()
                    .is_some_and(|(source, _)| *source == origin.record.source)
        })
}

impl EvidencePort for Port {
    fn safety_epoch(&self) -> Option<SafetyEpoch> {
        (self.shared.provider == ProviderKind::Claude).then(|| {
            crate::services::herdr_launch::clear_epoch::snapshot(
                self.shared.provider.as_str(),
                &self.shared.token_hash,
                self.channel,
            )
        })
    }

    fn safety_observations(
        &self,
        epoch: SafetyEpoch,
        observations: Vec<SafetyObservation>,
    ) -> Reply<'_, ()> {
        use crate::services::discord::safety_refusal_card;
        Box::pin(async move {
            if self.shared.provider != ProviderKind::Claude {
                return;
            }
            let current = |origin: &NoticeOrigin| {
                if !epoch.unchanged() {
                    return false;
                }
                let Ok(index) = self.bindings.native_bindings(self.channel) else {
                    return false;
                };
                current_safety_binding(self.channel, index.events(), origin)
            };
            if !observations
                .iter()
                .any(|observation| current(&observation.origin))
            {
                return;
            }
            let Some(owners) = self.shared.restart.native_channel_owners.get() else {
                return;
            };
            let owner = match owners.channel(self.channel).await {
                Ok(owner) => owner,
                Err(error) => {
                    tracing::warn!(channel = self.channel, %error, "safety observation owner unavailable");
                    return;
                }
            };
            let channel = ChannelId::new(self.channel);
            let http = self.shared.serenity_http_or_token_fallback();
            for observation in observations {
                if !current(&observation.origin) {
                    continue;
                }
                epoch.if_unchanged(|| {
                    if let Some(notice_key) = observation.refusal_key {
                        safety_refusal_card::record_refusal(
                            http.clone(),
                            channel,
                            &owner,
                            &notice_key,
                        );
                    } else {
                        safety_refusal_card::reset(http.clone(), channel, &owner);
                    }
                });
            }
        })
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
                owner
                    .try_lock()
                    .map_or(true, |store| store.settlement().native_retry_pending())
            })
    }

    fn notice_owner(
        &self,
        origin: &NoticeOrigin,
        prompt: &str,
        input_uuid: &str,
        command_uuid: Option<&str>,
    ) -> Result<NoticeOwner, String> {
        use sha2::{Digest, Sha256};
        let hashes =
            crate::services::tui_input::human_frame::history::v2::native::frame_hashes(prompt);
        let exact = format!("{:x}", Sha256::digest(prompt.as_bytes()));
        let registrations = match self.current_notice_registrations(origin) {
            Ok(registrations) => registrations,
            Err(state) => return Ok(state),
        };
        let mut pending = false;
        for registration in registrations {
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
                        && registration.exact_frame_hash == exact)
                {
                    return Ok(NoticeOwner::Injected);
                }
            }
            pending |= (registration.candidate || registration.barrier.is_some())
                && (registration.exact_frame_hash == exact
                    || hashes.iter().any(|hash| hash == &registration.frame_hash));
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
    ) -> Reply<'_, Result<bool, String>> {
        Box::pin(self.record_receipt(observed, current, origin))
    }

    fn abstain(
        &self,
        observed: Observation,
        current: Observation,
        proofs: (Vec<ObservedBarrier>, Vec<ObservedBarrier>),
        idle: bool,
        origin: NoticeOrigin,
    ) -> Reply<'_, Result<(), String>> {
        Box::pin(self.record_barriers(observed, current, proofs, idle, origin))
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

    fn retry(&self) -> Reply<'_, ()> {
        Box::pin(self.progress())
    }
}

#[cfg(test)]
mod safety_binding_tests {
    use super::*;
    use crate::services::tui_o::{
        shadow::{ShadowProvider, SourceId, SourceRange},
        writer::binding::{
            BindingCause, BindingEvent, BindingEvidence, BindingRecord, BindingTarget,
        },
    };

    #[test]
    fn direct_refusal_binding_follows_same_nonce_refresh_but_not_replacement() {
        let source = SourceId {
            path: "claude.jsonl".into(),
            session_id: "s".into(),
            dev: 1,
            ino: 2,
        };
        let now = chrono::Utc::now();
        let channel = 27;
        let bound = |seq, nonce: &str, target| BindingEvent {
            seq,
            channel_id: channel,
            provider: ShadowProvider::Claude,
            tmux_session: "pane".into(),
            execution_nonce: nonce.into(),
            record: BindingRecord::Bound {
                old: None,
                new: target,
                cause: BindingCause::SameSessionVerified,
                parent_hint: None,
                evidence: BindingEvidence {
                    hook_event: "stop".into(),
                    received_at: now,
                    reclaims: false,
                },
            },
            committed_at: now,
        };
        let origin = NoticeOrigin {
            record: SourceRange {
                source: source.clone(),
                start: 1,
                end: 2,
            },
            logical_session: "pane".into(),
            execution_nonce: "live".into(),
            binding_seq: 1,
        };
        let mut events = vec![
            bound(1, "live", BindingTarget::Source(source.clone())),
            bound(2, "live", BindingTarget::Source(source.clone())),
        ];
        assert!(current_safety_binding(channel, &events, &origin));
        events.push(bound(
            3,
            "live",
            BindingTarget::Pending {
                payload_session_id: "pending".into(),
                payload_transcript_path: "pending.jsonl".into(),
            },
        ));
        assert!(!current_safety_binding(channel, &events, &origin));
        events.pop();
        events.push(bound(3, "replacement", BindingTarget::Source(source)));
        assert!(!current_safety_binding(channel, &events, &origin));
    }
}
