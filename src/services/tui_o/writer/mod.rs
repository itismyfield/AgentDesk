pub mod activation;
pub mod actor;
pub mod adoption;
pub mod binding;
pub mod boot;
pub mod codex_adoption;
pub mod confirm;
mod deferred;
pub mod deliver;
mod diagnostics;
pub mod host;
pub mod input_facts;
pub mod input_notices;
pub mod late_adopt;
pub mod local_retry;
pub mod nightly_replay;
pub mod owed;
pub mod physical_end;
pub mod pieces;
mod poll_events;
pub mod progress;
mod replay;
pub mod reply_anchor;
pub mod restart_end;
mod stale_backlog;
pub use replay::ReplaySummary;
pub mod resume;
pub mod rotation;
pub(crate) mod suspension;
mod tool_cards;
pub use tool_cards::ReplCalls;
pub use tool_cards::render_activity_tool;
pub(crate) use tool_cards::{ActivityTools, render_activity_thought};
pub mod tool_images;
mod tool_results;
pub mod translate;
pub(crate) mod turn_summary;
#[cfg(test)]
mod turn_summary_tests;

#[cfg(test)]
mod tool_card_tests;

use crate::services::cluster::intake_router_hook::owner_record::output;
use std::future::Future;

use serde::{Deserialize, Serialize};

