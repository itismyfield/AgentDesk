//! The owner branch: a channel registered with the input owner hands its input effect to the
//! owner's pump instead of a provider driver, and no refusal falls back to that driver.
use std::path::PathBuf;
use std::sync::Mutex;

use super::StreamingTurn;
use crate::services::claude_tui::busy_inject::Screen;
use crate::services::claude_tui::host_input::BusyOperation;
use crate::services::claude_tui::host_input::busy::BusyObservation;
use crate::services::claude_tui::{busy_inject, owner_input as scope};
use crate::services::discord::inflight::{InflightTurnState, load_inflight_state_read_only};
use crate::services::discord::queue_io::decision_drain;
use crate::services::discord::queue_io::input_owner::claude_handoff::{self, bound_herdr};
use crate::services::discord::queue_io::input_owner::drive::{
    Drive, Front, FrontClaim, Handoff, Settled as Owed, claim_turn,
};
use crate::services::discord::queue_io::input_owner::effect::{
    self, BusyClaude, BusyCodex, BusyCodexHerdr, Clock, CodexInput, Completion, PreparedPayload,
};
use crate::services::discord::queue_io::input_owner::origin::{Execution, InputOrigin};
use crate::services::discord::queue_io::input_owner::{
    delay_notice, held_watch, pump, restart_seed, target,
};
use crate::services::discord::router::intake_dispatch::WRITER_HELD;
use crate::services::platform::tmux::PaneLiveness;
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::session_host::HerdrTarget;
use crate::services::tui_o::cutover::intake_route::{self, IntakeRoute};
use crate::services::turn_host::TurnHost;
use crate::services::turn_orchestrator::{ChannelMailboxHandle, PendingQueueItem};
use poise::serenity_prelude::MessageId;
use serde_json::{Value, json};
mod native_input;
use native_input::submit;

mod busy_source;
mod busy_turn;
mod cold_retry;
pub(super) mod held_effects;
#[path = "../intake_turn/owned_busy.rs"]
pub(in crate::services::discord) mod owned_busy;

/// What the owner verified about a channel's target before its turn reached dispatch.
pub(super) struct Registration {
    native: Option<native_input::Producer>,
    mailbox: ChannelMailboxHandle,
    execution: Execution,
    origin: InputOrigin,
    phase: target::Phase,
    /// The attempt as prepared; a created execution's own target and source replace these.
    attempt: serde_json::Value,
    sources: Vec<String>,
    transcript: PathBuf,
    /// The tmux program the busy pane is written through.
    program: PathBuf,
    /// A Herdr pane's gate and its physical writer `socket_path#pane_id`.
    herdr: Option<(HerdrTarget, String)>,
    author: String,
    name: String,
    clock: Clock,
    timing: &'static busy_inject::Timing,
    /// The provider's observer of the AI turn an idle submit starts; returns once that turn ends.
    until_done: Option<UntilDone>,
    /// Only a successfully settled write may attach its native input to this birth episode.
    native_pin_submitted: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    observation: Option<BusyObservation>,
    recovery: super::start_failure::MissingRecovery,
}

/// Reads an idle submit's AI turn to its end on the turn's sender and returns its outcome.
pub(super) type UntilDone = Box<dyn FnOnce() -> Result<(), String> + Send>;

impl Registration {
    /// A front's registration read from what its turn observes: host verdict, tmux spawn marker or
    /// Bound Herdr row, live transcript. Without a live execution under the channel's account it is
    /// Absent, whatever `busy`.
    pub(super) fn observed(
        mailbox: ChannelMailboxHandle,
        kind: (&str, InputOrigin, bool),
        at: (&TurnHost, &str, Option<(&str, Option<&str>)>),
        original: &PendingQueueItem,
        until_done: Option<UntilDone>,
    ) -> Result<Self, String> {
        Self::read_as(mailbox, kind, at, original, (until_done, None))
    }

    /// As `observed`; a tmux pane whose liveness its caller already read is registered as read.
    fn read_as(
        mailbox: ChannelMailboxHandle,
        (provider, origin, busy): (&str, InputOrigin, bool),
        (host, session, live): (&TurnHost, &str, Option<(&str, Option<&str>)>),
        original: &PendingQueueItem,
        (until_done, read): (Option<UntilDone>, Option<bool>),
    ) -> Result<Self, String> {
        let herdr = match host {
            TurnHost::Herdr(plan) => bound_herdr(plan),
            _ => None,
        };
        // A pane kept after its process exited is no live execution; an unknown answer refuses.
        let alive = match (host, read) {
            (TurnHost::Tmux, Some(alive)) => alive,
            (TurnHost::Tmux, None) => match crate::services::platform::tmux::pane_liveness(session)
            {
                PaneLiveness::Live => !other_account(provider, session),
                PaneLiveness::DeadOrAbsent => false,
                PaneLiveness::ProbeError => return Err("NotSent(\"pane_unobserved\")".into()),
            },
            _ => herdr.is_some(),
        };
        let phase = match (alive, busy) {
            (false, _) => target::Phase::Absent,
            (true, true) => target::Phase::Busy,
            (true, false) => target::Phase::Idle,
        };
        // An Absent attempt's target and source are the created execution's, set by its launch.
        let target = match (&herdr, phase) {
            (_, target::Phase::Absent) => Value::Null,
            (Some((_, _, target)), _) => target.clone(),
            (None, _) => scope::created_tmux_target(provider, session)?,
        };
        let source = match live.filter(|_| phase != target::Phase::Absent) {
            Some((path, Some(session_id))) => {
                use std::os::unix::fs::MetadataExt;
                let meta = std::fs::metadata(path).map_err(|error| error.to_string())?;
                json!({"kind":"existing","session_id":session_id,"transcript":path,
                    "file":[meta.dev(), meta.ino()],"offset":meta.len()})
            }
            _ => json!({"kind":"pre_source","expected_session_id":null,
                "expected_transcript":null,"binding_watermark":null}),
        };
        let sources = match original.source_message_ids.as_slice() {
            [] => vec![original.message_id.to_string()],
            ids => ids.iter().map(u64::to_string).collect(),
        };
        Ok(Self {
            native: None,
            mailbox,
            execution: Execution::LocalTui,
            origin,
            phase,
            attempt: json!({"nonce":busy_inject::fresh_nonce(),"provider":provider,
                "target":target,"source":source}),
            sources,
            transcript: live.map_or_else(PathBuf::new, |(path, _)| path.into()),
            program: "tmux".into(),
            herdr: herdr.map(|(pane, writer, _)| (pane, writer)),
            author: original.author_id.to_string(),
            name: format!("discord:{}", original.author_id),
            clock: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis().max(0) as u64),
            timing: &busy_inject::TIMING,
            until_done,
            native_pin_submitted: None,
            observation: None,
            recovery: Default::default(),
        })
    }
}

/// A tmux pane under another account than its channel's: no execution of this channel, so its
/// driver replaces it as the live path does, and nothing is written into it.
fn other_account(provider: &str, session: &str) -> bool {
    let Some(kind) = ProviderKind::from_str(provider) else {
        return false;
    };
    let overlay = crate::services::discord::org_schema::overlay_from_tmux_session(kind, session);
    let matches = crate::services::tmux_common::tmux_session_auth_profile_matches;
    overlay.is_ok_and(|overlay| !matches(session, &overlay.profile_id))
}

