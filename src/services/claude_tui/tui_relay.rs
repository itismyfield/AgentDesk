//! TUI relay HTTP primitives — single-shot `claude_tui_send` and event-driven
//! `claude_tui_wait` to replace the `write_stdin` + 1Hz polling pattern that
//! audit chunk-04 flagged (952 `write_stdin` calls across 29 sessions).
//!
//! Exposed by dcserver and registered as MCP tools downstream (see
//! `services::mcp_config` + the runtime config docs). The endpoints are
//! intentionally minimal so they can also be reached directly by other
//! AgentDesk processes (e.g. the runtime-ops skill).
//!
//! Endpoints (mounted under the dcserver root by `mod.rs`):
//! - `POST /tui/send`  — write a complete message to a tmux-hosted TUI in
//!   one call instead of streaming raw key bytes.
//! - `POST /tui/wait`  — block until a matching provider hook event arrives
//!   (Stop / SubagentStop / token-in-transcript), with caller-supplied
//!   timeout. No 1Hz polling.
//!
//! Notes:
//! - The send path uses tmux `load-buffer` + `paste-buffer -p -r` so that
//!   multi-line text, unicode, and special characters are preserved without
//!   tmux interpreting them as key names. A separate `Enter` follows when
//!   `submit=true` (default), matching how the Discord turn-bridge already
//!   submits prompts.
//! - The wait path subscribes to the existing in-process hook broadcast
//!   (`hook_server::subscribe_hook_events`) so we observe Stop events the
//!   moment they land instead of polling the transcript every second.

use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::Duration,
};

use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::services::claude_tui::hook_server::{HookEvent, HookEventKind, subscribe_hook_events};
use crate::services::claude_tui::host_input;
use crate::services::claude_tui::input::validate_prompt_text;
use crate::services::session_host::{HostKey, SubmitPayload};

/// Hard ceiling on `claude_tui_wait` timeout so a misbehaving caller cannot
/// pin a dcserver task indefinitely.
const MAX_WAIT_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Default timeout if the caller omits one.
const DEFAULT_WAIT_TIMEOUT: Duration = Duration::from_secs(120);

static SEND_NOT_BEFORE: OnceLock<Mutex<HashMap<String, DateTime<Utc>>>> = OnceLock::new();

/// Buffer name used when pasting send-text. Each request gets its own buffer
/// so concurrent sends to different sessions cannot stomp each other.
fn allocate_buffer_name() -> String {
    format!("adk-tui-send-{}", uuid::Uuid::new_v4().simple())
}

fn send_not_before_map() -> &'static Mutex<HashMap<String, DateTime<Utc>>> {
    SEND_NOT_BEFORE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn remember_send_not_before(session_name: &str, not_before: DateTime<Utc>) {
    if let Ok(mut map) = send_not_before_map().lock() {
        map.insert(session_name.to_string(), not_before);
    }
}

fn last_send_not_before(session_name: &str) -> Option<DateTime<Utc>> {
    send_not_before_map()
        .lock()
        .ok()
        .and_then(|map| map.get(session_name).copied())
}

fn resolve_wait_not_before(
    session_name: &str,
    explicit: Option<DateTime<Utc>>,
) -> Option<DateTime<Utc>> {
    explicit.or_else(|| last_send_not_before(session_name))
}

#[derive(Debug, Deserialize)]
pub struct SendRequest {
    /// tmux session name (without the leading `=`).
    pub session_name: String,
    /// Full message text. May contain newlines, unicode, etc.
    pub text: String,
    /// When true (default), follow the paste with a single `Enter` to
    /// submit. Set to false to leave the text in the prompt as a draft.
    #[serde(default = "default_true")]
    pub submit: bool,
}

