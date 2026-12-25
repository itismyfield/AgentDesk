//! Runs a reserved cold attempt under the owner's writer and input scope.
use super::drive::during_grant;
use crate::services::claude_tui::owner_input;
use crate::services::discord::grant_fence::GrantFence;
use crate::services::tui_input::human_frame::history::v2 as history;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle,
    native_settlement::{AttemptId, StoreError},
    queued_head::v2::BeforeEffect,
    queued_head::v2_types::{AttemptRef, AttemptSource},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(super) type NativeOwner = Arc<crate::services::discord::native_owners::ChannelOwner>;

#[derive(Clone)]
pub(super) enum Settler {
    Native(NativeOwner, GrantFence),
    #[cfg(any(test, feature = "test-support"))]
    Unowned(std::sync::Arc<dyn Fn() -> u64 + Send + Sync>),
}

pub(super) enum Settled {
    Native(NativeAttempt),
    #[cfg(any(test, feature = "test-support"))]
    Unowned(String, history::native::Ticket),
}

impl Settled {
    pub(super) fn native(&self) -> Option<&NativeAttempt> {
        match self {
            Self::Native(native) => Some(native),
            #[cfg(any(test, feature = "test-support"))]
            Self::Unowned(..) => None,
        }
    }

    fn scope(&self) -> (&str, &history::native::Ticket) {
        match self {
            Self::Native(native) => (&native.id.namespace, &native.ticket),
            #[cfg(any(test, feature = "test-support"))]
            Self::Unowned(namespace, ticket) => (namespace, ticket),
        }
    }
}

#[derive(Clone)]
pub(super) struct NativeAttempt {
    pub(super) owner: NativeOwner,
    pub(super) id: AttemptId,
    ticket: history::native::Ticket,
    registrations: Arc<[history::native::Shared]>,
}

pub struct ColdOutcome<O> {
    pub result: Result<O, String>,
    pub not_sent: Option<crate::services::claude_tui::owner_input::NotSentProof>,
    pub(super) refused_by_shutdown: bool,
    pub(super) settled: Settled,
}

#[derive(Clone)]
struct Shutdown {
    fence: Option<GrantFence>,
    refused: Arc<AtomicBool>,
}

impl Shutdown {
    fn before_key(&self) -> Self {
        let keyed = owner_input::key_attempted() == Some(true);
        Self {
            fence: self.fence.clone().filter(|_| !keyed),
            refused: self.refused.clone(),
        }
    }

    fn admit(&self, start: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
        during_grant(self.fence.as_ref(), start).unwrap_or_else(|| {
            self.refused.store(true, Ordering::Release);
            Err("runtime_shutting_down".into())
        })
    }
}

