//! First prompt receipt and response observation have separate lifetimes.
use super::*;
use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;

pub struct Submitted {
    start_offset: u64,
    hook_rx: tokio::sync::broadcast::Receiver<crate::services::claude_tui::hook_server::HookEvent>,
    hook_events_after: chrono::DateTime<chrono::Utc>,
}

#[cfg(any(test, feature = "test-support"))]
impl Submitted {
    /// The transcript offset the response is read from, for tests outside this module.
    pub fn start_offset_for_test(&self) -> u64 {
        self.start_offset
    }
}

pub fn submit(
    transcript_path_string: &str,
    fresh_turn_start_offset: u64,
    cancel_token: Option<&CancelToken>,
    tmux_session_name: &str,
    prompt: &str,
) -> Result<Submitted, SubmissionError> {
    crate::services::claude_tui::guarded_outcome::with_receipt_sink(cancel_token, || {
        submit_using(
            transcript_path_string,
            fresh_turn_start_offset,
            || {
                crate::services::claude_tui::input::send_prompt_with_readiness(
                    tmux_session_name,
                    prompt,
                    crate::services::claude_tui::input::PromptReadinessKind::FreshTurn,
                    cancel_token,
                )
            },
            std::thread::sleep,
            tmux_session_name,
        )
    })
    .inspect_err(|_| stopped_before_key(cancel_token))
}

/// A stop that took this token's first-key gate outranks the refusal that ended the submit.
fn stopped_before_key(cancel_token: Option<&CancelToken>) {
    if cancel_token.is_some_and(|token| token.native_stop.receipt_sink().stopped_before_key()) {
        crate::services::claude_tui::owner_input::stop_took_gate();
    }
}

/// The first prompt of an execution the caller just created, for the input owner's effect; the
/// response stays with the provider's observer, which takes the returned ticket.
#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn submit_created(
    transcript_path_string: &str,
    fresh_turn_start_offset: u64,
    tmux_session_name: &str,
    prompt: &str,
) -> Result<Submitted, SubmissionError> {
    submit(
        transcript_path_string,
        fresh_turn_start_offset,
        None,
        tmux_session_name,
        prompt,
    )
}

/// The created execution's first prompt through the owner waiting for it: the owner reserves its
/// frame on the target read from the created pane, and the observer keeps the submit's ticket.
pub(super) fn submit_owned(
    hook: crate::services::claude_tui::owner_input::LaunchHook,
    transcript_path_string: &str,
    fresh_turn_start_offset: u64,
    cancel_token: Option<std::sync::Arc<CancelToken>>,
    tmux_session_name: &str,
    (resolved_session_id, launch): (&str, Option<&PreparedIncarnation>),
) -> Result<Submitted, crate::services::claude_tui::owner_input::OwnedLaunch> {
    use crate::services::claude_tui::owner_input::{self, Lineage, OwnedLaunch};
    use crate::services::session_host::{CreatedInputSource, InteractiveSessionHost, TmuxHost};
    let held = |detail: String| {
        SubmissionError::Held(crate::services::claude_tui::input::PreparationHold {
            target: tmux_session_name.into(),
            reason: "composer_not_ready",
            phase: crate::services::claude_tui::input::EffectPhase::BeforePayload,
            detail,
            modal: false,
            unproven: None,
        })
    };
    let target = owner_input::created_tmux_target("claude", tmux_session_name).map_err(held)?;
    if let Some(launch) = launch {
        TmuxHost
            .prepare_created_input_source(CreatedInputSource {
                channel: launch
                    .context
                    .channel_id
                    .ok_or_else(|| held("created input channel missing".into()))?,
                owner: tmux_session_name,
                nonce: target["execution_nonce"].as_str().unwrap_or_default(),
                session: resolved_session_id,
                transcript: std::path::Path::new(transcript_path_string),
                launch: Some(launch),
            })
            .map_err(held)?;
    }
    let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let (ticket, transcript, session) = (
        slot.clone(),
        transcript_path_string.to_owned(),
        tmux_session_name.to_owned(),
    );
    let sid = resolved_session_id.to_owned();
    let submit = Box::new(move |frame: String| {
        crate::services::claude_tui::guarded_outcome::set_fresh_receipt_source(&transcript, &sid);
        let submitted = submit(
            &transcript,
            fresh_turn_start_offset,
            cancel_token.as_deref(),
            &session,
            &frame,
        )?;
        *ticket.lock().unwrap_or_else(|e| e.into_inner()) = Some(submitted);
        Ok(())
    });
    let source = serde_json::json!({"kind":"pre_source",
        "expected_session_id":resolved_session_id,
        "expected_transcript":transcript_path_string,"binding_watermark":null});
    hook(Lineage::Created, target, source, None, submit).map_err(OwnedLaunch::Settled)?;
    let submitted = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
    submitted.ok_or_else(|| {
        OwnedLaunch::Settled("owner submitted without the first prompt's ticket".into())
    })
}

