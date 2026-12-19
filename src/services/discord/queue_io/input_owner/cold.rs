//! Runs a reserved cold attempt under the owner's writer and input scope.
use crate::services::tui_input::human_frame::history::v2 as history;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle,
    native_settlement::{AttemptId, StoreError},
    queued_head::v2::BeforeEffect,
    queued_head::v2_types::AttemptSource,
};
use std::sync::Arc;

pub(super) type NativeOwner = Arc<crate::services::discord::native_owners::ChannelOwner>;

#[derive(Clone)]
pub(super) struct NativeAttempt {
    pub(super) owner: NativeOwner,
    pub(super) id: AttemptId,
    ticket: history::native::Ticket,
}

pub struct ColdOutcome<O> {
    pub result: Result<O, String>,
    pub not_sent: Option<crate::services::claude_tui::owner_input::NotSentProof>,
    pub(super) native: Option<NativeAttempt>,
}

pub async fn v2_cold_observed<O: Send + 'static>(
    mailbox: &ChannelMailboxHandle,
    now: u64,
    clock: std::sync::Arc<dyn Fn() -> u64 + Send + Sync>,
    effect: impl FnOnce(String) -> Result<O, String> + Send + 'static,
) -> Result<(serde_json::Value, ColdOutcome<O>), String> {
    observe(mailbox, now, clock, effect, None)
        .await
        .map_err(|failure| match failure {
            ColdFailure::BeforeLeaf(refusal) => refusal.into(),
            ColdFailure::Worker(detail) => detail,
        })
}

pub(super) enum ColdFailure {
    BeforeLeaf(BeforeEffect),
    Worker(String),
}

