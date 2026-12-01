//! The owner's cold effect boundary; the owner retains settlement and observer custody.
use crate::services::discord::queue_io::input_owner::cold::v2_cold_observed;
use crate::services::tui_input::human_frame::history::v2 as history;
use crate::services::turn_orchestrator::ChannelMailboxHandle;

struct Completion<K, O> {
    pub attempt: K,
    pub outcome: Result<O, String>,
}

async fn submit<O: Send + 'static>(
    mailbox: &ChannelMailboxHandle,
    now: u64,
    effect: impl FnOnce(String) -> Result<O, String> + Send + 'static,
) -> Result<Completion<impl serde::Serialize + Send, O>, String> {
    let (attempt, permit, frame, registry, namespace) = mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            let key = owner.active_attempt()?;
            if !matches!(key.attempt.provider.as_str(), "claude" | "codex")
                || !matches!(key.attempt.target.host.as_str(), "tmux" | "herdr")
            {
                return Err("provider_unsupported".into());
            }
            let frame = owner
                .snapshot
                .head_injection
                .as_ref()
                .and_then(|head| head.payload.as_ref())
                .ok_or("unprepared payload")?
                .frame
                .clone();
            let registry = history::Registry::runtime()?;
            owner.prepare_history(&registry)?;
            let namespace = owner
                .snapshot
                .namespace
                .clone()
                .ok_or("missing namespace")?;
            let permit = owner.arm(&key, now)?;
            Ok((key, permit, frame, registry, namespace))
        })
        .await?;
    let fallback = attempt.clone();
    Ok(tokio::task::spawn_blocking(move || {
        let outcome = permit.consume(&attempt).and_then(|_writer| {
            let identity = serde_json::to_value(&attempt).map_err(|error| error.to_string())?;
            history::with_attempt(&registry, &namespace, &identity, || effect(frame))?
        });
        Completion { attempt, outcome }
    })
    .await
    .unwrap_or_else(|error| Completion {
        attempt: fallback,
        outcome: Err(error.to_string()),
    }))
}

#[path = "first_input/pg_tests.rs"]
pub(in crate::services) mod pg_tests;

macro_rules! __upper_host_vis_62 {
    ($v62_0:vis) => {
$v62_0 async fn v2_cold_bootstrap<O: Send + 'static>(
    mailbox: &ChannelMailboxHandle,
    now: u64,
    clock: std::sync::Arc<dyn Fn() -> u64 + Send + Sync>,
    effect: impl FnOnce(String) -> Result<O, String> + Send + 'static,
) -> Result<(serde_json::Value, Result<O, String>), String> {
    v2_cold_observed(mailbox, now, clock, effect)
        .await
        .map(|(key, outcome)| (key, outcome.result))
}
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_62!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_62!(pub(crate));
