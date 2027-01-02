use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::chat::queue::input_owner::drive::{
    Drive, Front, FrontClaim, Handoff, Settled as Owed, claim_turn, prefer_idle_imessage,
};
use crate::services::chat::queue::input_owner::refusal::{Attempt, Cause, Failure, NoKey};
use crate::services::chat::queue::input_owner::target::front_context;
use crate::services::chat::queue::input_owner::{
    delay_notice, ingress, origin::InputOrigin, start,
};
use crate::services::session_host::surface_policy::uses_relay;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, PendingQueueItem,
    queued_head::v2::{BeforeEffect, Owner as QueueOwner},
};
#[cfg(unix)]
use {
    super::StreamingTurn,
    crate::domain::ids::MessageId,
    crate::services::chat::queue::decision_drain,
    crate::services::chat::queue::input_owner::claude_handoff::bound_pane,
    crate::services::chat::queue::input_owner::effect::{
        self, BusyClaude, BusyCodex, Clock, CodexInput, PreparedPayload,
    },
    crate::services::chat::queue::input_owner::origin::{Execution, joins_text},
    crate::services::chat::queue::input_owner::{
        held_watch, pump, refusal::Refusal, restart_seed, target,
    },
    crate::services::claude::hosted_turn::retry_probe::{self, RetryObservation},
    crate::services::claude_tui::busy_inject::Screen,
    crate::services::claude_tui::host_input::busy::BusyObservation,
    crate::services::claude_tui::{busy_inject, owner_input as scope},
    crate::services::codex_tui::input::submission::owned_prompt_frame as codex_hosted_frame,
    crate::services::codex_tui::signal::CodexPane,
    crate::services::provider::CancelToken,
    crate::services::tui_o::cutover::intake_route::{self, IntakeRoute},
    crate::services::turn_host::TurnHost,
    serde_json::{Value, json},
    std::cell::RefCell,
    std::path::PathBuf,
    std::rc::Rc,
    std::sync::{Arc, Mutex},
};
#[cfg(unix)]
mod native_input;
#[cfg(unix)]
use native_input::submit;

pub(in crate::services::chat) mod acp_input;
#[cfg(unix)]
pub mod busy_source;
#[cfg(unix)]
use busy_source::RunningTarget;
#[cfg(unix)]
pub(super) mod held_effects;
#[cfg(unix)]
#[path = "../intake_turn/owned_busy.rs"]
pub(in crate::services::chat) mod owned_busy;

#[cfg(unix)]
pub(super) struct Registration {
    native: Option<native_input::Producer>,
    mailbox: ChannelMailboxHandle,
    origin: InputOrigin,
    phase: target::Phase,
    attempt: serde_json::Value,
    sources: Vec<String>,
    transcript: PathBuf,
    pane: Option<(Arc<dyn CodexPane>, String)>,
    author: String,
    name: String,
    clock: Clock,
    observation: Option<BusyObservation>,
    recovery: super::start_failure::MissingRecovery,
}

#[cfg(unix)]
impl Registration {
    pub(super) fn observed(
        mailbox: ChannelMailboxHandle,
        (provider, origin, busy): (&str, InputOrigin, bool),
        (host, live): (&TurnHost, Option<(&str, &str)>),
        original: &PendingQueueItem,
    ) -> Result<Self, Failure> {
        let pane = match host {
            TurnHost::Hosted(plan) => bound_pane(plan),
            _ => None,
        };
        let (phase, target) = match &pane {
            None => (target::Phase::Absent, Value::Null),
            Some((_, _, target)) if busy => (target::Phase::Busy, target.clone()),
            Some((_, _, target)) => (target::Phase::Idle, target.clone()),
        };
        let source = match live.filter(|_| pane.is_some()) {
            Some((path, session_id)) => {
                use std::os::unix::fs::MetadataExt;
                let meta = std::fs::metadata(path).map_err(|error| error.to_string())?;
                json!({"kind":"existing","session_id":session_id,"transcript":path,
                    "file":[meta.dev(), meta.ino()],"offset":meta.len()})
            }
            None => json!({"kind":"pre_source","expected_session_id":null,
                "expected_transcript":null,"binding_watermark":null}),
        };
        let sources = match original.source_message_ids.as_slice() {
            [] => vec![original.message_id.to_string()],
            ids => ids.iter().map(u64::to_string).collect(),
        };
        Ok(Self {
            native: None,
            mailbox,
            origin,
            phase,
            attempt: json!({"nonce":busy_inject::fresh_nonce(),"provider":provider,
                "target":target,"source":source}),
            sources,
            transcript: live.map_or_else(PathBuf::new, |(path, _)| path.into()),
            pane: pane.map(|(pane, writer, _)| (pane, writer)),
            author: original.author_id.to_string(),
            name: format!("discord:{}", original.author_id),
            clock: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis().max(0) as u64),
            observation: None,
            recovery: Default::default(),
        })
    }
}

fn discord_unavailable() -> Failure {
    Failure::veto(NoKey::new(Cause::PaneUnavailable, "discord_unavailable"))
}

async fn check_channel_input(
    shared: &Shared,
    mailbox: &ChannelMailboxHandle,
    channel: ChannelId,
    front: &Front,
) -> Attempt {
    use crate::services::chat::actions::control::InputReadiness;
    let readiness = shared.input_readiness(channel, true).await;
    let held = match readiness {
        InputReadiness::Ready => return Ok(()),
        InputReadiness::Switching => acp_input::hold(mailbox, front.clone(), None, false).await,
        InputReadiness::Unavailable => {
            hold_start(mailbox, channel, front).await;
            Err(Failure::veto(NoKey::new(
                Cause::SessionSwitch,
                "channel_ai_transition",
            )))
        }
    };
    let _ = shared.transfer_waiting(channel).await;
    if matches!(readiness, InputReadiness::Switching)
        && shared.ready_for_input(channel, false).await
    {
        shared.owner_wake(channel);
    }
    held
}