#[derive(Debug, Serialize)]
pub struct SendResponse {
    pub ok: bool,
    pub session_name: String,
    pub bytes: usize,
    pub submitted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_before: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
pub struct WaitRequest {
    /// tmux session name (without the leading `=`). Reserved for caller
    /// telemetry; current implementation filters on provider-scoped
    /// session_id reported by the hook receiver.
    pub session_name: String,
    /// Provider hook session_id to match (typically the Claude session UUID
    /// or the Codex rollout id). When unset, *any* session_id is accepted —
    /// useful when the caller only knows the tmux name.
    #[serde(default)]
    pub session_id: Option<String>,
    /// One of `stop` (default) or `token`. When `token`, `token` must be
    /// supplied and we search the most recent hook payload for a substring.
    #[serde(default)]
    pub until: Option<String>,
    /// Substring to look for in hook event payloads (used with
    /// `until = "token"`).
    #[serde(default)]
    pub token: Option<String>,
    /// Timeout in milliseconds. Capped at 15 minutes. Defaults to 120s.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Optional provider filter (e.g. `"claude"` or `"codex"`). When unset,
    /// any provider matches.
    #[serde(default)]
    pub provider: Option<String>,
    /// Optional turn-boundary lower bound (RFC3339 / ISO-8601 wall-clock).
    ///
    /// #tui-hook-ttl-buffer: a `/tui/wait` MUST NOT be satisfied by a Stop (or
    /// token) hook that arrived *before* the caller's turn began, otherwise a
    /// previous turn's still-buffered (un-claimed, within-TTL) Stop can wake a
    /// brand-new wait. `WaitRequest` itself carries no turn id, so the caller —
    /// which is the only party that knows when it submitted the turn — passes the
    /// turn-start wall clock here. Any buffered/broadcast event with
    /// `received_at < not_before` is then rejected by `event_matches`, applied
    /// uniformly to both the registry-replay claim and the live broadcast loop.
    ///
    /// Optional and additive: callers that omit it keep the prior behaviour
    /// (any in-TTL event matches), so this is backward compatible.
    #[serde(default)]
    pub not_before: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
pub struct WaitResponse {
    pub ok: bool,
    pub matched: bool,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<Value>,
    pub waited_ms: u128,
}

fn default_true() -> bool {
    true
}

pub fn router() -> Router {
    send_routes(handle_send_with_backend)
}

type SendReply = (StatusCode, Json<Value>);
type SendHandler = fn(SendRequest) -> SendReply;

fn send_routes(send: SendHandler) -> Router {
    Router::new()
        .route("/tui/send", post(handle_send))
        .route("/tui/wait", post(handle_wait))
        .with_state(send)
}

async fn handle_send(State(send): State<SendHandler>, Json(req): Json<SendRequest>) -> SendReply {
    // P3 #4616: `handle_send_with_backend` acquires the per-pane composer mutation
    // lock (a `std::sync::Mutex`) and holds it across the blocking tmux paste +
    // Enter, which can wait several seconds behind a busy-pane auto `/compact`.
    // Blocking a tokio worker thread on a std Mutex starves the async runtime, so
    // run the whole blocking section on a blocking thread — matching the other
    // composer holders, which already offload via `spawn_blocking`
    // (`claude_stop_delivery`, `claude_compact_trigger`).
    let outcome = tokio::task::spawn_blocking(move || send(req)).await;
    match outcome {
        Ok(response) => response,
        Err(join_error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(error_json(&format!(
                "tui send worker join error: {join_error}"
            ))),
        ),
    }
}

fn handle_send_with_backend(req: SendRequest) -> SendReply {
    let session_name = req.session_name.trim().to_string();
    if session_name.is_empty() {
        return bad_request_json("session_name is required");
    }
    if let Err(error) = validate_prompt_text(&req.text) {
        return bad_request_json(&error);
    }
    if !host_input::legacy_present(&session_name) {
        return ok_error_json(&format!("tmux session not found: {session_name}"));
    }
    if req.text.is_empty() && !req.submit {
        // Empty text + no submit would be a no-op. Surface this as a 400 so
        // upstream bugs do not silently swallow attempted relays.
        return bad_request_json(
            "text must not be empty when submit=false (call would be a no-op)",
        );
    }

    let bytes = req.text.len();
    // F1: hold the SAME per-pane composer mutation lock `/compact` steering uses
    // across the paste + Enter, so a `/tui/send` and a busy-pane auto `/compact`
    // cannot interleave their key sends — otherwise the two could co-mingle into
    // a single corrupt `/compact<user text>` submission (or `/compact` could be
    // Enter-submitted mid-paste). This HTTP handler holds no other lock, so the
    // composer lock is the outermost acquisition here (one-directional order, no
    // deadlock). The hold is narrowed to just the paste + Enter mutation.
    let mutation = with_relay_composer(
        &session_name,
        req.submit && !req.text.is_empty(),
        || -> Result<(bool, Option<DateTime<Utc>>), SendReply> {
            if !req.text.is_empty() {
                let buffer_name = allocate_buffer_name();
                host_input::legacy_write(
                    &session_name,
                    SubmitPayload::LoadText {
                        buffer: &buffer_name,
                        text: &req.text,
                    },
                )
                .map_err(|error| ok_error_json(&format!("tmux load-buffer failed: {error}")))?;

                // `paste-buffer -p -r -d` pastes in bracketed-paste mode (so the
                // TUI recognises it as a paste, not many tiny keystrokes),
                // preserves LF (so it does NOT get auto-Enter'd by tmux), and
                // deletes the buffer after pasting. A failed paste skips
                // best-effort orphan-buffer cleanup: tmux removes buffers when the
                // server exits and we never reuse the UUID-suffixed name.
                host_input::legacy_write(
                    &session_name,
                    SubmitPayload::Paste {
                        buffer: &buffer_name,
                        delete: true,
                    },
                )
                .map_err(|error| ok_error_json(&format!("tmux paste-buffer failed: {error}")))?;
            }

            let mut submitted = false;
            let mut not_before = None;
            if req.submit {
                let turn_boundary = Utc::now();
                host_input::legacy_write(&session_name, SubmitPayload::Keys(&[HostKey::Enter]))
                    .map_err(|error| {
                        ok_error_json(&format!("tmux send-keys Enter failed: {error}"))
                    })?;
                submitted = true;
                not_before = Some(turn_boundary);
                remember_send_not_before(&session_name, turn_boundary);
            }
            Ok((submitted, not_before))
        },
    );
    let (submitted, not_before) = match mutation {
        Ok(values) => values,
        Err(response) => return response,
    };

    let resp = SendResponse {
        ok: true,
        session_name,
        bytes,
        submitted,
        not_before,
    };
    (
        StatusCode::OK,
        Json(serde_json::to_value(resp).unwrap_or_else(|_| json!({ "ok": true }))),
    )
}

async fn handle_wait(Json(req): Json<WaitRequest>) -> Json<Value> {
    let session_name = req.session_name.trim().to_string();
    if session_name.is_empty() {
        return Json(error_json("session_name is required"));
    }

    let timeout = req
        .timeout_ms
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_WAIT_TIMEOUT)
        .min(MAX_WAIT_TIMEOUT);

