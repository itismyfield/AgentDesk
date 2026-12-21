//! Busy-turn injection for human input: the kill switch, the vetoes read before any pane call,
//! the mailbox order reservation, and the hand-off of one input to `claude_tui::busy_inject`, a
//! Herdr pane's gate (`herdr`) or, once enabled, `codex_tui::busy_inject`.

mod catch_up_race;
#[cfg(all(test, unix))]
pub(in crate::services) mod first_input;
pub(in crate::services::discord) mod herdr;
mod names;
pub(in crate::services) mod queued_owner;
mod queued_provider;
pub(in crate::services) mod queued_reconcile;
mod queued_support;
mod settings;

use futures::FutureExt;
use std::path::PathBuf;
use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, MessageId};

use super::super::CodexLedger;
use super::{HumanInputRequest, queue_entry};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::claude_tui::busy_inject;
use crate::services::codex_tui::busy_inject as codex_inject;
use crate::services::discord::SharedData;
use crate::services::discord::inflight::{InflightTurnState, TurnSource};
use crate::services::discord::inject_disposition::{self, InjectionOutcome, SourceGuard};
pub(crate) use crate::services::discord::queue_io::human_input::InjectAttempt;
use crate::services::discord::queue_io::queued_head_inject::{
    BindingKey, binding_key, persistence_failed,
};
use crate::services::discord::router::live_intake_inject_covers;
use crate::services::imsg_reply::{self, ReplyObligation, episode};
use crate::services::provider::ProviderKind;
use crate::services::session_host::HerdrTarget;
use crate::services::turn_orchestrator::{
    ActiveTurnKind, ChannelMailboxSnapshot, ExpectedClaim, HANDBACK_NOT_WRITTEN, HeadOutcome,
    HeadSettle, InjectionSettlement, Intervention, QueueIdentity, QueuedHeadClaim, ReserveOutcome,
};
use names::{codex_unconfirmed_name, codex_veto_name};
use queued_support::{HEAD_UNKNOWN, queued_target_matches};
use tokio::sync::OwnedMutexGuard;

/// `ADK_BUSY_INJECT` turns on busy-turn injection of human input into Claude TUI sessions, read
/// once per process: `external` or `all` opens it for any turn holder; anything else keeps it off.
pub(crate) const INJECT_ENV: &str = "ADK_BUSY_INJECT";

pub(super) const HOLDER_CHANGED: &str = "holder_changed";
pub(super) const INPUT_IN_FLIGHT: &str = "input_in_flight";
const MAILBOX_UNAVAILABLE: &str = "mailbox_unavailable";
const NOT_BUSY: &str = "not_busy";
const EPISODE_UNIDENTIFIED: &str = "episode_unidentified";
/// The message is already queued, held, injected or claimed by another path.
pub(crate) const SOURCE_OWNED: &str = "source_owned";
pub(super) const QUEUE_NONEMPTY: &str = "queue_nonempty";
const SESSION_UNRESOLVED: &str = "session_unresolved";
pub(super) const TRANSITION_BUSY: &str = "transition_busy";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InjectMode {
    Off,
    External,
    All,
}

impl InjectMode {
    pub(super) fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("external") => Self::External,
            Some("all") => Self::All,
            _ => Self::Off,
        }
    }
}

/// Where the input came from. A Discord message carries its id, the queue entry a vetoed paste
/// becomes, and the claim the owner holds on it until the injection ends.
pub(crate) enum Origin {
    External,
    /// An admitted iMessage: its paste carries the reply contract, and its GUID is bound to the
    /// holder's episode before any pane effect.
    Obligated(ReplyObligation),
    QueuedHead {
        expected: QueueIdentity,
        parent: Option<ChannelId>,
        gate: fn(ChannelId, Option<ChannelId>) -> bool,
    },
    Discord {
        message: MessageId,
        handback: Box<(Intervention, String)>,
        guard: SourceGuard,
        /// The author's name as Discord shows it for this message.
        name: String,
    },
}