/// The channel's owner drive: a front goes into the turn that runs, else to `idle`, the start of
/// a turn that claims it.
pub(in crate::services::discord) fn owner_drive(
    (mailbox, pool): (ChannelMailboxHandle, Option<sqlx::PgPool>),
    (provider, channel): (ProviderKind, u64),
    idle: Handoff,
    runtime: Option<Shared>,
) -> std::sync::Arc<Drive> {
    let (busy, owed) = (
        mailbox.clone(),
        (mailbox.clone(), provider.as_str().to_string()),
    );
    let drains = pool.clone();
    let notice = runtime.clone().map(delay_notice::DelayNotice::discord);
    let hold_bound = runtime.clone().map(|shared| (shared, provider.clone()));
    #[cfg(unix)]
    let restart = runtime.clone();
    let handoff: Handoff = std::sync::Arc::new(move |front| {
        let (mailbox, pool, provider, idle, runtime) = (
            busy.clone(),
            pool.clone(),
            provider.clone(),
            idle.clone(),
            runtime.clone(),
        );
        #[cfg(unix)]
        let settle = (runtime.clone(), front.1.message_id);
        let handoff = async move {
            use crate::services::discord::queue_io::input_ingress as ingress;
            let original = front.clone();
            #[cfg(unix)]
            if runtime.as_ref().is_some_and(|shared| {
                crate::services::discord::queue_io::input_owner::restart_gate::inflight(
                    provider.as_str(),
                    &shared.token_hash,
                    channel,
                )
            }) {
                hold_start(&mailbox, ChannelId::new(channel), &front).await;
                return Err(WRITER_HELD.into());
            }
            #[cfg(unix)]
            if let Some(settled) =
                crate::services::discord::router::intake_dispatch::fail_writer_front(
                    runtime.as_ref(),
                    &mailbox,
                    &provider,
                    channel,
                    &front,
                )
                .await
            {
                return settled;
            }
            if crate::services::discord::router::intake_dispatch::writer_boot_held(
                runtime.as_ref(),
                &provider,
                channel,
                poise::serenity_prelude::MessageId::new(front.1.message_id),
            )
            .await
            {
                let id = ChannelId::new(channel);
                let probe = bootstrap_probe(runtime.as_ref(), &provider, channel, None).await;
                if let Some(probe) = probe {
                    held_watch::arm(channel, probe);
                }
                hold_start(&mailbox, id, &front).await;
                #[cfg(any(test, feature = "test-support"))]
                crate::services::discord::queue_io::cancel_backstop_test_support::owner_boot_hold_finished(
                    id, front.1.message_id,
                );
                if crate::services::tui_o::writer::host::channel_accepts(channel)
                    && intake_route::for_input_placement(provider.as_str(), channel).await
                        == IntakeRoute::Gateway
                    && let Some(shared) = &runtime
                {
                    wake(shared, id);
                }
                return Err(WRITER_HELD.into());
            }
            let granted = original.clone();
            let grant = mailbox
                .v2_request(move |slot| {
                    Ok(slot
                        .as_ref()
                        .and_then(|owner| owner.grant_number_of(&granted)))
                })
                .await?;
            let kept = front_context(&mailbox, &front).await?;
            let origin = InputOrigin::from_context(kept.as_ref());
            let synthetic = !origin.is_person();
            // Only a person's input opens a handoff; every other start except an effort
            // continuation is still judged under one that stands, by the session it runs under.
            let start = match &kept {
                Some(context) if synthetic => claude_handoff::Start::Kept(context),
                _ => claude_handoff::Start::Person,
            };
            let shared = runtime.as_ref();
            // A handoff's own hold and the first start after it settle below like any other result.
            let handoff = match origin {
                InputOrigin::EffortContinue => Ok(false),
                _ => {
                    claude_handoff::prepare(shared, &mailbox, &provider, channel, &front, start)
                        .await
                }
            };
            let handed = |front| {
                decision_drain::hand_front(pool.as_ref(), &mailbox, kept.as_ref(), front, |front| {
                    idle(front)
                })
            };
            let result = match handoff {
                Err(error) => Err(error),
                Ok(true) if !synthetic => handed(front).await,
                Ok(_) => match mailbox.has_active_turn().await {
                    Ok(active) => {
                        let row_hold = start_wait::durable_hold(&provider, channel);
                        if row_hold == Some(Screen::Unknown) && (active || shared.is_none()) {
                            held_watch::readiness::start_clock(
                                &mailbox,
                                channel,
                                &original,
                                Screen::Unknown,
                            )
                            .await;
                            Err(TARGET_WAITS.into())
                        } else if active || (kept.is_none() && row_hold == Some(Screen::ActiveTurn))
                        {
                            async {
                                let row = managed_busy_row(
                                    shared,
                                    &mailbox,
                                    &provider,
                                    channel,
                                    &front,
                                    kept.as_ref(),
                                )
                                .await?;
                                let busy = |front| {
                                    let live = (
                                        mailbox.clone(),
                                        pool.clone(),
                                        provider.clone(),
                                        runtime.clone(),
                                    );
                                    async move {
                                        let _transition =
                                            busy_transition(live.3.as_ref(), channel)?;
                                        hand_running(live, row, (front, origin)).await
                                    }
                                };
                                decision_drain::hand_front(
                                    pool.as_ref(),
                                    &mailbox,
                                    kept.as_ref(),
                                    front,
                                    busy,
                                )
                                .await
                            }
                            .await
                        } else if shared.is_none() && row_hold == Some(Screen::ActiveTurn) {
                            held_watch::readiness::start_clock(
                                &mailbox,
                                channel,
                                &original,
                                Screen::ActiveTurn,
                            )
                            .await;
                            Err(TARGET_WAITS.into())
                        } else {
                            handed(front).await
                        }
                    }
                    Err(unreachable) => Err(format!("{unreachable:?}")),
                },
            };
            #[cfg(any(test, feature = "test-support"))]
            owned_busy::note_drive_result(channel, &result);
            let refusal = result.as_ref().err().map(String::as_str);
            let held_grant = grant.filter(|_| {
                refusal.is_some_and(|error| {
                    error == TARGET_WAITS || ingress::Hold::from_refusal(error).is_some()
                })
            });
            let prefer_person = synthetic
                && origin != InputOrigin::EffortContinue
                && matches!(refusal, Some(TARGET_WAITS | BOOTSTRAP_WAITS));
            if held_grant.is_some() || prefer_person {
                let held = original.clone();
                mailbox
                    .v2_request(move |slot| {
                        let owner = slot.as_mut().ok_or("V2 not adopted")?;
                        if let Some(grant) = held_grant {
                            owner.hold_unclaimed_front(&held, grant)?;
                        }
                        if prefer_person {
                            owner.prefer_person(&held)?;
                        }
                        Ok(())
                    })
                    .await?;
            }
            if !synthetic && let Some(shared) = &runtime {
                let shared = (shared, &provider);
                held_effects::settle(shared, &mailbox, channel, &original, &result).await;
            }
            #[cfg(any(test, feature = "test-support"))]
            root_recovery_probe::observe_root_recovery_handoff(
                channel,
                original.1.message_id,
                &result,
            );
            result
        };
        #[cfg(unix)]
        let handoff = crate::services::discord::queue_io::input_owner::early_pending::after_handoff(
            settle.0, channel, settle.1, handoff,
        );
        Box::pin(handoff)
    });
    let settled: Option<Owed> = drains.map(|pool| {
        let settled: Owed = std::sync::Arc::new(move || {
            let (pool, (mailbox, provider)) = (pool.clone(), owed.clone());
            // A restart left unfinished (its end unproven, its continuation unconfirmed) is
            // carried on whenever the drive runs out of fronts.
            #[cfg(unix)]
            if let Some(shared) = &restart {
                let restart = crate::services::discord::commands::effort_restart::kick;
                restart(shared, ChannelId::new(channel));
            }
            Box::pin(async move {
                let drain = crate::services::discord::queue_io::input_owner::notice::drain;
                let drain = drain(&pool, &mailbox, &provider, channel).await;
                if let Err(error) = drain {
                    tracing::warn!(channel_id = channel, %error, "owner notices stay owed");
                }
            })
        });
        settled
    });
    #[cfg(any(test, feature = "test-support"))]
    let settled = owned_busy::observe_settlement(
        channel,
        root_recovery_probe::observe_settlement(channel, settled),
    );
    let drive = Drive {
        mailbox,
        channel,
        handoff,
        settled,
        notice,
    };
    crate::services::discord::hold_bound::attach(drive, hold_bound)
}

/// The context kept with the exact front; read failures stay unsent.
async fn front_context(
    mailbox: &ChannelMailboxHandle,
    (ticket, original): &Front,
) -> Result<Option<serde_json::Value>, String> {
    match ticket {
        Some(ticket) => {
            mailbox
                .v2_admission_context(original.clone(), ticket.clone())
                .await
        }
        None => Ok(None),
    }
}

/// A front into the running turn whose inflight row names the pane; the grant is spent only for a
/// live busy pane, and the drive waits for the input's settlement, not the AI turn.
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) async fn hand_busy(
    (mailbox, pool): (ChannelMailboxHandle, Option<sqlx::PgPool>),
    provider: ProviderKind,
    (channel, front): (u64, Front),
    runtime: Option<Shared>,
) -> Result<(), String> {
    let kept = front_context(&mailbox, &front).await?;
    let origin = InputOrigin::from_context(kept.as_ref());
    let row = managed_busy_row(
        runtime.as_ref(),
        &mailbox,
        &provider,
        channel,
        &front,
        kept.as_ref(),
    )
    .await?;
    hand_running((mailbox, pool, provider, runtime), row, (front, origin)).await
}