    let until_mode = req
        .until
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "stop".to_string());

    if until_mode != "stop" && until_mode != "token" {
        return Json(error_json(&format!(
            "unknown until mode: {until_mode} (expected 'stop' or 'token')"
        )));
    }

    let token = req.token.as_deref().map(str::trim).map(str::to_string);
    if until_mode == "token" && token.as_deref().map(str::is_empty).unwrap_or(true) {
        return Json(error_json("until=token requires a non-empty token"));
    }

    let wait_not_before = resolve_wait_not_before(&session_name, req.not_before);
    let started = Instant::now();

    // #tui-hook-ttl-buffer (REQ-002/REQ-005/REQ-006): SUBSCRIBE to the broadcast
    // BEFORE attempting the registry claim. The claim only sees events buffered
    // up to the moment it runs; a Stop that arrives AFTER the claim but BEFORE we
    // subscribe would otherwise be fed to the registry (for a later request) with
    // no live subscriber here, leaving this wait to time out. Subscribing first
    // guarantees any post-claim event is delivered to the broadcast loop below,
    // so the only events the claim must rescue are the ones already buffered when
    // it runs — closing the missed-event window in both directions.
    let mut rx = subscribe_hook_events();

    // Now claim the registry key for events that landed in the early window
    // (after the previous turn drained the channel but before this subscriber
    // existed). `claim_matching_once` consumes ONLY the matching event and leaves
    // any non-matching buffered events for a later waiter.
    if let Some(early) = try_claim_registry_match(
        req.provider.as_deref(),
        req.session_id.as_deref(),
        &until_mode,
        token.as_deref(),
        wait_not_before,
    ) {
        let summary = json!({
            "provider": early.provider,
            "session_id": early.session_id,
            "kind": early.kind.as_str(),
            "received_at": early.received_at,
        });
        return Json(
            serde_json::to_value(WaitResponse {
                ok: true,
                matched: true,
                reason: format!("matched:{until_mode}:registry"),
                event: Some(summary),
                waited_ms: started.elapsed().as_millis(),
            })
            .unwrap_or_else(|_| json!({ "ok": true, "matched": true })),
        );
    }

    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            _ = &mut deadline => {
                return Json(serde_json::to_value(WaitResponse {
                    ok: true,
                    matched: false,
                    reason: "timeout".to_string(),
                    event: None,
                    waited_ms: started.elapsed().as_millis(),
                }).unwrap_or_else(|_| json!({ "ok": true, "matched": false, "reason": "timeout" })));
            }
            event = rx.recv() => {
                let event = match event {
                    Ok(event) => event,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        // Lost events because the broadcast channel ran ahead.
                        // Resubscribe so we don't get stuck — the caller can
                        // re-poll if needed.
                        rx = subscribe_hook_events();
                        continue;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        return Json(error_json("hook event channel closed"));
                    }
                };