impl Origin {
    pub(crate) fn queued_head_ready(provider: &ProviderKind, channel: ChannelId) -> bool {
        let input = settings::channel(channel.get());
        let supported = *provider == ProviderKind::Claude
            || (input.settings.codex
                && queued_provider::QueuedProvider::select(provider, input.id).is_some());
        !cfg!(windows)
            && supported
            && input.mode() != InjectMode::Off
            && input.queued_head_enabled()
    }

    pub(crate) fn queued_head_gate_enabled(
        provider: &ProviderKind,
        channel: ChannelId,
        parent: Option<ChannelId>,
        gate: fn(ChannelId, Option<ChannelId>) -> bool,
    ) -> bool {
        Self::queued_head_ready(provider, channel) && gate(channel, parent)
    }
}

pub(super) fn mode(channel_id: u64) -> InjectMode {
    settings::channel(channel_id).mode()
}

fn codex_enabled(channel_id: u64) -> bool {
    settings::channel(channel_id).settings.codex
        || live_intake_inject_covers(ChannelId::new(channel_id), None)
}

/// Who holds the channel at one read: the mailbox claim and the durable row.
pub(super) struct Holder {
    claim: ExpectedClaim,
    row: Option<RowKey>,
    pub(super) turn_id: Option<String>,
}

type RowKey = (TurnSource, u64, String, Option<u64>);

fn row_key(row: &InflightTurnState) -> RowKey {
    let started = row.started_at.clone();
    (
        row.turn_source,
        row.user_msg_id,
        started,
        row.turn_start_offset,
    )
}

/// Any holder takes input, except a claimed input whose own row is not on disk: that input has not
/// reached the pane, so later input waits behind it. `turn_id` names a row's Discord message.
pub(super) fn holder(
    snapshot: &ChannelMailboxSnapshot,
    row: Option<&InflightTurnState>,
    channel_id: u64,
) -> Result<Holder, &'static str> {
    let message = snapshot.active_user_message_id;
    let claim = snapshot
        .cancel_token
        .clone()
        .map(|token| (token, snapshot.active_turn_kind, message));
    let own_row = row
        .zip(message)
        .is_some_and(|(row, message)| row.user_msg_id == message.get());
    if claim.is_some() && snapshot.active_turn_kind == ActiveTurnKind::UserOrAgent && !own_row {
        return Err(INPUT_IN_FLIGHT);
    }
    let turn_id = row
        .filter(|row| row.turn_source != TurnSource::ExternalInput && row.user_msg_id != 0)
        .map(|row| format!("discord:{channel_id}:{}", row.user_msg_id));
    let row = row.map(row_key);
    Ok(Holder {
        claim,
        row,
        turn_id,
    })
}

/// Queued input that is not parked, or a head dequeued but not yet claimed, must run before
/// this one; the owner's reservation decides again on its own state.
pub(super) fn backlog(
    snapshot: &ChannelMailboxSnapshot,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<(), &'static str> {
    use crate::services::discord::busy_followup_retry_store::{input_class, parked_only};
    let queue = snapshot.intervention_queue.iter();
    let classes: Vec<_> = queue
        .map(|item| input_class(provider, channel, item))
        .collect();
    if snapshot.pending_user_dispatch.is_none() && parked_only(&classes) {
        Ok(())
    } else {
        Err(QUEUE_NONEMPTY)
    }
}

struct Target {
    session: String,
    transcript: PathBuf,
    /// The Codex model turn the rollout read as open; None for Claude.
    native_turn: Option<String>,
    turn_id: Option<String>,
    /// The mailbox claim the holder check judged; the reservation requires it unchanged.
    claim: ExpectedClaim,
    /// Held from the first mailbox read until the owner settles.
    transition: OwnedMutexGuard<()>,
    row: Option<RowKey>,
    binding: Option<BindingKey>,
    /// The gated pane of a Herdr-hosted session; the effect then never calls tmux.
    herdr: HerdrTarget,
}

