//! Live Legacy terminal chrome, sharing the O summary format without claiming its body.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use super::gateway::TurnGateway;
use super::inflight::InflightTurnState;
use super::runtime_store::usage_footer;
use super::turn_finalizer::{LedgerKey, TurnKey};
use super::{ChannelId, SharedData};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::codex_tui::rollout_index::summary_context;
use crate::services::provider::ProviderKind;
use crate::services::tui_o::cutover::BodyClaim;
use crate::services::turn_summary_line::{Footer, Model, Outcome, quota, render};

const TTL: Duration = Duration::from_secs(60 * 60);
const CAP: usize = 1024;
static SENT: LazyLock<Mutex<Latch>> = LazyLock::new(|| Mutex::new(Latch::default()));

#[derive(Default)]
struct Latch(HashMap<LedgerKey, Attempt>);

struct Attempt {
    at: Instant,
    finished: bool,
}

impl Latch {
    fn take(&mut self, key: TurnKey, now: Instant) -> bool {
        // Pending sends are never evicted: an interrupted future may already have posted.
        self.0.retain(|_, attempt| {
            !attempt.finished || now.saturating_duration_since(attempt.at) < TTL
        });
        let key = key.exact_key();
        if self.0.contains_key(&key) {
            return false;
        }
        if self.0.len() >= CAP {
            let oldest = self
                .0
                .iter()
                .filter(|(_, attempt)| attempt.finished)
                .min_by_key(|(_, attempt)| attempt.at)
                .map(|(key, _)| *key);
            let Some(oldest) = oldest else { return false };
            self.0.remove(&oldest);
        }
        self.0.insert(
            key,
            Attempt {
                at: now,
                finished: false,
            },
        );
        true
    }

    fn finish(&mut self, key: TurnKey, now: Instant) {
        if let Some(attempt) = self.0.get_mut(&key.exact_key()) {
            attempt.at = now;
            attempt.finished = true;
        }
    }
}

#[derive(Clone)]
pub struct LiveSummary {
    key: TurnKey,
    output_claim: BodyClaim<'static>,
    outcome: Outcome,
    elapsed_ms: Option<u64>,
    context_pct: Option<u8>,
    started: Option<DateTime<Utc>>,
    ended: Option<DateTime<Utc>>,
    session_id: Option<String>,
    codex_rollout: Option<CodexRollout>,
    logical_session: Option<String>,
    show_quota: bool,
}

#[derive(Clone)]
struct CodexRollout {
    path: String,
    turn_start_offset: Option<u64>,
    native_turn_id: Option<String>,
}

impl CodexRollout {
    fn capture(state: &InflightTurnState) -> Option<Self> {
        if state.runtime_kind != Some(RuntimeHandoffKind::CodexTui) {
            return None;
        }
        Some(Self {
            path: state.output_path.clone()?,
            turn_start_offset: state.turn_start_offset,
            native_turn_id: state.native_turn_id.clone(),
        })
    }
}

pub(in crate::services::discord) fn outcome(cancelled: bool, failed: bool) -> Outcome {
    if cancelled {
        Outcome::Cancelled
    } else if failed {
        Outcome::Failed
    } else {
        Outcome::Completed
    }
}

impl LiveSummary {
    pub fn bridge(
        channel: ChannelId,
        state: &InflightTurnState,
        generation: u64,
        outcome: Outcome,
        elapsed_ms: Option<u64>,
    ) -> Self {
        let started = quota::legacy_started(&state.started_at);
        Self {
            key: TurnKey::new(channel, state.effective_finalizer_turn_id(), generation)
                .with_episode_nonce(state.turn_nonce.as_deref()),
            output_claim: BodyClaim::new(channel.get(), state.runtime_kind),
            outcome,
            elapsed_ms,
            context_pct: None,
            started,
            ended: (started.is_some() || elapsed_ms.is_some()).then(Utc::now),
            session_id: state.session_id.clone(),
            codex_rollout: CodexRollout::capture(state),
            logical_session: state.tmux_session_name.clone(),
            show_quota: true,
        }
    }

    pub(in crate::services::discord) fn with_context(mut self, shared: &SharedData) -> Self {
        self.context_pct = shared
            .ui
            .placeholder_live_events
            .context_panel_snapshot(self.key.channel_id)
            .filter(|snapshot| snapshot.context_window_tokens != 0)
            .map(|snapshot| {
                ((u128::from(snapshot.used_tokens) * 100)
                    / u128::from(snapshot.context_window_tokens))
                .min(100) as u8
            });
        self
    }

