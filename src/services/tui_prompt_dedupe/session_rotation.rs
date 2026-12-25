//! #5188: the Claude SESSION-ROTATION ledger.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

/// Records in BOTH stores are pruned after this long.
///
/// Reaching this bound is harmless — but NOT because "the ordinary launch-script
/// comparison takes over". That comparison reverting the binding to the FROZEN
/// transcript is the very bug this store exists to stop, so it cannot also be
/// the safety net. It is harmless because adoption is made DURABLE at the same
/// instant the authority is recorded: the hook guard that detects the rotation
/// (`claude_tui::hook_server`, the `command_session_id != payload_session_id`
/// branch) calls `persist_claude_continuation_session`, which rewrites the
/// on-disk launch script to name the adopted session. Long before 12h elapse the
/// launch script and the adopted binding already agree, so losing the in-memory
/// authority at that point changes nothing.
const ROTATION_RECORD_TTL: Duration = Duration::from_secs(12 * 60 * 60);

/// One observed Claude session rotation for a tmux pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeSessionRotation {
    pub tmux_session_name: String,
    /// Session id the pane was bound to before the FIRST unsettled rotation.
    pub old_session_id: Option<String>,
    /// Session id reported by the live hook payload (the newest hop).
    pub new_session_id: String,
    /// The channel's stored selector already moved to `new_session_id` while the record stays.
    pub selector_followed: bool,
    /// Every session this pane left while the record stays, oldest first; a channel selector
    /// still naming one of them follows the pane. The recorder fills it.
    pub left_session_ids: Vec<String>,
}

struct TimedRotation {
    rotation: ClaudeSessionRotation,
    recorded_at: Instant,
}

static ROTATIONS: LazyLock<Mutex<HashMap<String, TimedRotation>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn lock_rotations() -> std::sync::MutexGuard<'static, HashMap<String, TimedRotation>> {
    let mut guard = ROTATIONS.lock().unwrap_or_else(|error| error.into_inner());
    guard.retain(|_, entry| entry.recorded_at.elapsed() < ROTATION_RECORD_TTL);
    guard
}

struct TimedAdoption {
    session_id: String,
    recorded_at: Instant,
}

/// Session ids adopted from live hook payloads, keyed by tmux session name.
static ADOPTED_SESSIONS: LazyLock<Mutex<HashMap<String, TimedAdoption>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn lock_adopted_sessions() -> std::sync::MutexGuard<'static, HashMap<String, TimedAdoption>> {
    let mut guard = ADOPTED_SESSIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    guard.retain(|_, entry| entry.recorded_at.elapsed() < ROTATION_RECORD_TTL);
    guard
}

/// Record a rotation observed at binding-adoption time.
pub fn record_claude_session_rotation(rotation: ClaudeSessionRotation) {
    record_hook_adopted_claude_session_id(&rotation.tmux_session_name, &rotation.new_session_id);
    let mut rotations = lock_rotations();
    match rotations.get_mut(&rotation.tmux_session_name) {
        Some(existing) => {
            // A hop to another session leaves the previous target behind for the selector too.
            if existing.rotation.new_session_id != rotation.new_session_id {
                let left = std::mem::take(&mut existing.rotation.new_session_id);
                if !existing.rotation.left_session_ids.contains(&left) {
                    existing.rotation.left_session_ids.push(left);
                }
                existing.rotation.selector_followed = false;
            }
            existing.rotation.new_session_id = rotation.new_session_id;
            existing.recorded_at = Instant::now();
        }
        None => {
            let mut rotation = rotation;
            rotation.left_session_ids = rotation.old_session_id.iter().cloned().collect();
            rotations.insert(
                rotation.tmux_session_name.clone(),
                TimedRotation {
                    rotation,
                    recorded_at: Instant::now(),
                },
            );
        }
    }
}

/// Notes that the channel's stored selector moved to `new_session_id`; a later hop clears it.
pub fn mark_claude_rotation_selector_followed(tmux_session_name: &str, new_session_id: &str) {
    if let Some(entry) = lock_rotations().get_mut(tmux_session_name.trim())
        && entry.rotation.new_session_id == new_session_id
    {
        entry.rotation.selector_followed = true;
    }
}

/// Whether `tmux_session_name`'s rotation still holds later queued adoptions: a rotation whose
/// channel selector already followed its target keeps its history but no longer holds them.
pub(crate) fn claude_rotation_blocks_adoption(tmux_session_name: &str) -> bool {
    lock_rotations()
        .get(tmux_session_name.trim())
        .is_some_and(|entry| !entry.rotation.selector_followed)
}

/// The unsettled rotation for `tmux_session_name`, if any.
pub fn claude_session_rotation_for_tmux(tmux_session_name: &str) -> Option<ClaudeSessionRotation> {
    lock_rotations()
        .get(tmux_session_name.trim())
        .map(|entry| entry.rotation.clone())
}

/// Every unsettled rotation. Used by the per-tick Discord-side settle pass.
pub fn pending_claude_session_rotations() -> Vec<ClaudeSessionRotation> {
    lock_rotations()
        .values()
        .map(|entry| entry.rotation.clone())
        .collect()
}