async fn managed_busy_row(
    shared: Option<&Shared>,
    mailbox: &ChannelMailboxHandle,
    provider: &ProviderKind,
    channel: u64,
    front: &Front,
    kept: Option<&Value>,
) -> Result<InflightTurnState, String> {
    let row = load_inflight_state_read_only(provider, channel);
    let Some(context) = kept else {
        return row.ok_or_else(unobserved);
    };
    let (Some(shared), Some(row)) = (shared, row) else {
        held_watch::readiness::start_clock(mailbox, channel, front, Screen::ActiveTurn).await;
        return Err(TARGET_WAITS.into());
    };
    let id = ChannelId::new(channel);
    let origin = InputOrigin::from_context(kept);
    preclaim_wait::before_claim(shared, id, front).await?;
    if origin == InputOrigin::Routine {
        let http = shared
            .serenity_http_or_token_fallback()
            .ok_or(r#"NotSent("discord_unavailable")"#)?;
        start_wait::checked_context(shared, (id, &http), mailbox, front).await?;
    }
    if can_join(shared, id, context, front).await {
        let wanted = if origin == InputOrigin::Decision {
            crate::services::discord::adk_session::turn_session_key(shared, id, provider).await
        } else {
            super::super::headless_turn::owner_start_session_key(shared, id, context).await
        };
        let same_pane = origin == InputOrigin::Decision
            || matches!(
                super::super::headless_turn::owner_start_pane(shared, id, context).await,
                Ok(Some((logical, _))) if row.tmux_session_name.as_deref() == Some(logical.as_str())
            );
        if same_pane && wanted.is_some() && row.session_key == wanted {
            return Ok(row);
        }
    }
    held_watch::readiness::start_clock(mailbox, channel, front, Screen::ActiveTurn).await;
    Err(TARGET_WAITS.into())
}

async fn hand_running(
    (mailbox, pool, provider, runtime): (
        ChannelMailboxHandle,
        Option<sqlx::PgPool>,
        ProviderKind,
        Option<Shared>,
    ),
    expected: InflightTurnState,
    (front, origin): (Front, InputOrigin),
) -> Result<(), String> {
    let channel = expected.channel_id;
    let row = load_inflight_state_read_only(&provider, channel)
        .filter(|row| {
            row.turn_nonce == expected.turn_nonce
                && row.user_msg_id == expected.user_msg_id
                && row.session_key == expected.session_key
                && row.tmux_session_name == expected.tmux_session_name
        })
        .ok_or_else(unobserved)?;
    let session = row.tmux_session_name.clone().ok_or_else(unobserved)?;
    let host = crate::services::turn_host::for_turn(
        pool.as_ref(),
        &provider,
        channel,
        row.session_key.as_deref(),
    )
    .await;
    let live = busy_source::live_source(&provider, &host, &session, &row);
    submit_busy_front(
        (mailbox, pool, provider, runtime),
        (channel, session, host),
        (front, origin),
        live,
        (Some(row), true),
    )
    .await
}

async fn submit_busy_front(
    (mailbox, pool, provider, runtime): (
        ChannelMailboxHandle,
        Option<sqlx::PgPool>,
        ProviderKind,
        Option<Shared>,
    ),
    (channel, session, host): (u64, String, TurnHost),
    (front, origin): (Front, InputOrigin),
    live: Option<(String, Option<String>)>,
    (row, managed): (Option<InflightTurnState>, bool),
) -> Result<(), String> {
    let observed = owned_busy::running(
        runtime.as_ref(),
        &mailbox,
        (&provider, origin),
        (channel, &session, &host),
        &front,
    )
    .await?;
    let live = live
        .as_ref()
        .map(|(path, native)| (path.as_str(), native.as_deref()));
    let at = (&host, session.as_str(), live);
    let kind = (provider.as_str(), origin, true);
    let owner = observed
        .map(Ok)
        .unwrap_or_else(|| Registration::observed(mailbox.clone(), kind, at, &front.1, None))
        .map_err(|error| {
            if effect::surely_unsent(&error) {
                error
            } else {
                effect::unsent(format!("busy_target_identity_unavailable: {error}"))
            }
        })?;
    if owner.phase != target::Phase::Busy {
        return Err(unobserved());
    }
    let active = mailbox.cancel_token().await.map_err(|_| unobserved())?;
    let holder = if matches!(origin, InputOrigin::Discord | InputOrigin::Imessage) {
        None
    } else {
        match (active.as_ref(), row.as_ref()) {
            (Some(token), Some(row))
                if busy_holder_open(token)
                    && token
                        .turn_nonce()
                        .is_some_and(|nonce| row.turn_nonce.as_deref() == Some(nonce)) =>
            {
                Some(token.clone())
            }
            (None, _) if !managed => None,
            _ => return Err(unobserved()),
        }
    };
    let claim = claim_turn(&mailbox, front.1.message_id, &front).await?;
    let claim = claim.ok_or(r#"NotSent("front_not_granted")"#)?;
    // The running turn's token learns the attempt before its paste can land a row.
    if let (Some(row), Some(active), Some(attempt)) = (row, active, owner.attempt["nonce"].as_str())
        && owner.observation.as_ref().is_none_or(|source| {
            source.state() != crate::services::claude_tui::host_input::busy::BusyState::Idle
        })
        && active
            .turn_nonce()
            .is_some_and(|nonce| row.turn_nonce.as_deref() == Some(nonce))
        && !active.native_stop.is_completed()
    {
        crate::services::discord::inflight::record_native_busy_child(&row, &active, attempt);
    }
    let (settled, answer) = tokio::sync::oneshot::channel();
    let thread = paste_busy(
        (pool, provider, runtime),
        (channel, session, host),
        claim,
        owner,
        (settled, holder),
    )
    .await;
    match (answer.await, thread) {
        (Ok(settlement), _) => settlement,
        (Err(_), Some(thread)) => thread.await.map_err(|error| error.to_string())?,
        (Err(_), None) => Err(unobserved()),
    }
}

fn busy_transition(
    shared: Option<&Shared>,
    channel: u64,
) -> Result<Option<tokio::sync::OwnedMutexGuard<()>>, String> {
    use crate::services::discord::queue_io::input_ingress as ingress;
    let Some(shared) = shared else {
        return Ok(None);
    };
    if let Some(hold) = ingress::ingress_hold(shared, false) {
        let reason = match hold {
            ingress::Hold::RestartRecovery => "restart_recovery",
            _ => "upload_materialization_failed",
        };
        return Err(effect::unsent(reason.into()));
    }
    shared
        .session_transition_locks
        .lock(ChannelId::new(channel))
        .try_lock_owned()
        .map(Some)
        .map_err(|_| effect::unsent("session_transition_busy".into()))
}

async fn can_join(shared: &Shared, channel: ChannelId, context: &Value, front: &Front) -> bool {
    let kind = InputOrigin::from_context(Some(context));
    !kind.requires_restart_boundary()
        && super::super::headless_turn::can_reuse_owner_pane(
            shared,
            channel,
            context,
            &front.1.text,
        )
        .await
}

fn busy_holder_open(token: &CancelToken) -> bool {
    !token.cancelled.load(std::sync::atomic::Ordering::Acquire) && !token.native_stop.is_completed()
}

fn unobserved() -> String {
    "NotSent(\"busy_turn_unobserved\")".to_string()
}

/// Runs the busy effect for a claimed front on a blocking thread that answers `settled` once the
/// input settled; a body that cannot be built answers there too and starts no thread.
async fn paste_busy(
    (pool, provider, runtime): (Option<sqlx::PgPool>, ProviderKind, Option<Shared>),
    (channel, session, host): (u64, String, TurnHost),
    claim: FrontClaim,
    owner: Registration,
    (settled, holder): (Settled, Option<std::sync::Arc<CancelToken>>),
) -> Option<tokio::task::JoinHandle<Result<(), String>>> {
    let mut head = claim.front().1.clone();
    if owner.origin == InputOrigin::Imessage
        && head.reply_context.is_none()
        && let Some(ticket) = claim.front().0.clone()
    {
        let context = owner
            .mailbox
            .v2_admission_context(head.clone(), ticket)
            .await;
        match context {
            Ok(Some(context)) => {
                head.reply_context = crate::services::imsg_reply::with_started_contract(
                    None,
                    context["source"].as_str(),
                    context.get("metadata"),
                );
            }
            Ok(None) => {}
            Err(error) => {
                let _ = settled.send(Err(effect::unsent(error)));
                return None;
            }
        }
    }
    let mut bodies = Vec::new();
    for item in std::iter::once(&head).chain(claim.followers()) {
        match super::super::input_payload::busy_body(channel, item, pool.as_ref()).await {
            Ok(body) => bodies.push(body),
            Err(error) => {
                let _ = settled.send(Err(error));
                return None;
            }
        }
    }
    let payload = bodies.join("\n\n");
    if let Some(shared) = &runtime
        && let Some(http) = shared.serenity_http_or_token_fallback()
    {
        for item in std::iter::once(&head).chain(claim.followers()) {
            crate::services::discord::router::intake_dispatch::watch_notice_sources(
                (shared, &http),
                &provider,
                ChannelId::new(channel),
                MessageId::new(item.message_id),
                item.source_message_ids.iter().copied().map(MessageId::new),
            );
        }
    }
    let timing = crate::logging::intake_timing::carry();
    Some(tokio::task::spawn_blocking(move || {
        let _timing = timing.entered();
        if holder
            .as_ref()
            .is_some_and(|token| !busy_holder_open(token))
        {
            let refusal = unobserved();
            let _ = settled.send(Err(refusal.clone()));
            return Err(refusal);
        }
        let turn = busy_turn::build(
            pool.as_ref(),
            runtime.as_ref(),
            &provider,
            &payload,
            &session,
            &host,
            channel,
        );
        execute_front(turn, std::sync::mpsc::channel().0, claim, owner, settled)
    }))
}

/// A front the drive granted and the owner claimed, carried by value to the turn that starts it,
/// with the drive's answer once that input settled.
pub(in crate::services::discord) struct OwnerTurn {
    mailbox: ChannelMailboxHandle,
    runtime: Option<Shared>,
    claim: FrontClaim,
    settled: Settled,
    /// Where the front came from, read from the provenance its admission kept.
    origin: InputOrigin,
    /// What the start's headless turn knows of its pane for the late native read.
    late: LateRead,
    pub(super) recovery: super::start_failure::MissingRecovery,
    refusal: std::sync::Arc<Mutex<Option<crate::services::turn_host::HerdrRefusal>>>,
}

/// Whether the start's session id names the pane it writes to, and whether its fresh or snapshot
/// runtime-binding clear waits for that pane to read idle.
#[derive(Clone, Copy, Default)]
pub(in crate::services::discord) struct LateRead {
    native_start: bool,
    own_pane: bool,
    clear_binding: bool,
}

impl OwnerTurn {
    pub(super) fn mailbox(&self) -> &ChannelMailboxHandle {
        &self.mailbox
    }
    pub(super) fn claim(&self) -> &FrontClaim {
        &self.claim
    }
    pub(in crate::services::discord) fn refused(
        &self,
        refusal: crate::services::turn_host::HerdrRefusal,
    ) {
        *self.refusal.lock().unwrap_or_else(|e| e.into_inner()) = Some(refusal);
    }

    pub(in crate::services::discord) fn read_late(&mut self, own_pane: bool, clear_binding: bool) {
        self.late = LateRead {
            native_start: true,
            own_pane,
            clear_binding,
        };
    }

    pub(in crate::services::discord) fn front(&self) -> &Front {
        self.claim.front()
    }

    /// No effect began: leave the original at the owner's front until another real wake.
    pub(in crate::services::discord) fn defer_before_submit(self, reason: &str) {
        let _ = self.settled.send(Err(effect::unsent(reason.into())));
    }

    /// The input finished locally with no provider turn: it leaves the queue and the drive goes on.
    pub(in crate::services::discord) async fn complete_locally(self) {
        let claimed = (self.claim.front().clone(), self.claim.number());
        let followers = self.claim.followers().len();
        let done = self.mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            owner.complete_claimed_locally((&claimed.0, claimed.1), followers)
        });
        let _ = self.settled.send(done.await);
    }

    /// A pane running a turn AgentDesk did not start takes the claimed front now, through the busy
    /// entry; the row the input produces decides who answers, and the drive hears its settlement.
    pub(in crate::services::discord) async fn into_busy_pane(
        self,
        (pool, provider): (Option<sqlx::PgPool>, ProviderKind),
        (channel, session, key): (u64, String, Option<String>),
        (transcript, session_id): (String, Option<String>),
    ) {
        let OwnerTurn {
            mailbox,
            runtime,
            claim,
            settled,
            origin,
            ..
        } = self;
        let for_turn = crate::services::turn_host::for_turn;
        let host = for_turn(pool.as_ref(), &provider, channel, key.as_deref()).await;
        let live = Some((transcript.as_str(), session_id.as_deref()));
        let kind = (provider.as_str(), origin, true);
        let at = (&host, session.as_str(), live);
        let observed =
            Registration::observed(mailbox, kind, at, &claim.front().1, None).and_then(|owner| {
                (owner.phase == target::Phase::Busy)
                    .then_some(owner)
                    .ok_or_else(unobserved)
            });
        let owner = match observed {
            Ok(owner) => owner,
            Err(error) => {
                if let Some(shared) = runtime.as_ref() {
                    let originals: Vec<_> = std::iter::once(claim.front().1.clone())
                        .chain(claim.followers().iter().cloned())
                        .collect();
                    super::super::busy_retry::note_busy_result(
                        shared,
                        &provider,
                        ChannelId::new(channel),
                        &originals,
                        &[],
                        &Err(error.clone()),
                    )
                    .await;
                }
                return drop(settled.send(Err(error)));
            }
        };
        let at = (channel, session, host);
        let _ = paste_busy((pool, provider, runtime), at, claim, owner, (settled, None)).await;
    }
}