async fn observe(
    shared: &SharedData,
    request: &HumanInputRequest,
) -> (ChannelMailboxSnapshot, Option<InflightTurnState>) {
    let snapshot = crate::services::discord::mailbox_snapshot(shared, request.channel_id).await;
    let row = crate::services::discord::inflight::legacy_channel_state(
        &request.provider,
        request.channel_id.get(),
    );
    (snapshot, row)
}

async fn live_tui_session(
    shared: &SharedData,
    channel: ChannelId,
    provider: &ProviderKind,
    runtime: RuntimeHandoffKind,
    row: Option<&InflightTurnState>,
) -> Option<(String, PathBuf, HerdrTarget)> {
    use crate::services::tui_prompt_dedupe::binding_context::{
        SpawnNonceMarker, observe_spawn_nonce_marker,
    };
    if row
        .and_then(|row| row.runtime_kind)
        .is_some_and(|kind| kind != runtime)
    {
        return None;
    }
    let hashes = [shared.token_hash.clone()];
    let session = crate::services::discord::host_key_derivation::derive_channel_session_name(
        shared.pg_pool.as_ref()?,
        &hashes,
        provider,
        channel.get(),
    )
    .await
    .ok()?;
    if row
        .and_then(|row| row.tmux_session_name.as_deref())
        .is_some_and(|name| name != session)
    {
        return None;
    }
    let target = herdr::bound_pane(shared, provider, channel.get(), &session).await?;
    let path = crate::services::session_host::with_tmux_source_authority(&session, |authority| {
        let binding = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session_under_source_authority(authority)?;
        if binding.runtime_kind != runtime
            || observe_spawn_nonce_marker(&session)
                != SpawnNonceMarker::Known(target.execution_nonce().to_owned())
        {
            return None;
        }
        let path: &str = match provider {
            ProviderKind::Codex => &binding.output_path,
            _ => binding.relay_output_path(),
        };
        Some(PathBuf::from(path))
    })?;
    Some((session, path, target))
}

/// Whether the transcript shows a turn the input can join: a live Claude turn, or the open Codex
/// model turn, which the paste is then aimed at.
fn busy_turn(
    runtime: RuntimeHandoffKind,
    transcript: &std::path::Path,
) -> Result<Option<String>, &'static str> {
    if runtime == RuntimeHandoffKind::ClaudeTui {
        let turn = crate::services::tui_turn_state::observe_claude_jsonl_turn_state(transcript);
        return if turn.is_busy() {
            Ok(None)
        } else {
            Err(NOT_BUSY)
        };
    }
    match codex_inject::read_turn_detail(transcript) {
        Some(read) => match read.verdict {
            codex_inject::TurnVerdict::KnownModelTurn(turn) => Ok(Some(turn)),
            codex_inject::TurnVerdict::NotBusy => Err(NOT_BUSY),
            codex_inject::TurnVerdict::NonSteerable(_) => Err("not_steerable"),
            codex_inject::TurnVerdict::Unknown => Err(read.reason),
        },
        None => Err("turn_unknown"),
    }
}

/// Checks the holder or bound transcript without preparing uploads or touching the pane.
pub(in crate::services::discord) async fn has_inject_turn(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> bool {
    if crate::services::discord::mailbox_snapshot(shared, channel)
        .await
        .cancel_token
        .is_some()
    {
        return true;
    }
    let declined = |reason: &'static str| {
        tracing::info!(
            provider = provider.as_str(),
            channel_id = channel.get(),
            phase = "has_inject_turn",
            reason,
            "human input cannot join native turn"
        );
        false
    };
    let runtime = match provider {
        ProviderKind::Claude => RuntimeHandoffKind::ClaudeTui,
        ProviderKind::Codex => RuntimeHandoffKind::CodexTui,
        _ => return declined("provider_unsupported"),
    };
    let row = crate::services::discord::inflight::legacy_channel_state(provider, channel.get());
    match live_tui_session(shared, channel, provider, runtime, row.as_ref()).await {
        Some((_, transcript, _)) => match busy_turn(runtime, &transcript) {
            Ok(_) => true,
            Err(reason) => declined(reason),
        },
        None => declined(SESSION_UNRESOLVED),
    }
}

