//! Decides whether a refused intake enqueue lost the input, and sends the one notice that says so.
use std::sync::Arc;

use poise::serenity_prelude as serenity;

use crate::services::discord::{MailboxEnqueueOutcome, SharedData};
use crate::services::turn_orchestrator::EnqueueRefusalReason;

const LOST_NOTICE: &str =
    "⚠️ 이 메시지는 큐에 넣지 못해 처리되지 않을 수 있어요. 필요하면 다시 보내 주세요.";

/// What a refused or unconfirmed enqueue left of the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::services::discord::router) enum EnqueueVerdict {
    /// Queued or merged, or the same source is already queued, active or reserved.
    Retained,
    /// The V2 owner keeps the original and its ticket until it confirms admission.
    Pending,
    /// A failed save or any other refusal: nothing holds the input.
    Lost,
}

fn verdict(outcome: &MailboxEnqueueOutcome) -> EnqueueVerdict {
    use EnqueueRefusalReason as R;
    if outcome.owner_pending {
        return EnqueueVerdict::Pending;
    }
    if outcome.persistence_error.is_some() {
        return EnqueueVerdict::Lost;
    }
    let absorbed = matches!(
        outcome.refusal_reason,
        Some(
            R::AlreadyActiveTurn
                | R::AbsorbedByActiveTurn
                | R::ClaimedSinceObservation
                | R::SourceIdAlreadyQueued
                | R::SourceIdPendingOrActive
                | R::LastItemDedup
        )
    );
    if outcome.enqueued || absorbed {
        EnqueueVerdict::Retained
    } else {
        EnqueueVerdict::Lost
    }
}

/// Warns and replies once to a lost input asking for a resend; a kept input logs only at DEBUG.
pub(in crate::services::discord::router) async fn notify_if_lost(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    (channel_id, message_id): (serenity::ChannelId, serenity::MessageId),
    outcome: &MailboxEnqueueOutcome,
    site: &'static str,
) -> EnqueueVerdict {
    let verdict = verdict(outcome);
    if verdict != EnqueueVerdict::Lost {
        if !outcome.enqueued {
            tracing::debug!(
                channel_id = channel_id.get(),
                message_id = message_id.get(),
                site,
                refusal_reason = outcome.refusal_reason.map(EnqueueRefusalReason::as_str),
                ?verdict,
                "intake enqueue refusal kept the input"
            );
        }
        return verdict;
    }
    tracing::warn!(
        channel_id = channel_id.get(),
        message_id = message_id.get(),
        site,
        refusal_reason = outcome.refusal_reason.map(EnqueueRefusalReason::as_str),
        persistence_error = outcome.persistence_error.as_deref(),
        "intake enqueue refused; input lost, asking for a resend"
    );
    // The fixed correlation id lets the outbound deduper keep a second refusal of this input silent.
    let sent =
        crate::services::discord::outbound::serenity_reference::send_referenced_lifecycle_notice(
            http.clone(),
            shared.clone(),
            channel_id,
            message_id,
            LOST_NOTICE,
            format!("enqueue-lost:{}", message_id.get()),
            "enqueue_lost".into(),
        )
        .await;
    if let Err(error) = sent {
        tracing::warn!(%error, site, "failed to send the lost-input notice");
    }
    verdict
}

/// Captures a test thread's log lines and counts the lost-input WARNs among them.
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord::router) mod test_logs {
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    pub(in crate::services::discord::router) struct Logs(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Logs {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Logs {
        /// Installs the capture as this thread's subscriber until the guard drops.
        pub(in crate::services::discord::router) fn install()
        -> (Self, tracing::subscriber::DefaultGuard) {
            crate::logging::test_capture::pin_callsite_interest();
            let logs = Self::default();
            let writer = logs.clone();
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish();
            (logs, tracing::subscriber::set_default(subscriber))
        }

        /// The lost-input WARN lines `site` logged for `message`.
        pub(in crate::services::discord::router) fn lost_warnings(
            &self,
            site: &str,
            message: u64,
        ) -> usize {
            let id = format!("message_id={message}");
            let text = String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned();
            let lost = |line: &&str| line.contains("WARN") && line.contains("input lost");
            let lines = text.lines().filter(lost);
            lines
                .filter(|line| line.contains(&id) && line.contains(site))
                .count()
        }
    }
}
