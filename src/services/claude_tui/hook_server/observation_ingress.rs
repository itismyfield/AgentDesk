use crate::services::session_host::{current_tmux_owner_marker, read_host_kind_marker};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::services::tui_prompt_dedupe::binding_context::{
    BINDING_HEADER, BindingContext, decode_binding_header, execution_context,
};
pub(super) use crate::services::tui_prompt_dedupe::pane_registration::claude_source_before_pin as before_pin;
#[cfg(any(test, feature = "test-support"))]
pub use crate::services::tui_prompt_dedupe::pane_registration::note_claude_pane_registration;
use crate::services::tui_prompt_dedupe::pane_registration::pane_registration_failed;
use axum::Json;
use axum::http::{HeaderMap, StatusCode};
use serde_json::{Value, json};

use super::super::hook_output_guard::{
    HookOutputGuardError, HookOutputInspection, inspect_claude_hook_output,
};
use super::HookEventKind;
mod resume_start;
use super::adoption_retry::{self, AdoptionHttp, DurableKind, NotDurableReason};
use super::relay_receipts::{RELAY_PUBLISHED_AT_HEADER, RelayReceiptLedger, RelayReceiptTicket};
use crate::services::tui_prompt_dedupe::AdoptSkip;
use crate::services::tui_prompt_dedupe::binding_events::HookSignal;