type Shared = std::sync::Arc<crate::services::discord::SharedData>;
type ChannelId = poise::serenity_prelude::ChannelId;

/// The channel's owner drive: a front goes into the running turn, else starts its own.
fn drive(shared: &Shared, channel: ChannelId) -> std::sync::Arc<Drive> {
    let starts = std::sync::Arc::clone(shared);
    let idle: Handoff = std::sync::Arc::new(move |front| {
        Box::pin(start_idle(std::sync::Arc::clone(&starts), channel, front))
    });
    let at = (shared.mailbox(channel), shared.pg_pool.clone());
    owner_drive(
        at,
        (shared.provider.clone(), channel.get()),
        idle,
        Some(shared.clone()),
    )
}

/// Wakes the channel's owner drive.
pub(in crate::services::discord) fn wake(shared: &Shared, channel: ChannelId) {
    #[cfg(any(test, feature = "test-support"))]
    crate::services::discord::queue_io::cancel_backstop_test_support::record_owner_wake(channel);
    #[cfg(any(test, feature = "test-support"))]
    if crate::services::discord::queue_io::cancel_backstop_test_support::run_owner_wake_for_tests(
        channel,
    ) {
        return;
    }
    crate::services::discord::queue_io::input_owner::drive::wake(drive(shared, channel));
}

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) fn wake_drive_for_test(shared: &Shared, channel: ChannelId) {
    crate::services::discord::queue_io::input_owner::drive::wake(drive(shared, channel));
}

/// A headless start on a target the owner takes: its reservation's original is admitted under
/// that turn's ticket, then the drive wakes; `None` leaves the start to its legacy path.
pub(in crate::services::discord) async fn admit_start(
    shared: &Shared,
    channel: ChannelId,
    (turn_id, text): (&str, &str),
    mut provenance: serde_json::Value,
) -> Option<crate::services::discord::queue_io::input_ingress::Intake> {
    use crate::services::discord::queue_io::input_ingress::{self as ingress, Intake};
    use crate::services::discord::queue_io::input_owner::start;
    let execution = ingress::execution(&shared.provider, channel.get());
    if !execution.owner_takes(InputOrigin::HttpStart) {
        return None;
    }
    match ingress::adopt(shared, &shared.provider, channel).await {
        Ok(true) => {}
        Ok(false) => return None,
        Err(error) => return Some(Intake::Rejected(error)),
    }
    let (original, ticket) = match start::original(
        &shared.mailbox(channel),
        (turn_id, channel.get(), text),
        &mut provenance,
    )
    .await
    {
        Ok(original) => original,
        Err(error) => return Some(Intake::Rejected(error)),
    };
    let at = (execution, InputOrigin::from_context(Some(&provenance)));
    let ready = std::future::ready(Ok(()));
    start::admit_synthetic(
        drive(shared, channel),
        at,
        (&original, ticket),
        provenance,
        ready,
    )
    .await
}

pub(in crate::services::discord) async fn recover(shared: &Shared, channel: ChannelId) {
    native_input::recover(shared, channel).await;
}

mod pending_attached;
#[cfg(test)]
pub(super) use pending_attached::admits as admits_lineage;
mod preclaim_wait;
#[path = "owner_input_start_wait.rs"]
mod start_wait;

enum Wait {
    Go,
    Join(Option<NativeTarget>),
    Event(Screen),
    Watch(Screen, held_watch::ScreenProbe),
    Reject(String),
}

async fn start_waits(shared: &Shared, channel: ChannelId, context: &Value, join: bool) -> Wait {
    use crate::services::discord::receipt_settle::settle_marked_row;
    use crate::services::discord::recovery_engine::{herdr_row_end, herdr_server_replaced};
    use crate::services::discord::turn_finalizer::native_prepare::boot_ready;
    use crate::services::discord::turn_presence::activity::{Activity, activity_now};
    if !boot_ready(shared, channel).await {
        // An earlier execution may exit without retiring or changing its native input's ledger.
        let shared = shared.clone();
        let read = move || {
            if tokio::runtime::Handle::current().block_on(boot_ready(&shared, channel)) {
                Screen::Ready
            } else {
                Screen::Unknown
            }
        };
        return Wait::Watch(Screen::Unknown, Box::new(read));
    }
    let (provider, id) = (&shared.provider, channel.get());
    let mut hold = start_wait::durable_hold(provider, id);
    if hold == Some(Screen::Unknown) && settle_marked_row(shared, provider, id).await {
        // A concurrent successor keeps its own hold.
        hold = start_wait::durable_hold(provider, id);
    }
    if hold == Some(Screen::Unknown) {
        start_wait::wake_after_row(shared, channel);
        herdr_server_replaced::demand(shared, id);
        herdr_row_end::request_row_end(shared, provider, channel, herdr_row_end::RowEndAsk::Input);
        return Wait::Event(Screen::Unknown);
    }
    match start_wait::observe(shared, channel, context).await {
        start_wait::Observed::Legacy => {}
        // The driver preserves a known host refusal as a typed, confirmed non-send.
        start_wait::Observed::Refused => return Wait::Go,
        start_wait::Observed::Native(Screen::Ready) if hold.is_some() => {
            return Wait::Event(Screen::ActiveTurn);
        }
        observed => return start_wait::wait(observed, shared, channel, context, join),
    }
    let target = match start_target(shared, channel, context).await {
        Ok(target) => target,
        Err(_) => return named_wait(shared, channel, context),
    };
    if crate::services::tui_o::turn_mode::transcript_turns(id)
        && target.as_ref().is_none_or(|target| target.own_pane)
    {
        match activity_now(shared, provider, channel).await.activity {
            Activity::Busy if !join || target.is_none() => return Wait::Event(Screen::ActiveTurn),
            Activity::Unknown => return Wait::Event(Screen::Unknown),
            Activity::Busy => {}
            Activity::Idle if hold.is_none() => return Wait::Go,
            Activity::Idle => return Wait::Event(Screen::ActiveTurn),
        }
    }
    match target {
        Some(target) => native_wait(provider, target, join, hold.is_some()),
        None if hold.is_some() => Wait::Event(Screen::ActiveTurn),
        None => Wait::Go,
    }
}

/// The pane a start's headless turn writes to and where its native turn is read from; `None` when
/// that turn takes no pane, or for a provider whose native turn is not read here.
async fn start_target(
    shared: &Shared,
    channel: ChannelId,
    context: &Value,
) -> Result<Option<NativeTarget>, super::super::headless_turn::Unnamed> {
    if !matches!(shared.provider, ProviderKind::Claude | ProviderKind::Codex) {
        return Ok(None);
    }
    let pane = super::super::headless_turn::owner_start_pane(shared, channel, context);
    let Some((tmux, own_pane)) = pane.await? else {
        return Ok(None);
    };
    let (dir, session_id) = {
        let core = shared.core.lock().await;
        let session = core.sessions.get(&channel);
        let dir = session.and_then(|session| session.current_path.clone());
        (dir, session.and_then(|session| session.session_id.clone()))
    };
    Ok(Some(NativeTarget {
        tmux,
        dir,
        session_id: session_id.filter(|_| own_pane),
        own_pane,
    }))
}

/// A start whose pane is not named yet waits unclaimed; the watch names it again, and once named
/// wakes the drive, whose next look reads that pane.
fn named_wait(shared: &Shared, channel: ChannelId, context: &Value) -> Wait {
    let (shared, context) = (shared.clone(), context.clone());
    let read = move || {
        let pane = super::super::headless_turn::owner_start_pane(&shared, channel, &context);
        match tokio::runtime::Handle::current().block_on(pane) {
            Ok(_) => Screen::Ready,
            Err(_) => Screen::Unknown,
        }
    };
    Wait::Watch(Screen::Unknown, Box::new(read))
}

fn native_wait(provider: &ProviderKind, target: NativeTarget, join: bool, row_held: bool) -> Wait {
    let provider = provider.clone();
    let read = move |target: &NativeTarget| {
        let screen = native_read(&provider, target);
        let joined = screen == Screen::ActiveTurn
            && join
            && busy_source::legacy(&provider, target).is_some();
        (screen, joined)
    };
    match read(&target) {
        (_, true) => Wait::Join(Some(target)),
        (Screen::Ready | Screen::Gone, _) if row_held => Wait::Event(Screen::ActiveTurn),
        (Screen::Ready | Screen::Gone, _) => Wait::Go,
        (cause, _) => Wait::Watch(
            cause,
            Box::new(move || match read(&target) {
                (_, true) => Screen::Ready,
                (Screen::Ready | Screen::Gone, _) if row_held => Screen::ActiveTurn,
                (screen, _) => screen,
            }),
        ),
    }
}

