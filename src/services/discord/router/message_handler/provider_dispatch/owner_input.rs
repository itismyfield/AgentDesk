//! The owner branch: a channel registered with the input owner hands its input effect to the
//! owner's pump instead of a provider driver, and no refusal falls back to that driver.
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use super::StreamingTurn;
use crate::services::claude::herdr_turn::retry_probe::{self, RetryObservation};
use crate::services::claude_tui::busy_inject::Screen;
use crate::services::claude_tui::host_input::BusyOperation;
use crate::services::claude_tui::host_input::busy::BusyObservation;
use crate::services::claude_tui::{busy_inject, owner_input as scope};
use crate::services::codex_tui::input::submission::owned_prompt_frame as codex_herdr_frame;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::discord::queue_io::decision_drain;
use crate::services::discord::queue_io::input_owner::claude_handoff::{self, bound_herdr};
use crate::services::discord::queue_io::input_owner::drive::{
    Drive, Front, FrontClaim, Handoff, Settled as Owed, claim_turn,
};
use crate::services::discord::queue_io::input_owner::effect::{
    self, BusyClaude, BusyCodex, BusyCodexHerdr, Clock, CodexInput, PreparedPayload,
};
use crate::services::discord::queue_io::input_owner::origin::{
    Execution, InputOrigin, next_turn_only,
};
use crate::services::discord::queue_io::input_owner::refusal::{
    Attempt, Cause, Failure, NoKey, Refusal,
};
use crate::services::discord::queue_io::input_owner::{
    delay_notice, held_watch, ingress, pump, restart_seed, start, target,
};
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
    ) -> Result<Self, Failure> {
        Self::read_as(mailbox, kind, at, original, (until_done, None))
    }

    /// As `observed`; a tmux pane whose liveness its caller already read is registered as read.
    fn read_as(
        mailbox: ChannelMailboxHandle,
        (provider, origin, busy): (&str, InputOrigin, bool),
        (host, session, live): (&TurnHost, &str, Option<(&str, Option<&str>)>),
        original: &PendingQueueItem,
        (until_done, read): (Option<UntilDone>, Option<bool>),
    ) -> Result<Self, Failure> {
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
                PaneLiveness::ProbeError => {
                    return Err(Failure::veto(NoKey::new(
                        Cause::PaneUnavailable,
                        "pane_unobserved",
                    )));
                }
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
                return Err(Failure::veto(NoKey::new(
                    Cause::WriterBoot,
                    "writer_boot_held",
                )));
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
            let kept = front_context(&mailbox, &front).await?;
            if crate::services::discord::router::intake_dispatch::writer_boot_held(
                runtime.as_ref(),
                &provider,
                channel,
                poise::serenity_prelude::MessageId::new(front.1.message_id),
            )
            .await
            {
                let id = ChannelId::new(channel);
                let probe = writer_probe(runtime.as_ref(), &provider, channel, kept.as_ref());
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
                return Err(Failure::veto(NoKey::new(
                    Cause::WriterBoot,
                    "writer_boot_held",
                )));
            }
            let granted = original.clone();
            let mut grant = mailbox
                .v2_request(move |slot| {
                    Ok(slot
                        .as_ref()
                        .and_then(|owner| owner.grant_number_of(&granted)))
                })
                .await?;
            let origin = InputOrigin::from_context(kept.as_ref());
            let synthetic = !channel_input(origin, kept.as_ref());
            let start = match &kept {
                Some(context) if synthetic => claude_handoff::Start::Kept(context),
                context => claude_handoff::Start::Person(
                    context
                        .as_ref()
                        .filter(|value| value["origin"] == "headless"),
                ),
            };
            let shared = runtime.as_ref();
            // A handoff's own hold and the first start after it settle below like any other result.
            let handoff = match origin {
                _ if !synthetic
                    && shared.is_some_and(|data| {
                        data.channel_restart_recovery_pending(ChannelId::new(channel))
                    }) =>
                {
                    Err(Failure::veto(NoKey::new(
                        Cause::RestartRecovery,
                        "restart_recovery",
                    )))
                }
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
                        if active {
                            match busy_target(
                                shared,
                                &mailbox,
                                &provider,
                                channel,
                                &front,
                                kept.as_ref(),
                            )
                            .await
                            {
                                Ok(row) => {
                                    let mut retried = None;
                                    let busy = |front| async {
                                        let (result, again) = owned_busy::handoff(
                                            (&mailbox, pool.clone()),
                                            &provider,
                                            (channel, front),
                                            runtime.as_ref(),
                                            (row, origin),
                                        )
                                        .await;
                                        retried = again;
                                        result
                                    };
                                    let result = decision_drain::hand_front(
                                        pool.as_ref(),
                                        &mailbox,
                                        kept.as_ref(),
                                        front,
                                        busy,
                                    )
                                    .await;
                                    grant = retried.or(grant);
                                    result
                                }
                                Err(error) => Err(error),
                            }
                        } else {
                            handed(front).await
                        }
                    }
                    Err(unreachable) => Err(format!("{unreachable:?}").into()),
                },
            };
            #[cfg(any(test, feature = "test-support"))]
            owned_busy::note_drive_result(channel, &result.clone().map_err(String::from));
            let refusal = result.as_ref().err().map(Failure::proof);
            let held_grant = grant.filter(|_| {
                refusal.is_some_and(|error| ingress::Hold::from_refusal(error).is_some())
            });
            if let Some(grant) = held_grant {
                let held = original.clone();
                mailbox
                    .v2_request(move |slot| {
                        slot.as_mut()
                            .ok_or("V2 not adopted")?
                            .hold_unclaimed_front(&held, grant)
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
                &result.clone().map_err(String::from),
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
    Drive {
        mailbox,
        channel,
        handoff,
        settled,
        notice,
    }
    .into()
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
) -> Attempt {
    let kept = front_context(&mailbox, &front).await?;
    let origin = InputOrigin::from_context(kept.as_ref());
    let row = busy_target(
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

#[derive(Clone)]
struct RunningTarget {
    channel: u64,
    session: String,
    key: Option<String>,
    token: Option<Arc<CancelToken>>,
    row: Option<InflightTurnState>,
}

async fn hold_for_next_turn(
    mailbox: &ChannelMailboxHandle,
    front: &Front,
    claim: Option<u64>,
) -> Failure {
    let front = front.clone();
    let held = mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            let current = match claim {
                Some(number) => owner.owns_claim(&front, number),
                None => owner.grant_number_of(&front).is_some(),
            };
            if current {
                owner.end_episode_for_turn(&front)?;
                owner.hold_front(&front)?;
            }
            Ok(())
        })
        .await;
    match held {
        Ok(()) => Failure::veto(NoKey::new(
            Cause::OwnerRefused,
            "delegation_waits_for_next_turn",
        )),
        Err(error) => Failure::before_key(error),
    }
}

async fn busy_target(
    shared: Option<&Shared>,
    mailbox: &ChannelMailboxHandle,
    provider: &ProviderKind,
    channel: u64,
    front: &Front,
    kept: Option<&Value>,
) -> Result<RunningTarget, Failure> {
    let id = ChannelId::new(channel);
    if next_turn_only(kept.and_then(|context| context.get("metadata"))) {
        return Err(hold_for_next_turn(mailbox, front, None).await);
    }
    if InputOrigin::from_context(kept) == InputOrigin::Decision
        && crate::utils::format::normalize_line_separators(&front.1.text) != front.1.text
    {
        return Err(Failure::veto(NoKey::new(
            Cause::NotSteerable,
            "frame_mismatch",
        )));
    }
    let target = if crate::services::tui_o::cutover::owns_output(channel) {
        let shared = shared.ok_or_else(unobserved)?;
        let token = mailbox
            .cancel_token()
            .await
            .map_err(|_| unobserved())?
            .ok_or_else(unobserved)?;
        let key =
            crate::services::discord::adk_session::turn_session_key(shared, id, provider).await;
        let session = token
            .tmux_session_name()
            .or_else(|| {
                key.as_deref().and_then(
                    crate::services::discord::session_identity::tmux_name_from_session_key,
                )
            })
            .ok_or_else(unobserved)?;
        RunningTarget {
            channel,
            session,
            key,
            token: Some(token),
            row: None,
        }
    } else {
        let row =
            crate::services::discord::inflight::load_inflight_state_read_only(provider, channel)
                .ok_or_else(unobserved)?;
        RunningTarget {
            channel,
            session: row.tmux_session_name.clone().ok_or_else(unobserved)?,
            key: row.session_key.clone(),
            token: None,
            row: Some(row),
        }
    };
    if let Some(shared) = shared {
        let origin = InputOrigin::from_context(kept);

        if origin == InputOrigin::Routine {
            let http = shared
                .serenity_http_or_token_fallback()
                .ok_or_else(|| Failure::before_key("discord_unavailable"))?;
            start_wait::checked_context(shared, (id, &http), mailbox, front).await?;
        }
    }
    Ok(target)
}

fn channel_input(origin: InputOrigin, context: Option<&Value>) -> bool {
    !origin.requires_restart_boundary()
        && origin != InputOrigin::Routine
        && !context.is_some_and(|c| c["metadata"]["routine_id"].is_string())
}

async fn hand_running(
    (mailbox, pool, provider, runtime): (
        ChannelMailboxHandle,
        Option<sqlx::PgPool>,
        ProviderKind,
        Option<Shared>,
    ),
    target: RunningTarget,
    (front, origin): (Front, InputOrigin),
) -> Attempt {
    let RunningTarget {
        channel,
        session,
        key,
        token,
        row,
    } = target;
    let host =
        crate::services::turn_host::for_turn(pool.as_ref(), &provider, channel, key.as_deref())
            .await;
    let live = match row.as_ref() {
        Some(row) => busy_source::live_source(&provider, &host, &session, row),
        None => match &host {
            TurnHost::Herdr(_) => busy_source::bound_codex_herdr(&provider, &host, &session),
            TurnHost::Tmux => {
                crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(&session)
                    .map(|bound| (bound.output_path, bound.session_id))
            }
            _ => return Err(unobserved()),
        },
    };
    submit_busy_front(
        (mailbox, pool, provider, runtime),
        (channel, session, host),
        (front, origin),
        live,
        (row, true, token),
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
    (row, managed, expected): (Option<InflightTurnState>, bool, Option<Arc<CancelToken>>),
) -> Attempt {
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
            if error.proof().no_key() {
                error
            } else {
                Failure::veto(NoKey::new(
                    Cause::PaneUnavailable,
                    format!("busy_target_identity_unavailable: {error}"),
                ))
            }
        })?;
    if owner.phase != target::Phase::Busy {
        return Err(unobserved());
    }
    let active = mailbox.cancel_token().await.map_err(|_| unobserved())?;
    let holder = if let Some(expected) = expected {
        if !active.as_ref().is_some_and(|token| {
            Arc::ptr_eq(token, &expected)
                && token.tmux_session_name().is_none_or(|name| name == session)
        }) {
            return Err(unobserved());
        }
        (!channel_input(origin, None)).then_some(expected)
    } else if channel_input(origin, None) {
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
    let claim =
        claim.ok_or_else(|| Failure::veto(NoKey::new(Cause::FrontChanged, "front_not_granted")))?;
    // The running turn's token learns the attempt before its paste can land a row.
    if let (None, Some(token), Some(attempt)) = (&row, &active, owner.attempt["nonce"].as_str())
        && managed
    {
        token.native_stop.register_busy_child(attempt);
    }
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
        (Ok(Err(refused)), Some(thread)) if owned_busy::transient_refusal(&refused) => {
            thread.await.map_err(|error| error.to_string())?
        }
        (Ok(settlement), _) => settlement,
        (Err(_), Some(thread)) => thread.await.map_err(|error| error.to_string())?,
        (Err(_), None) => Err(unobserved()),
    }
}

fn busy_transition(
    shared: &Shared,
    channel: u64,
) -> Result<tokio::sync::OwnedMutexGuard<()>, Failure> {
    if ingress::restart_held(shared, ChannelId::new(channel)) {
        return Err(Failure::veto(NoKey::new(
            Cause::RestartRecovery,
            "restart_recovery",
        )));
    }
    shared
        .session_transition_locks
        .lock(ChannelId::new(channel))
        .try_lock_owned()
        .map_err(|_| Failure::veto(NoKey::new(Cause::SessionSwitch, "session_transition_busy")))
}

fn busy_holder_open(token: &CancelToken) -> bool {
    !token.cancelled.load(std::sync::atomic::Ordering::Acquire) && !token.native_stop.is_completed()
}

fn unobserved() -> Failure {
    Failure::veto(NoKey::new(Cause::PaneUnavailable, "busy_turn_unobserved"))
}

/// Runs the busy effect for a claimed front on a blocking thread that answers `settled` once the
/// input settled; a body that cannot be built answers there too and starts no thread.
async fn paste_busy(
    (pool, provider, runtime): (Option<sqlx::PgPool>, ProviderKind, Option<Shared>),
    (channel, session, host): (u64, String, TurnHost),
    claim: FrontClaim,
    owner: Registration,
    (settled, holder): (Settled, Option<std::sync::Arc<CancelToken>>),
) -> Option<tokio::task::JoinHandle<Attempt>> {
    let kept = match front_context(&owner.mailbox, claim.front()).await {
        Ok(kept) => kept,
        Err(error) => {
            let _ = settled.send(Err(error.into()));
            return None;
        }
    };
    if next_turn_only(kept.as_ref().and_then(|context| context.get("metadata"))) {
        let error = hold_for_next_turn(&owner.mailbox, claim.front(), Some(claim.number())).await;
        let _ = settled.send(Err(error));
        return None;
    }
    let mut head = claim.front().1.clone();
    if owner.origin == InputOrigin::Imessage
        && head.reply_context.is_none()
        && let Some(context) = kept
    {
        head.reply_context = crate::services::imsg_reply::with_started_contract(
            None,
            context["source"].as_str(),
            context.get("metadata"),
        );
    }
    let mut bodies = Vec::new();
    for item in std::iter::once(&head).chain(claim.followers()) {
        match super::super::input_payload::busy_body(channel, item, pool.as_ref()).await {
            Ok(body) => bodies.push(body),
            Err(_) => {
                let refusal = NoKey::new(Cause::Uploads, "upload_materialization_failed");
                let _ = settled.send(Err(Failure::veto(refusal)));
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
        execute_front(
            turn,
            std::sync::mpsc::channel().0,
            claim,
            owner,
            settled,
            super::drive,
        )
    }))
}

enum StartRefusal {
    Host(crate::services::turn_host::HerdrRefusal),
    MissingWorkspace,
}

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
    refusal: std::sync::Arc<Mutex<Option<StartRefusal>>>,
}