/// Every veto that needs no pane call, in the documented order.
async fn resolve(
    shared: &Arc<SharedData>,
    request: &HumanInputRequest,
    queued: bool,
) -> Result<Target, &'static str> {
    let result = async {
        let channel = request.channel_id.get();
        let runtime = match request.provider {
            ProviderKind::Claude => RuntimeHandoffKind::ClaudeTui,
            ProviderKind::Codex if codex_enabled(channel) => RuntimeHandoffKind::CodexTui,
            _ => return Err("provider_unsupported"),
        };
        // A session that resolves to no TUI pane of that runtime stops here, before acquiring the
        // session-transition guard or issuing pane I/O.
        let read = crate::services::discord::inflight::legacy_channel_state;
        let row = read(&request.provider, channel);

        let pane = live_tui_session(
            shared,
            request.channel_id,
            &request.provider,
            runtime,
            row.as_ref(),
        )
        .await
        .ok_or(SESSION_UNRESOLVED)?;
        let binding = binding_key(&pane.0);
        let native_turn = busy_turn(runtime, &pane.1)?;
        // Held until the pane effect ends. Bounded waiters (claim handback, headless start, /clear,
        // /resume) give up after 3s; intake and kickoff never wait and fall back to their queue.
        let transition = shared
            .session_transition_locks
            .lock(request.channel_id)
            .try_lock_owned()
            .map_err(|_| TRANSITION_BUSY)?;
        let (snapshot, row) = observe(shared, request).await;
        let first = holder(&snapshot, row.as_ref(), channel)?;
        if !queued {
            backlog(&snapshot, &request.provider, request.channel_id)?;
        }
        #[cfg(test)]
        test_hook::final_name_lookup(channel);
        let row = read(&request.provider, channel);
        if live_tui_session(
            shared,
            request.channel_id,
            &request.provider,
            runtime,
            row.as_ref(),
        )
        .await
        .as_ref()
            != Some(&pane)
            || binding_key(&pane.0) != binding
        {
            return Err(SESSION_UNRESOLVED);
        }
        if row.as_ref().map(row_key) != first.row {
            return Err(HOLDER_CHANGED);
        }
        let (session, transcript, herdr) = pane;
        Ok(Target {
            session,
            transcript,
            native_turn,
            turn_id: first.turn_id,
            claim: first.claim,
            transition,
            row: first.row,
            binding,
            herdr,
        })
    }
    .await;
    if let Err(reason) = &result {
        tracing::info!(
            provider = request.provider.as_str(),
            channel_id = request.channel_id.get(),
            phase = "resolve",
            reason,
            "human input injection declined"
        );
    }
    result
}

/// Checks the existing effect-free target predicate before origin admission.
pub(super) async fn external_ready(shared: &Arc<SharedData>, request: &HumanInputRequest) -> bool {
    resolve(shared, request, false).await.is_ok()
}