/// The pane a start writes to; its session id is kept only when that pane is the channel's own.
struct NativeTarget {
    tmux: String,
    dir: Option<String>,
    session_id: Option<String>,
    own_pane: bool,
}

/// One read of a start's pane: gone (dead, absent or another account's), a running native turn, an
/// idle one, or unknown when the pane or its transcript cannot be read.
fn native_read(provider: &ProviderKind, target: &NativeTarget) -> Screen {
    use crate::services::tui_turn_state::{TuiTurnState, observe_claude_jsonl_turn_state};
    match crate::services::platform::tmux::pane_liveness(&target.tmux) {
        PaneLiveness::Live => {}
        PaneLiveness::DeadOrAbsent => return Screen::Gone,
        // A pane that could not be read is not gone; the watch reads it again.
        PaneLiveness::ProbeError => return Screen::Unknown,
    }
    if other_account(provider.as_str(), &target.tmux) {
        return Screen::Gone;
    }
    if *provider == ProviderKind::Codex {
        return codex_read(target);
    }
    let resolve = super::super::tui_followup::claude_followup_transcript;
    let (dir, session_id) = (target.dir.as_deref(), target.session_id.as_deref());
    let Some(path) = resolve(dir, session_id, Some(&target.tmux)) else {
        return Screen::Unknown;
    };
    match observe_claude_jsonl_turn_state(&path) {
        TuiTurnState::Idle => Screen::Ready,
        TuiTurnState::Streaming | TuiTurnState::UserSubmitted => Screen::ActiveTurn,
        // Session markers with no tool waiting read idle once the composer would take a send.
        TuiTurnState::Unknown => {
            use crate::services::claude_tui::input::{
                final_prompt_ready, prompt_readiness_snapshot,
            };
            match final_prompt_ready(&prompt_readiness_snapshot(&target.tmux)) {
                true => Screen::Ready,
                false => Screen::Unknown,
            }
        }
    }
}

/// A live Codex pane is idle only once its bound rollout, its hooks and its process prove the
/// latest turn's end; with no binding the rollout its session id names is read for that end.
fn codex_read(target: &NativeTarget) -> Screen {
    use crate::services::codex_tui::busy_inject::NativeEnd;
    use crate::services::codex_tui::readiness::Verdict;
    let cwd = crate::services::tmux_diagnostics::tmux_session_pane_cwd(&target.tmux);
    match super::super::tui_followup::codex_verdict(&target.tmux, cwd.as_deref()) {
        Some(Verdict::Idle(_)) => return Screen::Ready,
        Some(Verdict::Busy(_)) => return Screen::ActiveTurn,
        Some(Verdict::Gone) => return Screen::Gone,
        Some(Verdict::Unknown(_)) => return Screen::Unknown,
        None => {}
    }
    let end = super::super::tui_followup::codex_native_end;
    match end(&target.tmux, target.session_id.as_deref()) {
        NativeEnd::Ended => Screen::Ready,
        NativeEnd::Open => Screen::ActiveTurn,
        NativeEnd::NoStart | NativeEnd::Unknown => Screen::Unknown,
    }
}

async fn join_native_front(
    shared: &Shared,
    channel: ChannelId,
    context: &Value,
    front: Front,
    legacy: Option<NativeTarget>,
) -> Result<(), String> {
    let _transition = busy_transition(Some(shared), channel.get())?;
    let provider = shared.provider.clone();
    let origin = InputOrigin::from_context(Some(context));
    let pool = shared.pg_pool.clone();
    let mailbox = shared.mailbox(channel);
    let target = super::super::headless_turn::owner_start_pane(shared, channel, context)
        .await
        .map_err(|_| TARGET_WAITS.to_string())?;
    let (session, _) = target.ok_or(TARGET_WAITS)?;
    let key = super::super::headless_turn::owner_start_session_key(shared, channel, context)
        .await
        .ok_or(TARGET_WAITS)?;
    let host =
        crate::services::turn_host::for_turn(pool.as_ref(), &provider, channel.get(), Some(&key))
            .await;
    let row = load_inflight_state_read_only(&provider, channel.get());
    if row.as_ref().is_some_and(|row| {
        row.session_key.as_deref() != Some(key.as_str())
            || row.tmux_session_name.as_deref() != Some(session.as_str())
    }) {
        return Err(TARGET_WAITS.into());
    }
    let live = match (&host, legacy) {
        (TurnHost::Tmux, Some(target))
            if target.tmux == session && native_read(&provider, &target) == Screen::ActiveTurn =>
        {
            Some(busy_source::legacy(&provider, &target).ok_or(TARGET_WAITS)?)
        }
        (TurnHost::Herdr(plan), None)
            if provider == ProviderKind::Claude && bound_herdr(plan).is_some() =>
        {
            None
        }
        (TurnHost::Herdr(_), None) if provider == ProviderKind::Codex => {
            Some(busy_source::bound_codex_herdr(&provider, &host, &session).ok_or(TARGET_WAITS)?)
        }
        _ => return Err(TARGET_WAITS.into()),
    };
    submit_busy_front(
        (mailbox, pool, provider, Some(shared.clone())),
        (channel.get(), session, host),
        (front, origin),
        live,
        (row, false),
    )
    .await
}

/// An idle channel's front: the owner claims it, then a queued start presenting that claim runs
/// it; the drive hears the input's settlement, never the AI turn's.
async fn start_idle(
    shared: std::sync::Arc<crate::services::discord::SharedData>,
    channel: poise::serenity_prelude::ChannelId,
    front: Front,
) -> Result<(), String> {
    use crate::services::discord::queue_io::transport::QueueTransport;
    let transport = QueueTransport::from_runtime(&shared);
    let deps = transport
        .as_ref()
        .map(|transport| transport.intake_deps(&shared));
    let deps = deps.ok_or("NotSent(\"discord_unavailable\")")?;
    let mailbox = shared.mailbox(channel);
    let kept = start_wait::checked_context(&shared, (channel, deps.http), &mailbox, &front).await?;
    preclaim_wait::before_claim(&shared, channel, &front).await?;
    let wait = match &kept {
        Some(context) if InputOrigin::from_context(Some(context)) != InputOrigin::RestartSeed => {
            let join = can_join(&shared, channel, context, &front).await;
            start_waits(&shared, channel, context, join).await
        }
        _ => Wait::Go,
    };
    let wait = match wait {
        Wait::Join(legacy) => {
            let context = kept.as_ref().ok_or(TARGET_WAITS)?;
            let result = join_native_front(&shared, channel, context, front.clone(), legacy).await;
            if result.as_ref().is_err_and(|error| error == TARGET_WAITS) {
                start_wait::note_wait(
                    Some(Screen::Unknown),
                    &shared,
                    channel,
                    (&mailbox, &front),
                    Some(context),
                )
                .await;
                let (shared, context) = (shared.clone(), context.clone());
                let probe = move || {
                    tokio::runtime::Handle::current().block_on(async {
                        match start_waits(&shared, channel, &context, true).await {
                            Wait::Go | Wait::Join(_) | Wait::Reject(_) => Screen::Ready,
                            _ => Screen::Unknown,
                        }
                    })
                };
                held_watch::arm(channel.get(), Box::new(probe));
                hold_start(&mailbox, channel, &front).await;
            }
            return result;
        }
        wait => wait,
    };
    start_wait::note_wait(
        wait.cause(),
        &shared,
        channel,
        (&mailbox, &front),
        kept.as_ref(),
    )
    .await;
    if let Wait::Watch(_, read) = wait {
        crate::services::discord::queue_io::input_owner::held_watch::arm(channel.get(), read);
        hold_start(&mailbox, channel, &front).await;
        return Err(TARGET_WAITS.into());
    }
    if let Wait::Event(_) = wait {
        return Err(TARGET_WAITS.into());
    }
    let (held, holder) = (front.clone(), mailbox.clone());
    let claim = claim_turn(&mailbox, front.1.message_id, &front).await?;
    let claim = claim.ok_or("NotSent(\"front_not_granted\")")?;
    if let Wait::Reject(reason) = wait {
        return start_wait::reject(&shared, channel, (&mailbox, &claim), reason).await;
    }
    let (settled, answer) = tokio::sync::oneshot::channel();
    let origin = InputOrigin::from_context(kept.as_ref());
    let recovery = super::start_failure::MissingRecovery::default();
    let failed =
        super::start_failure::Failure::claimed(&mailbox, &claim).with_recovery(recovery.clone());
    let permit = super::start_failure::greeting_permit;
    let failed = permit(&shared, channel, kept.as_ref(), failed).await?;
    // The claim is held and no turn of it is published yet: a never-started pane ends here.
    crate::services::discord::queue_io::input_owner::pending_recovery::recover(
        &shared, channel, &claim,
    )
    .await;
    let refusal = std::sync::Arc::new(Mutex::new(None));
    let owner = OwnerTurn {
        mailbox,
        runtime: Some(shared.clone()),
        claim,
        settled,
        origin,
        late: LateRead::default(),
        recovery,
        refusal: refusal.clone(),
    };
    let now = (std::time::SystemTime::now(), std::time::Instant::now());
    let join = crate::services::turn_orchestrator::pending_queue_persistence::joined_intervention;
    let intervention = join(front.1, owner.claim.followers(), now);
    #[cfg(any(test, feature = "test-support"))]
    let owner = match root_recovery_probe::root_recovery_launch(channel, owner, &intervention.text)
    {
        Ok(owner) => owner,
        Err(result) => return result,
    };
    let owner_name = crate::services::discord::queue_dispatch::kickoff::queued_owner_name;
    let name = owner_name(deps.http, intervention.author_id).await;
    let at = (shared.provider.clone(), channel);
    let started = match (&kept, deps.ctx_for_chained_dispatch) {
        // Its session key, role, workspace and fresh boundary resolve as its legacy start's do.
        (Some(context), Some(ctx)) => {
            let start = super::super::headless_turn::start_owner_headless;
            let at = (ctx, &shared, deps.token);
            let started = start(at, channel, (&intervention.text, context), owner).await;
            started.map(drop).map_err(|error| error.to_string())
        }
        (Some(_), None) => {
            drop(owner);
            Err("discord_unavailable".to_string())
        }
        (None, _) => {
            let start = crate::services::discord::router::start_owner_front;
            let started = start(&deps, at, &intervention, name, owner).await;
            started.map(drop).map_err(|error| error.to_string())
        }
    };
    if failed.discard_recovered(&shared, channel, &started).await? {
        return Err("NotSent(\"recovery_start_discarded\")".into());
    }
    let typed = refusal.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut bootstrap = match typed {
        Some(crate::services::turn_host::HerdrRefusal::OWriterNotReady) => {
            bootstrap_probe(
                Some(&shared),
                &shared.provider,
                channel.get(),
                kept.as_ref(),
            )
            .await
        }
        _ => None,
    };
    if let Some(refusal) = typed
        && let Some(kind) = super::start_failure::confirmed(&refusal)
    {
        if failed
            .commit(
                kind,
                refusal.to_string(),
                Ok(None),
                Some(shared.clone()),
                channel,
                None,
            )
            .await?
            .is_some()
        {
            return Err("NotSent(\"owner_start_failed\")".into());
        }
    }
    let turn_mode = crate::services::discord::router::intake_dispatch::TURN_MODE_AWAITED;
    use crate::services::discord::router::intake_dispatch::TRANSIENT_HELD;
    match (answer.await, started) {
        (_, Err(error)) if error == TRANSIENT_HELD => {
            hold_start(&holder, channel, &held).await;
            Err(error)
        }
        (_, Err(error)) if error == WRITER_HELD => {
            if let Some(probe) =
                bootstrap_probe(Some(&shared), &shared.provider, channel.get(), None).await
            {
                held_watch::arm(channel.get(), probe);
            }
            hold_start(&holder, channel, &held).await;
            if crate::services::tui_o::writer::host::channel_accepts(channel.get())
                && intake_route::for_input_placement(shared.provider.as_str(), channel.get()).await
                    == IntakeRoute::Gateway
            {
                wake(&shared, channel);
            }
            Err(error)
        }
        // Held only by an awaited turn mode: watched by the confirmation that releases it.
        (_, Err(error)) if error == turn_mode => {
            let watch = crate::services::discord::router::intake_dispatch::turn_mode_watch;
            if let Some(read) = watch(channel.get()) {
                crate::services::discord::queue_io::input_owner::held_watch::arm(
                    channel.get(),
                    read,
                );
                hold_start(&holder, channel, &held).await;
            }
            Err(error)
        }
        // A canary writer the bootstrap could unblock: held until the turn host would plan it.
        (_, Err(_)) if bootstrap.is_some() => {
            if let Some(probe) = bootstrap.take() {
                held_watch::arm(channel.get(), probe);
            }
            hold_start(&holder, channel, &held).await;
            Err(BOOTSTRAP_WAITS.into())
        }
        // The late read held the claimed start: it waits as an unclaimed start would, watched.
        (Ok(Err(error)), _) if error == TARGET_WAITS => {
            hold_start(&holder, channel, &held).await;
            Err(error)
        }
        (Ok(settlement), _) => settlement,
        (Err(_), Err(error)) => Err(format!("NotSent({error:?})")),
        (Err(_), Ok(_)) => Err("NotSent(\"turn_not_started\")".into()),
    }
}