fn submit_using(
    transcript_path_string: &str,
    fresh_turn_start_offset: u64,
    mut ready: impl FnMut() -> Result<(), SubmissionError>,
    mut sleep: impl FnMut(std::time::Duration),
    tmux_session_name: &str,
) -> Result<Submitted, SubmissionError> {
    for attempt in 1..=CLAUDE_TUI_FRESH_PROMPT_MAX_READY_ATTEMPTS {
        let hook_rx = crate::services::claude_tui::hook_server::subscribe_hook_events();
        let turn_started_at = chrono::Utc::now();
        match ready() {
            Ok(()) => {
                let hook_events_after = chrono::Utc::now();
                let start_offset = claude_tui_turn_start_offset_after_timestamp(
                    std::path::Path::new(transcript_path_string),
                    turn_started_at,
                    fresh_turn_start_offset,
                );
                return Ok(Submitted {
                    start_offset,
                    hook_rx,
                    hook_events_after,
                });
            }
            Err(SubmissionError::Guarded(run)) => return Err(SubmissionError::Guarded(run)),
            Err(hold @ SubmissionError::Held(_)) => return Err(hold),
            Err(SubmissionError::Legacy(error))
                if should_retry_claude_tui_fresh_prompt_ready(&error, attempt) =>
            {
                let backoff = claude_tui_fresh_prompt_ready_backoff(attempt);
                debug_log(&format!(
                    "Claude TUI fresh prompt readiness timed out on attempt {}/{}; retrying after {}s",
                    attempt,
                    CLAUDE_TUI_FRESH_PROMPT_MAX_READY_ATTEMPTS,
                    backoff.as_secs()
                ));
                tracing::warn!(
                    tmux_session_name = %tmux_session_name,
                    attempt = attempt,
                    max_attempts = CLAUDE_TUI_FRESH_PROMPT_MAX_READY_ATTEMPTS,
                    backoff_secs = backoff.as_secs(),
                    error = %error,
                    "claude_tui fresh prompt readiness retry scheduled"
                );
                sleep(backoff);
            }
            Err(SubmissionError::Legacy(error)) => {
                if crate::services::claude_tui::input::is_prompt_ready_timeout_error(&error) {
                    return Err(exhausted(Some(&error)).into());
                }
                return Err(error.into());
            }
        }
    }

    Err(exhausted(None).into())
}

fn exhausted(detail: Option<&str>) -> String {
    match detail {
        Some(error) => format!(
            "{error}; fresh prompt readiness attempts exhausted ({} attempts)",
            CLAUDE_TUI_FRESH_PROMPT_MAX_READY_ATTEMPTS
        ),
        None => format!(
            "claude tui fresh prompt readiness attempts exhausted ({} attempts)",
            CLAUDE_TUI_FRESH_PROMPT_MAX_READY_ATTEMPTS
        ),
    }
}

/// The owned first prompt, for tests outside this module.
#[cfg(any(test, feature = "test-support"))]
pub fn submit_owned_for_test(
    hook: crate::services::claude_tui::owner_input::LaunchHook,
    transcript_path_string: &str,
    fresh_turn_start_offset: u64,
    cancel_token: Option<std::sync::Arc<CancelToken>>,
    tmux_session_name: &str,
    resolved_session_id: &str,
) -> Result<Submitted, crate::services::claude_tui::owner_input::OwnedLaunch> {
    submit_owned(
        hook,
        transcript_path_string,
        fresh_turn_start_offset,
        cancel_token,
        tmux_session_name,
        (resolved_session_id, None),
    )
}

#[cfg(any(test, feature = "test-support"))]
pub fn submit_spawned_for_test(
    hook: crate::services::claude_tui::owner_input::LaunchHook,
    transcript: &str,
    launch: &PreparedIncarnation,
) -> Result<Submitted, crate::services::claude_tui::owner_input::OwnedLaunch> {
    submit_owned(
        hook,
        transcript,
        0,
        None,
        &launch.context.tmux_session,
        (
            launch
                .context
                .expected_native_session_id
                .as_deref()
                .unwrap(),
            Some(launch),
        ),
    )
}

/// The readiness retry loop with injected readiness and sleep, for tests outside this module.
#[cfg(any(test, feature = "test-support"))]
pub fn submit_using_for_test(
    transcript_path_string: &str,
    fresh_turn_start_offset: u64,
    ready: impl FnMut() -> Result<(), SubmissionError>,
    sleep: impl FnMut(std::time::Duration),
    tmux_session_name: &str,
) -> Result<Submitted, SubmissionError> {
    submit_using(
        transcript_path_string,
        fresh_turn_start_offset,
        ready,
        sleep,
        tmux_session_name,
    )
}

/// The readiness exhaustion message, for tests outside this module.
#[cfg(any(test, feature = "test-support"))]
pub fn exhausted_for_test(detail: Option<&str>) -> String {
    exhausted(detail)
}

/// The fresh prompt readiness attempt limit, for tests outside `claude`.
#[cfg(any(test, feature = "test-support"))]
pub fn claude_tui_fresh_prompt_max_ready_attempts_for_test() -> usize {
    CLAUDE_TUI_FRESH_PROMPT_MAX_READY_ATTEMPTS
}

pub(super) fn observe(
    transcript_path_string: &str,
    sender: Sender<StreamMessage>,
    cancel_token: Option<std::sync::Arc<CancelToken>>,
    tmux_session_name: &str,
    resolved_session_id: &str,
    submitted: Submitted,
) -> Result<(ReadOutputResult, ReadHarvestStats, u64), SubmissionError> {
    let Submitted {
        start_offset,
        hook_rx,
        hook_events_after,
    } = submitted;
    read_claude_tui_transcript_until_done(
        transcript_path_string,
        start_offset,
        sender.clone(),
        cancel_token.clone(),
        tmux_session_name,
        resolved_session_id,
        hook_rx,
        hook_events_after,
        None,
    )
    .map(|(result, harvest)| (result, harvest, start_offset))
    .map_err(SubmissionError::from)
}
