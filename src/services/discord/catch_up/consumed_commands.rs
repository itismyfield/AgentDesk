use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use crate::domain::ids::{ChannelId, MessageId};
use dashmap::DashMap;
use poise::serenity_prelude as serenity;
use serenity::MessageReferenceKind;

use super::super::{queue_dispatch::MailboxEnqueueOutcome, runtime_store};
use super::handled_command::TextCommandEvidence;
use crate::domain::provider::ProviderKind;
use crate::services::chat::actions::is_text_command;
use crate::services::turn_orchestrator::EnqueueRefusalReason;

pub(super) const MAX_CONSUMED_PER_CHANNEL: usize = 1024;

type ChannelLock = Arc<tokio::sync::Mutex<()>>;

static CHANNEL_LOCKS: LazyLock<DashMap<(String, u64), ChannelLock>> = LazyLock::new(DashMap::new);

fn channel_lock(provider: &ProviderKind, channel_id: ChannelId) -> ChannelLock {
    let key = (provider.as_str().to_string(), channel_id.get());
    CHANNEL_LOCKS.entry(key).or_default().clone()
}

fn record_path(provider: &ProviderKind, channel_id: ChannelId) -> Option<PathBuf> {
    let file = format!("{}.consumed.json", channel_id.get());
    runtime_store::last_message_root().map(|root| root.join(provider.as_str()).join(file))
}

fn load(path: &Path) -> Vec<u64> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "consumed-command record unreadable");
            return Vec::new();
        }
    };
    serde_json::from_str(&raw).unwrap_or_else(|error| {
        tracing::warn!(path = %path.display(), %error, "consumed-command record malformed");
        Vec::new()
    })
}

fn record_blocking(path: &Path, channel_id: u64, message_id: u64) {
    let mut ids = load(path);
    if ids.contains(&message_id) {
        return;
    }
    ids.push(message_id);
    let overflow = ids.len().saturating_sub(MAX_CONSUMED_PER_CHANNEL);
    if overflow > 0 {
        let dropped: Vec<u64> = ids.drain(..overflow).collect();
        tracing::warn!(
            channel_id,
            ?dropped,
            "consumed-command record full; oldest commands dropped and may replay"
        );
    }
    let raw = serde_json::to_string(&ids).expect("u64 ids serialize");
    if let Err(error) = runtime_store::atomic_write(path, &raw) {
        tracing::warn!(path = %path.display(), %error, "consumed-command record not saved");
    }
}

pub async fn record(provider: &ProviderKind, channel_id: ChannelId, message_id: MessageId) {
    let Some(path) = record_path(provider, channel_id) else {
        return;
    };
    let lock = channel_lock(provider, channel_id);
    let held = lock.lock_owned().await;
    let channel_raw = channel_id.get();
    let message_raw = message_id.get();
    if let Err(error) = tokio::task::spawn_blocking(move || {
        let _held = held;
        record_blocking(&path, channel_raw, message_raw);
    })
    .await
    {
        tracing::warn!(
            channel_id = channel_raw,
            %error,
            "consumed-command record task failed"
        );
    }
}

pub(super) struct ConsumedCommands {
    provider: ProviderKind,
    channel_id: ChannelId,
    ids: HashSet<u64>,
}

pub(super) async fn read(provider: &ProviderKind, channel_id: ChannelId) -> ConsumedCommands {
    let ids = match record_path(provider, channel_id) {
        Some(path) => match tokio::task::spawn_blocking(move || load(&path)).await {
            Ok(ids) => ids,
            Err(error) => {
                tracing::warn!(
                    channel_id = channel_id.get(),
                    %error,
                    "consumed-command read task failed"
                );
                Vec::new()
            }
        },
        None => Vec::new(),
    };
    ConsumedCommands {
        provider: provider.clone(),
        channel_id,
        ids: ids.into_iter().collect(),
    }
}

impl ConsumedCommands {
    pub(super) fn evidence(
        &self,
        text: &str,
        message_id: MessageId,
        scanned: &[serenity::Message],
        bot_user_id: Option<u64>,
    ) -> TextCommandEvidence {
        if !is_text_command(text) {
            return TextCommandEvidence::Unconsumed;
        }
        if self.ids.contains(&message_id.get()) {
            return TextCommandEvidence::Consumed;
        }
        let Some(bot_user_id) = bot_user_id else {
            return TextCommandEvidence::ReplierUnknown;
        };
        let replied = scanned.iter().any(|reply| {
            reply.author.id.get() == bot_user_id
                && reply.message_reference.as_ref().is_some_and(|reference| {
                    reference.kind == MessageReferenceKind::Default
                        && reference
                            .message_id
                            .map(crate::services::chat::ids::message_id)
                            == Some(message_id)
                })
        });
        if replied {
            TextCommandEvidence::Consumed
        } else {
            TextCommandEvidence::Unconsumed
        }
    }