pub(crate) async fn attempt(
    shared: &Arc<SharedData>,
    request: &HumanInputRequest,
    origin: Origin,
) -> InjectAttempt {
    let origin = match catch_up_race::own_queued_head(shared, request, origin).await {
        Ok(attempt) => return attempt,
        Err(origin) => origin,
    };
    if let Origin::QueuedHead {
        expected,
        parent,
        gate,
    } = origin
    {
        if !Origin::queued_head_gate_enabled(&request.provider, request.channel_id, parent, gate) {
            return InjectAttempt::NotSent("queued_gate_off");
        }
        return queued_owner::queued_attempt(shared, request, expected, parent, gate, None).await;
    }
    let target = match resolve(shared, request, false).await {
        Ok(target) => target,
        Err(veto) => return InjectAttempt::NotSent(veto),
    };
    let channel = request.channel_id.get();
    let reply = match &origin {
        Origin::Obligated(reply) => match busy_episode(request, &target) {
            Some(episode) => Some((reply.clone(), episode)),
            None => return InjectAttempt::NotSent(EPISODE_UNIDENTIFIED),
        },
        _ => None,
    };
    let text = match &reply {
        Some((reply, _)) => reply.frame(&request.text),
        None => request.text.clone(),
    };
    // An external input names its author as its idle header does: the source and the id.
    let name = match &origin {
        Origin::Discord { name, .. } => name.clone(),
        _ => format!("{}:{}", request.source, request.author_id),
    };
    let input = Arc::new(Input {
        channel,
        provider: request.provider.as_str().to_string(),
        source: request.source.clone(),
        author: request.author_id.to_string(),
        name,
        text,
        nonce: busy_inject::fresh_nonce(),
    });
    let (session, turn_id) = (target.session.clone(), target.turn_id.clone());
    let (message, handback, guard) = match origin {
        Origin::External => (None, queue_entry(request, None), None),
        Origin::Obligated(reply) => (None, queue_entry(request, Some(&reply)), None),
        Origin::Discord {
            message,
            handback,
            guard,
            ..
        } => (Some(message), *handback, Some(guard)),
        Origin::QueuedHead { .. } => unreachable!("queued origin has its own owner"),
    };
    let owner = Owner {
        shared: shared.clone(),
        provider: request.provider.clone(),
        channel_id: request.channel_id,
        message,
        handback,
        guard,
        reply,
    };
    // The owner outlives a cancelled request: it settles the reservation and any handback itself.
    match tokio::spawn(owner.run(target, input.clone())).await {
        Ok(attempt) => attempt,
        // The owner panicked; its reservation is an orphan and its paste is unknown.
        Err(_) => {
            let _ = unconfirmed(&input, &session, turn_id.clone(), "executor_failed");
            InjectAttempt::OwnerFailed { turn_id }
        }
    }
}

/// The episode of the row the target verified; a holder that names no single turn has none.
fn busy_episode(request: &HumanInputRequest, target: &Target) -> Option<String> {
    let (_, user_msg_id, started_at, start_offset) = target.row.as_ref()?;
    let holder = episode::Holder {
        session: &target.session,
        user_msg_id: *user_msg_id,
        started_at,
        start_offset: *start_offset,
        native_turn: target.native_turn.as_deref(),
    };
    episode::busy(&request.provider, request.channel_id.get(), &holder)
}

struct Owner {
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel_id: ChannelId,
    /// The Discord message the input is, whose injection is recorded so it never replays.
    message: Option<MessageId>,
    /// The queue entry a vetoed paste becomes, and the turn id that names it.
    handback: (Intervention, String),
    /// Dropped before the result returns, so a caller that falls back to its own intake is not
    /// refused by this claim.
    guard: Option<SourceGuard>,
    /// An admitted iMessage's obligation and the holder episode its paste joins.
    reply: Option<(ReplyObligation, String)>,
}

impl Owner {
    async fn run(self, target: Target, input: Arc<Input>) -> InjectAttempt {
        let channel = self.channel_id.get();
        let provider = self.provider.as_str().to_string();
        let result = self.run_inner(target, input).await;
        let (outcome, reason, head_state) = result.queued_report();
        tracing::info!(
            channel_id = channel,
            provider,
            phase = "owner",
            outcome,
            reason,
            head_state,
            "human input injection outcome"
        );
        result
    }