pub fn owner_drive(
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
    let notice = runtime.clone().map(delay_notice::DelayNotice::Discord);
    let notice_runtime = runtime.clone();
    let shutdown = runtime.as_ref().map(|shared| shared.restart.grant_fence());
    #[cfg(windows)]
    let handoff: Handoff = std::sync::Arc::new(move |front| {
        let (runtime, mailbox, idle) = (runtime.clone(), busy.clone(), idle.clone());
        Box::pin(async move {
            let shared = runtime.ok_or_else(|| Failure::before_key("ACP runtime unavailable"))?;
            if crate::services::tui_input::input_key::is_discord_key(front.1.message_id) {
                check_channel_input(&shared, &mailbox, ChannelId::new(channel), &front).await?;
            }
            let granted = front.clone();
            let grant = mailbox
                .v2_request(move |slot| {
                    Ok(slot
                        .as_ref()
                        .and_then(|owner| owner.grant_number_of(&granted)))
                })
                .await?;
            let result = acp_input::dispatch(&shared, &mailbox, channel, &front, idle).await;
            if let Some(grant) = grant.filter(|_| result.is_err()) {
                mailbox
                    .v2_request(move |slot| {
                        slot.as_mut()
                            .ok_or("V2 not adopted")?
                            .hold_unclaimed_front(&front, grant)
                    })
                    .await?;
            }
            result
        })
    });
    #[cfg(unix)]
    let handoff: Handoff = std::sync::Arc::new(move |front| {
        let (mailbox, pool, provider, idle, runtime) = (
            busy.clone(),
            pool.clone(),
            provider.clone(),
            idle.clone(),
            runtime.clone(),
        );
        let settle = (runtime.clone(), front.1.message_id);
        let handoff = async move {
            let original = front.clone();
            if let Some(pool) = pool.as_ref()
                && crate::services::chat::external_sessions::wait::waiting(pool, channel, &provider)
                    .await
                    .is_some()
            {
                hold_start(&mailbox, ChannelId::new(channel), &front).await;
                return Err(Failure::veto(NoKey::new(Cause::WriterBoot, "binding_wait")));
            }
            if runtime.as_ref().is_some_and(|shared| {
                crate::services::chat::queue::input_owner::restart_gate::inflight(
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
            if let Some(settled) = crate::services::chat::input::dispatch::fail_unstartable_front(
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
            let granted = original.clone();
            let mut grant = mailbox
                .v2_request(move |slot| {
                    Ok(slot
                        .as_ref()
                        .and_then(|owner| owner.grant_number_of(&granted)))
                })
                .await?;
            let checked = async {
                let kept = front_context(&mailbox, &front).await?;
                if let Some(data) = kept
                    .as_ref()
                    .and_then(|ctx| ctx.pointer("/metadata/imessage_channel"))
                {
                    let store = pool
                        .as_ref()
                        .ok_or_else(|| Failure::before_key("imessage store unavailable"))?;
                    crate::db::imsg_reply::channel::confirm(store, data)
                        .await
                        .map_err(|e| Failure::before_key(e.to_string()))?;
                }
                Ok::<_, Failure>(kept)
            }
            .await;
            let kept = match checked {
                Ok(kept) => kept,
                Err(error) => {
                    if let Some(grant) = grant {
                        mailbox
                            .v2_request(move |slot| {
                                slot.as_mut()
                                    .ok_or("V2 not adopted")?
                                    .hold_unclaimed_front(&front, grant)
                            })
                            .await?;
                    }
                    return Err(error);
                }
            };
            if crate::services::chat::input::dispatch::writer_boot_held(
                runtime.as_ref(),
                &provider,
                channel,
                crate::domain::ids::MessageId::new(front.1.message_id),
            )
            .await
            {
                let id = ChannelId::new(channel);
                hold_writer_boot(&mailbox, id, &front, runtime.as_ref(), &provider, kept.as_ref(), || {
                    #[cfg(any(test, feature = "test-support"))]
                    crate::services::chat::queue::cancel_backstop_test_support::owner_boot_hold_finished(
                        id, front.1.message_id,
                    );
                }).await;
                return Err(Failure::veto(NoKey::new(
                    Cause::WriterBoot,
                    "writer_boot_held",
                )));
            }
            let origin = InputOrigin::from_context(kept.as_ref());
            let synthetic = !channel_input(origin, kept.as_ref());
            if origin == InputOrigin::Discord
                && let Some(source) = runtime.as_ref()
            {
                check_channel_input(source, &mailbox, ChannelId::new(channel), &front).await?;
            }
            let relayed = uses_relay(&provider, channel);
            let shared = runtime.as_ref();
            let handed = async |front| {
                if relayed
                    && let Some(shared) = shared
                    && acp_input::wait_for_turn(shared, &mailbox, channel, &front, kept.as_ref())
                        .await?
                {
                    return Ok(());
                }
                prefer_idle_imessage(&mailbox, &front).await?;
                decision_drain::hand_front(pool.as_ref(), &mailbox, kept.as_ref(), front, &*idle)
                    .await
            };
            let result = if !synthetic
                && shared.is_some_and(|data| {
                    data.channel_restart_recovery_pending(ChannelId::new(channel))
                }) {
                Err(Failure::veto(NoKey::new(
                    Cause::RestartRecovery,
                    "restart_recovery",
                )))
            } else if relayed {
                handed(front).await
            } else {
                match mailbox.try_snapshot().await {
                    Ok(snapshot) => {
                        let mut active = snapshot.active_user_message_id.map(|id| id.get());
                        let running = if let Some(token) = snapshot.cancel_token {
                            Some(
                                busy_target(
                                    shared, &mailbox, &provider, channel, &front, origin, token,
                                )
                                .await,
                            )
                        } else if origin.requires_restart_boundary() {
                            None
                        } else {
                            match busy_source::survived_restart(
                                shared,
                                &provider,
                                channel,
                                &mut active,
                            )
                            .await
                            {
                                Some(target) => {
                                    let checked = async {
                                        check_decision_frame(origin, &front)?;
                                        if let Some(shared) = shared {
                                            check_busy_routine(
                                                shared,
                                                &mailbox,
                                                ChannelId::new(channel),
                                                &front,
                                                origin,
                                            )
                                            .await?;
                                        }
                                        Ok(target)
                                    }
                                    .await;
                                    Some(checked)
                                }
                                None => None,
                            }
                        };
                        let exclusive =
                            target::exclusive(pool.as_ref(), channel, active, kept.as_ref());
                        match running {
                            None => handed(front).await,
                            Some(_)
                                if front.1.resumed_from.is_some()
                                    || !joins_text(&front.1.text)
                                    || exclusive.await =>
                            {
                                acp_input::hold(&mailbox, front, None, true).await
                            }
                            Some(Err(error)) => Err(error),
                            Some(Ok(row)) => {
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
                        }
                    }
                    Err(unreachable) => Err(format!("{unreachable:?}").into()),
                }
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
        let handoff = crate::services::chat::queue::input_owner::early_pending::after_handoff(
            settle.0, channel, settle.1, handoff,
        );
        Box::pin(handoff)
    });
    let settled: Option<Owed> = drains.map(|pool| {
        let settled: Owed = std::sync::Arc::new(move || {
            let (pool, (mailbox, provider)) = (pool.clone(), owed.clone());
            #[cfg(unix)]
            if let Some(shared) = &notice_runtime {
                tokio::spawn(shared.clone().resume_owed(ChannelId::new(channel)));
            }
            let runtime = notice_runtime.clone();
            Box::pin(async move {
                let drain = crate::services::chat::queue::input_owner::notice::drain;
                let drain = drain(&pool, &mailbox, &provider, channel, runtime.as_ref()).await;
                if let Err(error) = drain {
                    tracing::warn!(channel_id = channel, %error, "owner notices stay owed");
                }
            })
        });
        settled
    });
    #[cfg(all(unix, any(test, feature = "test-support")))]
    let settled = owned_busy::observe_settlement(channel, settled);
    Drive {
        shutdown,
        mailbox,
        channel,
        handoff,
        settled,
        notice,
    }
    .into()
}

#[cfg(unix)]
fn check_decision_frame(origin: InputOrigin, front: &Front) -> Attempt {
    if origin == InputOrigin::Decision
        && crate::utils::format::normalize_line_separators(&front.1.text) != front.1.text
    {
        return Err(Failure::veto(NoKey::new(
            Cause::NotSteerable,
            "frame_mismatch",
        )));
    }
    Ok(())
}

#[cfg(unix)]
async fn check_busy_routine(
    shared: &Shared,
    mailbox: &ChannelMailboxHandle,
    channel: ChannelId,
    front: &Front,
    origin: InputOrigin,
) -> Attempt {
    if origin == InputOrigin::Routine {
        let http = shared.turn_io(channel).ok_or_else(discord_unavailable)?;
        start_wait::checked_context(shared, (channel, &http), mailbox, front).await?;
    }
    Ok(())
}

#[cfg(unix)]
async fn busy_target(
    shared: Option<&Shared>,
    mailbox: &ChannelMailboxHandle,
    provider: &ProviderKind,
    channel: u64,
    front: &Front,
    origin: InputOrigin,
    token: Arc<CancelToken>,
) -> Result<RunningTarget, Failure> {
    let id = ChannelId::new(channel);
    check_decision_frame(origin, front)?;
    if !crate::services::tui_o::cutover::owns_output(channel) {
        return Err(unobserved());
    }
    let shared = shared.ok_or_else(unobserved)?;
    let key = crate::services::chat::adk_session::turn_session_key(shared, id, provider).await;
    let session = token
        .tmux_session_name()
        .or_else(|| {
            key.as_deref()
                .and_then(crate::services::chat::session_identity::tmux_name_from_session_key)
        })
        .ok_or_else(unobserved)?;
    check_busy_routine(shared, mailbox, id, front, origin).await?;
    Ok(RunningTarget {
        channel,
        session,
        key,
        token: Some(token),
    })
}

#[cfg(unix)]
fn channel_input(origin: InputOrigin, context: Option<&Value>) -> bool {
    !origin.requires_restart_boundary()
        && origin != InputOrigin::Routine
        && !context.is_some_and(|c| c["metadata"]["routine_id"].is_string())
}

#[cfg(unix)]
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
        token: expected,
    } = target;
    let host =
        crate::services::turn_host::for_turn(pool.as_ref(), &provider, channel, key.as_deref())
            .await;
    if !matches!(host, TurnHost::Hosted(_)) {
        return Err(unobserved());
    }
    let live = busy_source::bound_codex_hosted(&provider, &host, &session);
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
        .map(|(path, native)| (path.as_str(), native.as_str()));
    let at = (&host, live);
    let kind = (provider.as_str(), origin, true);
    let owner = observed
        .map(Ok)
        .unwrap_or_else(|| Registration::observed(mailbox.clone(), kind, at, &front.1))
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
    let channel_owned = channel_input(origin, None);
    let current = match expected.as_ref() {
        Some(expected) => active.as_ref().is_some_and(|token| {
            Arc::ptr_eq(token, expected)
                && token.tmux_session_name().is_none_or(|name| name == session)
        }),
        None => active.is_none() && !origin.requires_restart_boundary(),
    };
    if !current {
        return Err(unobserved());
    }
    let holder = expected.filter(|_| !channel_owned);
    let claim = claim_turn(&mailbox, front.1.message_id, &front).await?;
    let claim =
        claim.ok_or_else(|| Failure::veto(NoKey::new(Cause::FrontChanged, "front_not_granted")))?;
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

#[cfg(unix)]
fn unobserved() -> Failure {
    Failure::veto(NoKey::new(Cause::PaneUnavailable, "busy_turn_unobserved"))
}

#[cfg(unix)]
async fn paste_busy(
    (pool, provider, runtime): (Option<sqlx::PgPool>, ProviderKind, Option<Shared>),
    (channel, session, host): (u64, String, TurnHost),
    claim: FrontClaim,
    owner: Registration,
    (settled, holder): (Settled, Option<std::sync::Arc<CancelToken>>),
) -> Option<tokio::task::JoinHandle<Attempt>> {
    let head = &claim.front().1;
    let mut bodies = Vec::new();
    for item in std::iter::once(head).chain(claim.followers()) {
        match super::super::input_payload::busy_body(channel, item, pool.as_ref()).await {
            Ok(body) => bodies.push(body),
            Err(_) => {
                let refusal = NoKey::new(Cause::Uploads, "upload_materialization_failed");
                let _ = settled.send(Err(Failure::veto(refusal)));
                return None;
            }
        }
    }
    let payload = crate::services::tui_input::human_frame::joined_body(&bodies.join("\n\n"));
    if let (Some(pool), Some(shared)) = (&pool, &runtime) {
        use crate::services::chat::input::dispatch::replay_admission::discord_input;
        use crate::services::cluster::intake_router_hook::owner_record::input_start::admit_busy;
        let inputs = std::iter::once(head).chain(claim.followers()).map(|item| {
            let input = discord_input(
                provider.as_str(),
                channel,
                item.message_id,
                item.source_message_ids.iter().copied(),
                &item.text,
            );
            let key = json!([
                shared.token_hash,
                item.queued_generation,
                item.created_at_wall_time_ms
            ]);
            (input, key)
        });
        let writer = crate::services::tui_o::cutover::intake_route::input_writer;
        if let Err(error) = admit_busy(pool, inputs, writer).await {
            let _ = settled.send(Err(Failure::veto(NoKey::new(
                Cause::FrontChanged,
                error.to_string(),
            ))));
            return None;
        }
    }
    if let Some(shared) = &runtime
        && shared.outbound(ChannelId::new(channel)).is_ok()
    {
        for item in std::iter::once(head).chain(claim.followers()) {
            crate::services::chat::input::dispatch::watch_notice_sources(
                shared,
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
            .is_some_and(|token| token.cancelled.load(std::sync::atomic::Ordering::Acquire))
        {
            let refusal = unobserved();
            let _ = settled.send(Err(refusal.clone()));
            return Err(refusal);
        }
        let turn = StreamingTurn {
            native_context: None,
            pool: pool.as_ref(),
            shared: runtime.as_ref(),
            provider: &provider,
            prompt: &payload,
            session_id: None,
            working_dir: "",
            system_prompt: None,
            allowed_tools: &[],
            cancel: Arc::new(CancelToken::new()),
            tmux_session_name: Some(&session),
            session_key: None,
            host: &host,
            channel_id: channel,
            model: None,
            native_fast_mode: None,
            effort: None,
            compact_token_limit: None,
            force_fresh: false,
        };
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

#[cfg(unix)]
pub(in crate::services::chat) use claim::LateRead;
pub use claim::OwnerTurn;
#[cfg(unix)]
pub(super) use claim::Reply;
#[cfg(unix)]
pub(super) use claim::Settled;
use claim::Shared;
#[cfg(unix)]
use claim::StartRefusal;
pub(super) use claim::hold_start;
mod claim {
    use crate::domain::ids::ChannelId;
    use crate::services::chat::queue::input_owner::{
        drive::{Front, FrontClaim},
        origin::InputOrigin,
        refusal::Attempt,
    };
    use crate::services::turn_orchestrator::ChannelMailboxHandle;
    #[cfg(unix)]
    use std::sync::Mutex;
    pub(super) type Shared = std::sync::Arc<crate::services::chat::SharedData>;
    #[cfg(unix)]
    pub(super) enum StartRefusal {
        Host(crate::services::turn_host::HostedRefusal),
        Confirmed(super::super::start_failure::Kind, &'static str),
    }

    pub struct OwnerTurn {
        pub(super) mailbox: ChannelMailboxHandle,
        #[cfg(windows)]
        pub(super) authority: super::super::super::recorded_admission::ReadyChannel,
        #[cfg(unix)]
        pub(super) runtime: Option<Shared>,
        pub(super) claim: FrontClaim,
        pub(super) settled: Settled,
        pub(super) origin: InputOrigin,
        #[cfg(unix)]
        pub(super) late: LateRead,
        #[cfg(unix)]
        pub(in crate::services::chat::input::start::provider_dispatch) recovery:
            super::super::start_failure::MissingRecovery,
        #[cfg(unix)]
        pub(super) refusal: std::sync::Arc<Mutex<Option<StartRefusal>>>,
    }

    #[cfg(unix)]
    #[derive(Default)]
    pub(in crate::services::chat) struct LateRead {
        pub(super) resident:
            Option<Box<crate::db::dispatched_sessions::hosted_execution::HostedExecution>>,
        pub(super) own_turn: bool,
        pub(super) expired_start: bool,
    }

    pub(in crate::services::chat::input::start::provider_dispatch) type Settled =
        tokio::sync::oneshot::Sender<Attempt>;
    #[cfg(unix)]
    pub(in crate::services::chat::input::start::provider_dispatch) type Reply =
        std::sync::Arc<dyn Fn(&Attempt) + Send + Sync>;
    pub(in crate::services::chat::input::start::provider_dispatch) async fn hold_start(
        mailbox: &ChannelMailboxHandle,
        channel: ChannelId,
        front: &Front,
    ) {
        let held = front.clone();
        let held = mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            owner.hold_refused_start(&held)
        });
        if let Err(error) = held.await {
            tracing::warn!(channel_id = channel.get(), %error, "start hold unwatched");
        }
    }
}
impl OwnerTurn {
    #[cfg(unix)]
    pub(in crate::services::chat) fn resident(
        &self,
    ) -> Option<&crate::db::dispatched_sessions::hosted_execution::HostedExecution> {
        self.late.resident.as_deref()
    }

    #[cfg(all(unix, any(test, feature = "test-support")))]
    pub fn local_for_test(
        mailbox: ChannelMailboxHandle,
        claim: FrontClaim,
        settled: Settled,
    ) -> Self {
        Self {
            mailbox,
            runtime: None,
            claim,
            settled,
            origin: InputOrigin::Discord,
            late: Default::default(),
            recovery: Default::default(),
            refusal: Default::default(),
        }
    }

    pub(in crate::services::chat) fn restart_operation(&self) -> Option<&str> {
        self.claim
            .front()
            .0
            .as_deref()
            .filter(|_| self.origin == InputOrigin::RestartSeed)
    }

    #[cfg(unix)]
    pub(super) fn mailbox(&self) -> &ChannelMailboxHandle {
        &self.mailbox
    }
    pub fn claim(&self) -> &FrontClaim {
        &self.claim
    }
    #[cfg(unix)]
    pub(in crate::services::chat) fn refused(
        &self,
        refusal: crate::services::turn_host::HostedRefusal,
    ) {
        *self.refusal.lock().unwrap_or_else(|e| e.into_inner()) = Some(StartRefusal::Host(refusal));
    }

    #[cfg(unix)]
    pub(in crate::services::chat) fn missing_workspace(&self) {
        self.reject_start(
            super::start_failure::Kind::ThreadSessionMissing,
            "thread_workspace_missing",
        );
    }

    #[cfg(unix)]
    pub(in crate::services::chat) fn reject_start(
        &self,
        kind: super::start_failure::Kind,
        reason: &'static str,
    ) {
        *self.refusal.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(StartRefusal::Confirmed(kind, reason));
    }

    #[cfg(unix)]
    pub(in crate::services::chat) fn guard_expired_start(&mut self) {
        self.late.expired_start = true;
    }

    pub fn defer_before_submit(self, reason: &str) {
        self.defer(Failure::before_key(reason));
    }

    pub async fn hold_before_submit(self, reason: &str) {
        self.hold_before_submit_refusal(NoKey::from(reason)).await;
    }

    pub async fn hold_before_submit_refusal(self, reason: NoKey) {
        let (front, number) = (self.claim.front().clone(), self.claim.number());
        let hold = self.mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            if owner.owns_claim(&front, number) {
                owner.keep_pre_reserve_episode(&front)?;
                owner.hold_front(&front)?;
            }
            Ok(())
        });
        if let Err(error) = hold.await {
            tracing::warn!(message_id = self.claim.front().1.message_id, %error, "intake claim hold failed");
        }
        self.defer(Failure::before_key(reason));
    }

    fn defer(self, refusal: Failure) {
        let _ = self.settled.send(Err(refusal));
    }

    pub(in crate::services::chat) async fn fail_locally(self) {
        self.finish_claim(QueueOwner::fail_claimed_locally).await;
    }

    pub(in crate::services::chat) async fn release_to_peer(self) {
        self.finish_claim(QueueOwner::transfer_claimed_inputs).await;
    }

    pub async fn complete_locally(self) {
        self.finish_claim(QueueOwner::complete_claimed_locally)
            .await;
    }

    async fn finish_claim(
        self,
        finish: impl FnOnce(&mut QueueOwner, (&Front, u64), usize) -> Result<(), BeforeEffect>
        + Send
        + 'static,
    ) {
        let claim = self.claim;
        #[cfg(windows)]
        let authority = self.authority;
        let done = self.mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            let commit = || {
                finish(
                    owner,
                    (claim.front(), claim.number()),
                    claim.followers().len(),
                )
            };
            #[cfg(unix)]
            return Ok(commit());
            #[cfg(windows)]
            authority
                .gate
                .admit(|epoch| (authority.epoch.get() == epoch).then(commit))
                .flatten()
                .ok_or_else(|| "recorded input ownership changed".to_owned())
        });
        let result = match done.await {
            Ok(outcome) => outcome.map_err(Failure::from),
            Err(error) => Err(error.into()),
        };
        let _ = self.settled.send(result);
    }
}

pub fn drive(shared: &Shared, channel: ChannelId) -> std::sync::Arc<Drive> {
    let starts = std::sync::Arc::clone(shared);
    let idle: Handoff = std::sync::Arc::new(move |front| {
        Box::pin(start_granted_front(starts.clone(), channel, front))
    });
    let at = (shared.mailbox(channel), shared.pg_pool.clone());
    owner_drive(
        at,
        (shared.provider.clone(), channel.get()),
        idle,
        Some(shared.clone()),
    )
}

impl crate::services::chat::SharedData {
    pub fn owner_wake(self: &Shared, channel: ChannelId) {
        #[cfg(any(test, feature = "test-support"))]
        (self.owner_wake)(self, channel);
        #[cfg(not(any(test, feature = "test-support")))]
        self.wake_owner_drive(channel);
    }

    pub fn wake_owner_drive(self: &Shared, channel: ChannelId) {
        #[cfg(all(unix, any(test, feature = "test-support")))]
        {
            use crate::services::chat::queue::cancel_backstop_test_support as probe;
            probe::record_owner_wake(channel);
            if probe::run_owner_wake_for_tests(channel) {
                return;
            }
        }
        crate::services::chat::queue::input_owner::drive::wake(drive(self, channel));
    }
}

#[cfg(all(unix, any(test, feature = "test-support")))]
pub fn wake_drive_for_test(shared: &Shared, channel: ChannelId) {
    crate::services::chat::queue::input_owner::drive::wake(drive(shared, channel));
}

pub async fn admit_start(
    shared: &Shared,
    channel: ChannelId,
    (turn_id, text): (&str, &str),
    mut provenance: serde_json::Value,
) -> Option<ingress::Intake> {
    use ingress::Intake;
    let execution = ingress::execution(&shared.provider, channel.get());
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

pub async fn recover(shared: &Shared, channel: ChannelId) -> bool {
    #[cfg(unix)]
    return native_input::recover(shared, channel).await;
    #[cfg(windows)]
    {
        use crate::services::chat::queue::waiting_inputs::adopt_waiting_queue;
        match adopt_waiting_queue(shared, &shared.provider, channel).await {
            Ok((_, adopted)) => adopted,
            Err(error) => {
                tracing::warn!(%channel, %error, "recorded queue recovery held");
                false
            }
        }
    }
}

#[cfg(unix)]
pub mod pending_attached;
#[cfg(unix)]
#[path = "owner_input_start_wait.rs"]
mod start_wait;

pub async fn start_granted_front(shared: Shared, channel: ChannelId, front: Front) -> Attempt {
    #[cfg(unix)]
    use crate::services::chat::finish::{active_supply::settle_switched, native_prepare};
    use crate::services::chat::queue::transport::QueueTransport;
    #[cfg(unix)]
    use crate::services::chat::recovery::session_reader::first_input;
    #[cfg(unix)]
    use owned_busy::dead_bound::DeadBound::{Refused, Reobserve, Retry};
    let transport = QueueTransport::from_runtime(&shared, channel);
    let deps = transport
        .as_ref()
        .map(|transport| transport.intake_deps(&shared));
    let deps = deps.ok_or_else(discord_unavailable)?;
    let mailbox = shared.mailbox(channel);
    #[cfg(unix)]
    let kept = start_wait::checked_context(&shared, (channel, &deps.io), &mailbox, &front).await?;
    #[cfg(windows)]
    let authority = super::super::recorded_admission::ready_channel(
        &shared,
        &shared.provider,
        channel,
        |gate| Some(gate.current()),
    )
    .map_err(Failure::before_key)?;
    #[cfg(windows)]
    let kept = front_context(&mailbox, &front).await?;
    #[cfg(unix)]
    if crate::services::tui_o::cutover::claimed_child_input(channel.get()).is_err() {
        let (runtime, provider) = (Some(&shared), &shared.provider);
        hold_writer_boot(
            &mailbox,
            channel,
            &front,
            runtime,
            provider,
            kept.as_ref(),
            || {},
        )
        .await;
        return Err(Failure::veto(NoKey::new(
            Cause::WriterBoot,
            "writer_boot_held",
        )));
    }
    let origin = InputOrigin::from_context(kept.as_ref());
    #[cfg(unix)]
    let (refusal_reason, recovery, seed, resident) = {
        let seed = kept.as_ref().filter(|_| origin == InputOrigin::RestartSeed);
        if seed.is_none()
            && let Err(reason) = settle_switched(&shared, channel).await
        {
            hold_start(&mailbox, channel, &front).await;
            return Err(Failure::veto(NoKey::new(Cause::RestartRecovery, reason)));
        }
        let recovery = super::start_failure::MissingRecovery::default();
        let setting = shared.restart.setting_commands.lock(channel);
        let observed = if setting.try_lock().is_err() {
            Err(Reobserve("setting command in progress".into()))
        } else if !native_prepare::ingress_ready(&shared, channel).await {
            Err(Retry(
                "native input ownership unavailable or clearing".into(),
            ))
        } else if let Some(context) = kept.as_ref()
            && let Err(why) = start_wait::recover_dead(&shared, channel, context, &recovery).await
        {
            Err(why)
        } else if seed.is_none() {
            first_input(&shared, channel, None, true)
                .await
                .map_err(|hold| Reobserve(format!("first input held: {hold:?}")))
        } else {
            Ok(None)
        };
        let (refusal_reason, resident) = match observed {
            Ok(resident) => (None, resident),
            Err(Refused(reason)) => (Some(reason), None),
            Err(Retry(reason) | Reobserve(reason)) => {
                hold_start(&mailbox, channel, &front).await;
                let transition = shared.session_transition_locks.lock(channel);
                if transition.try_lock().is_err() {
                    use crate::services::chat::queue::kick_after_transition;
                    let released = "first_input_transition_released";
                    kick_after_transition(&shared, &shared.provider, channel, channel, released);
                }
                return Err(Failure::dead_bound_recovery(&reason));
            }
        };
        (refusal_reason, recovery, seed, resident)
    };
    let (held, holder) = (front.clone(), mailbox.clone());
    #[cfg(windows)]
    let settled_input = acp_input::settle_recorded(channel, &authority.root, &front).await?;
    let claim = claim_turn(&mailbox, front.1.message_id, &front).await?;
    let claim =
        claim.ok_or_else(|| Failure::veto(NoKey::new(Cause::FrontChanged, "front_not_granted")))?;
    let number = claim.number();
    #[cfg(unix)]
    if let Some(reason) = refusal_reason {
        return start_wait::reject(&shared, channel, (&mailbox, &claim), reason, recovery).await;
    }
    let (settled, answer) = tokio::sync::oneshot::channel();
    #[cfg(unix)]
    let failed =
        super::start_failure::Failure::claimed(&mailbox, &claim).with_recovery(recovery.clone());
    #[cfg(unix)]
    if let Some(context) = seed {
        failed.greeting_permit(&shared, channel, context).await?;
    }
    #[cfg(unix)]
    crate::services::chat::queue::input_owner::pending_recovery::recover(&shared, channel, &claim)
        .await;
    #[cfg(unix)]
    let refusal = std::sync::Arc::new(Mutex::new(None));
    let owner = OwnerTurn {
        mailbox,
        #[cfg(windows)]
        authority,
        #[cfg(unix)]
        runtime: Some(shared.clone()),
        claim,
        settled,
        origin,
        #[cfg(unix)]
        late: LateRead {
            resident,
            own_turn: !channel_input(origin, kept.as_ref()),
            ..LateRead::default()
        },
        #[cfg(unix)]
        recovery,
        #[cfg(unix)]
        refusal: refusal.clone(),
    };
    #[cfg(windows)]
    if let Some(end) = settled_input {
        owner.settle(end).await;
        return answer
            .await
            .map_err(|_| Failure::before_key("recorded settlement unavailable"))?;
    }
    let input = match acp_input::imessage_claim(&shared, channel, &front.1, kept.as_ref()).await {
        Ok(input) => input,
        Err(error) => return owner.reject_input(channel, error, answer).await,
    };
    let now = (std::time::SystemTime::now(), std::time::Instant::now());
    let join = crate::services::chat::input::dispatch::joined_intervention;
    let intervention = join(front.1, owner.claim.followers(), now);
    #[cfg(all(unix, any(test, feature = "test-support")))]
    let owner = match root_recovery_probe::root_recovery_launch(channel, owner, &intervention.text)
    {
        Ok(owner) => owner,
        Err(result) => {
            result.map_err(Failure::from)?;
            return answer
                .await
                .map_err(|_| Failure::before_key("turn_not_started"))?;
        }
    };
    let owner_name = crate::services::chat::queue_dispatch::kickoff::queued_owner_name;
    let name = owner_name(&shared, channel, intervention.author_id).await;
    let at = (shared.provider.clone(), channel);
    let with_claim = crate::services::imsg_reply::agy_input::with_claim;
    let mut pending = None;
    let started = match &kept {
        Some(context) => {
            pending = Some(owner);
            let start = super::super::headless_turn::start_owner_headless;
            let at = (&deps.io, &shared, deps.token);
            let start = start(at, channel, (&intervention.text, context), &mut pending);
            with_claim(input, start)
                .await
                .map(drop)
                .map_err(|error| Failure::from(error.to_string()))
        }
        None => {
            let start = crate::services::chat::input::dispatch::start_owner_front;
            let deadline = shared
                .dispatch
                .intake_dedup
                .get(&format!("mid:{}", intervention.message_id))
                .and_then(|stamp| stamp.2);
            let turn = start(&deps, at, &intervention, name, owner);
            crate::services::chat::session_runtime::scope_read_deadline(deadline, turn)
                .await
                .map(drop)
        }
    };
    #[cfg(unix)]
    if failed.discard_recovered(&shared, channel, &started).await? {
        return Err(Failure::before_key("recovery_start_discarded"));
    }
    #[cfg(unix)]
    let typed = refusal.lock().unwrap_or_else(|e| e.into_inner()).take();
    #[cfg(unix)]
    let mut writer = match typed {
        Some(StartRefusal::Host(crate::services::turn_host::HostedRefusal::OWriterNotReady)) => {
            writer_probe(
                Some(&shared),
                &shared.provider,
                channel.get(),
                kept.as_ref(),
            )
        }
        _ => None,
    };
    #[cfg(unix)]
    let confirmed = match typed {
        Some(StartRefusal::Host(refusal)) => {
            super::start_failure::confirmed_front(&refusal, &shared, channel, origin)
                .await
                .map(|kind| (kind, refusal.reason_code()))
        }
        Some(StartRefusal::Confirmed(kind, reason)) => Some((kind, reason)),
        None => None,
    };
    #[cfg(unix)]
    if let Some((kind, reason)) = confirmed {
        if failed
            .commit(kind, reason.to_owned(), Some(shared.clone()), channel, None)
            .await?
            .is_some()
        {
            return Err(Failure::start_failed());
        }
    }
    if let Some(owner) = pending {
        owner.hold_before_submit("headless_not_submitted").await;
    }
    let answered = answer.await;
    if !matches!(answered, Ok(Ok(()))) {
        let held = held.clone();
        holder
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                if owner.owns_claim(&held, number) {
                    owner.hold_front(&held)?;
                }
                Ok(())
            })
            .await?;
    }
    match (answered, started) {
        #[cfg(unix)]
        (_, Err(error)) if error.proof() == Refusal::BeforeKey(Cause::CustodyRetry) => {
            hold_start(&holder, channel, &held).await;
            Err(error)
        }
        #[cfg(unix)]
        (_, Err(error)) if error.proof() == Refusal::BeforeKey(Cause::WriterBoot) => {
            hold_writer_boot(
                &holder,
                channel,
                &held,
                Some(&shared),
                &shared.provider,
                kept.as_ref(),
                || {},
            )
            .await;
            Err(error)
        }
        #[cfg(unix)]
        (_, Err(_)) if writer.is_some() => {
            if let Some(probe) = writer.take() {
                held_watch::arm(channel.get(), probe);
            }
            hold_start(&holder, channel, &held).await;
            Err(Failure::veto(NoKey::new(
                Cause::BootstrapWaiting,
                "hosted_bootstrap_waits",
            )))
        }
        (Ok(settlement), _) => settlement,
        (Err(_), Err(error)) if error.proof().surely_unsent() => Err(error),
        (Err(_), Err(error)) => Err(Failure::before_key(String::from(error))),
        (Err(_), Ok(_)) => Err(Failure::before_key("turn_not_started")),
    }
}

#[cfg(unix)]
async fn hold_writer_boot(
    mailbox: &ChannelMailboxHandle,
    channel: ChannelId,
    front: &Front,
    runtime: Option<&Shared>,
    provider: &ProviderKind,
    kept: Option<&serde_json::Value>,
    after_hold: impl FnOnce(),
) {
    if let Some(probe) = writer_probe(runtime, provider, channel.get(), kept) {
        held_watch::arm(channel.get(), probe);
    }
    hold_start(mailbox, channel, front).await;
    after_hold();
    if crate::services::tui_o::writer::host::channel_accepts(channel.get())
        && intake_route::for_input_placement(provider.as_str(), channel.get()).await
            == IntakeRoute::Gateway
        && let Some(shared) = runtime
    {
        shared.wake_owner_drive(channel);
    }
}

#[cfg(unix)]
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
                    crate::services::chat::adk_session::turn_session_key(&shared, id, &provider)
                        .await
                }
            };
            let pool = &shared.pg_pool;
            let look = if canary {
                held_look(pool.as_ref(), &provider, channel, key.as_deref()).await
            } else {
                use crate::services::turn_host::{HostedRefusal, intake_refusal_before_turn};
                match intake_refusal_before_turn(pool.as_ref(), &provider, channel, || async {
                    key
                })
                .await
                {
                    Some(HostedRefusal::OWriterNotReady) => HeldLook::Wait,
                    Some(
                        HostedRefusal::HostedRowUnreadable { .. }
                        | HostedRefusal::AdmissionStopped { .. },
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

#[cfg(all(unix, any(test, feature = "test-support")))]
mod root_recovery_probe;
#[cfg(all(unix, any(test, feature = "test-support")))]
pub use root_recovery_probe::{
    RootRecoveryDriveEvent, install_root_recovery_drive_probe, install_root_recovery_launch,
};

#[cfg(unix)]
pub(super) fn execute_owned(
    turn: StreamingTurn<'_>,
    sender: std::sync::mpsc::Sender<crate::services::agent_protocol::StreamMessage>,
    owner: OwnerTurn,
) -> Attempt {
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
    if late.expired_start
        && !super::cold_dispatch_is_current(
            turn.host,
            turn.pool,
            turn.provider,
            turn.channel_id,
            turn.session_key,
        )
    {
        let error = Failure::before_key("expired_session_host_changed");
        let _ = settled.send(Err(error.clone()));
        return Err(error);
    }
    let registered = owned_busy::late(&turn, (origin, late.own_turn), &mailbox, &claim, || {
        let kind = (turn.provider.as_str(), origin, false);
        Registration::observed(mailbox.clone(), kind, (turn.host, None), &claim.front().1)
    });
    let as_restart = crate::services::codex::hosted_turn::restart_intent::scope;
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

#[cfg(unix)]
fn reply_once(settled: Settled) -> Reply {
    let slot = Mutex::new(Some(settled));
    std::sync::Arc::new(move |result| {
        if let Some(settled) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = settled.send(result.clone());
        }
    })
}

#[cfg(unix)]
enum Taken {
    Done(Attempt),
    Launch(Launch),
}

#[cfg(unix)]
type LaunchAttempt = Rc<RefCell<Option<Attempt>>>;

#[cfg(unix)]
pub(super) struct Launch {
    guard: scope::LaunchGuard,
    attempted: LaunchAttempt,
}

#[cfg(unix)]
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

#[cfg(unix)]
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
    let reply = reply_once(settled);
    let failure = super::start_failure::Failure::claimed(&owner.mailbox, &claim)
        .with_recovery(owner.recovery.clone());
    let context = turn.clone();
    let inside = failure.guard_reply(reply.clone(), turn.cancel.clone());
    let (result, pending) = match take_owned(&turn, claim, owner, inside) {
        Some(Taken::Done(result)) => (result, None),
        Some(Taken::Launch(launch)) => launch.finish(|| drive(turn, sender)),
        None => (Err(Failure::before_key("not_owned")), None),
    };
    let result = failure.finish_attempt(&context, result, pending);
    reply(&result);
    result
}

#[cfg(unix)]
fn take_owned(
    turn: &StreamingTurn<'_>,
    front: FrontClaim,
    registration: Registration,
    reply: Reply,
) -> Option<Taken> {
    match turn.host {
        TurnHost::NonTerminal => return None,
        TurnHost::Hosted(_) => {}
        TurnHost::Refused(refusal) => return Some(Taken::Done(Err(refusal.to_string().into()))),
    }
    let route = target::route(
        Execution::LocalTui,
        registration.origin,
        turn.provider.as_str(),
        registration.phase,
    )?;
    let handed_over = match route {
        target::Route::Cold => Some(scope::Lineage::Created),
        target::Route::HostedIdle => Some(scope::Lineage::Existing),
        _ => None,
    };
    if let Some(wanted) = handed_over {
        let owner = turn.tmux_session_name.map(str::to_owned);
        let seed = (registration.origin == InputOrigin::RestartSeed)
            .then(|| restart_seed::successor(&registration.mailbox, &front));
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
    let busy = matches!(
        route,
        target::Route::ClaudeBusy | target::Route::CodexHostedBusy
    );
    if busy {
        crate::logging::intake_timing::note_busy();
    }
    let originals: Vec<_> = std::iter::once(front.front().1.clone())
        .chain(front.followers().iter().cloned())
        .collect();
    let owned_person = registration.origin.is_person();
    let result = run(turn, route, registration, front);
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
            &[],
            &result,
        ));
    }
    reply(&result);
    Some(Taken::Done(result))
}

#[cfg(unix)]
fn created(
    r: Registration,
    frame: String,
    (wanted, owner): (scope::Lineage, Option<String>),
    (front, reply, attempted): (FrontClaim, Reply, LaunchAttempt),
) -> scope::LaunchHook {
    Box::new(move |lineage, target, source, writer, submit_created| {
        let attempt = || {
            if !pending_attached::admits(&wanted, &lineage, &r.attempt, &target, owner.as_deref()) {
                return Err(Failure::before_key(format!("lineage_refused: {lineage:?}")));
            }
            let frame = if r.attempt["provider"] == "codex" {
                codex_hosted_frame(&frame).map_err(Failure::invalid_prompt)?
            } else {
                frame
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
            let result = submit((&r.mailbox, r.clock), Some(front), prepared, leaf, r.native);
            reply(&result);
            result
        };
        let result = attempt();
        *attempted.borrow_mut() = Some(result.clone());
        result.map_err(String::from)
    })
}

#[cfg(unix)]
fn run(
    turn: &StreamingTurn<'_>,
    route: target::Route,
    r: Registration,
    front: FrontClaim,
) -> Attempt {
    let nonce = r.attempt["nonce"].as_str().unwrap_or_default().to_string();
    let session = || {
        turn.tmux_session_name
            .ok_or_else(|| Failure::before_key("owner input without a pane"))
    };
    let (frame, leaf) = match route {
        target::Route::ClaudeBusy => (
            busy_inject::frame("discord", &r.author, &r.name, &nonce, turn.prompt),
            BusyClaude {
                probe_guard: owned_busy::watch_guard(
                    turn.pool,
                    turn.host,
                    r.mailbox.clone(),
                    front.front(),
                ),
                operation: r
                    .observation
                    .as_ref()
                    .ok_or_else(unobserved)?
                    .prepare_busy(),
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
        target::Route::CodexHostedBusy => {
            use crate::services::codex_tui::busy_inject::{TurnVerdict, read_turn};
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
            let Some((target, writer)) = r.pane else {
                return Err(Failure::before_key("owner input without a pane"));
            };
            let leaf = BusyCodex {
                target,
                writer,
                input,
            }
            .leaf();
            (frame, leaf)
        }
        target::Route::Cold | target::Route::HostedIdle => {
            return Err(Failure::before_key("cold_launch_unowned"));
        }
        target::Route::Held(cause) => return Err(Failure::veto(target::held(cause))),
    };
    let prepared = PreparedPayload {
        frame,
        sources: r.sources,
        attempt: r.attempt,
    };
    submit((&r.mailbox, r.clock), Some(front), prepared, leaf, r.native)
}

#[cfg(all(unix, test))]
#[path = "owner_input_tests.rs"]
pub(super) mod tests;