#[cfg(any(test, feature = "test-support"))]
pub async fn v2_cold_observed<O: Send + 'static>(
    mailbox: &ChannelMailboxHandle,
    now: u64,
    clock: std::sync::Arc<dyn Fn() -> u64 + Send + Sync>,
    effect: impl FnOnce(String) -> Result<O, String> + Send + 'static,
) -> Result<(serde_json::Value, ColdOutcome<O>), String> {
    observe(
        mailbox,
        (now, clock.clone()),
        effect,
        Settler::Unowned(clock),
        None,
    )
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
    (now, clock): (u64, std::sync::Arc<dyn Fn() -> u64 + Send + Sync>),
    effect: impl FnOnce(String) -> Result<O, String> + Send + 'static,
    settler: Settler,
    reserved: Option<&AttemptRef>,
) -> Result<(serde_json::Value, ColdOutcome<O>), ColdFailure> {
    use std::sync::Mutex;
    let reserved = reserved.cloned();
    let (key, original, frame, channel) = mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            let key = owner.active_attempt()?;
            if reserved.is_some_and(|reserved| reserved != key) {
                return Err("another attempt holds the queue front".into());
            }
            if !matches!(key.attempt.provider.as_str(), "claude" | "codex")
                || key.attempt.target.execution().is_none()
            {
                return Err("provider_unsupported".into());
            }
            let head = owner.snapshot.head_injection.as_ref().ok_or("no head")?;
            let frame = head.payload.as_ref().ok_or("unprepared")?.frame.clone();
            let original = head.original.clone();
            let channel = original.channel_id.ok_or("missing channel")?;
            Ok((key, original, frame, channel))
        })
        .await
        .map_err(|detail| ColdFailure::BeforeLeaf(BeforeEffect::Other(detail)))?;
    let (permit, settled, fence) = match settler {
        Settler::Native(owner, shutdown) => {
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
            if let Some(source) = existing_source(&key, &ticket.key) {
                ticket.source = Some(source);
            }
            let registrations = store.native_evidence_registrations();
            drop(store);
            let settled = Settled::Native(NativeAttempt {
                owner,
                id,
                ticket,
                registrations,
            });
            (permit, settled, Some(shutdown))
        }
        #[cfg(any(test, feature = "test-support"))]
        Settler::Unowned(_) => {
            let (permit, settled) = unowned::arm(mailbox, &key, channel, now).await?;
            (permit, settled, None)
        }
    };
    let identity = serde_json::to_value(&key)
        .map_err(|e| ColdFailure::BeforeLeaf(BeforeEffect::Other(e.to_string())))?;
    let fallback = identity.clone();
    let shutdown = Shutdown {
        fence,
        refused: Arc::default(),
    };
    let mailbox = mailbox.clone();
    let timing = crate::logging::intake_timing::carry();
    tokio::task::spawn_blocking(move || {
        let _timing = timing.entered();
        let outcome = (|| {
            let lease = Arc::new(Mutex::new((permit.consume(&key)?, None::<String>)));
            let (m, k, c) = (mailbox.clone(), key.clone(), clock.clone());
            let native_approval = settled.native().cloned();
            let approved = AtomicBool::new(false);
            let fence = shutdown.clone();
            let approve: owner_input::Approve = Arc::new(move || {
                let (key, clock) = (k.clone(), c.clone());
                let shutdown = fence.before_key();
                let channel_owner = native_approval.is_some();
                tokio::runtime::Handle::current().block_on(async {
                    let mut unapproved = match &native_approval {
                        Some(native) if !approved.load(Ordering::Acquire) => {
                            Some((native.owner.lock().await, &native.id))
                        }
                        _ => None,
                    };
                    m.v2_request(move |s| {
                        let owner = s.as_mut().ok_or("owner missing")?;
                        shutdown.admit(|| {
                            if channel_owner {
                                owner.approve_native_first_key(&key, &*clock)
                            } else {
                                owner.approve_first_key(&key, &*clock)
                            }
                        })
                    })
                    .await?;
                    if let Some((store, id)) = &mut unapproved {
                        store.authorize_first_key(id).await.map_err(|error| {
                            format!("native first key not durably authorized: {error:?}")
                        })?;
                        approved.store(true, Ordering::Release);
                    }
                    Ok(())
                })
            });
            let m = mailbox.clone();
            let k = key.clone();
            let fence = shutdown.clone();
            let commit: owner_input::Commit = Arc::new(move |_| {
                let key = k.clone();
                let now = clock();
                let shutdown = fence.before_key();
                tokio::runtime::Handle::current().block_on(m.v2_request(move |s| {
                    let owner = s.as_mut().ok_or("owner missing")?;
                    shutdown.admit(|| owner.payload_started(&key, now))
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
            let (namespace, ticket) = settled.scope();
            let run = || {
                owner_input::capture_owner_scope(
                    key.attempt.provider.clone(),
                    target,
                    channel,
                    (commit, approve),
                    pin,
                    hold,
                    || {
                        let checked = (ticket.source.as_ref())
                            .map_or(Ok(()), |source| source.validate(&ticket.key));
                        if let Err(error) = shutdown.admit(|| checked) {
                            owner_input::vetoed(&error);
                            return Err(error);
                        }
                        effect(frame.clone())
                    },
                )
            };
            history::with_channel_attempt(
                namespace,
                ticket,
                &frame,
                settled.native().map(|native| native.registrations.clone()),
                run,
            )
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
                refused_by_shutdown: shutdown.refused.load(Ordering::Acquire),
                settled,
            },
        )
    })
    .await
    .map_err(|failure| ColdFailure::Worker(format!("cold effect {fallback}: {failure}")))
}

fn existing_source(key: &AttemptRef, ticket: &history::Key) -> Option<history::Source> {
    let AttemptSource::Existing {
        session_id,
        transcript,
        file,
        offset,
    } = &key.attempt.source
    else {
        return None;
    };
    Some(history::Source {
        target: ticket.target(),
        provider: key.attempt.provider.clone(),
        session_id: session_id.clone(),
        transcript: std::path::PathBuf::from(transcript.as_str()),
        file: *file,
        offset: *offset,
        binding_watermark: None,
    })
}

#[cfg(any(test, feature = "test-support"))]
#[path = "cold_unowned_test_support.rs"]
mod unowned;
