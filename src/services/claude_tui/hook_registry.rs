use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::services::claude_tui::hook_server::{HookEvent, HookEventKind};

/// Compiled-in fallback TTL for buffered hooks when the runtime override is
/// unset. Matches the PRD default (`tui_hook_buffer_ttl_secs=30`).
pub const DEFAULT_HOOK_BUFFER_TTL: Duration = Duration::from_secs(30);

/// Compiled-in fallback diagnostic delay for unclaimed Stop handling when the
/// runtime override is unset. Matches the PRD default
/// (`tui_unclaimed_stop_delay_ms=2000`).
pub const DEFAULT_UNCLAIMED_STOP_DELAY: Duration = Duration::from_millis(2000);

pub const MAX_BUFFERED_EVENTS_PER_KEY: usize = 64;
pub const MAX_BUFFERED_BYTES_PER_KEY: usize = 1024 * 1024;

/// Composite registry key. Provider is always part of the key so the same id
/// (a shared tmux session name) under two providers never cross-leaks. The
/// `session_key` is the provider session id when known, else the tmux session
/// name. Channel id alone is intentionally NOT representable here — callers map
/// channel -> tmux session before keying.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RegistryKey {
    pub provider: String,
    pub session_key: String,
}

impl RegistryKey {
    /// Build a key from a provider plus the preferred provider session id and
    /// an optional tmux session fallback. Returns `None` when neither a
    /// provider session id nor a tmux session name is available (channel alone
    /// is never a valid key — REQ-001).
    pub fn new(
        provider: &str,
        provider_session_id: Option<&str>,
        tmux_session_name: Option<&str>,
    ) -> Option<Self> {
        let provider = provider.trim().to_ascii_lowercase();
        if provider.is_empty() {
            return None;
        }
        let session_key = provider_session_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or_else(|| tmux_session_name.map(str::trim).filter(|v| !v.is_empty()))?
            .to_string();
        Some(Self {
            provider,
            session_key,
        })
    }
}

#[derive(Clone, Debug)]
struct BufferedEvent {
    buffered_at: Instant,
    bytes: usize,
}

/// The newest unclaimed qualifying Stop retained for diagnostics (REQ-004).
#[derive(Clone, Debug)]
struct UnclaimedStop {
    kind: HookEventKind,
    armed_at: Instant,
    /// `false` for an empty Stop / one missing `last_assistant_message`: still
    /// counted, but flagged so P1 can refuse to sync on it.
    qualifying: bool,
}

#[derive(Default)]
struct KeyState {
    buffer: Vec<BufferedEvent>,
    /// Newest unclaimed Stop retained for diagnostics, if any.
    unclaimed_stop: Option<UnclaimedStop>,
    buffered_bytes: usize,
    // ---- monotonically-increasing diagnostic counters (additive) ----
    buffered_total: u64,
    expired_total: u64,
    unclaimed_stop_total: u64,
    empty_stop_total: u64,
}

/// Outcome of delivering a single event into the registry. Returned so the
/// caller (and tests) can assert what happened without reaching into private
/// state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliverOutcome {
    Buffered,
    UnclaimedStopArmed,
}

/// Serializable, additive per-key diagnostic for a retained unclaimed Stop.
/// Surfaced on the per-session `/diag` payload so operators can tell whether a
/// terminal Stop landed with no consumer claiming the key (the early-Stop race
/// this registry exists to make observable). Diagnostic-only in P0 — nothing
/// finalizes or syncs on it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UnclaimedStopDiagnostic {
    /// Hook kind of the retained unclaimed Stop (`stop` / `subagent_stop`).
    pub kind: String,
    /// `true` when the Stop carried a non-empty `last_assistant_message`.
    /// `false` for an empty Stop that is counted but must not drive a sync.
    pub qualifying: bool,
    /// `true` once the configured `tui_unclaimed_stop_delay_ms` has elapsed with
    /// the Stop still unclaimed.
    pub delay_elapsed: bool,
}