                if !event_matches(
                    &event,
                    req.provider.as_deref(),
                    req.session_id.as_deref(),
                    &until_mode,
                    token.as_deref(),
                    wait_not_before,
                ) {
                    continue;
                }

                let summary = json!({
                    "provider": event.provider,
                    "session_id": event.session_id,
                    "kind": event.kind.as_str(),
                    "received_at": event.received_at,
                });
                return Json(serde_json::to_value(WaitResponse {
                    ok: true,
                    matched: true,
                    reason: format!("matched:{}", until_mode),
                    event: Some(summary),
                    waited_ms: started.elapsed().as_millis(),
                }).unwrap_or_else(|_| json!({ "ok": true, "matched": true })));
            }
        }
    }
}

/// #tui-hook-ttl-buffer: claim the registry key for this wait and return the
/// newest buffered event that already satisfies the wait filter, if any. The
/// claim drains the key's fresh buffer exactly once (single-consumption) and
/// cancels any unclaimed-Stop diagnostic timer, so a stale event cannot be
/// replayed into a later turn.
///
/// A key is only formed when BOTH a provider and a session_id are supplied —
/// the registry key requires a concrete session id (provider session id or the
/// tmux fallback), and `/tui/wait` callers that omit `session_id` intentionally
/// accept "any session", which the registry (per-key) cannot represent. Those
/// callers fall through to the broadcast wait unchanged. Returns `None` when
/// no key can be formed or no buffered event matches.
fn try_claim_registry_match(
    want_provider: Option<&str>,
    want_session_id: Option<&str>,
    until_mode: &str,
    token: Option<&str>,
    not_before: Option<DateTime<Utc>>,
) -> Option<HookEvent> {
    use crate::services::claude_tui::hook_registry;
    // Registry replay must be tied to a concrete turn lower-bound. Without it,
    // a previous turn's still-in-TTL Stop/token payload for the same provider
    // session can satisfy the next wait before the live broadcast path sees any
    // new assistant output.
    let not_before = not_before?;
    let provider = want_provider.map(str::trim).filter(|p| !p.is_empty())?;
    let session_id = want_session_id.map(str::trim).filter(|s| !s.is_empty())?;
    let key = hook_registry::RegistryKey::new(provider, Some(session_id), None)?;
    // `claim_matching_once` consumes ONLY the freshest event satisfying THIS
    // wait's filter and re-buffers every other fresh event, so a buffered Stop or
    // a different `until=token` payload is not discarded for a later waiter on the
    // same session. (The old `claim_once` drained the whole buffer up front and
    // dropped unmatched events.) The closure is the same predicate the live
    // broadcast loop applies, keeping registry replay and live waits consistent.
    let until_mode = until_mode.to_string();
    let token = token.map(str::to_string);
    hook_registry::global().claim_matching_once(key, |event| {
        event_matches_registry_replay(
            event,
            want_provider,
            want_session_id,
            &until_mode,
            token.as_deref(),
            Some(not_before),
        )
    })
}

fn event_matches_registry_replay(
    event: &HookEvent,
    want_provider: Option<&str>,
    want_session_id: Option<&str>,
    until_mode: &str,
    token: Option<&str>,
    not_before: Option<DateTime<Utc>>,
) -> bool {
    if until_mode == "token" && matches!(event.kind, HookEventKind::UserPromptSubmit) {
        return false;
    }
    event_matches(
        event,
        want_provider,
        want_session_id,
        until_mode,
        token,
        not_before,
    )
}

fn event_matches(
    event: &HookEvent,
    want_provider: Option<&str>,
    want_session_id: Option<&str>,
    until_mode: &str,
    token: Option<&str>,
    not_before: Option<DateTime<Utc>>,
) -> bool {
    // #tui-hook-ttl-buffer (turn-boundary gate): reject any event that arrived
    // before the caller's turn started. This is the lower bound that stops a
    // previous turn's still-buffered Stop from satisfying a new wait. Applied
    // first so it gates BOTH the registry-replay claim and the live broadcast
    // loop (both funnel through this predicate). Callers that omit `not_before`
    // keep the prior any-in-TTL-event behaviour.
    if let Some(min) = not_before {
        if event.received_at < min {
            return false;
        }
    }
    if let Some(provider) = want_provider {
        if !provider.trim().is_empty() && !event.provider.eq_ignore_ascii_case(provider.trim()) {
            return false;
        }
    }
    if let Some(sid) = want_session_id {
        if !sid.trim().is_empty() && event.session_id != sid.trim() {
            return false;
        }
    }
    match until_mode {
        "stop" => matches!(
            event.kind,
            HookEventKind::Stop | HookEventKind::SubagentStop
        ),
        "token" => {
            let needle = match token {
                Some(value) if !value.is_empty() => value,
                _ => return false,
            };
            payload_contains(&event.payload, needle)
        }
        _ => false,
    }
}