/// Whether the start's session id names the pane it writes to, and whether its fresh or snapshot
/// runtime-binding clear waits for that pane to read idle.
#[derive(Clone, Copy, Default)]
pub(in crate::services::discord) struct LateRead {
    own_turn: bool,
    clear_binding: bool,
    expired_start: bool,
}

impl OwnerTurn {
    pub(in crate::services::discord) fn restart_operation(&self) -> Option<&str> {
        self.front()
            .0
            .as_deref()
            .filter(|_| self.origin == InputOrigin::RestartSeed)
    }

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
        *self.refusal.lock().unwrap_or_else(|e| e.into_inner()) = Some(StartRefusal::Host(refusal));
    }

    pub(in crate::services::discord) fn missing_workspace(&self) {
        *self.refusal.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(StartRefusal::MissingWorkspace);
    }

    pub(in crate::services::discord) fn read_late(&mut self, clear_binding: bool) {
        self.late.clear_binding = clear_binding;
    }

    pub(in crate::services::discord) fn guard_expired_start(&mut self) {
        self.late.expired_start = true;
    }

    pub(in crate::services::discord) fn front(&self) -> &Front {
        self.claim.front()
    }

    /// No effect began: leave the original at the owner's front until another real wake.
    pub(in crate::services::discord) fn defer_before_submit(self, reason: &str) {
        self.defer(Failure::before_key(reason));
    }

    pub(in crate::services::discord) async fn defer_expiry(self, reason: &str) {
        let (front, number) = (self.front().clone(), self.claim.number());
        let hold = self.mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            if owner.owns_claim(&front, number) {
                owner.keep_pre_reserve_episode(&front)?;
                owner.hold_front(&front)?;
            }
            Ok(())
        });
        if let Err(error) = hold.await {
            tracing::warn!(message_id = self.front().1.message_id, %error, "expiry claim hold failed");
        }
        self.defer_before_submit(reason);
    }

    fn defer(self, refusal: Failure) {
        let _ = self.settled.send(Err(refusal));
    }

    /// The input finished locally with no provider turn: it leaves the queue and the drive goes on.
    pub(in crate::services::discord) async fn complete_locally(self) {
        let claim = self.claim;
        let done = self.mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            Ok(owner
                .complete_claimed_locally((claim.front(), claim.number()), claim.followers().len()))
        });
        let result = match done.await {
            Ok(outcome) => outcome.map_err(Failure::from),
            Err(error) => Err(error.into()),
        };
        let _ = self.settled.send(result);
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
    let idle: Handoff =
        std::sync::Arc::new(move |front| start_idle(starts.clone(), channel, front));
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
) -> Option<ingress::Intake> {
    use ingress::Intake;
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

/// An idle channel's front: the owner claims it, then a queued start presenting that claim runs
/// it; the drive hears the input's settlement, never the AI turn's.
pub(in crate::services::discord) fn start_idle(
    shared: Shared,
    channel: ChannelId,
    front: Front,
) -> futures::future::BoxFuture<'static, Attempt> {
    Box::pin(start_granted_front(shared, channel, front))
}