pub(super) async fn observe<O: Send + 'static>(
    mailbox: &ChannelMailboxHandle,
    now: u64,
    clock: std::sync::Arc<dyn Fn() -> u64 + Send + Sync>,
    effect: impl FnOnce(String) -> Result<O, String> + Send + 'static,
    native_owner: Option<NativeOwner>,
) -> Result<(serde_json::Value, ColdOutcome<O>), ColdFailure> {
    use crate::services::claude_tui::owner_input;
    use std::sync::Mutex;
    let channel_owner = native_owner.is_some();
    let (key, original, frame, ledger, channel, retry_due) = mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            let key = owner.active_attempt()?;
            if !matches!(key.attempt.provider.as_str(), "claude" | "codex")
                || !matches!(key.attempt.target.host.as_str(), "tmux" | "herdr")
            {
                return Err("provider_unsupported".into());
            }
            let head = owner.snapshot.head_injection.as_ref().ok_or("no head")?;
            let frame = head.payload.as_ref().ok_or("unprepared")?.frame.clone();
            let original = head.original.clone();
            let channel = original.channel_id.ok_or("missing channel")?;
            let retry_due = owner
                .attempt_readiness_hold(&key)
                .map(|hold| (hold.started_at_ms, hold.due_at_ms));
            let ledger = if channel_owner {
                None
            } else {
                let registry = history::Registry::runtime()?;
                owner.prepare_history(&registry)?;
                let namespace = owner
                    .snapshot
                    .namespace
                    .clone()
                    .ok_or("missing namespace")?;
                Some((registry, namespace, owner.arm_bootstrap(&key, now)))
            };
            Ok((key, original, frame, ledger, channel, retry_due))
        })
        .await
        .map_err(|detail| ColdFailure::BeforeLeaf(BeforeEffect::Other(detail)))?;
    let (permit, ledger, native) = match (native_owner, ledger) {
        (Some(owner), None) => {
            let mut store = owner.lock().await;
            let (id, permit) = store
                .prepare_first_key(mailbox, &key, &original, now)
                .await
                .map_err(|error| {
                    ColdFailure::BeforeLeaf(match error {
                        StoreError::BeforeEffect(refusal) => refusal,
                        error => BeforeEffect::Other(format!(
                            "native first key reservation held: {error:?}"
                        )),
                    })
                })?;
            let mut ticket = store.native_ticket(&id).ok_or_else(|| {
                ColdFailure::BeforeLeaf(BeforeEffect::Other(
                    "native attempt ticket unavailable".into(),
                ))
            })?;
            if let AttemptSource::Existing {
                session_id,
                transcript,
                file,
                offset,
            } = &key.attempt.source
            {
                ticket.source = Some(history::Source {
                    target: ticket.key["attempt"]["target"].clone(),
                    provider: key.attempt.provider.clone(),
                    session_id: session_id.clone(),
                    transcript: std::path::PathBuf::from(transcript.as_str()),
                    file: *file,
                    offset: *offset,
                    binding_watermark: None,
                });
            }
            (
                permit,
                None,
                Some(NativeAttempt {
                    owner: owner.clone(),
                    id,
                    ticket,
                }),
            )
        }
        (None, Some((history, namespace, permit))) => (
            permit.map_err(ColdFailure::BeforeLeaf)?,
            Some((history, namespace)),
            None,
        ),
        _ => {
            return Err(ColdFailure::BeforeLeaf(BeforeEffect::Other(
                "native effect backend mismatch".into(),
            )));
        }
    };
    let identity = serde_json::to_value(&key)
        .map_err(|e| ColdFailure::BeforeLeaf(BeforeEffect::Other(e.to_string())))?;
    let fallback = identity.clone();
    let mailbox = mailbox.clone();
    let timing = crate::logging::intake_timing::carry();
    tokio::task::spawn_blocking(move || {
        let _timing = timing.entered();
        let outcome = (|| {
            let lease = Arc::new(Mutex::new((permit.consume(&key)?, None::<String>)));
            let (m, k, c) = (mailbox.clone(), key.clone(), clock.clone());
            let native_approval = native.clone();
            let approved = std::sync::atomic::AtomicBool::new(false);
            let approve: owner_input::Approve = Arc::new(move || {
                let (key, clock) = (k.clone(), c.clone());
                let channel_owner = native_approval.is_some();
                tokio::runtime::Handle::current().block_on(async {
                    m.v2_request(move |s| {
                        let owner = s.as_mut().ok_or("owner missing")?;
                        if channel_owner {
                            owner.approve_native_first_key(&key, &*clock)
                        } else {
                            owner.approve_first_key(&key, &*clock)
                        }
                    })
                    .await?;
                    if let Some(native) = &native_approval
                        && !approved.load(std::sync::atomic::Ordering::Acquire)
                    {
                        native
                            .owner
                            .lock()
                            .await
                            .authorize_first_key(&native.id)
                            .await
                            .map_err(|error| {
                                format!("native first key not durably authorized: {error:?}")
                            })?;
                        approved.store(true, std::sync::atomic::Ordering::Release);
                    }
                    Ok(())
                })
            });
            let readiness_deadline = retry_due.map(|(started, due)| {
                let at = clock();
                let remaining = if at < started {
                    0
                } else {
                    due.saturating_sub(at)
                };
                std::time::Instant::now() + std::time::Duration::from_millis(remaining)
            });
            let m = mailbox.clone();
            let k = key.clone();
            let commit: owner_input::Commit = Arc::new(move |_| {
                let key = k.clone();
                let now = clock();
                tokio::runtime::Handle::current().block_on(m.v2_request(move |s| {
                    s.as_mut()
                        .ok_or("owner missing")?
                        .payload_started(&key, now)
                }))
            });
            let m = mailbox.clone();
            let k = key.clone();
            let writer = lease.clone();
            let pin: owner_input::Pin = Arc::new(move |epoch, physical| {
                let mut writer = writer.lock().map_err(|_| "writer poisoned")?;
                match &writer.1 {
                    Some(old) if *old != physical => {
                        return Err("physical writer cannot transfer".into());
                    }
                    Some(_) => {}
                    None => {
                        writer.0.add_physical(physical.clone())?;
                        writer.1 = Some(physical);
                    }
                }
                if let Some(epoch) = epoch {
                    let key = k.clone();
                    tokio::runtime::Handle::current().block_on(m.v2_request(move |s| {
                        s.as_mut().ok_or("owner missing")?.bind_target(&key, epoch)
                    }))?;
                }
                Ok(())
            });
            let m = mailbox;
            let k = key.clone();
            let hold: owner_input::Hold = Arc::new(move |value| {
                let key = k.clone();
                tokio::runtime::Handle::current().block_on(m.v2_request(move |s| {
                    s.as_mut()
                        .ok_or("owner missing")?
                        .record_preparation_hold(&key, value)
                }))
            });
            let mut target =
                serde_json::to_value(&key.attempt.target).map_err(|e| e.to_string())?;
            target["_attempt"] = identity.clone();
            let run = || {
                owner_input::capture_owner_scope(
                    key.attempt.provider.clone(),
                    target,
                    channel,
                    (commit, approve, readiness_deadline),
                    pin,
                    hold,
                    || {
                        if let Some(native) = &native
                            && let Some(source) = &native.ticket.source
                            && let Err(error) = source.validate(&native.ticket.key)
                        {
                            owner_input::vetoed(&error);
                            return Err(error);
                        }
                        effect(frame.clone())
                    },
                )
            };
            match (native.as_ref(), ledger) {
                (Some(native), None) => {
                    history::with_channel_attempt(&native.id.namespace, &native.ticket, &frame, run)
                }
                (None, Some((registry, namespace))) => {
                    history::with_attempt(&registry, &namespace, &identity, run)
                }
                _ => Err("native effect backend mismatch".into()),
            }
        })();
        let (result, not_sent) = match outcome {
            Ok(pair) => pair,
            Err(error) => (Err(error), None),
        };
        (
            identity,
            ColdOutcome {
                result,
                not_sent,
                native,
            },
        )
    })
    .await
    .map_err(|failure| ColdFailure::Worker(format!("cold effect {fallback}: {failure}")))
}