const TARGET_WAITS: &str = "NotSent(\"start_target_unready\")";

/// A start the turn host refused while the canary bootstrap may still unblock its writer.
const BOOTSTRAP_WAITS: &str = "NotSent(\"herdr_bootstrap_waits\")";

/// The turn host's judgement on the key the refusal used: a kept start's own, else the channel's
/// turn key that writer holds and user inputs are judged on. `None` off the bootstrap path.
async fn bootstrap_probe(
    shared: Option<&Shared>,
    provider: &ProviderKind,
    channel: u64,
    kept: Option<&serde_json::Value>,
) -> Option<held_watch::ScreenProbe> {
    use crate::services::turn_host::{HeldLook, bootstrap_watched, held_look};
    if !bootstrap_watched(provider, channel) {
        return None;
    }
    let shared = shared?;
    let id = ChannelId::new(channel);
    let key = match kept {
        Some(context) => {
            let resolve = super::super::headless_turn::owner_start_session_key;
            resolve(shared, id, context).await
        }
        None => crate::services::discord::adk_session::turn_session_key(shared, id, provider).await,
    };
    let (pool, provider) = (shared.pg_pool.clone(), provider.clone());
    let runtime = tokio::runtime::Handle::current();
    Some(Box::new(move || {
        let (pool, provider, key) = (pool.clone(), provider.clone(), key.clone());
        let (sender, judged) = std::sync::mpsc::sync_channel(1);
        runtime.spawn(async move {
            let look = held_look(pool.as_ref(), &provider, channel, key.as_deref()).await;
            let _ = sender.send(look);
        });
        match judged.recv() {
            Ok(HeldLook::Ready) => Screen::Ready,
            Ok(HeldLook::Wait) => Screen::Blocked,
            Ok(HeldLook::Unread) | Err(_) => Screen::Unknown,
        }
    }))
}

/// Marks the start's front held so the drive watches the read a hold armed.
async fn hold_start(mailbox: &ChannelMailboxHandle, channel: ChannelId, front: &Front) {
    let held = front.clone();
    let held =
        mailbox.v2_request(move |slot| slot.as_mut().ok_or("V2 not adopted")?.hold_front(&held));
    if let Err(error) = held.await {
        tracing::warn!(channel_id = channel.get(), %error, "start hold unwatched");
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) async fn start_idle_for_test(
    shared: Shared,
    channel: ChannelId,
    front: Front,
) -> Result<(), String> {
    start_idle(shared, channel, front).await
}

#[cfg(any(test, feature = "test-support"))]
mod root_recovery_probe;
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) use root_recovery_probe::{
    RootRecoveryDriveEvent, install_root_recovery_drive_probe, install_root_recovery_launch,
};
#[cfg(test)]
pub(in crate::services::discord) use tests::idle::claimed_root_recovery_launch;

/// An owner front's turn, registered from this turn's own host and pane: a running Claude pane
/// takes it through the busy entry, an idle pane's AI turn is read on this turn's sender.
pub(super) fn execute_owned(
    turn: StreamingTurn<'_>,
    sender: std::sync::mpsc::Sender<crate::services::agent_protocol::StreamMessage>,
    owner: OwnerTurn,
) -> Result<(), String> {
    use crate::services::platform::tmux::pane_liveness;
    let OwnerTurn {
        mailbox,
        runtime,
        claim,
        settled,
        origin,
        late,
        recovery,
        ..
    } = owner;
    let turn = StreamingTurn {
        shared: turn.shared.or(runtime.as_ref()),
        ..turn
    };
    let session = turn.tmux_session_name.unwrap_or_default();
    let checked_native = late.native_start
        && matches!(turn.host, TurnHost::Tmux)
        && matches!(turn.provider, ProviderKind::Claude | ProviderKind::Codex);
    let may_join = !late.clear_binding && !turn.force_fresh && !origin.requires_restart_boundary();
    let (mut read, mut busy_source) = (None, None);
    if checked_native {
        let target = NativeTarget {
            tmux: session.to_string(),
            dir: Some(turn.working_dir.to_string()).filter(|dir| !dir.is_empty()),
            session_id: (turn.session_id.filter(|_| late.own_pane)).map(str::to_string),
            own_pane: late.own_pane,
        };
        let screen = native_read(turn.provider, &target);
        read = Some(matches!(screen, Screen::Ready | Screen::ActiveTurn));
        if screen == Screen::ActiveTurn && may_join {
            busy_source = busy_source::legacy(turn.provider, &target);
        }
        if screen == Screen::Unknown || (screen == Screen::ActiveTurn && busy_source.is_none()) {
            let nonce = turn.cancel.turn_nonce().map(str::to_string);
            let probe = late_probe(
                turn.provider.clone(),
                target,
                mailbox.clone(),
                (turn.channel_id, nonce),
                may_join,
            );
            held_watch::arm(turn.channel_id, probe);
            held_watch::readiness::start_clock_blocking(
                &mailbox,
                turn.channel_id,
                claim.front(),
                screen,
            );
            let _ = settled.send(Err(TARGET_WAITS.into()));
            return Err(TARGET_WAITS.into());
        }
    }
    if late.clear_binding
        && let Some(tmux) = turn.tmux_session_name
    {
        crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(tmux);
    }
    let registered = owned_busy::late(&turn, origin, &mailbox, claim.front(), || {
        let live = read.unwrap_or_else(|| {
            matches!(turn.host, TurnHost::Tmux)
                && pane_liveness(session) == PaneLiveness::Live
                && !other_account(turn.provider.as_str(), session)
        });
        let running = busy_source.or_else(|| {
            (live && !checked_native && may_join)
                .then(|| running_transcript(&turn, session))
                .flatten()
                .map(|path| (path, turn.session_id.map(str::to_owned)))
        });
        match &running {
            Some((transcript, native)) => {
                let kind = (turn.provider.as_str(), origin, true);
                let at = (
                    turn.host,
                    session,
                    Some((transcript.as_str(), native.as_deref())),
                );
                Registration::observed(mailbox.clone(), kind, at, &claim.front().1, None).map(
                    |mut owner| {
                        if *turn.provider == ProviderKind::Claude {
                            owner.until_done = busy_observer(&turn, &sender, &mut owner);
                        }
                        owner
                    },
                )
            }
            None => {
                let observer = live.then(|| observer(&turn, &sender)).flatten();
                let kind = (turn.provider.as_str(), origin, false);
                let at = (turn.host, session, None);
                let front = &claim.front().1;
                Registration::read_as(mailbox.clone(), kind, at, front, (observer, read))
            }
        }
    });
    // Only the greeting of an explicit restart carries its operation to a Codex launch.
    let restart = (origin == InputOrigin::RestartSeed)
        .then(|| claim.front().0.clone())
        .flatten();
    let as_restart = crate::services::codex::herdr_turn::restart_intent::scope;
    match registered {
        Ok(mut owner) => as_restart(restart, || {
            owner.native = native_input::for_front(&turn, &claim, true);
            owner.recovery = recovery;
            execute_front(turn, sender, claim, owner, settled)
        }),
        Err(error) => {
            let _ = settled.send(Err(error.clone()));
            Err(error)
        }
    }
}