    pub(in crate::services::discord) async fn load_usage_footer(
        &mut self,
        provider: &ProviderKind,
        pool: Option<&sqlx::PgPool>,
    ) {
        if self.outcome == Outcome::Completed
            && matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
        {
            self.show_quota = usage_footer::enabled(pool, self.key.channel_id.get()).await;
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct WatcherOutcome {
    failed: bool,
    aborted: bool,
}

impl WatcherOutcome {
    pub(in crate::services::discord) fn observe(&mut self, value: &serde_json::Value) {
        match value["type"].as_str() {
            Some("assistant") => self.failed = value["isApiErrorMessage"] == true,
            Some("result") => self.failed |= value["is_error"] == true,
            Some("user") => {
                let content = &value["message"]["content"];
                let interrupted = |text: &str| text.starts_with("[Request interrupted by user");
                self.aborted |= content.as_str().is_some_and(interrupted)
                    || content.as_array().is_some_and(|parts| {
                        parts
                            .iter()
                            .any(|part| part["text"].as_str().is_some_and(interrupted))
                    });
            }
            _ => {}
        }
    }

    pub(in crate::services::discord) fn native(
        &mut self,
        message: &crate::services::agent_protocol::StreamMessage,
    ) {
        use crate::services::agent_protocol::{NativeTerminalKind, StreamMessage};
        match message {
            StreamMessage::Error { .. } => self.failed = true,
            StreamMessage::CodexTuiTerminalDone {
                kind: NativeTerminalKind::Aborted,
                ..
            } => self.aborted = true,
            _ => {}
        }
    }
}

pub async fn post_live<G: TurnGateway + ?Sized>(
    gateway: &G,
    provider: &ProviderKind,
    summary: LiveSummary,
) {
    if summary
        .output_claim
        .peek_o_owns_tui_output_for_channel()
        .unwrap_or(true)
        || !SENT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take(summary.key, Instant::now())
    {
        return;
    }
    // An error may follow a successful POST, so the attempt remains consumed even on cancellation.
    let channel = summary.key.channel_id.get();
    let snapshot = quota::snapshot(
        provider.as_str(),
        channel,
        summary.started.map(quota::Selected::Within),
        summary.session_id.as_deref(),
        summary.logical_session.as_deref(),
        summary.outcome == Outcome::Completed && summary.show_quota,
    );
    let codex = if *provider == ProviderKind::Codex {
        summary
            .codex_rollout
            .as_ref()
            .zip(summary.session_id.as_deref())
            .zip(summary.started.zip(summary.ended))
            .and_then(|((rollout, session), (started, ended))| {
                summary_context::read(
                    Path::new(&rollout.path),
                    session,
                    rollout.turn_start_offset,
                    rollout.native_turn_id.as_deref(),
                    started,
                    ended,
                )
            })
    } else {
        None
    };
    let model = codex.as_ref().map_or_else(
        || snapshot.model(),
        |codex| Model {
            name: codex.model.as_deref(),
            effort: codex.effort.as_deref(),
            fast: false,
        },
    );
    let text = render(
        summary.outcome,
        Footer {
            elapsed_ms: summary.elapsed_ms,
            started: summary.started,
            ended: summary.ended,
            model,
            context_pct: summary.context_pct,
            quota: snapshot.quota,
        },
    );
    if let Err(error) =
        super::outbound::confirmation::send_terminal_notice(gateway, summary.key.channel_id, &text)
            .await
    {
        tracing::warn!(channel_id = summary.key.channel_id.get(), provider = provider.as_str(), %error,
            "Legacy terminal summary was not confirmed; it will not be replayed");
    }
    SENT.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .finish(summary.key, Instant::now());
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::*;

    pub fn row(channel: u64, user: u64, nonce: &str) -> InflightTurnState {
        serde_json::from_value(serde_json::json!({
            "version":9,"provider":"claude","channel_id":channel,"channel_name":"summary-test",
            "request_owner_user_id":1,"user_msg_id":user,"current_msg_id":100,"current_msg_len":6,
            "user_text":"question","source":"text","session_id":null,"tmux_session_name":null,
            "output_path":null,"input_fifo_path":null,"last_offset":20,"turn_start_offset":10,
            "full_response":"answer","response_sent_offset":6,"started_at":"unknown","updated_at":"unknown",
            "turn_nonce":nonce,"runtime_kind":"claude_tui"
        })).unwrap()
    }
}
#[cfg(test)]
#[path = "turn_end_summary_tests.rs"]
pub(in crate::services::discord) mod tests;
