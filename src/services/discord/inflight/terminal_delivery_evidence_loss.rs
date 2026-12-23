//! Operator-visible routing for terminal-delivery evidence loss (#5025).

use serenity::all::{ChannelId, MessageId};

use super::GuardedSaveOutcome;
use crate::services::provider::ProviderKind;

pub(in crate::services::discord) struct BridgeEvidenceLossContext<'a> {
    pub(in crate::services::discord) provider: &'a ProviderKind,
    pub(in crate::services::discord) channel_id: ChannelId,
    pub(in crate::services::discord) current_msg_id: MessageId,
    pub(in crate::services::discord) response_sent_offset: usize,
}

pub(in crate::services::discord) fn warn_for_bridge_terminal_mirror_outcome(
    outcome: GuardedSaveOutcome,
    ctx: BridgeEvidenceLossContext<'_>,
) {
    match outcome {
        GuardedSaveOutcome::Saved | GuardedSaveOutcome::RowAbsent => {}
        GuardedSaveOutcome::AuthorityPinned
        | GuardedSaveOutcome::Unnameable
        | GuardedSaveOutcome::SuccessorOwned => {
            tracing::warn!(
                provider = %ctx.provider.as_str(),
                channel_id = ctx.channel_id.get(),
                current_msg_id = ctx.current_msg_id.get(),
                response_sent_offset = ctx.response_sent_offset,
                "turn bridge delivered the terminal answer but could not mirror terminal_delivery_committed: the inflight row is owned by a different turn identity, so this turn's delivery evidence is lost (row will read as undelivered)"
            );
        }
        GuardedSaveOutcome::IoError => {
            tracing::warn!(
                provider = %ctx.provider.as_str(),
                channel_id = ctx.channel_id.get(),
                "turn bridge failed to mirror committed terminal delivery before cleanup"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{self, Write},
        sync::{Arc, Mutex},
    };

    use super::*;
    use tracing_subscriber::fmt::MakeWriter;

    #[derive(Clone)]
    struct CapturingWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for CapturingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for CapturingWriter {
        type Writer = CapturingWriter;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    fn capture_warn(run: impl FnOnce()) -> String {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .without_time()
            .with_writer(CapturingWriter(buffer.clone()))
            .finish();
        crate::logging::test_capture::pin_callsite_interest();
        tracing::subscriber::with_default(subscriber, run);
        String::from_utf8(buffer.lock().unwrap().clone()).unwrap()
    }

    #[test]
    fn identity_mismatch_bridge_outcome_emits_lost_evidence_warn() {
        let logs = capture_warn(|| {
            warn_for_bridge_terminal_mirror_outcome(
                GuardedSaveOutcome::SuccessorOwned,
                BridgeEvidenceLossContext {
                    provider: &ProviderKind::Claude,
                    channel_id: ChannelId::new(5025),
                    current_msg_id: MessageId::new(5026),
                    response_sent_offset: 128,
                },
            );
        });

        assert!(
            logs.contains("turn bridge delivered the terminal answer but could not mirror terminal_delivery_committed"),
            "logs={logs}"
        );
    }
}