/// Serializable, additive observability snapshot of the registry. Exposed for
/// `/diag`-style telemetry; every field is additive (new), so existing API
/// consumers are unaffected.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct HookRegistrySnapshot {
    /// Number of distinct live keys currently tracked.
    pub keys_tracked: usize,
    /// Sum of currently-buffered (unconsumed, unexpired) events across keys.
    pub buffered_event_count: usize,
    /// Cumulative events ever buffered.
    pub buffered_total: u64,
    pub expired_total: u64,
    /// Cumulative unclaimed Stop events observed (qualifying + non-qualifying).
    pub unclaimed_stop_total: u64,
    /// Cumulative empty / non-qualifying Stop events observed.
    pub empty_stop_total: u64,
    /// Keys that currently hold a retained unclaimed Stop for diagnostics.
    pub keys_with_unclaimed_stop: usize,
}

/// The registry itself. Cheap to construct; the process uses one global
/// instance via [`global`], but tests construct isolated instances.
pub struct HookRegistry {
    keys: Mutex<HashMap<RegistryKey, KeyState>>,
    ttl: Duration,
    unclaimed_stop_delay: Duration,
    evicted_buffered_total: AtomicU64,
    evicted_expired_total: AtomicU64,
    evicted_unclaimed_stop_total: AtomicU64,
    evicted_empty_stop_total: AtomicU64,
}

impl HookRegistry {
    pub fn new(ttl: Duration, unclaimed_stop_delay: Duration) -> Self {
        Self {
            keys: Mutex::new(HashMap::new()),
            ttl,
            unclaimed_stop_delay,
            evicted_buffered_total: AtomicU64::new(0),
            evicted_expired_total: AtomicU64::new(0),
            evicted_unclaimed_stop_total: AtomicU64::new(0),
            evicted_empty_stop_total: AtomicU64::new(0),
        }
    }

    fn absorb_evicted_counters(&self, state: &KeyState) {
        self.evicted_buffered_total
            .fetch_add(state.buffered_total, Ordering::Relaxed);
        self.evicted_expired_total
            .fetch_add(state.expired_total, Ordering::Relaxed);
        self.evicted_unclaimed_stop_total
            .fetch_add(state.unclaimed_stop_total, Ordering::Relaxed);
        self.evicted_empty_stop_total
            .fetch_add(state.empty_stop_total, Ordering::Relaxed);
    }

    fn state_is_droppable(state: &KeyState) -> bool {
        state.buffer.is_empty() && state.unclaimed_stop.is_none()
    }

    fn sweep_and_evict_empty_keys(&self, keys: &mut HashMap<RegistryKey, KeyState>, now: Instant) {
        keys.retain(|_, state| {
            Self::sweep_state(state, self.ttl, now);
            if Self::state_is_droppable(state) {
                self.absorb_evicted_counters(state);
                return false;
            }
            true
        });
    }

    pub fn deliver(&self, key: RegistryKey, event: HookEvent) -> DeliverOutcome {
        let now = Instant::now();
        let mut keys = self.lock();
        self.sweep_and_evict_empty_keys(&mut keys, now);
        let state = keys.entry(key).or_default();

        let is_stop = matches!(
            event.kind,
            HookEventKind::Stop | HookEventKind::StopFailure | HookEventKind::SubagentStop
        );

        if is_stop {
            let qualifying = stop_is_qualifying(&event);
            state.unclaimed_stop_total += 1;
            if !qualifying {
                state.empty_stop_total += 1;
            }
            state.unclaimed_stop = Some(UnclaimedStop {
                kind: event.kind.clone(),
                armed_at: now,
                qualifying,
            });
        }

        let event_bytes = buffered_event_bytes(&event);
        if event_bytes <= MAX_BUFFERED_BYTES_PER_KEY {
            while state.buffer.len() + 1 > MAX_BUFFERED_EVENTS_PER_KEY
                || state.buffered_bytes + event_bytes > MAX_BUFFERED_BYTES_PER_KEY
            {
                if state.buffer.is_empty() {
                    break;
                }
                let removed = state.buffer.remove(0);
                state.buffered_bytes = state.buffered_bytes.saturating_sub(removed.bytes);
                state.expired_total += 1;
            }
            state.buffered_bytes += event_bytes;
            state.buffer.push(BufferedEvent {
                buffered_at: now,
                bytes: event_bytes,
            });
        } else {
            state.expired_total += 1;
        }
        state.buffered_total += 1;
        if is_stop {
            DeliverOutcome::UnclaimedStopArmed
        } else {
            DeliverOutcome::Buffered
        }
    }

