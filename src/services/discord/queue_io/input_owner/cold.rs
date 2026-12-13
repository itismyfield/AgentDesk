//! Runs a reserved cold attempt under the owner's writer and input scope.
use crate::services::tui_input::human_frame::history::v2 as history;
use crate::services::turn_orchestrator::ChannelMailboxHandle;
use crate::services::turn_orchestrator::queued_head::v2_types::refusal::{OwnerError, Refusal};

pub struct ColdOutcome<O, E = String> {
    pub result: Result<O, E>,
    pub not_sent: Option<crate::services::claude_tui::owner_input::NotSentProof>,
    pub(super) writer_refusal: Option<Refusal>,
}

pub async fn v2_cold_observed<O: Send + 'static>(
    mailbox: &ChannelMailboxHandle,
    now: u64,
    clock: std::sync::Arc<dyn Fn() -> u64 + Send + Sync>,
    effect: impl FnOnce(String) -> Result<O, String> + Send + 'static,
) -> Result<(serde_json::Value, ColdOutcome<O>), String> {
    v2_cold_observed_with(mailbox, now, clock, effect)
        .await
        .map_err(|error| match error {
            ColdError::BeforeEffect(error) | ColdError::EffectPanicked(error) => error,
            ColdError::Arm(OwnerError::Refused(refusal)) => refusal.tag.as_str().into(),
            ColdError::Arm(OwnerError::Operation(error)) => error,
        })
}

pub(super) enum ColdError {
    BeforeEffect(String),
    Arm(OwnerError),
    EffectPanicked(String),
}

impl From<String> for ColdError {
    fn from(error: String) -> Self {
        Self::BeforeEffect(error)
    }
}

pub(super) async fn v2_cold_observed_with<O: Send + 'static, E: From<String> + Send + 'static>(
    mailbox: &ChannelMailboxHandle,
    now: u64,
    clock: std::sync::Arc<dyn Fn() -> u64 + Send + Sync>,
    effect: impl FnOnce(String) -> Result<O, E> + Send + 'static,
) -> Result<(serde_json::Value, ColdOutcome<O, E>), ColdError> {
    use crate::services::claude_tui::owner_input;
    use std::sync::{Arc, Mutex};
    let prepared = mailbox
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
            let channel = head.original.channel_id.ok_or("missing channel")?;
            let registry = history::Registry::runtime()?;
            owner.prepare_history(&registry)?;
            let namespace = owner
                .snapshot
                .namespace
                .clone()
                .ok_or("missing namespace")?;
            let retry_due = owner
                .attempt_readiness_hold(&key)
                .map(|hold| (hold.started_at_ms, hold.due_at_ms));
            Ok(owner
                .arm_bootstrap_typed(&key, now)
                .map(|permit| (key, permit, frame, registry, namespace, channel, retry_due)))
        })
        .await?;
    let (key, permit, frame, registry, namespace, channel, retry_due) =
        prepared.map_err(ColdError::Arm)?;
    let identity = serde_json::to_value(&key).map_err(|e| e.to_string())?;
    let fallback = identity.clone();
    let mailbox = mailbox.clone();
    let timing = crate::logging::intake_timing::carry();
    tokio::task::spawn_blocking(move || {
        let _timing = timing.entered();
        let writer_refusal = Arc::new(Mutex::new(None));
        let pin_refusal = writer_refusal.clone();
        let outcome = (|| -> Result<_, String> {
            let lease = Arc::new(Mutex::new((permit.consume(&key)?, None::<String>)));
            let (m, k, c) = (mailbox.clone(), key.clone(), clock.clone());
            let approve: owner_input::Approve = Arc::new(move || {
                let (key, clock) = (k.clone(), c.clone());
                tokio::runtime::Handle::current().block_on(m.v2_request(move |s| {
                    let owner = s.as_mut().ok_or("owner missing")?;
                    owner.approve_first_key(&key, &*clock)
                }))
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
                *pin_refusal.lock().map_err(|_| "writer poisoned")? = None;
                let mut writer = writer.lock().map_err(|_| "writer poisoned")?;
                match &writer.1 {
                    Some(old) if *old != physical => {
                        return Err("physical writer cannot transfer".into());
                    }
                    Some(_) => {}
                    None => match writer.0.add_physical_typed(physical.clone()) {
                        Ok(()) => writer.1 = Some(physical),
                        Err(OwnerError::Refused(refusal)) => {
                            *pin_refusal.lock().map_err(|_| "writer poisoned")? = Some(refusal);
                            return Err(refusal.tag.as_str().into());
                        }
                        Err(OwnerError::Operation(error)) => return Err(error),
                    },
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
            history::with_attempt(&registry, &namespace, &identity, || {
                owner_input::capture_owner_scope(
                    key.attempt.provider.clone(),
                    target,
                    channel,
                    (commit, approve, readiness_deadline),
                    pin,
                    hold,
                    || effect(frame),
                )
            })
        })();
        let (result, not_sent) = match outcome {
            Ok(pair) => pair,
            Err(error) => (Err(error.into()), None),
        };
        let writer_refusal = writer_refusal
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        (
            identity,
            ColdOutcome {
                result,
                not_sent,
                writer_refusal,
            },
        )
    })
    .await
    .map_err(|e| ColdError::EffectPanicked(format!("cold effect {fallback}: {e}")))
}