    pub(super) async fn guard(
        &self,
        enqueue: impl Future<Output = MailboxEnqueueOutcome>,
        message_id: MessageId,
        text: &str,
    ) -> MailboxEnqueueOutcome {
        if !is_text_command(text) {
            return enqueue.await;
        }
        #[cfg(any(test, feature = "test-support"))]
        test_gate::pause(test_gate::Stage::BeforeLock, message_id).await;
        let lock = channel_lock(&self.provider, self.channel_id);
        let held = lock.lock_owned().await;
        let (held, claimed) = match record_path(&self.provider, self.channel_id) {
            Some(path) => {
                let target = message_id.get();
                match tokio::task::spawn_blocking(move || {
                    let claimed = load(&path).contains(&target);
                    (held, claimed)
                })
                .await
                {
                    Ok(result) => result,
                    Err(error) => {
                        tracing::warn!(
                            channel_id = self.channel_id.get(),
                            %error,
                            "consumed-command guard read task failed"
                        );
                        return MailboxEnqueueOutcome {
                            refusal_reason: Some(EnqueueRefusalReason::ClaimedSinceObservation),
                            ..Default::default()
                        };
                    }
                }
            }
            None => (held, false),
        };
        let _held = held;
        if claimed {
            return MailboxEnqueueOutcome {
                refusal_reason: Some(EnqueueRefusalReason::ClaimedSinceObservation),
                ..Default::default()
            };
        }
        #[cfg(any(test, feature = "test-support"))]
        test_gate::pause(test_gate::Stage::AfterRead, message_id).await;
        enqueue.await
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "consumed_commands/test_gate"]
pub(in crate::services::chat) mod test_gate {
    use std::sync::{Arc, Mutex};

    use crate::domain::ids::MessageId;
    use tokio::sync::Notify;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(in crate::services::chat) enum Stage {
        BeforeLock,
        AfterRead,
    }

    struct Gate {
        stage: Stage,
        message_id: u64,
        held: Arc<Notify>,
        release: Arc<Notify>,
    }

    static GATES: Mutex<Vec<Gate>> = Mutex::new(Vec::new());

    pub(in crate::services::chat) fn hold(
        stage: Stage,
        message_id: u64,
    ) -> (Arc<Notify>, Arc<Notify>) {
        let (held, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        GATES
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(Gate {
                stage,
                message_id,
                held: held.clone(),
                release: release.clone(),
            });
        (held, release)
    }

    pub(super) async fn pause(stage: Stage, message_id: MessageId) {
        let gate = {
            let mut gates = GATES.lock().unwrap_or_else(|poison| poison.into_inner());
            let index = gates
                .iter()
                .position(|gate| gate.stage == stage && gate.message_id == message_id.get());
            index.map(|index| gates.remove(index))
        };
        if let Some(gate) = gate {
            gate.held.notify_one();
            gate.release.notified().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn consumed_commands_record_offloads_sync_io_while_holding_channel_lock() {
        let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
        let blocking_threads = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&blocking_threads);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .on_thread_start(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            })
            .build()
            .unwrap();

        let provider = ProviderKind::Claude;
        let channel = ChannelId::new(74_190_301);

        let (polls, max_poll_us, total_poll_us) = runtime.block_on(async {
            let mut total_polls = 0usize;
            let mut max_poll = 0u128;
            let mut total_poll = 0u128;
            for message_id in [1001u64, 1002u64] {
                let mut fut =
                    std::pin::pin!(record(&provider, channel, MessageId::new(message_id)));
                std::future::poll_fn(|cx| {
                    let started = std::time::Instant::now();
                    let ready = fut.as_mut().poll(cx);
                    let elapsed = started.elapsed().as_micros();
                    total_polls += 1;
                    max_poll = max_poll.max(elapsed);
                    total_poll += elapsed;
                    ready
                })
                .await;
            }
            (total_polls, max_poll, total_poll)
        });

        let path = record_path(&provider, channel).expect("record path");
        assert_eq!(load(&path), vec![1001, 1002]);
        let spawned = blocking_threads.load(Ordering::SeqCst);
        eprintln!(
            "MEASURED[consumed_commands] blocking_threads={spawned} polls={polls} max_poll_us={max_poll_us} total_poll_us={total_poll_us}"
        );
        assert!(
            spawned >= 1 && polls >= 4,
            "consumed_commands sync I/O blocked worker thread: blocking_threads={spawned} polls={polls} max_poll_us={max_poll_us} total_poll_us={total_poll_us}"
        );
        panic!(
            "AFTER_MEASURED[consumed_commands] blocking_threads={spawned} polls={polls} max_poll_us={max_poll_us} total_poll_us={total_poll_us}"
        );
    }
}