    pub fn unclaimed_stop_diagnostic(&self, key: &RegistryKey) -> Option<UnclaimedStopDiagnostic> {
        let now = Instant::now();
        let mut keys = self.lock();
        let diagnostic = {
            let state = keys.get_mut(key)?;
            Self::sweep_state(state, self.ttl, now);
            state
                .unclaimed_stop
                .as_ref()
                .map(|stop| UnclaimedStopDiagnostic {
                    kind: stop.kind.as_str().to_string(),
                    qualifying: stop.qualifying,
                    delay_elapsed: now.duration_since(stop.armed_at) >= self.unclaimed_stop_delay,
                })
        };
        if diagnostic.is_none()
            && keys.get(key).is_some_and(Self::state_is_droppable)
            && let Some(removed) = keys.remove(key)
        {
            self.absorb_evicted_counters(&removed);
        }
        diagnostic
    }

    /// Number of currently-buffered (unconsumed, unexpired) events for `key`,
    /// after sweeping expired entries. Test-only contract pin (production reads
    /// the aggregate via `snapshot`).
    #[cfg(any(test, feature = "test-support"))]
    pub fn buffered_len(&self, key: &RegistryKey) -> usize {
        let now = Instant::now();
        let mut keys = self.lock();
        match keys.get_mut(key) {
            Some(state) => {
                Self::sweep_state(state, self.ttl, now);
                state.buffer.len()
            }
            None => 0,
        }
    }

    #[cfg(test)]
    pub fn buffered_bytes(&self, key: &RegistryKey) -> usize {
        let now = Instant::now();
        let mut keys = self.lock();
        match keys.get_mut(key) {
            Some(state) => {
                Self::sweep_state(state, self.ttl, now);
                state.buffered_bytes
            }
            None => 0,
        }
    }