use crate::services::tui_o::shadow::SourceId;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WriterConfig {
    pub enabled: bool,
    pub producer_absent: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReaderConfig {
    pub dormant: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProducerPresence {
    Absent,
    Present,
    #[default]
    Unknown,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProducerObservation {
    pub presence: ProducerPresence,
    pub incarnation: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeenMessage {
    pub id: u64,
    pub author_id: u64,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PostOutcome {
    Created(SeenMessage),
    Refused(u16),
    Withheld(String),
    NotSent(String, Option<chrono::DateTime<chrono::Utc>>),
    Uncertain(String),
}

pub const FIRST_LOOK: std::time::Duration = std::time::Duration::from_secs(10);
pub const LAST_LOOK: std::time::Duration = std::time::Duration::from_secs(30);

pub struct PostedAnswer {
    pub id: u64,
    pub text: String,
    pub through_ms: Option<i64>,
    pub origin: Option<output::Origin>,
    pub after_turn_id: Option<String>,
}

pub trait DiscordPort: Send + Sync + 'static {
    fn bot_id(&self) -> u64;

    fn claude_turn_posted(&self, _channel: u64, _refusal: Option<&str>) {}

    fn answer_display(
        &self,
        _channel: u64,
        _turn: Option<(i64, i64)>,
        _text: &str,
    ) -> impl std::future::Future<Output = Option<String>> + Send {
        std::future::ready(None)
    }
    fn answer_event(&self, _channel: u64, _start_ms: i64, _posted: Option<PostedAnswer>) {}

    fn edit_tool_card(
        &self,
        channel: u64,
        message: u64,
        content: String,
        original: String,
        origin: Option<output::Artifact>,
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        let _ = (channel, message, content, original, origin);
        std::future::ready(PostOutcome::Withheld(
            "writer port has no card editing".into(),
        ))
    }
    fn enforces_nonce(&self) -> bool {
        false
    }

    fn settlement_look_delays(&self) -> (std::time::Duration, std::time::Duration) {
        (FIRST_LOOK, LAST_LOOK)
    }

    fn output_scope(&self) -> Option<&output::Scope> {
        None
    }

    fn verified_human_input(
        &self,
        _channel: u64,
        _message: u64,
    ) -> impl Future<Output = bool> + Send {
        std::future::ready(false)
    }

    fn usage_footer_pool(&self) -> Option<&sqlx::PgPool> {
        self.output_scope().map(|scope| &scope.pool)
    }
    fn codex_profile_for_sessions(&self) -> fn(&std::path::Path) -> Option<String> {
        |_| None
    }

    fn codex_subscription_check(&self) -> fn(&str) -> bool {
        |_| false
    }
    fn post(
        &self,
        channel: u64,
        content: String,
    ) -> impl Future<Output = PostOutcome> + Send + 'static;
    fn post_origin(
        &self,
        channel: u64,
        content: String,
        origin: Option<output::Artifact>,
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        let request = origin.is_none().then(|| self.post(channel, content));
        async move {
            match request {
                Some(request) => request.await,
                None => PostOutcome::Withheld("writer has no execution owner scope".into()),
            }
        }
    }

    fn post_origin_reply(
        &self,
        channel: u64,
        content: String,
        origin: Option<output::Artifact>,
        reply_to: Option<u64>,
        _nonce: Option<String>,
        _: (bool, Option<&'static str>, Option<u64>),
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        let _ = reply_to;
        self.post_origin(channel, content, origin)
    }

    fn mark_joined(&self, channel: u64, message: u64) -> impl Future<Output = ()> + Send + 'static {
        let _ = (channel, message);
        std::future::ready(())
    }

    fn post_unit_attachment(
        &self,
        channel: u64,
        caption: String,
        origin: Option<output::Artifact>,
        reply_to: Option<u64>,
        bytes: Vec<u8>,
        filename: String,
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        let _ = (channel, caption, origin, reply_to, bytes, filename);
        std::future::ready(PostOutcome::Withheld(
            "writer port has no attachment upload".into(),
        ))
    }

    fn history_after(
        &self,
        channel: u64,
        after: u64,
    ) -> impl Future<Output = Result<Vec<SeenMessage>, String>> + Send;
    fn message(
        &self,
        channel: u64,
        id: u64,
    ) -> impl Future<Output = Result<Option<SeenMessage>, String>> + Send;
}

pub trait DeliveryLease: Send + Sync {
    type Held: Send + 'static;
    fn try_acquire(&self, channel: u64, serial: u64) -> Option<Self::Held>;
    fn writer_unavailable(&self, _channel: u64) {}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetainedReaderReason {
    AgeEligible,
    AgeUnknown,
    AgeUnverified,
    AgeScanPending,
    ProviderPolicy,
}

pub type RetainedReader = (String, RetainedReaderReason);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriterAlarm {
    Blocked {
        serial: u64,
        status: u16,
    },
    PausedNoGateway,
    SchemaBlocked {
        reason: String,
    },
    ResumeChromeSkipped {
        at: u64,
    },
    LedgerViolation {
        detail: String,
    },
    Halted {
        detail: String,
    },
    HaltedMissingSource {
        source: SourceId,
        detail: String,
    },
    Released {
        detail: String,
    },
    Abandoned {
        source: SourceId,
        from: u64,
        to: u64,
    },
    ContentTransform {
        serial: u64,
    },
    Ambiguous {
        serial: u64,
    },
    Unresolved {
        serial: u64,
        reason: String,
        stalls_output: bool,
    },
    NotFound {
        serial: u64,
    },
    SpoolFull,
    WaitingTooLong {
        incident: String,
        ready: usize,
        prepared: Option<u64>,
    },
    BindingGap {
        expected: u64,
        found: u64,
    },
    BindingLogUnavailable {
        checkpoint: Option<u64>,
        detail: String,
    },
    BindingPending {
        seq: u64,
        committed_at: chrono::DateTime<chrono::Utc>,
    },
    BoundaryPending {
        source: SourceId,
    },
    SourceStillGrowing {
        source: SourceId,
    },
    TooManyReaders {
        count: usize,
        open: usize,
        uncertain: usize,
    },
    ReaderRetentionStalled {
        reading: usize,
        retained: usize,
        sources: Vec<RetainedReader>,
    },
    RetiredSourceGrew {
        source: SourceId,
        cleanup_history: Option<String>,
    },
    CleanupRetired {
        source: SourceId,
        offset: u64,
        modified: std::time::SystemTime,
        age: std::time::Duration,
    },
    RotationStalled {
        source: SourceId,
    },
    SelectionMissing,
    BindingMissing,
}

pub trait AlarmSink: Send + Sync {
    fn raise(&self, channel: u64, alarm: WriterAlarm);
    fn raise_halt(&self, channel: u64, alarm: WriterAlarm, _position: (u64, u64)) {
        self.raise(channel, alarm);
    }
    fn missed_output(
        &self,
        _channel: u64,
        _source: &SourceId,
        _at: chrono::DateTime<chrono::Utc>,
    ) -> bool {
        false
    }
    fn waiting_cleared(&self, channel: u64) {
        self.clear_alarm(channel, "waiting_too_long");
    }
    fn reconcile_reader_count(&self, _channel: u64, _count: usize) {}
    fn reconcile_retained_readers(
        &self,
        _channel: u64,
        _reading: usize,
        _retained: &[RetainedReader],
    ) {
    }
    fn reconcile_boundary_pending(&self, _channel: u64, _count: usize) {}
    fn resume_pending(&self, _channel: u64, _pending: bool) {}
    fn halt_cleared(&self, _channel: u64) {}
    fn clear_alarm(&self, _channel: u64, _kind: &str) {}
}

mod historical_hops;
mod past_bind;
mod renumbered;
#[cfg(unix)]
pub(crate) use renumbered::claude_resume_offset;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
#[cfg(test)]
#[path = "writer_tests.rs"]
pub(crate) mod tests;