fn payload_contains(payload: &Value, needle: &str) -> bool {
    match payload {
        Value::String(text) => text.contains(needle),
        Value::Array(items) => items.iter().any(|item| payload_contains(item, needle)),
        Value::Object(map) => map.values().any(|value| payload_contains(value, needle)),
        _ => false,
    }
}

fn error_json(message: &str) -> Value {
    json!({ "ok": false, "error": message })
}

fn ok_error_json(message: &str) -> (StatusCode, Json<Value>) {
    (StatusCode::OK, Json(error_json(message)))
}

fn bad_request_json(message: &str) -> (StatusCode, Json<Value>) {
    (StatusCode::BAD_REQUEST, Json(error_json(message)))
}

fn with_relay_composer<R, F>(
    session_name: &str,
    new_submission: bool,
    mutate: F,
) -> Result<R, SendReply>
where
    F: FnOnce() -> Result<R, SendReply>,
{
    use crate::services::provider::{ProviderKind, session_source::tmux_session_provider};

    let capture = || host_input::observe_draft(session_name);
    let refusal = |reason| (StatusCode::CONFLICT, Json(error_json(reason)));
    let legacy = |inspect: bool, mutate: F| {
        crate::services::claude_tui::composer_lock::with_composer_mutation_lock(
            session_name,
            || {
                crate::services::claude_tui::composer_lock::admit_composer_write(
                    session_name,
                    capture,
                )
                .map_err(|_| refusal("draft_recovery_hold"))?;
                if new_submission && inspect {
                    let capture = capture();
                    if let Some(reason) = crate::services::claude_tui::input::composer_refusal(
                        session_name,
                        capture.as_deref(),
                    ) {
                        return Err(refusal(reason));
                    }
                }
                mutate()
            },
        )
    };
    match tmux_session_provider(session_name) {
        Some(ProviderKind::Codex) => {
            crate::services::codex_tui::input::with_composer_mutation_lock(session_name, || {
                if new_submission {
                    match capture()
                        .as_deref()
                        .map(crate::services::codex_tui::input::submission_readiness_from_ansi_pane)
                    {
                        Some((true, false, _)) => {}
                        Some((_, true, _)) => return Err(refusal("draft_recovery_hold")),
                        _ => return Err(refusal("codex_composer_unconfirmed")),
                    }
                }
                mutate()
            })
        }
        Some(ProviderKind::Claude) | None => legacy(true, mutate),
        _ => legacy(false, mutate),
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn router_for_test() -> Router {
    send_routes(simulated_send)
}

#[cfg(any(test, feature = "test-support"))]
fn simulated_send(req: SendRequest) -> (StatusCode, Json<Value>) {
    let guard = host_input::SpyGuard::install(empty_pane());
    let response = handle_send_with_backend(req);
    drop(guard);
    response
}

#[cfg(any(test, feature = "test-support"))]
fn empty_pane() -> host_input::SpyState {
    host_input::SpyState {
        captures: (0..2).map(|_| Some(empty_composer_for_tests())).collect(),
        ..Default::default()
    }
}

/// An idle Claude pane with an empty composer, as `capture-pane -e` returns it.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn empty_composer_for_tests() -> String {
    let border = "\u{2500}".repeat(60);
    let footer = "  \u{23f5}\u{23f5} bypass permissions on (shift+tab to cycle)";
    format!("\u{23fa} Done.\n\n\n{border}\n\u{276f}\u{a0}\n{border}\n{footer}\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use chrono::Utc;
    use serde_json::json;

    fn send_request(text: &str, submit: bool) -> SendRequest {
        SendRequest {
            session_name: "test-session".to_string(),
            text: text.to_string(),
            submit,
        }
    }

    #[test]
    fn handle_send_rejects_control_characters_with_bad_request() {
        let (status, body) = simulated_send(send_request("hello\u{1b}[31m", true));

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            body.0["error"],
            "prompt contains unsupported terminal control characters"
        );
    }

    #[test]
    fn codex_send_preserves_existing_draft_and_retries_only_after_it_is_gone() {
        let mut req = send_request("next request", true);
        req.session_name = format!(
            "{}-codex-relay-draft",
            crate::domain::provider::naming::tmux_session_prefix()
        );
        let pane = |body: &str| format!("› {body}\n\n  gpt-5.4 · Fast off · Context 100% left");
        let spy = host_input::SpyGuard::install(host_input::SpyState {
            captures: [Some(pane("person's draft")), None, Some(pane(""))].into(),
            ..Default::default()
        });

        for reason in ["draft_recovery_hold", "codex_composer_unconfirmed"] {
            let (status, body) = handle_send_with_backend(SendRequest {
                session_name: req.session_name.clone(),
                text: req.text.clone(),
                submit: req.submit,
            });
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(body.0["error"], reason);
            assert_eq!(spy.0.borrow().sends, 0);
        }

        let (status, body) = handle_send_with_backend(req);
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.0["submitted"], true);
        assert_eq!(spy.0.borrow().sends, 3);
    }

    #[test]
    fn handle_send_records_not_before_for_followup_waits() {
        let mut req = send_request("hello", true);
        req.session_name = "not-before-session".to_string();
        let (status, body) = simulated_send(req);

        assert_eq!(status, StatusCode::OK);
        let recorded = body.0["not_before"]
            .as_str()
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .map(|value| value.with_timezone(&Utc))
            .expect("send response should include not_before");
        assert_eq!(
            resolve_wait_not_before("not-before-session", None),
            Some(recorded)
        );

        let explicit = recorded + chrono::Duration::seconds(5);
        assert_eq!(
            resolve_wait_not_before("not-before-session", Some(explicit)),
            Some(explicit),
            "caller-supplied not_before must override the remembered send boundary"
        );
    }

    /// F1 mutation guard: `/tui/send` must hold the per-pane composer mutation
    /// lock across its paste + Enter, so it cannot interleave key sends with a
    /// busy-pane auto `/compact`. While a simulated `/compact` holds the composer
    /// lock for the session, the handler must NOT reach its paste stage; it
    /// proceeds only after the lock releases. Reverting the composer-lock wrapping
    /// in `handle_send_with_backend` lets the paste run immediately even while the
    /// lock is held, failing the `recv_timeout(..).is_err()` assertion.
    #[cfg(unix)]
    #[test]
    fn tui_send_holds_composer_lock_across_paste_and_enter() {
        use crate::test_support::wait::{WAIT_CAP, recv_within};
        use std::sync::mpsc;
        use std::time::Duration;

        // A Claude-named session resolves its provider from the name: no tmux probe before the paste
        // stretches past the 50ms window and hides a send that skips the lock.
        let session = crate::services::provider::ProviderKind::Claude
            .build_tmux_session_name(&format!("lock-{}", uuid::Uuid::new_v4().simple()));
        let (holding_tx, holding_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (paste_tx, paste_rx) = mpsc::channel();

        // Simulate `/compact` steering holding the composer lock for this session.
        let lock_session = session.clone();
        std::thread::spawn(move || {
            crate::services::claude_tui::composer_lock::with_composer_mutation_lock(
                &lock_session,
                || {
                    holding_tx.send(()).expect("signal compact holding lock");
                    release_rx.recv().expect("await release");
                },
            );
        });
        // Positive waits return on the event; the long cap only absorbs CI scheduling stalls.
        recv_within(&holding_rx, WAIT_CAP);

        // Fire `/tui/send` on another thread; it must block on the composer lock.
        let handler_session = session.clone();
        std::thread::spawn(move || {
            let req = SendRequest {
                session_name: handler_session,
                text: "hello".to_string(),
                submit: true,
            };
            let guard = host_input::SpyGuard::install(host_input::SpyState {
                on_send: Some(Box::new(move |call| {
                    if call.starts_with("paste:") {
                        paste_tx.send(()).expect("signal paste reached");
                    }
                })),
                ..empty_pane()
            });
            let _ = handle_send_with_backend(req);
            drop(guard);
        });

        assert!(
            paste_rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "/tui/send paste must wait behind the /compact composer lock"
        );
        release_tx.send(()).expect("release compact");
        recv_within(&paste_rx, WAIT_CAP);
    }

    /// P3 #4616 regression: the async `handle_send` must offload its blocking
    /// composer-lock wait (`handle_send_with_backend` holds a `std::sync::Mutex`
    /// across the tmux paste + Enter) onto a blocking thread via `spawn_blocking`,
    /// so it never blocks a tokio runtime worker. On a current-thread runtime, a
    /// concurrently-spawned canary task must still make progress WHILE the handler
    /// is parked on a composer lock held elsewhere.
    ///
    /// Guard removal: reverting `handle_send` to call `handle_send_with_backend`
    /// directly (no `spawn_blocking`) blocks the single runtime worker on the std
    /// Mutex for the whole composer hold, so the canary cannot be polled until the
    /// lock releases — the observer samples `false` and this test fails. The
    /// composer hold is time-bounded on an independent std thread, so the pre-fix
    /// behaviour fails cleanly rather than hanging.
    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn handle_send_offloads_blocking_composer_wait_off_the_runtime_worker() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;
        use std::time::Duration;

        const HOLD_MS: u64 = 200;

        let session = format!("adk-tui-send-p3-{}", uuid::Uuid::new_v4());

        // A busy-pane `/compact` holds the composer lock for `HOLD_MS`, released on
        // an independent std timer so the pre-fix path fails cleanly (never hangs).
        let (holding_tx, holding_rx) = mpsc::channel();
        let lock_session = session.clone();
        std::thread::spawn(move || {
            crate::services::claude_tui::composer_lock::with_composer_mutation_lock(
                &lock_session,
                || {
                    holding_tx
                        .send(())
                        .expect("signal compact holding composer");
                    std::thread::sleep(Duration::from_millis(HOLD_MS));
                },
            );
        });
        holding_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("compact must acquire the composer lock first");

        // Canary task: flips the flag the moment the runtime worker polls it.
        let canary = std::sync::Arc::new(AtomicBool::new(false));
        let canary_task = std::sync::Arc::clone(&canary);
        tokio::spawn(async move {
            canary_task.store(true, Ordering::SeqCst);
        });

        // Observer runs OFF the runtime: it samples the canary mid-hold-window, so
        // it can witness worker starvation the starved runtime could not report.
        let observer_canary = std::sync::Arc::clone(&canary);
        let (observed_tx, observed_rx) = mpsc::channel();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(HOLD_MS / 2));
            observed_tx
                .send(observer_canary.load(Ordering::SeqCst))
                .expect("report mid-window canary sample");
        });

        // Drive the async handler; awaiting it must free the worker (fix) so the
        // runtime can poll the canary while the blocking paste waits off-worker.
        let req = SendRequest {
            session_name: session.clone(),
            text: "hello".to_string(),
            submit: true,
        };
        let (status, body) = handle_send(State(simulated_send), Json(req)).await;

        let observed_mid_window = observed_rx
            .recv()
            .expect("observer must report the mid-window canary sample");
        assert!(
            observed_mid_window,
            "the current-thread runtime worker must stay free to poll other tasks while /tui/send is parked on the composer lock"
        );
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.0["ok"], true);
    }

    fn make_event(provider: &str, sid: &str, kind: HookEventKind, payload: Value) -> HookEvent {
        HookEvent {
            provider: provider.to_string(),
            session_id: sid.to_string(),
            kind,
            received_at: Utc::now(),
            payload,
            ..Default::default()
        }
    }

    fn replay_lower_bound() -> Option<DateTime<Utc>> {
        Some(Utc::now() - chrono::Duration::seconds(1))
    }

    #[test]
    fn http_fanout_preserves_alias_only_live_and_registry_waits() {
        use crate::services::claude_tui::hook_registry::{RegistryKey, global};
        use crate::services::claude_tui::hook_server::{
            HookServerState, hook_receiver_router_with_state,
        };
        use axum::body::Body;
        use axum::http::{Method, Request};
        use tower::ServiceExt;
        let _env = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let root = tempfile::tempdir().unwrap();
        let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &root.path().join("absent.yaml"),
        );
        let _dedupe = crate::services::tui_prompt_dedupe::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        #[tokio::main(flavor = "current_thread")]
        async fn run() {
            let (command, alias) = ("echo-wait-command", "echo-wait-alias");
            for sid in [command, alias] {
                crate::services::tui_prompt_dedupe::register_provider_session(
                    "claude",
                    sid,
                    "echo-wait-pane",
                );
            }
            let state = HookServerState::new();
            let mut live = state.subscribe();
            let key = RegistryKey::new("claude", Some(alias), None).unwrap();
            let _ = global().claim_once(key.clone());
            for kind in ["Stop", "SubagentStop", "Notification"] {
                let payload = json!({"session_id": alias, "text": "ready-alias-token"});
                let response = hook_receiver_router_with_state(state.clone())
                    .oneshot(
                        Request::builder()
                            .method(Method::POST)
                            .uri(format!("/hooks/claude/{kind}?session_id={command}"))
                            .header("content-type", "application/json")
                            .body(Body::from(payload.to_string()))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert!(response.status().is_success());
                let primary = tokio::time::timeout(Duration::from_secs(5), live.recv())
                    .await
                    .expect("primary fanout missing")
                    .unwrap();
                let event = tokio::time::timeout(Duration::from_secs(5), live.recv())
                    .await
                    .expect("alias fanout missing")
                    .unwrap();
                assert_eq!(event.session_id, alias);
                assert_eq!(event.payload, primary.payload);
                assert_eq!(event.received_at, primary.received_at);
                assert!(json!(event).get("fanout").is_none());
                let mode = match kind {
                    "Notification" => "token",
                    _ => "stop",
                };
                assert!(event_matches(
                    &event,
                    Some("claude"),
                    Some(alias),
                    mode,
                    Some("ready-alias-token"),
                    Some(event.received_at)
                ));
                assert!(!event_matches(
                    &event,
                    Some("claude"),
                    Some(alias),
                    mode,
                    Some(command),
                    Some(event.received_at + chrono::Duration::milliseconds(1))
                ));
                assert!(!event_matches(
                    &event,
                    Some("claude"),
                    Some(alias),
                    "token",
                    Some(command),
                    Some(event.received_at)
                ));
                let replay = global()
                    .claim_matching_once(key.clone(), |candidate| {
                        event_matches_registry_replay(
                            candidate,
                            Some("claude"),
                            Some(alias),
                            mode,
                            Some("ready-alias-token"),
                            Some(event.received_at),
                        )
                    })
                    .expect("alias-only registry waiter");
                assert_eq!(replay.payload, event.payload);
                assert_eq!(replay.received_at, event.received_at);
            }
        }
        run();
    }

    // -------- #tui-hook-ttl-buffer: turn-boundary lower bound (`not_before`) ----

    /// A Stop that arrived BEFORE the caller's turn began (`received_at <
    /// not_before`) must NOT satisfy the wait — this is the turn-boundary gate
    /// that stops a previous turn's still-buffered, un-claimed, within-TTL Stop
    /// from waking a brand-new `/tui/wait`. The same predicate gates both the
    /// registry-replay claim and the live broadcast loop, so closing it here
    /// closes the stale-Stop replay race deferred from the earlier fix pass.
    #[test]
    fn stale_stop_before_turn_start_is_rejected_by_not_before() {
        let turn_start = Utc::now();
        // Stop from the *previous* turn: stamped one second before the boundary.
        let mut stale = make_event("claude", "abc", HookEventKind::Stop, json!({}));
        stale.received_at = turn_start - chrono::Duration::seconds(1);

        // Without a lower bound the stale Stop matches (legacy behaviour).
        assert!(event_matches(&stale, None, None, "stop", None, None));
        // With the turn boundary it is rejected: it predates this turn.
        assert!(!event_matches(
            &stale,
            None,
            None,
            "stop",
            None,
            Some(turn_start),
        ));
    }

    // -------- #tui-hook-ttl-buffer: registry-backed early-Stop claim --------

    /// Do-not-discard-unmatched-events: a `until=token` wait whose token does not
    /// match the buffered events must NOT drain/discard them — a subsequent Stop
    /// wait for the same session must still be able to replay the buffered Stop.
    #[test]
    fn try_claim_registry_match_does_not_discard_unmatched_events() {
        use crate::services::claude_tui::hook_registry::{RegistryKey, global};
        let provider = "claude";
        for (session, records, miss, until, token) in [
            (
                "wait-no-discard",
                vec![(HookEventKind::Stop, json!({}))],
                "absent-token",
                "stop",
                None,
            ),
            (
                "wait-token-prompt-submit",
                vec![
                    (
                        HookEventKind::UserPromptSubmit,
                        json!({"prompt": "marker-from-user-prompt"}),
                    ),
                    (
                        HookEventKind::Notification,
                        json!({"text": "marker-from-assistant"}),
                    ),
                ],
                "marker-from-user-prompt",
                "token",
                Some("marker-from-assistant"),
            ),
        ] {
            let key = RegistryKey::new(provider, Some(session), None).unwrap();
            drop(global().claim_once(key.clone()));
            for (kind, body) in records {
                global().deliver(key.clone(), make_event(provider, session, kind, body));
            }
            let claim = |until, token, from| {
                try_claim_registry_match(Some(provider), Some(session), until, token, from)
            };
            if until == "stop" {
                assert!(
                    claim("stop", None, None).is_none(),
                    "a wait needs a turn lower bound before replaying a Stop"
                );
            }
            assert!(
                claim("token", Some(miss), replay_lower_bound()).is_none(),
                "{session}"
            );
            assert!(
                claim(until, token, replay_lower_bound()).is_some(),
                "{session}"
            );
        }
    }
}
