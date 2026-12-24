//! The owner's cold effect boundary; the owner retains settlement and observer custody.
use crate::services::discord::queue_io::input_owner::cold::v2_cold_observed;
use crate::services::turn_orchestrator::ChannelMailboxHandle;

#[path = "first_input/pg_tests.rs"]
pub(in crate::services) mod pg_tests;

pub(crate) async fn v2_cold_bootstrap<O: Send + 'static>(
    mailbox: &ChannelMailboxHandle,
    now: u64,
    clock: std::sync::Arc<dyn Fn() -> u64 + Send + Sync>,
    effect: impl FnOnce(String) -> Result<O, String> + Send + 'static,
) -> Result<(serde_json::Value, Result<O, String>), String> {
    v2_cold_observed(mailbox, now, clock, effect)
        .await
        .map(|(key, outcome)| (key, outcome.result))
}

struct EffectCompletion<K> {
    attempt: K,
    outcome: Result<bool, String>,
}

pub(crate) async fn v2_effect(
    mailbox: &ChannelMailboxHandle,
    now: u64,
    effect: impl FnOnce(String) -> Result<bool, String> + Send + 'static,
) -> Result<bool, String> {
    v2_effect_clock(
        mailbox,
        now,
        std::sync::Arc::new(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
                .min(u64::MAX as u128) as u64
        }),
        effect,
    )
    .await
}

pub(crate) async fn v2_effect_clock(
    mailbox: &ChannelMailboxHandle,
    now: u64,
    clock: std::sync::Arc<dyn Fn() -> u64 + Send + Sync>,
    effect: impl FnOnce(String) -> Result<bool, String> + Send + 'static,
) -> Result<bool, String> {
    let mailbox = mailbox.clone();
    tokio::spawn(async move {
        let (key, permit, frame) = mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                let key = owner.active_attempt()?;
                if !matches!(key.attempt.target.host.as_str(), "tmux" | "herdr")
                    || !matches!(key.attempt.provider.as_str(), "claude" | "codex")
                {
                    return Err("provider_unsupported".into());
                }
                let frame = owner
                    .snapshot
                    .head_injection
                    .as_ref()
                    .and_then(|h| h.payload.as_ref())
                    .ok_or("unprepared payload")?
                    .frame
                    .clone();
                let permit = owner.arm(&key, now)?;
                Ok((key, permit, frame))
            })
            .await?;
        let fallback = key.clone();
        let completion = tokio::task::spawn_blocking(move || {
            let outcome = permit.consume(&key).and_then(|_writer| effect(frame));
            EffectCompletion {
                attempt: key,
                outcome,
            }
        })
        .await
        .unwrap_or_else(|e| EffectCompletion {
            attempt: fallback,
            outcome: Err(e.to_string()),
        });
        let identity = serde_json::to_value(&completion.attempt).map_err(|e| e.to_string())?;
        v2_settle_exact(
            &mailbox,
            identity,
            completion.outcome.as_ref().copied().unwrap_or(false),
            clock(),
        )
        .await?;
        completion.outcome
    })
    .await
    .map_err(|e| e.to_string())?
}

async fn v2_settle_exact(
    mailbox: &ChannelMailboxHandle,
    identity: serde_json::Value,
    delivered: bool,
    now: u64,
) -> Result<(), String> {
    mailbox
        .v2_request(move |slot| {
            let key = serde_json::from_value(identity).map_err(|e| e.to_string())?;
            slot.as_mut()
                .ok_or("V2 not adopted")?
                .settle(&key, delivered, now)
        })
        .await
}