    async fn run_inner(self, target: Target, input: Arc<Input>) -> InjectAttempt {
        let Owner {
            shared,
            provider,
            channel_id,
            message,
            handback: (handback, queued_turn),
            guard,
            reply,
        } = self;
        let Target {
            session,
            transcript,
            native_turn,
            turn_id,
            claim,
            transition,
            herdr,
            ..
        } = target;
        let mailbox = shared.mailbox(channel_id);
        let discord = crate::services::discord::queue_persistence_context;
        let persistence = discord(&shared, &provider, channel_id);
        #[cfg(test)]
        test_hook::before_reserve(input.channel).await;
        let reserve = mailbox.reserve_injection(message, claim, persistence.clone());
        let ticket = match reserve.await {
            ReserveOutcome::Reserved(ticket) => ticket,
            ReserveOutcome::Owned | ReserveOutcome::Consumed => {
                return InjectAttempt::NotSent(SOURCE_OWNED);
            }
            ReserveOutcome::HolderChanged => return InjectAttempt::NotSent(HOLDER_CHANGED),
            ReserveOutcome::Backlog => return InjectAttempt::NotSent(QUEUE_NONEMPTY),
            ReserveOutcome::Unavailable => return InjectAttempt::NotSent(MAILBOX_UNAVAILABLE),
        };
        #[cfg(test)]
        test_hook::owner_crash(input.channel);
        // The GUID names the holder's episode, with this paste's nonce, before the pane can take it.
        let bound = match &reply {
            Some((reply, episode)) => reply.bind_episode(episode, Some(&input.nonce)).await,
            None => true,
        };
        let effect = tokio::task::spawn_blocking({
            let (input, session, turn_id) = (input.clone(), session.clone(), turn_id.clone());
            move || {
                if !bound {
                    InjectAttempt::NotSent(imsg_reply::UNBOUND)
                } else if let Some(native) = native_turn {
                    run_codex(
                        &herdr,
                        (&session, &transcript, &native),
                        turn_id,
                        message,
                        &input,
                    )
                } else {
                    herdr::run(&herdr, &session, &transcript, turn_id, &input)
                }
            }
        });
        let attempt = match effect.await {
            Ok(attempt) => attempt,
            // The effect panicked outside its catch_unwind or never started, so it recorded nothing.
            Err(_) => unconfirmed(&input, &session, turn_id, "executor_failed"),
        };
        // A refused paste leaves its episode before its queue entry exists; unbound, nothing queues.
        let rebound = match (&attempt, &reply) {
            (InjectAttempt::NotSent(_), Some((reply, episode))) => {
                let queued = handback.message_id.get();
                bound && reply.hand_back(episode, &input.nonce, queued).await
            }
            _ => true,
        };
        let attempt = match attempt {
            // The dropped ticket's reservation counts as gone; nothing reached the pane or queue.
            InjectAttempt::NotSent(_) if !rebound => {
                drop(ticket);
                InjectAttempt::HandbackFailed(imsg_reply::UNBOUND)
            }
            InjectAttempt::NotSent(veto) => {
                let source = [handback.message_id.get()];
                let handed = mailbox.hand_back_injected_input(ticket, handback, persistence);
                #[cfg(test)]
                let handed = test_hook::hand_back(input.channel, handed);
                match handed.await {
                    Ok(events) => {
                        let apply = crate::services::discord::apply_queue_exit_feedback;
                        apply(&shared, channel_id, &events).await;
                        crate::services::discord::queue_io::waiting_inputs::record_cancelled(
                            &shared, channel_id, &events,
                        )
                        .await;
                        InjectAttempt::HandedBack {
                            turn_id: queued_turn,
                            veto,
                        }
                    }
                    Err(reason) => {
                        if reason == HANDBACK_NOT_WRITTEN {
                            let notice =
                                crate::services::discord::queue_io::input_persistence_refusal_notice;
                            notice(&shared, channel_id, &source).await;
                        }
                        InjectAttempt::HandbackFailed(reason)
                    }
                }
            }
            delivered => {
                let outcome = match delivered {
                    InjectAttempt::Injected { .. } => InjectionOutcome::Observed,
                    _ => InjectionOutcome::Unconfirmed,
                };
                let settle = InjectionSettlement::Delivered(outcome);
                let _ = mailbox
                    .settle_injected_input(ticket, settle, persistence)
                    .await;
                // Recorded whatever the settle answered, so a restart still finds it.
                if let Some(message) = message {
                    if outcome == InjectionOutcome::Observed {
                        catch_up_race::confirmed(
                            &shared,
                            &provider,
                            channel_id,
                            &handback.source_message_queued_generations(),
                        )
                        .await;
                    } else {
                        record_terminal(&provider, channel_id, message, outcome).await;
                    }
                }
                delivered
            }
        };
        // A handed-back message now waits in the queue, so the drain must not see it claimed.
        drop((guard, transition));
        // Ending the reservation may release a drain it withheld.
        let kick = crate::services::discord::queue_io::schedule_post_enqueue_idle_queue_kick;
        kick(shared, provider, channel_id);
        attempt
    }
}