/// Record the session id a live hook payload just reported for this pane.
///
/// Called on EVERY adoption-path hook, including the "already adopted" one that
/// records no rotation, so the authority signal is refreshed rather than written
/// exactly once per rotation.
pub fn record_hook_adopted_claude_session_id(tmux_session_name: &str, session_id: &str) {
    let tmux_session_name = tmux_session_name.trim();
    let session_id = session_id.trim();
    if tmux_session_name.is_empty() || session_id.is_empty() {
        return;
    }
    lock_adopted_sessions().insert(
        tmux_session_name.to_string(),
        TimedAdoption {
            session_id: session_id.to_string(),
            recorded_at: Instant::now(),
        },
    );
}

/// The session id most recently ADOPTED from a live hook payload for this pane.
///
/// This is the R1 authority signal: a launch script on disk is a LAUNCH-time
/// artifact, while this id came from the running Claude process itself, so a
/// binding carrying it must not be reverted to the launch script's stale UUID.
///
/// Read from the pane-lifetime [`ADOPTED_SESSIONS`] store, NOT from the settle
/// ledger — the settle ledger is retired within ~500ms of adoption while this
/// answer must stay true for the 5s rehydration pass and every one after it.
///
/// It needs no explicit retirement: the predicate built on it
/// (`hook_adopted_binding_supersedes_launch`) also requires that the LAUNCH
/// binding does not already carry this id, so once
/// `persist_claude_continuation_session` has rewritten the launch script the
/// signal stops applying on its own and the ordinary match-launch path wins
/// again.
pub fn hook_adopted_claude_session_id(tmux_session_name: &str) -> Option<String> {
    lock_adopted_sessions()
        .get(tmux_session_name.trim())
        .map(|entry| entry.session_id.clone())
}

/// Forget the adopted-session authority for a pane that is being torn down.
///
/// Only for genuine pane death / mirror eviction. The settle path must NEVER
/// call this — that coupling is the exact defect the two-store split removes.
#[cfg(any(test, feature = "test-support"))]
pub fn forget_hook_adopted_claude_session_id(tmux_session_name: &str) -> bool {
    lock_adopted_sessions()
        .remove(tmux_session_name.trim())
        .is_some()
}

#[cfg(any(test, feature = "test-support"))]
pub fn clear_claude_session_rotation(tmux_session_name: &str) -> bool {
    lock_rotations().remove(tmux_session_name.trim()).is_some()
}

/// Serializes every test that touches the two process-wide stores above.
///
/// Module-scoped (not buried inside `mod tests`) because the stores are read
/// from OTHER modules' tests too — notably the rehydration-gate predicates in
/// `discord::tui_prompt_relay::session_rotation_settle`, which look the adopted
/// id up exactly the way production does. Without one shared lock those tests
/// would clear each other's fixtures.
#[cfg(any(test, feature = "test-support"))]
static ROTATION_TEST_SERIAL: Mutex<()> = Mutex::new(());

/// Take the shared lock and start from empty stores.
#[cfg(any(test, feature = "test-support"))]
pub fn lock_claude_session_rotations_for_tests() -> std::sync::MutexGuard<'static, ()> {
    let guard = ROTATION_TEST_SERIAL
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    reset_claude_session_rotations_for_tests();
    guard
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn reset_claude_session_rotations_for_tests() {
    ROTATIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
    ADOPTED_SESSIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stores are process-wide statics, so these tests must not interleave —
    /// each one resets them. `cargo test` runs them on separate threads by
    /// default, and cross-module tests share this same lock.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        lock_claude_session_rotations_for_tests()
    }

    fn rotation(tmux: &str) -> ClaudeSessionRotation {
        ClaudeSessionRotation {
            tmux_session_name: tmux.to_string(),
            old_session_id: Some("old-uuid".to_string()),
            new_session_id: "new-uuid".to_string(),
            selector_followed: false,
            left_session_ids: Vec::new(),
        }
    }

    #[test]
    fn second_hop_keeps_the_first_session_and_every_session_left() {
        let _serial = serial();
        for (pane, two_hops, left, expected_id) in [
            ("pane", false, vec!["old-uuid"], "new-uuid"),
            (
                "pane-two-hops",
                true,
                vec!["old-uuid", "new-uuid"],
                "third-uuid",
            ),
        ] {
            record_claude_session_rotation(rotation(pane));
            if two_hops {
                let mut second = rotation(pane);
                second.new_session_id = expected_id.to_string();
                record_claude_session_rotation(second);
            }
            let stored = claude_session_rotation_for_tmux(pane).expect("record retained");
            assert_eq!(stored.old_session_id.as_deref(), Some("old-uuid"));
            assert_eq!(stored.new_session_id, expected_id);
            assert_eq!(stored.left_session_ids, left);
            assert_eq!(
                hook_adopted_claude_session_id(pane).as_deref(),
                Some(expected_id)
            );
            assert!(clear_claude_session_rotation(pane));
            assert!(claude_session_rotation_for_tmux(pane).is_none());
            assert_eq!(
                hook_adopted_claude_session_id(pane).as_deref(),
                Some(expected_id)
            );
        }
    }
}