    pub fn snapshot(&self) -> HookRegistrySnapshot {
        let now = Instant::now();
        let mut keys = self.lock();
        let mut snap = HookRegistrySnapshot::default();
        keys.retain(|_, state| {
            Self::sweep_state(state, self.ttl, now);
            if Self::state_is_droppable(state) {
                self.absorb_evicted_counters(state);
                return false;
            }
            snap.buffered_event_count += state.buffer.len();
            if state.unclaimed_stop.is_some() {
                snap.keys_with_unclaimed_stop += 1;
            }
            snap.buffered_total += state.buffered_total;
            snap.expired_total += state.expired_total;
            snap.unclaimed_stop_total += state.unclaimed_stop_total;
            snap.empty_stop_total += state.empty_stop_total;
            true
        });
        snap.keys_tracked = keys.len();
        snap.buffered_total += self.evicted_buffered_total.load(Ordering::Relaxed);
        snap.expired_total += self.evicted_expired_total.load(Ordering::Relaxed);
        snap.unclaimed_stop_total += self.evicted_unclaimed_stop_total.load(Ordering::Relaxed);
        snap.empty_stop_total += self.evicted_empty_stop_total.load(Ordering::Relaxed);
        snap
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<RegistryKey, KeyState>> {
        self.keys.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Drop expired entries from a key's buffer and clear an expired unclaimed
    /// Stop. Counts expirations into the diagnostic counter. Pure on `state`.
    fn sweep_state(state: &mut KeyState, ttl: Duration, now: Instant) {
        let mut expired = 0usize;
        let mut expired_bytes = 0usize;
        state.buffer.retain(|buffered| {
            let keep = now.duration_since(buffered.buffered_at) < ttl;
            if !keep {
                expired += 1;
                expired_bytes += buffered.bytes;
            }
            keep
        });
        state.buffered_bytes = state.buffered_bytes.saturating_sub(expired_bytes);
        state.expired_total += expired as u64;

        if let Some(stop) = state.unclaimed_stop.as_ref() {
            if now.duration_since(stop.armed_at) >= ttl {
                state.unclaimed_stop = None;
            }
        }
    }
}

/// Whether a Stop event "qualifies" for diagnostic retention: it must carry a
/// non-empty `last_assistant_message`. An empty Stop body (the common case for
/// the Claude TUI) or a missing `last_assistant_message` is still *counted* but
/// flagged non-qualifying so P0 never syncs / finalizes on it (REQ-004).
fn stop_is_qualifying(event: &HookEvent) -> bool {
    let Some(message) = event
        .payload
        .get("last_assistant_message")
        .or_else(|| event.payload.get("lastAssistantMessage"))
    else {
        return false;
    };
    message
        .as_str()
        .map(|text| !text.trim().is_empty())
        .unwrap_or(false)
}

fn buffered_event_bytes(event: &HookEvent) -> usize {
    event.provider.len()
        + event.session_id.len()
        + event
            .fanout
            .as_ref()
            .map_or(0, |fanout| fanout.origin_session_id.len())
        + event.kind.as_str().len()
        + event.payload.to_string().len()
}

/// Process-global registry, lazily built from the live config TTL / delay
/// overrides at first access. Subsequent calls reuse the same instance — the
/// TTL is captured at construction; a hot-reload of the TTL takes effect for
/// the next process (a restart) OR can be observed by reading the live config
/// in the caller before invoking diagnostic helpers.
static GLOBAL: LazyLock<HookRegistry> = LazyLock::new(|| {
    let (ttl, delay) = current_registry_durations();
    HookRegistry::new(ttl, delay)
});

/// Read the TTL / unclaimed-Stop-delay overrides from the runtime config,
/// falling back to the compiled defaults. A configured `0` is treated as unset
/// to avoid an immediate-expiry footgun. Clamped so a bad value cannot overflow
/// `Instant + Duration`.
///
/// NOTE: although this reads from the live config, it is called exactly once —
/// when `GLOBAL` is first initialised — so the resulting durations are frozen on
/// the immutable `HookRegistry` for the life of the process. Editing
/// `tui_hook_buffer_ttl_secs` / `tui_unclaimed_stop_delay_ms` therefore requires
/// a restart.
pub fn current_registry_durations() -> (Duration, Duration) {
    let cfg = crate::config_live_reload::current();
    let ttl = cfg
        .as_ref()
        .and_then(|c| c.runtime.tui_hook_buffer_ttl_secs)
        .filter(|secs| *secs > 0)
        .map(|secs| Duration::from_secs(secs.min(86_400)))
        .unwrap_or(DEFAULT_HOOK_BUFFER_TTL);
    let delay = cfg
        .as_ref()
        .and_then(|c| c.runtime.tui_unclaimed_stop_delay_ms)
        .filter(|ms| *ms > 0)
        .map(|ms| Duration::from_millis(ms.min(600_000)))
        .unwrap_or(DEFAULT_UNCLAIMED_STOP_DELAY);
    (ttl, delay)
}

/// The process-global registry instance.
pub fn global() -> &'static HookRegistry {
    &GLOBAL
}

/// Convenience for `/diag`-style telemetry: a snapshot of the global registry.
pub fn global_snapshot() -> HookRegistrySnapshot {
    global().snapshot()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use serde_json::json;

    fn registry() -> HookRegistry {
        HookRegistry::new(Duration::from_secs(30), Duration::from_millis(2000))
    }

    fn event(
        provider: &str,
        sid: &str,
        kind: HookEventKind,
        payload: serde_json::Value,
    ) -> HookEvent {
        HookEvent {
            provider: provider.to_string(),
            session_id: sid.to_string(),
            kind,
            received_at: Utc::now(),
            payload,
            ..Default::default()
        }
    }

    fn key(provider: &str, sid: &str) -> RegistryKey {
        RegistryKey::new(provider, Some(sid), None).unwrap()
    }

    // -------- REQ-001: keying --------

    #[test]
    fn cross_provider_same_session_id_is_isolated() {
        let reg = registry();
        let claude_key = key("claude", "ABC");
        let codex_key = key("codex", "ABC");

        reg.deliver(
            claude_key.clone(),
            event("claude", "ABC", HookEventKind::Stop, json!({})),
        );
        reg.deliver(
            codex_key.clone(),
            event("codex", "ABC", HookEventKind::Stop, json!({})),
        );

        assert_eq!(reg.buffered_len(&claude_key), 1);
        assert_eq!(reg.buffered_len(&codex_key), 1);
    }

    // -------- REQ-001 / stale: TTL sweep --------

    #[test]
    fn expired_events_are_swept() {
        // TTL of 0 makes every buffered event immediately stale.
        let reg = HookRegistry::new(Duration::from_millis(0), Duration::from_millis(2000));
        let k = key("claude", "sid");
        reg.deliver(
            k.clone(),
            event("claude", "sid", HookEventKind::Stop, json!({})),
        );
        // With a zero TTL the buffered event is already expired on the next touch.
        assert_eq!(reg.buffered_len(&k), 0);
        let snap = reg.snapshot();
        assert!(snap.expired_total >= 1);
    }
}