/// Records an injected message in the provider file; a failure only loses replay protection.
async fn record_terminal(
    provider: &ProviderKind,
    channel: ChannelId,
    message: MessageId,
    outcome: InjectionOutcome,
) {
    let (provider, now_ms) = (provider.clone(), chrono::Utc::now().timestamp_millis());
    let record =
        move || inject_disposition::record_terminal(&provider, channel, message, outcome, now_ms);
    match tokio::task::spawn_blocking(record).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(%error, "injected input not recorded"),
        Err(error) => tracing::warn!(%error, "injected input record panicked"),
    }
}

pub(in crate::services::discord) struct Input {
    pub(in crate::services::discord) channel: u64,
    pub(in crate::services::discord) provider: String,
    pub(in crate::services::discord) source: String,
    pub(in crate::services::discord) author: String,
    pub(in crate::services::discord) name: String,
    pub(in crate::services::discord) text: String,
    pub(in crate::services::discord) nonce: String,
}

/// The Codex pane effect: `target` is the session, its rollout and the model turn read as open.
fn run_codex(
    pane: &HerdrTarget,
    (session, rollout, target_turn): (&str, &std::path::Path, &str),
    turn_id: Option<String>,
    message: Option<MessageId>,
    input: &Input,
) -> InjectAttempt {
    let nonce = &input.nonce;
    let request = codex_inject::Request {
        session,
        rollout,
        source: &input.source,
        author: &input.author,
        name: &input.name,
        nonce,
        text: &input.text,
        target_turn,
    };
    let ledger = CodexLedger {
        session,
        nonce,
        target_turn,
        message,
    };
    let inject = || crate::services::codex::herdr_turn::busy::inject(pane, &request, &ledger);
    // A panic may come after the paste, so it is reported like any later failure.
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(inject));
    let alert = |detail| unconfirmed(input, session, turn_id.clone(), detail);
    match outcome {
        Ok(codex_inject::Outcome::NotSent(veto)) => InjectAttempt::NotSent(codex_veto_name(veto)),
        Ok(codex_inject::Outcome::Injected) => {
            tracing::info!(
                channel_id = input.channel,
                tmux_session = %session,
                nonce = %nonce,
                target_turn,
                "busy Codex paste and Enter sent"
            );
            InjectAttempt::Injected { turn_id }
        }
        Ok(codex_inject::Outcome::Unconfirmed(detail)) => alert(codex_unconfirmed_name(detail)),
        Err(_) => alert("executor_failed"),
    }
}

fn unconfirmed(
    input: &Input,
    session: &str,
    turn_id: Option<String>,
    detail: &'static str,
) -> InjectAttempt {
    let payload = serde_json::json!({
        "detail": detail,
        "nonce": input.nonce,
        "source": input.source,
        "tmux_session": session,
        "turn_id": turn_id,
    });
    tracing::warn!(
        channel_id = input.channel,
        %payload,
        "busy turn injection unconfirmed; nothing was queued"
    );
    crate::services::observability::events::record_simple(
        "busy_inject_unconfirmed",
        Some(input.channel),
        Some(&input.provider),
        payload,
    );
    InjectAttempt::Unconfirmed { turn_id, detail }
}

#[cfg(test)]
pub(crate) mod test_hook;

#[cfg(all(test, unix))]
mod catch_up_race_tests;
