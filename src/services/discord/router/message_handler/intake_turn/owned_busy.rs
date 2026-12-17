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

fn held_source(observation: &BusyObservation) -> Failure {
    if observation.output_not_ready() {
        return Failure::output_not_ready();
    }
    let detail = observation.held_reason().map_or_else(
        || SOURCE_HELD.to_owned(),
        |reason| format!("{SOURCE_HELD}: {reason}"),
    );
    let cause = if observation.source_authority_busy() {
        Cause::SourceAuthorityBusy
    } else {
        Cause::PaneUnavailable
    };
    Failure::veto(NoKey::new(cause, detail))
}

pub(super) async fn handoff(
    (mailbox, pool): (&ChannelMailboxHandle, Option<sqlx::PgPool>),
    provider: &ProviderKind,
    (channel, front): (u64, Front),
    runtime: Option<&Shared>,
    (row, origin): (InflightTurnState, InputOrigin),
) -> (Attempt, Option<u64>) {
    let id = ChannelId::new(channel);
    retry_front(mailbox, front, |front| {
        let (pool, row) = (pool.clone(), row.clone());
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
                return Err(Failure::veto(NoKey::new(
                    Cause::WriterBoot,
                    "writer_boot_held",
                )));
            }
            if runtime.is_some_and(|shared| {
                crate::services::discord::queue_io::input_owner::ingress::restart_held(shared, id)
            }) {
                return Err(Failure::veto(NoKey::new(
                    Cause::RestartRecovery,
                    "restart_recovery",
                )));
            }
            let _transition = transition.transpose().map_err(|_| {
                Failure::veto(NoKey::new(Cause::SessionSwitch, "session_transition_busy"))
            })?;
            hand_running(
                (mailbox.clone(), pool, provider.clone(), runtime.cloned()),
                row,
                (front, origin),
            )
            .await
        }
    })
    .await
}

pub(super) fn transient_refusal(error: &Failure) -> bool {
    matches!(
        error.proof(),
        Refusal::BeforeKey(Cause::TurnChanged | Cause::WriterBusy | Cause::SourceAuthorityBusy)
    )
}

