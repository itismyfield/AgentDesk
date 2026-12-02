//! #5996 — the active-turn anchor release, moved verbatim out of a registered giant.

use std::sync::Arc;
use std::time::Instant;

use poise::serenity_prelude::ChannelId;

use super::{ActiveTurnKind, ChannelMailboxState, pause_inbound_stall_for_turn};
use crate::services::provider::{CancelToken, ProviderKind};

/// Rendering only, never the discriminator: `ProviderKind::Unsupported::as_str`
/// returns whatever provider string a config supplied, so an agent named
/// `unidentified` renders identically. No consumer reads either term yet;
/// `provider_measured` is the one a future consumer must read.
const UNIDENTIFIED_RELEASE_PROVIDER: &str = "unidentified";

/// Drop the active-turn anchor, returning the token that turn owned. #5937 —
/// `Clear` and a force `PurgeQueue` release this same anchor. #5996 — the
/// channel and the CALL SITE's provider (never the retiring turn's) now arrive
/// here; nothing DECIDES on them, and I20 still does not authorize the release.
pub(super) fn release_active_turn_anchor(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    provider: Option<&ProviderKind>,
) -> Option<Arc<CancelToken>> {
    let (removed_token, held) = detach_active_turn_anchor(state);
    tracing::debug!(
        channel_id = channel_id.get(),
        provider_measured = provider.is_some(),
        provider = provider.map_or(UNIDENTIFIED_RELEASE_PROVIDER, ProviderKind::as_str),
        released_token = removed_token.is_some(),
        "active-turn anchor release ran without consulting progress evidence"
    );
    pause_inbound_stall_for_turn(state, held);
    removed_token
}

/// The release's field moves alone, with no logging or clock arithmetic, so it cannot panic;
/// returns the removed token and, when one was removed, when its turn started.
pub(super) fn detach_active_turn_anchor(
    state: &mut ChannelMailboxState,
) -> (Option<Arc<CancelToken>>, Option<Instant>) {
    state.control_custody = None;
    let removed_token = state.cancel_token.take();
    let held = state
        .turn_started_instant
        .filter(|_| removed_token.is_some());
    state.active_request_owner = None;
    state.active_user_message_id = None;
    state.active_absorbed_source_ids.clear();
    state.active_turn_nonce = None;
    // #3167 — clear the priority class with the rest of the active-turn anchor.
    state.active_turn_kind = ActiveTurnKind::default();
    state.recovery_started_at = None;
    state.turn_started_at = None;
    state.turn_started_instant = None;
    (removed_token, held)
}

/// #5996 — these pin the ARRIVAL of I20's two terms, never that a release was earned.
#[cfg(test)]
mod lease_release_identity_tests {
    use super::super::*;
    use super::*;
    use std::io::Write;
    use std::sync::Mutex;

    #[derive(Clone, Default)]
    struct CapturingWriter {
        buffer: Arc<Mutex<Vec<u8>>>,
    }

    impl Write for CapturingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.buffer
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::writer::MakeWriter<'a> for CapturingWriter {
        type Writer = CapturingWriter;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    /// Drive `body` to completion on a current-thread runtime and return what it
    /// logged. The runtime must be current-thread: the mailbox actor is a spawned
    /// task, and only there does it run on the thread whose dispatcher
    /// `with_default` replaced.
    fn captured_release_logs<F>(body: F) -> String
    where
        F: std::future::Future<Output = ()>,
    {
        crate::logging::test_capture::pin_callsite_interest();
        let writer = CapturingWriter::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .without_time()
            .with_writer(writer.clone())
            .finish();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("current-thread runtime");
        tracing::subscriber::with_default(subscriber, || runtime.block_on(body));
        let bytes = writer
            .buffer
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        String::from_utf8(bytes).expect("captured log is utf-8")
    }

    const MEASURED_TERM: &str = "provider_measured=true";

    /// The `Some` provider term reaches `finalize_turn_state` through the
    /// `FinishTurn` message, which hands it a context of its own.
    #[test]
    fn finish_turn_release_names_the_channel_and_the_carried_provider() {
        let channel_id = ChannelId::new(5_996_001);
        let logs = captured_release_logs(async move {
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            assert!(
                handle
                    .try_start_turn(
                        Arc::new(CancelToken::new()),
                        UserId::new(5996),
                        MessageId::new(1),
                    )
                    .await
            );
            let finished = handle
                .finish_turn(QueuePersistenceContext::new(
                    &ProviderKind::Codex,
                    "l1-carried",
                    None,
                ))
                .await;
            assert!(finished.removed_token.is_some());
        });

        assert!(
            logs.contains(&format!("channel_id={}", channel_id.get())),
            "the release must name the channel it retires: {logs}"
        );
        assert!(
            logs.contains("provider=\"codex\""),
            "the release must name the provider its call site carried: {logs}"
        );
        assert!(
            logs.contains(MEASURED_TERM),
            "a carried provider must read as measured: {logs}"
        );
    }
}