/// The late hold's read of its pane: ready only once the held attempt's own unwind ended (its
/// mailbox turn released, its inflight row gone), so the one wake is not spent on its leftovers.
fn late_probe(
    provider: ProviderKind,
    target: NativeTarget,
    mailbox: ChannelMailboxHandle,
    (channel, nonce): (u64, Option<String>),
    join: bool,
) -> crate::services::discord::queue_io::input_owner::held_watch::ScreenProbe {
    let kind = provider.clone();
    let read = Box::new(move || match native_read(&provider, &target) {
        Screen::ActiveTurn if join && busy_source::legacy(&provider, &target).is_some() => {
            Screen::Ready
        }
        screen => screen,
    });
    owned_busy::unwound(kind, read, mailbox, (channel, nonce))
}

/// The bound Claude tmux transcript when it proves a turn is running.
fn running_transcript(turn: &StreamingTurn<'_>, session: &str) -> Option<String> {
    (*turn.provider == ProviderKind::Claude).then_some(())?;
    let dir = Some(turn.working_dir).filter(|dir| !dir.is_empty());
    let resolve = super::super::tui_followup::claude_followup_transcript;
    let path = resolve(dir, turn.session_id, Some(session))?;
    let state = crate::services::tui_turn_state::observe_claude_jsonl_turn_state(&path);
    state.is_busy().then(|| path.display().to_string())
}

/// The reader of a busy paste's answer, from the row its attempt takes to that turn's end.
fn busy_observer(
    turn: &StreamingTurn<'_>,
    sender: &std::sync::mpsc::Sender<crate::services::agent_protocol::StreamMessage>,
    owner: &mut Registration,
) -> Option<UntilDone> {
    let nonce = owner.attempt["nonce"].as_str()?;
    let frame = busy_inject::frame("discord", &owner.author, &owner.name, nonce, turn.prompt);
    let at = (
        turn.tmux_session_name?,
        nonce,
        frame.as_str(),
        turn.channel_id,
    );
    let cancel = std::sync::Arc::clone(&turn.cancel);
    let submitted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    owner.native_pin_submitted = Some(submitted.clone());
    let proof = crate::services::discord::inflight::BusyNativeInput::capture(
        at.0,
        nonce,
        &frame,
        &owner.transcript,
        &owner.attempt["source"],
        submitted,
        cancel.clone(),
    );
    let on_native_user = Box::new(move |offset| {
        if let Some(proof) = proof {
            proof.adopt(offset);
        }
    });
    let observe = crate::services::claude_tui::hosting::busy_owner_observer;
    observe(
        at,
        &owner.transcript,
        sender.clone(),
        cancel,
        on_native_user,
    )
}

/// The provider's own observer of the AI turn an idle submit starts, set up before that submit.
fn observer(
    turn: &StreamingTurn<'_>,
    sender: &std::sync::mpsc::Sender<crate::services::agent_protocol::StreamMessage>,
) -> Option<UntilDone> {
    let at = (turn.tmux_session_name?, turn.prompt, turn.channel_id);
    let session = (turn.session_id, std::path::Path::new(turn.working_dir));
    let (sender, cancel) = (sender.clone(), std::sync::Arc::clone(&turn.cancel));
    match turn.provider {
        ProviderKind::Claude => {
            use crate::services::claude_tui::hosting::owner_observer;
            owner_observer(at, session, sender, cancel)
        }
        ProviderKind::Codex => {
            use crate::services::codex_tui::warm_followup::owner_observer;
            owner_observer(at, session, sender, cancel)
        }
        _ => None,
    }
}

/// The drive's answer for one front: its local settlement, never its AI completion.
pub(super) type Settled = tokio::sync::oneshot::Sender<Result<(), String>>;
pub(super) type Reply = std::sync::Arc<dyn Fn(&Result<(), String>) + Send + Sync>;

fn reply_once(settled: Option<Settled>) -> Reply {
    let slot = Mutex::new(settled);
    std::sync::Arc::new(move |result| {
        if let Some(settled) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = settled.send(result.clone());
        }
    })
}

#[cfg(any(test, feature = "test-support"))]
static REGISTERED: Mutex<Vec<(u64, Registration)>> = Mutex::new(Vec::new());

/// The next turn on `channel` goes to the owner.
#[cfg(any(test, feature = "test-support"))]
fn register(channel: u64, registration: Registration) {
    let mut registered = REGISTERED.lock().unwrap_or_else(|e| e.into_inner());
    registered.retain(|(id, _)| *id != channel);
    registered.push((channel, registration));
}

/// How dispatch goes on after the owner looked at the turn.
pub(super) enum Taken {
    /// The owner ran or refused the input; no driver runs.
    Done(Result<(), String>),
    /// The driver runs its launch, and the owner writes the created execution's first prompt.
    Launch(scope::LaunchGuard),
}

/// `None` leaves the turn to its driver: the channel is not registered, or its execution is not
/// one the owner takes.
#[cfg(any(test, feature = "test-support"))]
pub(super) fn take(turn: &StreamingTurn<'_>) -> Option<Taken> {
    let registration = {
        let mut registered = REGISTERED.lock().unwrap_or_else(|e| e.into_inner());
        let at = registered
            .iter()
            .position(|(id, _)| *id == turn.channel_id)?;
        registered.remove(at).1
    };
    take_owned(turn, None, registration, reply_once(None))
}

/// The owner's front handoff, from its arguments alone: the drive hears `settled` once the input
/// settled, while this thread runs on with the AI turn.
pub(super) fn execute_front(
    turn: StreamingTurn<'_>,
    sender: std::sync::mpsc::Sender<crate::services::agent_protocol::StreamMessage>,
    claim: FrontClaim,
    owner: Registration,
    settled: Settled,
) -> Result<(), String> {
    let mut owner = owner;
    if owner.native.is_none() {
        owner.native = native_input::for_front(&turn, &claim, false);
    }
    let reply = reply_once(Some(settled));
    let failure = super::start_failure::Failure::claimed(&owner.mailbox, &claim)
        .with_recovery(owner.recovery.clone());
    let watch =
        crate::services::discord::inflight::row_removed::watch(turn.provider, turn.channel_id);
    let context = turn.clone();
    let inside = failure.guard_reply(reply.clone(), turn.cancel.clone());
    let result = match cold_retry::take(&turn, &sender, claim, owner, inside) {
        Some(Taken::Done(result)) => result,
        Some(Taken::Launch(guard)) => guard.finish(super::drive(turn, sender)),
        None => Err("NotSent(\"not_owned\")".into()),
    };
    let result = failure.finish(&context, watch, result);
    reply(&result);
    result
}

