//! Owned busy admission shared by the early and late entries.
use super::*;
use crate::services::claude_tui::host_input::busy::{BusyObservation, BusyState};
use crate::services::discord::queue_io::input_owner::{claude_handoff, held_watch};

#[path = "owned_busy/missing_watch.rs"]
mod missing_watch;
pub(super) use missing_watch::guard as watch_guard;
#[path = "owned_busy/dead_bound.rs"]
pub(in crate::services::discord) mod dead_bound;

const SOURCE_HELD: &str = "busy_target_identity_unavailable";

enum HoldKind {
    Observe,
    Readiness,
    Identity,
}

fn source_hold(observation: &BusyObservation) -> HoldKind {
    if observation.state() == BusyState::Held {
        HoldKind::Readiness
    } else {
        HoldKind::Observe
    }
}

fn held_source(observation: &BusyObservation) -> String {
    let reason = match observation.held_reason() {
        Some("output_not_ready") => "output_not_ready".into(),
        Some(reason) => format!("{SOURCE_HELD}: {reason}"),
        None => SOURCE_HELD.into(),
    };
    effect::unsent(reason)
}

fn restart_holds_channel(
    shared: &crate::services::discord::SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> bool {
    use std::sync::atomic::Ordering::Acquire;
    let restart = &shared.restart;
    if restart.restart_pending.load(Acquire) {
        return true;
    }
    if restart.reconcile_done.load(Acquire) {
        return false;
    }
    if restart.recovering_channels.contains_key(&channel)
        || shared.catch_up_scan_in_progress.contains_key(&channel)
        || shared.catch_up_retry_pending.contains_key(&channel)
    {
        return true;
    }
    match crate::services::discord::inflight::load_inflight_state_read_only_result(
        provider,
        channel.get(),
    ) {
        Ok(None) => false,
        Ok(Some(row)) => {
            row.provider != provider.as_str()
                || row.channel_id != channel.get()
                || row.born_generation == 0
                || row.born_generation != restart.current_generation
                || row.restart_mode.is_some()
                || row.terminal_receipt.is_some()
        }
        Err(_) => true,
    }
}

pub(super) async fn handoff(
    (mailbox, pool): (&ChannelMailboxHandle, Option<sqlx::PgPool>),
    provider: &ProviderKind,
    (channel, front): (u64, Front),
    runtime: Option<&Shared>,
) -> (Result<(), String>, Option<u64>) {
    let id = ChannelId::new(channel);
    retry_front(mailbox, front, |front| {
        let pool = pool.clone();
        async move {
            let transition =
                runtime.map(|shared| shared.session_transition_locks.lock(id).try_lock_owned());
            if runtime.is_some_and(|shared| {
                crate::services::discord::queue_io::input_owner::restart_gate::inflight(
                    provider.as_str(),
                    &shared.token_hash,
                    channel,
                )
            }) {
                hold_start(mailbox, id, &front).await;
                return Err(WRITER_HELD.into());
            }
            if runtime.is_some_and(|shared| restart_holds_channel(shared, provider, id)) {
                return Err(effect::unsent("restart_recovery".into()));
            }
            let _transition = transition
                .transpose()
                .map_err(|_| effect::unsent("session_transition_busy".into()))?;
            hand_busy(
                (mailbox.clone(), pool),
                provider.clone(),
                (channel, front),
                runtime.cloned(),
            )
            .await
        }
    })
    .await
}

pub(super) fn transient_refusal(detail: &str) -> bool {
    matches!(
        detail,
        "NotSent(\"LockContended\")"
            | "NotSent(\"TurnChanged\")"
            | "NotSent(\"busy_target_identity_unavailable: source_authority_busy\")"
    )
}

pub(super) async fn retry_front<F: std::future::Future<Output = Result<(), String>>>(
    mailbox: &ChannelMailboxHandle,
    front: Front,
    mut attempt: impl FnMut(Front) -> F,
) -> (Result<(), String>, Option<u64>) {
    use tokio::time::{Duration, Instant};
    let mut result = Box::pin(attempt(front.clone())).await;
    let limit = Instant::now() + Duration::from_millis(300);
    let mut latest_grant = None;
    for pause in [30, 60, 120] {
        if !result
            .as_ref()
            .is_err_and(|detail| transient_refusal(detail))
        {
            break;
        }
        let due = Instant::now() + Duration::from_millis(pause);
        if due >= limit {
            break;
        }
        tokio::time::sleep_until(due).await;
        if Instant::now() >= limit {
            break;
        }
        if !mailbox.cancel_token().await.is_ok_and(|token| {
            token.is_none_or(|token| !token.cancelled.load(std::sync::atomic::Ordering::Acquire))
        }) {
            break;
        }
        let expected = front.clone();
        let granted = mailbox
            .v2_request(move |slot| {
                if Instant::now() >= limit {
                    return Ok(None);
                }
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                let Some(next) = owner
                    .front()
                    .filter(|next| same_front(&expected, Some(next)))
                else {
                    return Ok(None);
                };
                if owner.front_outstanding()
                    || owner.retry_waiting_for_recheck(&next)
                    || !owner.take_held(next.1.message_id)
                    || !owner.grant_front(&next)?
                {
                    return Ok(None);
                }
                Ok(owner.grant_number_of(&next).map(|number| (next, number)))
            })
            .await;
        let Ok(Some((next, number))) = granted else {
            break;
        };
        latest_grant = Some(number);
        if Instant::now() >= limit {
            break;
        }
        result = Box::pin(attempt(next)).await;
    }
    (result, latest_grant)
}

/// A managed running turn keeps its inflight cursor while hooks move the verified native source.
pub(super) async fn running(
    shared: Option<&Shared>,
    mailbox: &ChannelMailboxHandle,
    (provider, origin): (&ProviderKind, InputOrigin),
    (channel, session, host): (u64, &str, &TurnHost),
    front: &Front,
) -> Result<Option<Registration>, String> {
    if *provider != ProviderKind::Claude
        || !origin.joins_running_turn()
        || matches!(host, TurnHost::Tmux)
    {
        return Ok(None);
    }
    let observation = claude_handoff::observe_busy(
        channel,
        session,
        host,
        shared.map_or("", |shared| shared.token_hash.as_str()),
    );
    if observation.state() == BusyState::Idle && observation.transcript().is_none() {
        let channel = ChannelId::new(channel);
        let reason = "turn_completion_pending";
        decided(channel, "wait", reason, &observation);
        hold_start(mailbox, channel, front).await;
        return Err(reason.into());
    }
    let error = if matches!(observation.state(), BusyState::Busy | BusyState::Idle) {
        match prepare(
            mailbox.clone(),
            provider,
            origin,
            host,
            session,
            front,
            observation.clone(),
        ) {
            Ok(registered) => {
                finish_identity_hold(mailbox, front)
                    .await
                    .map_err(effect::unsent)?;
                return Ok(Some(registered));
            }
            Err(error) => error,
        }
    } else {
        held_source(&observation)
    };
    let channel = ChannelId::new(channel);
    decided(channel, "hold", &error, &observation);
    if let Some(shared) = shared {
        hold(
            (shared, source_hold(&observation), error.as_str()),
            mailbox,
            channel,
            front,
            recoverable_probe(
                host,
                &observation,
                shared.pg_pool.as_ref(),
                mailbox,
                Some(front),
            ),
            !transient_refusal(&error),
        )
        .await;
    } else {
        hold_start(mailbox, channel, front).await;
        if let Some(probe) = recoverable_probe(host, &observation, None, mailbox, Some(front)) {
            held_watch::arm(
                channel.get(),
                held_front(probe, mailbox.clone(), front.clone()),
            );
        }
    }
    Err(error)
}

impl OwnerTurn {
    pub(in crate::services::discord) async fn early(
        shared: &Shared,
        provider: &ProviderKind,
        channel: ChannelId,
        session: Option<&str>,
        key: Option<&str>,
        owner: Option<Self>,
        (fresh, transition): (bool, &tokio::sync::OwnedMutexGuard<()>),
    ) -> Result<(Option<Self>, bool), ()> {
        let Some(owner) = owner else {
            return Ok((None, true));
        };
        if fresh || *provider != ProviderKind::Claude || !owner.origin.joins_running_turn() {
            return Ok((Some(owner), true));
        }
        #[cfg(any(test, feature = "test-support"))]
        probes::observed(channel.get(), false);
        let Some(session) = session.filter(|session| !session.is_empty()) else {
            return Ok((Some(owner), true));
        };
        let host = crate::services::turn_host::for_turn(
            shared.pg_pool.as_ref(),
            provider,
            channel.get(),
            key,
        )
        .await;
        let observation =
            claude_handoff::observe_busy(channel.get(), session, &host, &shared.token_hash);
        if let TurnHost::Herdr(plan) = &host
            && let Some(row) = &plan.row
            && let crate::db::dispatched_sessions::hosted_execution::HostedRecord::Known(record) =
                &row.record
            && crate::services::herdr_launch::retire::recovered_missing(record)
        {
            owner.recovery.mark();
        }
        let state = observation.state();
        match state {
            BusyState::Legacy => return Ok((Some(owner), true)),
            BusyState::Idle if matches!(&host, TurnHost::Herdr(_)) => {
                return Ok((Some(owner.finish_reobservation().await?), false));
            }
            BusyState::Idle => return Ok((Some(owner), false)),
            _ => {}
        }
        let registered = if state == BusyState::Held {
            Err(held_source(&observation))
        } else {
            prepare(
                owner.mailbox.clone(),
                provider,
                owner.origin,
                &host,
                session,
                owner.front(),
                observation.clone(),
            )
        };
        let registered = match registered {
            Ok(registered) => registered,
            Err(error) => {
                if observation.held_reason() != Some("output_not_ready")
                    && owner.mailbox.has_active_turn().await == Ok(false)
                {
                    return owner
                        .recover_or_discard(
                            shared,
                            (provider, channel, key, session),
                            (&host, transition),
                            &observation,
                        )
                        .await;
                }
                decided(channel, "hold", &error, &observation);
                hold(
                    (shared, source_hold(&observation), error.as_str()),
                    &owner.mailbox,
                    channel,
                    owner.front(),
                    recoverable_probe(
                        &host,
                        &observation,
                        shared.pg_pool.as_ref(),
                        &owner.mailbox,
                        Some(owner.front()),
                    ),
                    true,
                )
                .await;
                owner.defer_before_submit(&error);
                return Err(());
            }
        };
        let OwnerTurn {
            claim,
            settled,
            runtime,
            ..
        } = owner.finish_reobservation().await?;
        let runtime = runtime.or_else(|| Some(shared.clone()));
        let _ = paste_busy(
            (shared.pg_pool.clone(), provider.clone(), runtime),
            (channel.get(), session.to_string(), host),
            claim,
            registered,
            settled,
        )
        .await;
        Err(())
    }

    async fn recover_or_discard(
        self,
        shared: &Shared,
        (provider, channel, key, session): (&ProviderKind, ChannelId, Option<&str>, &str),
        (host, transition): (&TurnHost, &tokio::sync::OwnedMutexGuard<()>),
        observation: &BusyObservation,
    ) -> Result<(Option<Self>, bool), ()> {
        use dead_bound::DeadBound::{Refused, Reobserve, Retry};
        let marked = self.recovery.clone();
        let recovery = dead_bound::recover(
            shared,
            (provider, channel, key, session),
            host,
            &self.mailbox,
            dead_bound::LeaseRef::Borrow(transition),
            move || marked.mark(),
        )
        .await;
        let (reason, probe) = match recovery {
            Ok(()) => return Ok((Some(self.finish_reobservation().await?), false)),
            Err(Refused(reason)) => {
                decided(channel, "discard", &reason, observation);
                let failure = super::super::start_failure::Failure::owner(&self);
                // Nothing reached the provider: the refusal settles as a non-send, never a success.
                let refused = match failure.fail(Some(shared.clone()), channel, reason).await {
                    Ok(_) => super::super::start_failure::RECOVERY_REFUSED.to_string(),
                    Err(error) => effect::unsent(error),
                };
                let _ = self.settled.send(Err(refused));
                return Err(());
            }
            Err(Reobserve(reason)) => (
                reason,
                recovery_probe(
                    host,
                    observation,
                    shared.pg_pool.as_ref(),
                    &self.mailbox,
                    self.front(),
                ),
            ),
            Err(Retry(reason)) => (reason, None),
        };
        decided(channel, "hold", &reason, observation);
        // When the exact read cannot be built, re-resolve on the next look.
        let probe = probe.unwrap_or_else(|| Box::new(|| Screen::Ready));
        hold(
            (shared, HoldKind::Identity, reason.as_str()),
            &self.mailbox,
            channel,
            self.front(),
            Some(probe),
            true,
        )
        .await;
        self.defer_before_submit(&reason);
        Err(())
    }

    async fn finish_reobservation(self) -> Result<Self, ()> {
        if let Err(error) = finish_identity_hold(&self.mailbox, self.front()).await {
            self.defer_before_submit(&error);
            return Err(());
        }
        Ok(self)
    }

    pub(in crate::services::discord) async fn legacy_diagnostic(
        self,
        shared: &Shared,
        provider: &ProviderKind,
        channel: ChannelId,
        (session, key): (Option<String>, Option<String>),
        (dir, native): (&str, Option<String>),
    ) {
        let host = crate::services::turn_host::for_turn(
            shared.pg_pool.as_ref(),
            provider,
            channel.get(),
            key.as_deref(),
        )
        .await;
        let live = session
            .as_deref()
            .filter(|session| {
                *provider == ProviderKind::Claude
                    && claude_handoff::observe_busy(
                        channel.get(),
                        session,
                        &host,
                        &shared.token_hash,
                    )
                    .state()
                        == BusyState::Legacy
            })
            .and_then(|session| {
                super::super::super::tui_followup::claude_followup_transcript(
                    Some(dir),
                    native.as_deref(),
                    Some(session),
                )
            })
            .zip(session);
        match live {
            Some((transcript, session)) => {
                self.into_busy_pane(
                    (shared.pg_pool.clone(), provider.clone()),
                    (channel.get(), session, key),
                    (transcript.display().to_string(), native),
                )
                .await;
            }
            None => self.defer_before_submit("hosted_tui_busy_pre_submit"),
        }
    }
}

pub(super) fn late(
    turn: &StreamingTurn<'_>,
    origin: InputOrigin,
    mailbox: &ChannelMailboxHandle,
    front: &Front,
    legacy: impl FnOnce() -> Result<Registration, String>,
) -> Result<Registration, String> {
    if turn.force_fresh || *turn.provider != ProviderKind::Claude || !origin.joins_running_turn() {
        return legacy();
    }
    #[cfg(any(test, feature = "test-support"))]
    probes::observed(turn.channel_id, true);
    let Some(session) = turn.tmux_session_name.filter(|session| !session.is_empty()) else {
        return legacy();
    };
    let observation = claude_handoff::observe_busy(
        turn.channel_id,
        session,
        turn.host,
        turn.shared
            .map(|shared| shared.token_hash.as_str())
            .unwrap_or_default(),
    );
    match observation.state() {
        BusyState::Legacy | BusyState::Idle => legacy(),
        BusyState::Held => {
            let reason = held_source(&observation);
            hold_late(turn, mailbox, front, &observation, &reason);
            Err(reason)
        }
        BusyState::Busy => {
            let registered = prepare(
                mailbox.clone(),
                turn.provider,
                origin,
                turn.host,
                session,
                front,
                observation.clone(),
            );
            if let Err(reason) = &registered {
                hold_late(turn, mailbox, front, &observation, reason);
            }
            registered
        }
    }
}

fn hold_late(
    turn: &StreamingTurn<'_>,
    mailbox: &ChannelMailboxHandle,
    front: &Front,
    observation: &BusyObservation,
    reason: &str,
) {
    let channel = ChannelId::new(turn.channel_id);
    let at = (
        turn.channel_id,
        turn.cancel.turn_nonce().map(str::to_string),
    );
    let probe = recoverable_probe(turn.host, observation, turn.pool, mailbox, Some(front))
        .map(|probe| unwound(turn.provider.clone(), probe, mailbox.clone(), at));
    let handle = tokio::runtime::Handle::current();
    decided(channel, "hold", reason, observation);
    if let Some(shared) = turn.shared {
        handle.block_on(hold(
            (shared, source_hold(observation), reason),
            mailbox,
            channel,
            front,
            probe,
            true,
        ));
    } else {
        handle.block_on(hold_start(mailbox, channel, front));
        if let Some(probe) = probe {
            held_watch::arm(turn.channel_id, probe);
        }
    }
}

fn prepare(
    mailbox: ChannelMailboxHandle,
    provider: &ProviderKind,
    origin: InputOrigin,
    host: &TurnHost,
    session: &str,
    front: &Front,
    observation: BusyObservation,
) -> Result<Registration, String> {
    let unavailable = || effect::unsent(SOURCE_HELD.into());
    if observation.held_reason() == Some("output_not_ready") {
        return Err(effect::unsent("output_not_ready".into()));
    }
    let transcript = observation
        .transcript()
        .and_then(|path| path.to_str())
        .ok_or_else(unavailable)?;
    let native = observation.session_id().ok_or_else(unavailable)?;
    let target = observation.target().ok_or_else(unavailable)?;
    let source = observation.source().ok_or_else(unavailable)?;
    let herdr = observation.herdr().ok_or_else(unavailable)?;
    #[cfg(any(test, feature = "test-support"))]
    probes::before_registration(front.1.channel_id);
    let mut registered = Registration::observed(
        mailbox,
        (provider.as_str(), origin, true),
        (host, session, Some((transcript, Some(native)))),
        &front.1,
        None,
    )
    .map_err(effect::unsent)?;
    if registered.phase != target::Phase::Busy || registered.attempt["target"] != target {
        return Err(unavailable());
    }
    registered.attempt["source"] = source;
    registered.transcript = transcript.into();
    registered.herdr = Some(herdr);
    registered.until_done = None;
    registered.observation = Some(observation);
    Ok(registered)
}

pub(super) fn unwound(
    provider: ProviderKind,
    mut read: crate::services::claude_tui::host_input::busy::BusyProbe,
    mailbox: ChannelMailboxHandle,
    (channel, nonce): (u64, Option<String>),
) -> crate::services::claude_tui::host_input::busy::BusyProbe {
    use crate::services::discord::inflight::load_inflight_state_read_only_result as row_now;
    Box::new(move || match read() {
        Screen::Ready => {
            let active = futures::executor::block_on(mailbox.has_active_turn());
            let own = |row: &crate::services::discord::inflight::InflightTurnState| {
                nonce.is_some() && row.turn_nonce == nonce
            };
            match (active, row_now(&provider, channel)) {
                (Ok(false), Ok(row)) if !row.as_ref().is_some_and(own) => Screen::Ready,
                _ => Screen::Unknown,
            }
        }
        read => read,
    })
}

async fn finish_identity_hold(mailbox: &ChannelMailboxHandle, front: &Front) -> Result<(), String> {
    let front = front.clone();
    mailbox
        .v2_request(move |slot| {
            slot.as_mut()
                .ok_or("V2 not adopted")?
                .finish_identity_hold(&front)
        })
        .await
}

/// Holds the front and gives the readiness deadline to the watch that owns it; an identity hold
/// gets that deadline too, so the hold ends by one delivery or one unsent settlement.
async fn hold(
    (shared, kind, reason): (&Shared, HoldKind, &str),
    mailbox: &ChannelMailboxHandle,
    channel: ChannelId,
    front: &Front,
    probe: Option<crate::services::claude_tui::host_input::busy::BusyProbe>,
    mark: bool,
) {
    let pre_key_hold =
        crate::services::claude_tui::owner_input::pre_key_hold_enabled(channel.get());
    let drive = drive(shared, channel);
    if matches!(kind, HoldKind::Identity) {
        held_watch::readiness::hold_identity(drive.clone(), front).await;
    } else {
        hold_start(mailbox, channel, front).await;
        if pre_key_hold && matches!(kind, HoldKind::Readiness) {
            held_watch::readiness::hold(drive.clone(), front).await;
        }
    }
    if mark {
        super::super::super::busy_retry::note_busy_result(
            shared,
            &ProviderKind::Claude,
            channel,
            std::slice::from_ref(&front.1),
            &[],
            &Err(if effect::surely_unsent(reason) {
                reason.to_owned()
            } else {
                effect::unsent(reason.into())
            }),
        )
        .await;
    }
    let Some(probe) = probe else {
        return;
    };
    held_watch::arm(
        channel.get(),
        held_front(probe, mailbox.clone(), front.clone()),
    );
    if !pre_key_hold && matches!(kind, HoldKind::Readiness) {
        held_watch::readiness::hold(drive.clone(), front).await;
    }
    held_watch::watch(drive, front.1.message_id);
}

/// One line per busy-entry disposition, so a discard or hold can be traced without its notice.
fn decided(channel: ChannelId, decision: &str, reason: &str, observation: &BusyObservation) {
    tracing::info!(
        channel_id = channel.get(),
        decision,
        reason,
        screen = ?observation.state(),
        held_reason = observation.held_reason(),
        "herdr busy entry decision"
    );
}

fn recoverable_probe(
    host: &TurnHost,
    observation: &BusyObservation,
    pool: Option<&sqlx::PgPool>,
    mailbox: &ChannelMailboxHandle,
    front: Option<&Front>,
) -> Option<crate::services::claude_tui::host_input::busy::BusyProbe> {
    observation.herdr()?;
    watch_guard(pool, host, mailbox.clone(), front).map(|guard| guard(observation.probe()))
}

fn recovery_probe(
    host: &TurnHost,
    observation: &BusyObservation,
    pool: Option<&sqlx::PgPool>,
    mailbox: &ChannelMailboxHandle,
    front: &Front,
) -> Option<crate::services::claude_tui::host_input::busy::BusyProbe> {
    use crate::services::discord::herdr_terminate::root_replaced::current;
    let TurnHost::Herdr(plan) = host else {
        return None;
    };
    let row = plan.row.as_ref()?.clone();
    let pool = pool?.clone();
    let mut read = recoverable_probe(host, observation, Some(&pool), mailbox, Some(front))?;
    Some(Box::new(move || {
        let screen = read();
        // A replaced row needs a fresh intake decision even if its old pane never looks Idle.
        if screen != Screen::Ready && futures::executor::block_on(current(&pool, &row)).is_err() {
            return Screen::Ready;
        }
        screen
    }))
}

fn same_front(expected: &Front, current: Option<&Front>) -> bool {
    current.is_some_and(|current| {
        current.0 == expected.0
            && current.1.message_id == expected.1.message_id
            && current.1.queued_generation == expected.1.queued_generation
    })
}

fn held_front(
    mut read: crate::services::claude_tui::host_input::busy::BusyProbe,
    mailbox: ChannelMailboxHandle,
    expected: Front,
) -> crate::services::claude_tui::host_input::busy::BusyProbe {
    Box::new(move || {
        let owns = || {
            futures::executor::block_on(
                mailbox.v2_request(|slot| Ok(slot.as_ref().and_then(|owner| owner.front()))),
            )
            .map(|front| same_front(&expected, front.as_ref()))
        };
        match owns() {
            Ok(false) => return Screen::Gone,
            Err(_) => return Screen::Unknown,
            _ => {}
        }
        let screen = read();
        match owns() {
            Ok(true) => screen,
            Ok(false) => Screen::Gone,
            Err(_) => Screen::Unknown,
        }
    })
}

#[cfg(any(test, feature = "test-support"))]
type DrivePassObserver = std::sync::Arc<dyn Fn() + Send + Sync>;

#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
struct DriveObservation {
    results: Vec<String>,
    pass: Option<DrivePassObserver>,
}

#[cfg(any(test, feature = "test-support"))]
type DriveResults = std::collections::HashMap<u64, DriveObservation>;
#[cfg(any(test, feature = "test-support"))]
static DRIVE_RESULTS: std::sync::LazyLock<Mutex<DriveResults>> =
    std::sync::LazyLock::new(Default::default);

#[cfg(any(test, feature = "test-support"))]
pub(super) fn note_drive_result(channel: u64, result: &Result<(), String>) {
    DRIVE_RESULTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .entry(channel)
        .or_default()
        .results
        .push(format!("{result:?}"));
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn observe_settlement(channel: u64, previous: Option<Owed>) -> Option<Owed> {
    previous.map(|previous| {
        let observed: Owed = std::sync::Arc::new(move || {
            let previous = previous.clone();
            Box::pin(async move {
                previous().await;
                let pass = {
                    let mut all = DRIVE_RESULTS
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    let observed = all.entry(channel).or_default();
                    observed.results.push("loop-settled".into());
                    observed.pass.clone()
                };
                if let Some(pass) = pass {
                    pass();
                }
            })
        });
        observed
    })
}

#[cfg(any(test, feature = "test-support"))]
mod probes {
    use super::*;

    impl OwnerTurn {
        pub(in crate::services::discord) fn drive_results(channel: u64) -> Vec<String> {
            DRIVE_RESULTS
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(&channel)
                .map(|observed| observed.results.clone())
                .unwrap_or_default()
        }

        pub(in crate::services::discord) fn set_drive_pass_observer(
            channel: u64,
            observer: Option<DrivePassObserver>,
        ) -> Option<DrivePassObserver> {
            let mut all = DRIVE_RESULTS
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            std::mem::replace(&mut all.entry(channel).or_default().pass, observer)
        }

        #[cfg(any(test, feature = "test-support"))]
        pub(in crate::services::discord) fn probes(channel: u64) -> (usize, usize) {
            COUNTS
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(&channel)
                .copied()
                .unwrap_or_default()
        }

        #[cfg(any(test, feature = "test-support"))]
        pub(in crate::services::discord) fn pause_late(
            channel: u64,
        ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
            let (entered, observed) = std::sync::mpsc::channel();
            let (release, wait) = std::sync::mpsc::channel();
            PAUSES
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .insert(channel, (entered, wait));
            (observed, release)
        }
    }

    type BeforeRegistration = Option<(u64, Box<dyn FnOnce()>)>;
    thread_local! {
        static BEFORE_REGISTRATION: std::cell::RefCell<BeforeRegistration> = const {
            std::cell::RefCell::new(None)
        };
    }

    impl OwnerTurn {
        pub(in crate::services::discord) fn before_busy_registration(
            channel: u64,
            action: impl FnOnce() + 'static,
        ) {
            BEFORE_REGISTRATION.with_borrow_mut(|slot| *slot = Some((channel, Box::new(action))));
        }
    }

    pub(super) fn before_registration(channel: Option<u64>) {
        let action = BEFORE_REGISTRATION
            .with_borrow_mut(|slot| slot.take_if(|(expected, _)| Some(*expected) == channel));
        if let Some((_, action)) = action {
            action();
        }
    }

    static COUNTS: std::sync::LazyLock<Mutex<std::collections::HashMap<u64, (usize, usize)>>> =
        std::sync::LazyLock::new(Default::default);

    type Pause = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);

    static PAUSES: std::sync::LazyLock<Mutex<std::collections::HashMap<u64, Pause>>> =
        std::sync::LazyLock::new(Default::default);

    pub(super) fn observed(channel: u64, late: bool) {
        {
            let mut counts = COUNTS.lock().unwrap_or_else(|error| error.into_inner());
            let counts = counts.entry(channel).or_default();
            if late {
                counts.1 += 1;
            } else {
                counts.0 += 1;
            }
        }
        if !late {
            return;
        }
        let pause = PAUSES
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&channel);
        if let Some((entered, release)) = pause {
            let _ = entered.send(());
            let _ = release.recv_timeout(std::time::Duration::from_secs(20));
        }
    }
}

#[cfg(test)]
#[path = "owned_busy_missing_tests.rs"]
mod missing_tests;