pub(super) async fn retry_front<F: std::future::Future<Output = Attempt>>(
    mailbox: &ChannelMailboxHandle,
    front: Front,
    mut attempt: impl FnMut(Front) -> F,
) -> (Attempt, Option<u64>) {
    use tokio::time::{Duration, Instant};
    let mut result = Box::pin(attempt(front.clone())).await;
    let limit = Instant::now() + Duration::from_millis(300);
    let mut latest_grant = None;
    for pause in [30, 60, 120] {
        if !result.as_ref().is_err_and(transient_refusal) {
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
) -> Result<Option<Registration>, Failure> {
    if *provider != ProviderKind::Claude || matches!(host, TurnHost::Tmux) {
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
        return Err(Failure::before_key(reason));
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
                    .map_err(Failure::before_key)?;
                return Ok(Some(registered));
            }
            Err(error) => error,
        }
    } else {
        held_source(&observation)
    };
    let channel = ChannelId::new(channel);
    decided(channel, "hold", error.as_str(), &observation);
    if let Some(shared) = shared {
        hold(
            (shared, provider, source_hold(&observation), &error),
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
        let eligible = match provider {
            ProviderKind::Claude if !fresh => true,
            ProviderKind::Claude | ProviderKind::Codex => {
                matches!(owner.origin, InputOrigin::Discord | InputOrigin::Imessage)
            }
            _ => false,
        };
        if owner.late.own_turn || !eligible {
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
        if dead_bound::record(&host)
            .is_some_and(crate::services::herdr_launch::retire::recovered_missing)
        {
            owner.recovery.mark();
        }
        let observation = if fresh || *provider == ProviderKind::Codex {
            if !matches!(host, TurnHost::Herdr(_)) {
                return Ok((Some(owner), true));
            }
            if let Some(read) = dead_bound::execution_alive(&host)
                && !tokio::task::spawn_blocking(read).await.unwrap_or(false)
            {
                BusyObservation::only(BusyState::Held)
            } else {
                return Ok((Some(owner.finish_reobservation().await?), true));
            }
        } else {
            claude_handoff::observe_busy(channel.get(), session, &host, &shared.token_hash)
        };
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
                if !observation.output_not_ready()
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
                decided(channel, "hold", error.as_str(), &observation);
                hold(
                    (shared, provider, source_hold(&observation), &error),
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
                owner.defer(error);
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
            (settled, None),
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
        let (refusal, reason, probe) = match recovery {
            Ok(()) => return Ok((Some(self.finish_reobservation().await?), false)),
            Err(Refused(reason)) => {
                decided(channel, "discard", &reason, observation);
                let failure = super::super::start_failure::Failure::owner(&self);
                // Nothing reached the provider: the refusal settles as a non-send, never a success.
                let refused = match failure.fail(Some(shared.clone()), channel, reason).await {
                    Ok(_) => Failure::before_key(super::super::start_failure::RECOVERY_REFUSED),
                    Err(error) => Failure::before_key(error),
                };
                self.defer(refused);
                return Err(());
            }
            Err(Reobserve(reason)) => (
                Failure::dead_bound_recovery(&reason),
                reason,
                recovery_probe(
                    host,
                    observation,
                    shared.pg_pool.as_ref(),
                    &self.mailbox,
                    self.front(),
                ),
            ),
            Err(Retry(reason)) => (
                Failure::veto(NoKey::new(Cause::DeadBoundRetry, &reason)),
                reason,
                None,
            ),
        };
        decided(channel, "hold", &reason, observation);
        // When the exact read cannot be built, re-resolve on the next look.
        let probe = probe.unwrap_or_else(|| Box::new(|| Screen::Ready));
        hold(
            (shared, provider, HoldKind::Identity, &refusal),
            &self.mailbox,
            channel,
            self.front(),
            Some(probe),
            true,
        )
        .await;
        self.defer(refusal);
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
    (origin, own_turn): (InputOrigin, bool),
    mailbox: &ChannelMailboxHandle,
    front: &Front,
    legacy: impl FnOnce() -> Result<Registration, Failure>,
) -> Result<Registration, Failure> {
    if turn.force_fresh || *turn.provider != ProviderKind::Claude || own_turn {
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
    reason: &Failure,
) {
    let channel = ChannelId::new(turn.channel_id);
    let at = (
        turn.channel_id,
        turn.cancel.turn_nonce().map(str::to_string),
    );
    let probe = recoverable_probe(turn.host, observation, turn.pool, mailbox, Some(front))
        .map(|probe| unwound(turn.provider.clone(), probe, mailbox.clone(), at));
    let handle = tokio::runtime::Handle::current();
    decided(channel, "hold", reason.as_str(), observation);
    if let Some(shared) = turn.shared {
        handle.block_on(hold(
            (shared, turn.provider, source_hold(observation), reason),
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
) -> Result<Registration, Failure> {
    let unavailable = || Failure::veto(NoKey::new(Cause::PaneUnavailable, SOURCE_HELD));
    if observation.output_not_ready() {
        return Err(held_source(&observation));
    }
    let transcript = observation
        .transcript()
        .and_then(|path| path.to_str())
        .ok_or_else(unavailable)?;
    let native = observation.session_id().ok_or_else(unavailable)?;
    let target = observation.target().ok_or_else(unavailable)?;
    let source = observation.source().ok_or_else(unavailable)?;
    let herdr = observation.herdr().ok_or_else(unavailable)?;
    let mut registered = Registration::observed(
        mailbox,
        (provider.as_str(), origin, true),
        (host, session, Some((transcript, Some(native)))),
        &front.1,
        None,
    )
    .map_err(|failure| {
        if failure.proof().surely_unsent() {
            failure
        } else {
            Failure::before_key(String::from(failure))
        }
    })?;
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
    (shared, provider, kind, refusal): (&Shared, &ProviderKind, HoldKind, &Failure),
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
            provider,
            channel,
            std::slice::from_ref(&front.1),
            &[],
            &Err(refusal.clone()),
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
    let guard = watch_guard(pool, host, mailbox.clone(), front)?;
    Some(guard(if observation.herdr().is_some() {
        observation.probe()
    } else {
        let alive = dead_bound::execution_alive(host)?;
        Box::new(move || {
            if alive() {
                Screen::Ready
            } else {
                Screen::Unknown
            }
        })
    }))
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