fn take_owned(
    turn: &StreamingTurn<'_>,
    front: Option<FrontClaim>,
    mut registration: Registration,
    reply: Reply,
) -> Option<Taken> {
    let host = match turn.host {
        TurnHost::Tmux => "tmux",
        TurnHost::Herdr(_) => "herdr",
        TurnHost::Refused(refusal) => return Some(Taken::Done(Err(refusal.to_string()))),
        // `execute` brings a returning session back first; one still returning is never written.
        TurnHost::Return(_) => return Some(Taken::Done(Err("NotSent(\"host_returning\")".into()))),
    };
    let route = target::route(
        registration.execution,
        registration.origin,
        turn.provider.as_str(),
        host,
        registration.phase,
    )?;
    if let Some(wanted) = handed_over(route, turn.provider.as_str()) {
        let owner = turn.tmux_session_name.map(str::to_owned);
        let seed = (front.as_ref()).filter(|_| registration.origin == InputOrigin::RestartSeed);
        let seed = seed.map(|claim| restart_seed::successor(&registration.mailbox, claim));
        let hook = created(
            registration,
            turn.prompt.into(),
            (wanted, owner),
            (front, reply),
        );
        let launch = scope::install_launch(hook);
        if let Some(record) = seed {
            scope::install_successor(record);
        }
        return Some(Taken::Launch(launch));
    }
    // An idle pane runs a new turn, so it holds the node's execution capacity until that AI turn
    // ends; a busy pane writes into the turn that already holds it.
    let idle = matches!(route, target::Route::ClaudeIdle | target::Route::CodexIdle);
    // An idle submit starts an AI turn only its provider's observer reads, so none is sent without it.
    let until_done = match (idle, registration.until_done.take()) {
        (true, None) => {
            return Some(Taken::Done(Err(
                crate::domain::retry_wait::IDLE_UNOBSERVED.into()
            )));
        }
        (_, until_done) => until_done,
    };
    let capacity = match route {
        target::Route::ClaudeIdle | target::Route::CodexIdle => {
            let cancel = std::sync::Arc::clone(&turn.cancel);
            let (pool, provider) = (turn.pool, turn.provider.as_str());
            match crate::services::cluster::execution_capacity::acquire(
                pool,
                provider,
                turn.channel_id,
                cancel,
            ) {
                Ok(guard) => guard,
                Err(refused) => return Some(Taken::Done(Err(format!("NotSent({refused:?})")))),
            }
        }
        _ => None,
    };
    let declared = until_done.is_some();
    // Only adapters that consume the first-key gate can supply its stopped-before-key proof.
    let gate = matches!(route, target::Route::ClaudeIdle | target::Route::ClaudeBusy)
        .then(|| turn.cancel.native_stop.receipt_sink());
    let native_pin_submitted = registration.native_pin_submitted.clone();
    let busy = matches!(
        route,
        target::Route::ClaudeBusy | target::Route::CodexBusy | target::Route::CodexHerdrBusy
    );
    if busy {
        crate::logging::intake_timing::note_busy();
    }
    let originals: Vec<_> = front
        .as_ref()
        .map(|claim| {
            std::iter::once(claim.front().1.clone())
                .chain(claim.followers().iter().cloned())
                .collect()
        })
        .unwrap_or_default();
    let fallback = registration.sources.clone();
    let result = run(turn, (route, declared), registration, front);
    if busy && let Some(shared) = turn.shared {
        let note = super::super::busy_retry::note_busy_result;
        tokio::runtime::Handle::current().block_on(note(
            shared,
            turn.provider,
            ChannelId::new(turn.channel_id),
            &originals,
            &fallback,
            &result,
        ));
    }
    if result.is_ok()
        && let Some(submitted) = native_pin_submitted
    {
        submitted.store(true, std::sync::atomic::Ordering::Release);
    }
    reply(&result);
    let result = match (result, until_done) {
        (Ok(()), Some(until_done)) => until_done(),
        // A write that may have landed starts an AI turn, so the capacity is held to its end too;
        // a stop that took the Claude writer's gate before its first key started none.
        (Err(error), Some(until_done))
            if !effect::surely_unsent(&error)
                && !gate.as_ref().is_some_and(|gate| gate.stopped_before_key()) =>
        {
            until_done().and(Err(error))
        }
        (result, _) => result,
    };
    drop(capacity);
    Some(Taken::Done(result))
}

/// The lineage a route whose driver hands its observed execution over waits for; that driver
/// writes the prompt as the owner's effect.
fn handed_over(route: target::Route, provider: &str) -> Option<scope::Lineage> {
    match (route, provider) {
        (target::Route::Cold, "claude" | "codex") => Some(scope::Lineage::Created),
        (target::Route::HerdrIdle, "claude" | "codex") => Some(scope::Lineage::Existing),
        _ => None,
    }
}

/// Reserves the first prompt on the target of the execution its driver observed, runs the driver's
/// submit as the effect, and refuses any lineage but `wanted` before reserving; a Claude Pending
/// its driver attached is admitted only for the execution and the turn's `owner` its target names.
fn created(
    r: Registration,
    frame: String,
    (wanted, owner): (scope::Lineage, Option<String>),
    (front, reply): (Option<FrontClaim>, Reply),
) -> scope::LaunchHook {
    Box::new(move |lineage, target, source, writer, submit_created| {
        let admitted =
            pending_attached::admits(&wanted, &lineage, &r.attempt, &target, owner.as_deref());
        if !admitted {
            return Err(format!("NotSent(\"lineage_refused: {lineage:?}\")"));
        }
        // A Codex Herdr write types its plan's normalized text, so that text is what is reserved.
        let frame = match (r.attempt["provider"].as_str(), target["host"].as_str()) {
            (Some("codex"), Some("herdr")) => codex_herdr_frame(&frame)
                .map_err(|error| format!("NotSent(\"invalid_prompt: {error}\")"))?,
            _ => frame,
        };
        let mut attempt = r.attempt;
        attempt["target"] = target;
        attempt["source"] = source;
        let prepared = PreparedPayload {
            frame,
            sources: r.sources,
            attempt,
        };
        let leaf = effect::created(submit_created, writer);
        let result = submit((&r.mailbox, r.clock), front, prepared, leaf, r.native);
        reply(&result);
        result
    })
}

/// The bytes a Codex write types for `prompt`: the text of its submit plan.
fn codex_herdr_frame(prompt: &str) -> Result<String, String> {
    use crate::services::codex_tui::input::{TuiInputAction, plan_prompt_submit};
    let plan = plan_prompt_submit(prompt)?;
    let typed = plan.iter().filter_map(|action| match action {
        TuiInputAction::Literal(text) | TuiInputAction::PasteBuffer(text) => Some(text.as_str()),
        TuiInputAction::Enter | TuiInputAction::Escape => None,
    });
    Ok(typed.collect())
}

/// Writes the prepared input on `route`; `declared` says a reader set up before the write answers it.
fn run(
    turn: &StreamingTurn<'_>,
    (route, declared): (target::Route, bool),
    r: Registration,
    front: Option<FrontClaim>,
) -> Result<(), String> {
    let nonce = r.attempt["nonce"].as_str().unwrap_or_default().to_string();
    let session = || {
        turn.tmux_session_name
            .ok_or("NotSent(\"owner input without a pane\")")
    };
    let (frame, leaf) = match route {
        // The busy frame carries main's header, so the prepared bytes are the ones pasted.
        target::Route::ClaudeBusy => (
            busy_inject::frame("discord", &r.author, &r.name, &nonce, turn.prompt),
            BusyClaude {
                probe_guard: owned_busy::watch_guard(
                    turn.pool,
                    turn.host,
                    r.mailbox.clone(),
                    front.as_ref().map(FrontClaim::front),
                ),
                operation: match r.observation {
                    Some(observation) => Ok(observation.prepare_busy(
                        r.program,
                        r.timing,
                        declared,
                        turn.cancel.clone(),
                    )),
                    None => BusyOperation::for_session(
                        session()?,
                        r.herdr,
                        r.program,
                        r.timing,
                        declared,
                        turn.cancel.clone(),
                    ),
                }?,
                session: session()?.into(),
                transcript: r.transcript,
                channel: turn.channel_id,
                source: "discord".into(),
                author: r.author,
                name: r.name,
                nonce,
                text: turn.prompt.into(),
                draft_notice: draft_notice(turn, &r.sources),
            }
            .leaf(),
        ),
        target::Route::ClaudeIdle => (
            turn.prompt.into(),
            effect::idle_claude(
                busy_inject::Pane::with_program(session()?, r.program)?,
                session()?.into(),
                turn.channel_id,
                turn.cancel.clone(),
            ),
        ),
        target::Route::CodexIdle => (
            codex_herdr_frame(turn.prompt)
                .map_err(|error| format!("NotSent(\"invalid_prompt: {error}\")"))?,
            effect::idle_codex(
                busy_inject::Pane::with_program(session()?, r.program)?,
                session()?.into(),
                turn.channel_id,
            ),
        ),
        target::Route::CodexBusy | target::Route::CodexHerdrBusy => {
            // A readable rollout supplies a diagnostic turn, not permission to deliver.
            use crate::services::codex_tui::busy_inject::{TIMING, TurnVerdict, read_turn};
            let target_turn = match read_turn(&r.transcript) {
                Some(TurnVerdict::KnownModelTurn(turn)) => turn,
                Some(_) => String::new(),
                None => return Err("NotSent(\"busy_turn: transcript unavailable\")".into()),
            };
            let frame = busy_inject::frame("discord", &r.author, &r.name, &nonce, turn.prompt);
            let input = CodexInput {
                session: session()?.into(),
                rollout: r.transcript,
                target_turn,
                channel: turn.channel_id,
                message: r.sources.first().and_then(|id| id.parse().ok()),
                source: "discord".into(),
                author: r.author,
                name: r.name,
                nonce,
                text: turn.prompt.into(),
            };
            let leaf = match (route, r.herdr) {
                (target::Route::CodexBusy, _) => BusyCodex {
                    pane: busy_inject::Pane::with_program(session()?, r.program)?,
                    timing: &TIMING,
                    input,
                }
                .leaf(),
                (_, Some((target, writer))) => BusyCodexHerdr {
                    target,
                    writer,
                    input,
                }
                .leaf(),
                (_, None) => return Err("NotSent(\"owner Herdr input without a pane\")".into()),
            };
            (frame, leaf)
        }
        // Every other create or idle pane belongs to a driver that does not hand it over yet.
        target::Route::Cold => return Err("NotSent(\"cold_launch_unowned\")".into()),
        target::Route::HerdrIdle => return Err("NotSent(\"idle_unowned\")".into()),
        target::Route::Held(reason) => return Err(format!("NotSent({reason:?})")),
    };
    let prepared = PreparedPayload {
        frame,
        sources: r.sources,
        attempt: r.attempt,
    };
    submit((&r.mailbox, r.clock), front, prepared, leaf, r.native)
}

/// Posts the original's one notice that a draft beside its paste may not be kept; the outbox key
/// is the original's, so a later attempt of it posts nothing.
fn draft_notice(turn: &StreamingTurn<'_>, sources: &[String]) -> Option<effect::DraftNotice> {
    let pool = turn.pool?.clone();
    let runtime = tokio::runtime::Handle::try_current().ok()?;
    let (provider, channel) = (turn.provider.as_str().to_string(), turn.channel_id);
    let sources = sources.to_vec();
    Some(Box::new(move || {
        runtime.spawn(async move {
            let post = crate::services::discord::queue_io::retained_notice::draft_unproven;
            if let Err(error) = post(&pool, &provider, channel, &sources).await {
                tracing::warn!(channel_id = channel, %error, "draft notice not enqueued");
            }
        });
    }))
}

#[cfg(test)]
#[path = "owner_input_codex_tests.rs"]
mod codex_tests;
#[cfg(test)]
#[path = "owner_input_tests.rs"]
pub(super) mod tests;
