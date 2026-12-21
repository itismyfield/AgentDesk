use std::time::Duration;

use axum::{Json, Router, routing::post};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::services::claude_tui::hook_server::{HookEvent, HookEventKind, subscribe_hook_events};

/// Hard ceiling on `claude_tui_wait` timeout so a misbehaving caller cannot
/// pin a dcserver task indefinitely.
const MAX_WAIT_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Default timeout if the caller omits one.
const DEFAULT_WAIT_TIMEOUT: Duration = Duration::from_secs(120);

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

pub fn router() -> Router {
    Router::new().route("/tui/wait", post(handle_wait))
}

fn error_json(message: &str) -> Value {
    json!({ "ok": false, "error": message })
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

    let wait_not_before = req.not_before;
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

#[cfg(test)]
mod tests {
    use super::*;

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