async fn start_granted_front(shared: Shared, channel: ChannelId, front: Front) -> Attempt {
    use crate::services::discord::queue_io::transport::QueueTransport;
    use crate::services::discord::recovery_engine::herdr_reader::first_input_hold;
    let transport = QueueTransport::from_runtime(&shared);
    let deps = transport
        .as_ref()
        .map(|transport| transport.intake_deps(&shared));
    let deps = deps
        .ok_or_else(|| Failure::veto(NoKey::new(Cause::PaneUnavailable, "discord_unavailable")))?;
    let mailbox = shared.mailbox(channel);
    let kept = start_wait::checked_context(&shared, (channel, deps.http), &mailbox, &front).await?;
    preclaim_wait::before_claim(&shared, channel, &front).await?;
    let origin = InputOrigin::from_context(kept.as_ref());
    let recovery = super::start_failure::MissingRecovery::default();
    let refusal_reason =
        if !crate::services::discord::turn_finalizer::native_prepare::ingress_ready(
            &shared, channel,
        )
        .await
        {
            Some("native input ownership unavailable or clearing".into())
        } else if let Some(context) = kept.as_ref()
            && let Err(reason) =
                start_wait::recover_dead(&shared, channel, context, &recovery).await
        {
            Some(reason)
        } else if origin != InputOrigin::RestartSeed
            && first_input_hold(&shared, &shared.provider, channel, None)
                .await
                .is_some()
        {
            Some("channel execution unavailable".into())
        } else {
            None
        };
    let (held, holder) = (front.clone(), mailbox.clone());
    let claim = claim_turn(&mailbox, front.1.message_id, &front).await?;
    let claim =
        claim.ok_or_else(|| Failure::veto(NoKey::new(Cause::FrontChanged, "front_not_granted")))?;
    if let Some(reason) = refusal_reason {
        return start_wait::reject(&shared, channel, (&mailbox, &claim), reason, recovery).await;
    }
    let (settled, answer) = tokio::sync::oneshot::channel();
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
        late: LateRead {
            own_turn: !channel_input(origin, kept.as_ref()),
            ..LateRead::default()
        },
        recovery,
        refusal: refusal.clone(),
    };
    let now = (std::time::SystemTime::now(), std::time::Instant::now());
    let join = crate::services::turn_orchestrator::joined_intervention;
    let intervention = join(front.1, owner.claim.followers(), now);
    #[cfg(any(test, feature = "test-support"))]
    let owner = match root_recovery_probe::root_recovery_launch(channel, owner, &intervention.text)
    {
        Ok(owner) => owner,
        Err(result) => return result.map_err(Failure::from),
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
            started
                .map(drop)
                .map_err(|error| Failure::from(error.to_string()))
        }
        (Some(_), None) => {
            drop(owner);
            Err(Failure::veto(NoKey::new(
                Cause::PaneUnavailable,
                "discord_unavailable",
            )))
        }
        (None, _) => {
            let start = crate::services::discord::router::start_owner_front;
            start(&deps, at, &intervention, name, owner).await.map(drop)
        }
    };
    if failed.discard_recovered(&shared, channel, &started).await? {
        return Err(Failure::before_key("recovery_start_discarded"));
    }
    let typed = refusal.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut writer = match typed {
        Some(StartRefusal::Host(crate::services::turn_host::HerdrRefusal::OWriterNotReady)) => {
            writer_probe(
                Some(&shared),
                &shared.provider,
                channel.get(),
                kept.as_ref(),
            )
        }
        _ => None,
    };
    let confirmed = match typed {
        Some(StartRefusal::Host(refusal)) => {
            super::start_failure::confirmed_front(&refusal, &shared, channel, origin)
                .await
                .map(|kind| (kind, refusal.reason_code()))
        }
        Some(StartRefusal::MissingWorkspace) => Some((
            super::start_failure::Kind::ThreadSessionMissing,
            "thread_workspace_missing",
        )),
        None => None,
    };
    if let Some((kind, reason)) = confirmed {
        if failed
            .commit(
                kind,
                reason.to_owned(),
                Ok(None),
                Some(shared.clone()),
                channel,
                None,
            )
            .await?
            .is_some()
        {
            return Err(Failure::start_failed());
        }
    }
    match (answer.await, started) {
        (_, Err(error)) if error.proof() == Refusal::BeforeKey(Cause::CustodyRetry) => {
            hold_start(&holder, channel, &held).await;
            Err(error)
        }
        (_, Err(error)) if error.proof() == Refusal::BeforeKey(Cause::WriterBoot) => {
            if let Some(probe) = writer_probe(
                Some(&shared),
                &shared.provider,
                channel.get(),
                kept.as_ref(),
            ) {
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
        (_, Err(_)) if writer.is_some() => {
            if let Some(probe) = writer.take() {
                held_watch::arm(channel.get(), probe);
            }
            hold_start(&holder, channel, &held).await;
            Err(Failure::veto(NoKey::new(
                Cause::BootstrapWaiting,
                "herdr_bootstrap_waits",
            )))
        }
        (Ok(settlement), _) => settlement,
        (Err(_), Err(error)) if error.proof().surely_unsent() => Err(error),
        (Err(_), Err(error)) => Err(Failure::before_key(String::from(error))),
        (Err(_), Ok(_)) => Err(Failure::before_key("turn_not_started")),
    }
}

fn writer_probe(
    shared: Option<&Shared>,
    provider: &ProviderKind,
    channel: u64,
    kept: Option<&serde_json::Value>,
) -> Option<held_watch::ScreenProbe> {
    use crate::services::turn_host::{HeldLook, bootstrap_watched, held_look};
    let canary = bootstrap_watched(provider, channel);
    if !canary && kept.is_none_or(|context| context["origin"] != "headless") {
        return None;
    }
    let shared = Arc::downgrade(shared?);
    let kept = kept.cloned().map(Arc::new);
    let provider = provider.clone();
    let runtime = tokio::runtime::Handle::current();
    Some(Box::new(move || {
        let Some(shared) = shared.upgrade() else {
            return Screen::Gone;
        };
        let (provider, kept) = (provider.clone(), kept.clone());
        let (sender, judged) = std::sync::mpsc::sync_channel(1);
        runtime.spawn(async move {
            let id = ChannelId::new(channel);
            let key = match kept.as_deref() {
                Some(context) => {
                    super::super::headless_turn::owner_start_session_key(&shared, id, context).await
                }
                None => {
                    crate::services::discord::adk_session::turn_session_key(&shared, id, &provider)
                        .await
                }
            };
            let pool = &shared.pg_pool;
            let look = if canary {
                held_look(pool.as_ref(), &provider, channel, key.as_deref()).await
            } else {
                use crate::services::turn_host::{HerdrRefusal, intake_refusal_before_turn};
                match intake_refusal_before_turn(pool.as_ref(), &provider, channel, || async {
                    key
                })
                .await
                {
                    Some(HerdrRefusal::OWriterNotReady) => HeldLook::Wait,
                    Some(
                        HerdrRefusal::HostedRowUnreadable { .. }
                        | HerdrRefusal::AdmissionStopped { .. },
                    ) => HeldLook::Unread,
                    None if matches!(
                        intake_route::for_input_placement(provider.as_str(), channel).await,
                        IntakeRoute::Hold(_)
                    ) =>
                    {
                        HeldLook::Wait
                    }
                    _ => HeldLook::Ready,
                }
            };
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
) -> Attempt {
    use crate::services::platform::tmux::pane_liveness;
    let restart = owner.restart_operation().map(str::to_owned);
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
    if late.expired_start && !super::permits_cold_dispatch(turn.host, turn.tmux_session_name) {
        let error = Failure::before_key("expired_session_host_changed");
        let _ = settled.send(Err(error.clone()));
        return Err(error);
    }
    let session = turn.tmux_session_name.unwrap_or_default();
    let may_join = !late.own_turn && !late.clear_binding && !turn.force_fresh;
    if late.clear_binding
        && !late.expired_start
        && let Some(tmux) = turn.tmux_session_name
    {
        crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(tmux);
    }
    let registered = owned_busy::late(
        &turn,
        (origin, late.own_turn),
        &mailbox,
        claim.front(),
        || {
            let live = matches!(turn.host, TurnHost::Tmux)
                && pane_liveness(session) == PaneLiveness::Live
                && !other_account(turn.provider.as_str(), session);
            let running = (live && may_join)
                .then(|| running_transcript(&turn, session))
                .flatten();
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
                            owner.until_done = busy_observer(&turn, &sender, &mut owner);
                            owner
                        },
                    )
                }
                None => {
                    let observer = live.then(|| observer(&turn, &sender)).flatten();
                    let kind = (turn.provider.as_str(), origin, false);
                    let at = (turn.host, session, None);
                    let front = &claim.front().1;
                    Registration::observed(mailbox.clone(), kind, at, front, observer)
                }
            }
        },
    );
    // Only the greeting of an explicit restart carries its operation to a Codex launch.
    let as_restart = crate::services::codex::herdr_turn::restart_intent::scope;
    match registered {
        Ok(mut owner) => as_restart(restart, || {
            owner.native = native_input::for_front(&turn, &claim, true);
            owner.recovery = recovery;
            execute_front(turn, sender, claim, owner, settled, super::drive)
        }),
        Err(error) => {
            let _ = settled.send(Err(error.clone()));
            Err(error)
        }
    }
}

fn running_transcript(turn: &StreamingTurn<'_>, session: &str) -> Option<(String, Option<String>)> {
    (*turn.provider == ProviderKind::Claude).then_some(())?;
    let dir = Some(turn.working_dir).filter(|dir| !dir.is_empty());
    let resolve = super::super::tui_followup::claude_followup_transcript;
    if let Some(path) = resolve(dir, turn.session_id, Some(session))
        && crate::services::tui_turn_state::observe_claude_jsonl_turn_state(&path).is_busy()
    {
        return Some((
            path.display().to_string(),
            turn.session_id.map(str::to_owned),
        ));
    }
    let (path, native) = crate::services::claude_tui::readiness::running_turn(session)?;
    Some((path.display().to_string(), Some(native)))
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
pub(super) type Settled = tokio::sync::oneshot::Sender<Attempt>;
pub(super) type Reply = std::sync::Arc<dyn Fn(&Attempt) + Send + Sync>;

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
    Done(Attempt),
    /// The driver runs its launch, and the owner writes the created execution's first prompt.
    Launch(Launch),
}

type LaunchAttempt = Rc<RefCell<Option<Attempt>>>;

pub(super) struct Launch {
    guard: scope::LaunchGuard,
    attempted: LaunchAttempt,
}

impl Launch {
    pub(super) fn finish(
        self,
        drive: impl FnOnce() -> Result<(), String>,
    ) -> (Attempt, Option<RetryObservation>) {
        drop(retry_probe::take());
        let driven = drive();
        let pending = retry_probe::take();
        if let Some(Err(error)) = self.attempted.take() {
            return (Err(error), None);
        }
        let not_owned = Failure::launch_not_owned;
        match (driven, pending) {
            (Err(detail), Some(probe)) => {
                let cause = Cause::from(&probe.0);
                (
                    Err(Failure::before_key(NoKey::new(cause, detail))),
                    Some(probe),
                )
            }
            (result, _) => (
                self.guard.finish(result.map_err(Failure::from), not_owned),
                None,
            ),
        }
    }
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
pub(super) fn execute_front<'a>(
    turn: StreamingTurn<'a>,
    sender: std::sync::mpsc::Sender<crate::services::agent_protocol::StreamMessage>,
    claim: FrontClaim,
    owner: Registration,
    settled: Settled,
    drive: impl FnOnce(
        StreamingTurn<'a>,
        std::sync::mpsc::Sender<crate::services::agent_protocol::StreamMessage>,
    ) -> Result<(), String>,
) -> Attempt {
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
    let (result, pending) = match cold_retry::take(&turn, &sender, claim, owner, inside) {
        Some(Taken::Done(result)) => (result, None),
        Some(Taken::Launch(launch)) => launch.finish(|| drive(turn, sender)),
        None => (Err(Failure::before_key("not_owned")), None),
    };
    let result = failure.finish_attempt(&context, watch, result, pending);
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
        TurnHost::StreamJson => return None,
        TurnHost::Tmux => "tmux",
        TurnHost::Herdr(_) => "herdr",
        TurnHost::Refused(refusal) => return Some(Taken::Done(Err(refusal.to_string().into()))),
        // `execute` brings a returning session back first; one still returning is never written.
        TurnHost::Return(_) => {
            return Some(Taken::Done(Err(Failure::before_key("host_returning"))));
        }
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
        let attempted = LaunchAttempt::default();
        let hook = created(
            registration,
            turn.prompt.into(),
            (wanted, owner),
            (front, reply, attempted.clone()),
        );
        let guard = scope::install_launch(hook);
        if let Some(record) = seed {
            scope::install_successor(record);
        }
        return Some(Taken::Launch(Launch { guard, attempted }));
    }
    // An idle pane runs a new turn, so it holds the node's execution capacity until that AI turn
    // ends; a busy pane writes into the turn that already holds it.
    let idle = matches!(route, target::Route::ClaudeIdle | target::Route::CodexIdle);
    // An idle submit starts an AI turn only its provider's observer reads, so none is sent without it.
    let until_done = match (idle, registration.until_done.take()) {
        (true, None) => {
            return Some(Taken::Done(Err(Failure::veto(NoKey::new(
                Cause::IdleUnobserved,
                "idle_unobserved",
            )))));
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
                Err(refused) => {
                    return Some(Taken::Done(Err(Failure::veto(NoKey::new(
                        Cause::Other,
                        refused,
                    )))));
                }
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
    let owned_person = front.is_some() && registration.origin.is_person();
    let result = run(turn, (route, declared), registration, front);
    if busy
        && let Some(shared) = turn.shared
        && !(owned_person && result.as_ref().is_err_and(owned_busy::transient_refusal))
    {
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
        (Ok(()), Some(until_done)) => until_done().map_err(Failure::from),
        // A write that may have landed starts an AI turn, so the capacity is held to its end too;
        // a stop that took the Claude writer's gate before its first key started none.
        (Err(error), Some(until_done))
            if !error.proof().surely_unsent()
                && !gate.as_ref().is_some_and(|gate| gate.stopped_before_key()) =>
        {
            until_done().map_err(Failure::from).and(Err(error))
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
    (front, reply, attempted): (Option<FrontClaim>, Reply, LaunchAttempt),
) -> scope::LaunchHook {
    Box::new(move |lineage, target, source, writer, submit_created| {
        let attempt = || {
            if !pending_attached::admits(&wanted, &lineage, &r.attempt, &target, owner.as_deref()) {
                return Err(Failure::before_key(format!("lineage_refused: {lineage:?}")));
            }
            let frame = match (r.attempt["provider"].as_str(), target["host"].as_str()) {
                (Some("codex"), Some("herdr")) => {
                    codex_herdr_frame(&frame).map_err(Failure::invalid_prompt)?
                }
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
        };
        let result = attempt();
        *attempted.borrow_mut() = Some(result.clone());
        result.map_err(String::from)
    })
}

/// Writes the prepared input on `route`; `declared` says a reader set up before the write answers it.
fn run(
    turn: &StreamingTurn<'_>,
    (route, declared): (target::Route, bool),
    r: Registration,
    front: Option<FrontClaim>,
) -> Attempt {
    let nonce = r.attempt["nonce"].as_str().unwrap_or_default().to_string();
    let session = || {
        turn.tmux_session_name
            .ok_or_else(|| Failure::before_key("owner input without a pane"))
    };
    let pane = |program| {
        busy_inject::BusyTarget::with_program(session()?, program).map_err(Failure::before_key)
    };
    if route == target::Route::ClaudeBusy
        && matches!(turn.host, TurnHost::Tmux)
        && let Some(claim) = &front
    {
        let original = claim.front().clone();
        tokio::runtime::Handle::current()
            .block_on(r.mailbox.v2_request(move |slot| {
                slot.as_mut()
                    .ok_or("V2 not adopted")?
                    .end_episode_for_turn(&original)
            }))
            .map_err(Failure::before_key)?;
    }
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
                }
                .map_err(Failure::before_key)?,
                session: session()?.into(),
                transcript: r.transcript,
                channel: turn.channel_id,
                source: "discord".into(),
                author: r.author,
                name: r.name,
                nonce,
                text: turn.prompt.into(),
            }
            .leaf(),
        ),
        target::Route::ClaudeIdle => (
            turn.prompt.into(),
            effect::idle_claude(
                pane(r.program)?,
                session()?.into(),
                turn.channel_id,
                turn.cancel.clone(),
            ),
        ),
        target::Route::CodexIdle => (
            codex_herdr_frame(turn.prompt).map_err(Failure::invalid_prompt)?,
            effect::idle_codex(pane(r.program)?, session()?.into(), turn.channel_id),
        ),
        target::Route::CodexBusy | target::Route::CodexHerdrBusy => {
            // A readable rollout supplies a diagnostic turn, not permission to deliver.
            use crate::services::codex_tui::busy_inject::{TIMING, TurnVerdict, read_turn};
            let target_turn = match read_turn(&r.transcript) {
                Some(TurnVerdict::KnownModelTurn(turn)) => turn,
                Some(_) => String::new(),
                None => {
                    return Err(Failure::veto(NoKey::new(
                        Cause::TranscriptUnavailable,
                        "busy_turn: transcript unavailable",
                    )));
                }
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
                    pane: pane(r.program)?,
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
                (_, None) => return Err(Failure::before_key("owner Herdr input without a pane")),
            };
            (frame, leaf)
        }
        // Every other create or idle pane belongs to a driver that does not hand it over yet.
        target::Route::Cold => return Err(Failure::before_key("cold_launch_unowned")),
        target::Route::HerdrIdle => return Err(Failure::before_key("idle_unowned")),
        target::Route::Held(cause) => return Err(Failure::veto(target::held(cause))),
    };
    let prepared = PreparedPayload {
        frame,
        sources: r.sources,
        attempt: r.attempt,
    };
    submit((&r.mailbox, r.clock), front, prepared, leaf, r.native)
}

#[cfg(test)]
#[path = "owner_input_codex_tests.rs"]
mod codex_tests;
#[cfg(test)]
#[path = "owner_input_tests.rs"]
pub(super) mod tests;