const DISCOVERY_GRACE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IngressOutcome {
    Proceed(ProceedReason),
    Durable(DurableKind),
    NotApplicable(NotApplicableReason),
    Unavailable(UnavailableReason),
    NotDurable(NotDurableReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProceedReason {
    NoSessionSwitch,
    NoChannelLog,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotApplicableReason {
    CodexContextUnavailable,
    CodexSourceRejected,
    OtherProvider,
    PayloadNotUuid,
    NotClaudeTui,
    MalformedBindingPath,
    ResumeConflict,
    UnmappedCommandSession,
    PayloadPathMissing,
    SourceRejected,
    SourceAnomaly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnavailableReason {
    RestoreNotReady,
    PaneRegistrationFailed,
    ChannelNotRestored,
    RuntimeNotRestored,
    HistoryUnreadable,
    SourceUnreadable,
    HostNotAdmitted,
}

impl IngressOutcome {
    #[cfg(any(test, feature = "test-support"))]
    pub fn refused_for_test(self) -> bool {
        self.refused()
    }

    pub(crate) fn refused(self) -> bool {
        matches!(self, Self::Unavailable(_) | Self::NotDurable(_))
    }
}

static DISCOVERY_DONE: AtomicBool = AtomicBool::new(false);
static GRACE_WARNED: AtomicBool = AtomicBool::new(false);
static RECEIVER_STARTED: LazyLock<Instant> = LazyLock::new(Instant::now);
static UNMAPPED_COMMAND_SESSIONS: AtomicU64 = AtomicU64::new(0);
static LEGACY_NOT_DURABLE: AtomicU64 = AtomicU64::new(0);

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_DISCOVERY_CLOCK: std::cell::Cell<(bool, Duration)> = const { std::cell::Cell::new((true, Duration::ZERO)) };
}

pub(crate) fn note_receiver_start() {
    LazyLock::force(&RECEIVER_STARTED);
}

pub fn mark_boot_discovery_complete() {
    DISCOVERY_DONE.store(true, Ordering::Release);
    #[cfg(any(test, feature = "test-support"))]
    TEST_DISCOVERY_CLOCK.set((true, Duration::ZERO));
}

fn discovery_clock() -> (bool, Duration) {
    let clock = (
        DISCOVERY_DONE.load(Ordering::Acquire),
        RECEIVER_STARTED.elapsed(),
    );
    #[cfg(any(test, feature = "test-support"))]
    let clock = {
        let _ = clock;
        TEST_DISCOVERY_CLOCK.get()
    };
    clock
}

fn discovery_done() -> bool {
    let clock = discovery_clock();
    if clock.0 {
        return true;
    }
    let expired = clock.1 >= DISCOVERY_GRACE;
    if expired && !GRACE_WARNED.swap(true, Ordering::AcqRel) {
        tracing::warn!(
            "no rehydrate pass listed tmux in time; unmapped hooks of unlaunched panes are accepted"
        );
    }
    expired
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn set_discovery_pending_for_tests(pending: bool) {
    TEST_DISCOVERY_CLOCK.set((!pending, Duration::ZERO));
}

pub fn observe_binding_hook(
    provider: &str,
    event: &str,
    command_session_id: Option<&str>,
    payload_session_id: Option<&str>,
    payload: &Value,
    headers: &HeaderMap,
) -> IngressOutcome {
    let published_at = headers
        .get(RELAY_PUBLISHED_AT_HEADER)
        .and_then(|h| h.to_str().ok());
    let published_at = published_at.and_then(|h| chrono::DateTime::parse_from_rfc3339(h).ok());
    let kind = HookEventKind::from_path(event);
    let hook = HookSignal {
        published_at: published_at.map(|t| t.with_timezone(&chrono::Utc)),
        ..HookSignal::from_payload(kind.as_str(), payload)
    };
    let envelope = headers
        .get(BINDING_HEADER)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| decode_binding_header(h).ok());
    let (Some(command), Some(payload_session)) = (command_session_id, payload_session_id) else {
        return IngressOutcome::Proceed(ProceedReason::NoSessionSwitch);
    };
    if provider == "codex"
        && let Some(outcome) = crate::services::tui_prompt_dedupe::observe_codex_hosted_hook(
            payload_session,
            &hook,
            envelope.as_ref(),
        )
    {
        return outcome;
    }
    if command == payload_session
        && !(provider == "codex"
            && kind == HookEventKind::SessionStart
            && payload["source"] == "clear")
    {
        let prompt = kind == HookEventKind::UserPromptSubmit;
        if provider == "claude" {
            let envelope = envelope.as_ref();
            let discovering = !discovery_clock().0;
            let start = match adoption_retry::observe_launch_hook(command, &hook, envelope, prompt)
            {
                Ok(Some(skip)) if managed_here(envelope) => {
                    return classify_skip(skip, command, envelope, true);
                }
                Ok(_) => resume_start::record_or_unlisted(payload_session, &hook, envelope),
                Err(reason) => Err(reason),
            };
            match start {
                Ok(Some(context))
                    if current_context("claude", context)
                        && (discovering
                            || read_host_kind_marker(&context.tmux_session)
                                .names_a_session_host()) =>
                {
                    return IngressOutcome::Unavailable(UnavailableReason::RestoreNotReady);
                }
                Err(reason) => return IngressOutcome::NotDurable(reason),
                Ok(_) => {}
            }
        }
        return IngressOutcome::Proceed(ProceedReason::NoSessionSwitch);
    }
    match provider {
        "claude" => {}
        "codex" => {
            return crate::services::tui_prompt_dedupe::observe_codex_hook(
                command,
                payload_session,
                &hook,
                envelope.as_ref(),
            );
        }
        _ => return IngressOutcome::NotApplicable(NotApplicableReason::OtherProvider),
    }
    if pane_registration_failed(command, envelope.as_ref()) {
        return IngressOutcome::Unavailable(UnavailableReason::PaneRegistrationFailed);
    }
    match adoption_retry::adopt_from_enveloped_hook(
        command,
        payload_session,
        &hook,
        envelope.as_ref(),
    ) {
        AdoptionHttp::Durable(kind) => IngressOutcome::Durable(kind),
        AdoptionHttp::NotDurable(reason) => IngressOutcome::NotDurable(reason),
        AdoptionHttp::Skipped(skip) => classify_skip(skip, command, envelope.as_ref(), false),
    }
}

pub(super) fn current_context(provider: &str, context: &BindingContext) -> bool {
    execution_context(provider, &context.execution_nonce)
        .is_ok_and(|canonical| canonical == *context)
}

pub(super) fn inspect_claude_output(
    payload: &Value,
    projects_root: Option<&std::path::Path>,
    context: Option<&BindingContext>,
    routed: &str,
    native: &str,
) -> Result<HookOutputInspection, HookOutputGuardError> {
    if let Some(claim) = context
        && let Ok(saved) = execution_context("claude", &claim.execution_nonce)
        && let Some(root) = saved.provider_root.as_deref()
    {
        if &saved != claim
            || saved.owner_runtime_root != current_tmux_owner_marker()
            || !matches_session(&saved, routed, native)
        {
            return Err(HookOutputGuardError::ExecutionMismatch);
        }
        return inspect_claude_hook_output(payload, Some(root), Some(native));
    }
    inspect_claude_hook_output(payload, projects_root, None)
}

fn matches_session(saved: &BindingContext, routed: &str, native: &str) -> bool {
    let expected = saved.expected_native_session_id.as_deref();
    if routed != native && expected != Some(routed) {
        return false;
    }
    if expected == Some(native) {
        return true;
    }
    saved.channel_id.is_some_and(|channel| {
        crate::services::tui_prompt_dedupe::binding_events::claude_history(
            channel,
            &saved.tmux_session,
            Some(&saved.execution_nonce),
        )
        .is_ok_and(|(pin, history)| {
            history.complete
                && history.awaiting.is_none()
                && history.current.is_some_and(|visit| {
                    visit.session == native && pin.is_some() && visit.pin == pin
                })
        })
    })
}

pub(super) fn wake_writer(accepted: bool, event: &super::HookEvent) {
    if accepted
        && let Some(context) = &event.original_context
        && let Some(channel) = context.channel_id
        && current_context(&event.provider, context)
    {
        crate::services::tui_o::store::wake::wake(channel);
    }
}

pub struct FailedStop {
    pub channel: u64,
    pub tmux_session: String,
    pub execution_nonce: String,
    pub session_id: String,
    pub transcript: std::path::PathBuf,
    pub error: Option<String>,
    pub prompt_id: String,
    pub published_at: chrono::DateTime<chrono::Utc>,
}

pub type EndFailedTurn = Box<dyn FnOnce() -> Result<bool, String> + Send>;
pub type PrepareFailedStop = fn(FailedStop) -> Result<Option<EndFailedTurn>, String>;

const TRANSCRIPT_FLUSH_WINDOW: chrono::Duration = chrono::Duration::seconds(10);
static PREPARE_FAILED_STOP: std::sync::OnceLock<PrepareFailedStop> = std::sync::OnceLock::new();

pub fn install_failed_stop(prepare: PrepareFailedStop) {
    let _ = PREPARE_FAILED_STOP.set(prepare);
}

pub(super) async fn record_failed_stop(
    headers: &HeaderMap,
    payload: &Value,
    ingress: IngressOutcome,
) -> (IngressOutcome, bool) {
    let Some((context, published_at)) = super::hook_event::original_context(headers)
        .zip(super::activity_published_at(headers))
        .filter(|(context, at)| {
            *at <= chrono::Utc::now()
                && *at >= context.created_at
                && current_context("claude", context)
        })
    else {
        return (ingress, false);
    };
    let (Some(channel), Some(session_id), Some(transcript), Some(prompt_id)) = (
        context.channel_id,
        payload["session_id"].as_str(),
        payload["transcript_path"]
            .as_str()
            .map(std::path::PathBuf::from),
        payload["prompt_id"]
            .as_str()
            .filter(|id| !id.trim().is_empty()),
    ) else {
        return (ingress, false);
    };
    if payload["agent_id"].is_string()
        || payload["agent_transcript_path"].is_string()
        || !before_pin(&context, channel, session_id, &transcript)
    {
        return (ingress, false);
    }
    let stop = FailedStop {
        channel,
        tmux_session: context.tmux_session,
        execution_nonce: context.execution_nonce,
        session_id: session_id.to_owned(),
        transcript,
        error: payload["error"].as_str().map(|code| match code {
            "rate_limit"
            | "model_not_found"
            | "authentication_failed"
            | "oauth_org_not_allowed"
            | "cloud_credential_error" => code.to_owned(),
            _ => "unknown".to_owned(),
        }),
        prompt_id: prompt_id.to_owned(),
        published_at,
    };
    let prepared = match PREPARE_FAILED_STOP.get() {
        Some(prepare) => prepare(stop),
        None => Err("failed stop recorder is not installed".into()),
    };
    let recorded = match prepared {
        Ok(Some(end)) => tokio::task::spawn_blocking(end)
            .await
            .unwrap_or_else(|error| Err(error.to_string())),
        Ok(None) => Ok(false),
        Err(error) => Err(error),
    };
    match recorded {
        Ok(closed) => {
            tracing::info!(channel, session_id, closed, "Claude failed stop observed");
            (ingress, closed)
        }
        Err(error) if chrono::Utc::now() - published_at < TRANSCRIPT_FLUSH_WINDOW => {
            tracing::debug!(channel, session_id, %error, "Claude failed stop held");
            (IngressOutcome::NotDurable(NotDurableReason::Append), false)
        }
        Err(error) => {
            tracing::warn!(channel, session_id, %error, "Claude failed stop closed no turn");
            (ingress, false)
        }
    }
}

fn classify_skip(
    skip: AdoptSkip,
    command_session_id: &str,
    envelope: Option<&crate::services::tui_prompt_dedupe::binding_context::HookBindingEnvelope>,
    managed_refresh: bool,
) -> IngressOutcome {
    use IngressOutcome::{NotApplicable, Unavailable};
    match skip {
        AdoptSkip::UnmappedCommandSession
            if pane_registration_failed(command_session_id, envelope) =>
        {
            Unavailable(UnavailableReason::PaneRegistrationFailed)
        }
        AdoptSkip::UnmappedCommandSession
            if managed_refresh
                || !discovery_done()
                || (!discovery_clock().0 && managed_here(envelope)) =>
        {
            Unavailable(UnavailableReason::RestoreNotReady)
        }
        AdoptSkip::UnmappedCommandSession => {
            UNMAPPED_COMMAND_SESSIONS.fetch_add(1, Ordering::AcqRel);
            NotApplicable(NotApplicableReason::UnmappedCommandSession)
        }
        AdoptSkip::NoChannel => IngressOutcome::Proceed(ProceedReason::NoChannelLog),
        AdoptSkip::ChannelNotRestored => Unavailable(UnavailableReason::ChannelNotRestored),
        AdoptSkip::RuntimeNotRestored => Unavailable(UnavailableReason::RuntimeNotRestored),
        AdoptSkip::PayloadNotUuid => NotApplicable(NotApplicableReason::PayloadNotUuid),
        AdoptSkip::NotClaudeTui => NotApplicable(NotApplicableReason::NotClaudeTui),
        AdoptSkip::MalformedBindingPath => NotApplicable(NotApplicableReason::MalformedBindingPath),
        AdoptSkip::ResumeConflict => NotApplicable(NotApplicableReason::ResumeConflict),
        AdoptSkip::PayloadPathMissing => NotApplicable(NotApplicableReason::PayloadPathMissing),
        AdoptSkip::SourceRejected(_) => NotApplicable(NotApplicableReason::SourceRejected),
        AdoptSkip::SourceAnomaly => NotApplicable(NotApplicableReason::SourceAnomaly),
        AdoptSkip::HistoryUnreadable => Unavailable(UnavailableReason::HistoryUnreadable),
        AdoptSkip::SourceUnreadable => Unavailable(UnavailableReason::SourceUnreadable),
        AdoptSkip::HostNotAdmitted => Unavailable(UnavailableReason::HostNotAdmitted),
    }
}

fn managed_here(
    envelope: Option<&crate::services::tui_prompt_dedupe::binding_context::HookBindingEnvelope>,
) -> bool {
    use crate::services::tui_prompt_dedupe::binding_context::CapturedContext;
    matches!(envelope.map(|e| &e.context), Some(CapturedContext::Captured(ctx))
        if ctx.schema == 1
            && ctx.provider == "claude"
            && ctx.owner_runtime_root == current_tmux_owner_marker())
}

pub(crate) fn refusal(
    ledger: &RelayReceiptLedger,
    ticket: Option<RelayReceiptTicket>,
    outcome: IngressOutcome,
    provider: &str,
    event: &str,
) -> Option<(StatusCode, Json<Value>)> {
    if !outcome.refused() {
        return None;
    }
    match ticket {
        Some(ticket) => ledger.abandon(ticket),
        None => {
            LEGACY_NOT_DURABLE.fetch_add(1, Ordering::AcqRel);
            tracing::error!(
                provider,
                event,
                ?outcome,
                "hook without a relay request id refused; nothing retries it automatically"
            );
        }
    }
    if outcome != IngressOutcome::NotDurable(NotDurableReason::ExecutionChanged) {
        tracing::warn!(
            provider,
            event,
            ?outcome,
            "hook refused until its binding observation is durable"
        );
    }
    let body = json!({
        "ok": false,
        "error": "binding observation is not durable yet",
        "reason": format!("{outcome:?}"),
    });
    Some((StatusCode::TOO_EARLY, Json(body)))
}

#[cfg(any(test, feature = "test-support"))]
#[path = "observation_ingress_tests.rs"]
pub mod tests;
