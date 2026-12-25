use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const ROTATION_RECORD_TTL: Duration = Duration::from_secs(12 * 60 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeSessionRotation {
    pub tmux_session_name: String,
    pub old_session_id: Option<String>,
    pub new_session_id: String,
    pub selector_followed: bool,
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

static ADOPTED_SESSIONS: LazyLock<Mutex<HashMap<String, TimedAdoption>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn lock_adopted_sessions() -> std::sync::MutexGuard<'static, HashMap<String, TimedAdoption>> {
    let mut guard = ADOPTED_SESSIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    guard.retain(|_, entry| entry.recorded_at.elapsed() < ROTATION_RECORD_TTL);
    guard
}

pub fn record_claude_session_rotation(rotation: ClaudeSessionRotation) {
    record_hook_adopted_claude_session_id(&rotation.tmux_session_name, &rotation.new_session_id);
    let mut rotations = lock_rotations();
    match rotations.get_mut(&rotation.tmux_session_name) {
        Some(existing) => {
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

pub fn mark_claude_rotation_selector_followed(tmux_session_name: &str, new_session_id: &str) {
    if let Some(entry) = lock_rotations().get_mut(tmux_session_name.trim())
        && entry.rotation.new_session_id == new_session_id
    {
        entry.rotation.selector_followed = true;
    }
}

pub(crate) fn claude_rotation_blocks_adoption(tmux_session_name: &str) -> bool {
    lock_rotations()
        .get(tmux_session_name.trim())
        .is_some_and(|entry| !entry.rotation.selector_followed)
}

pub fn claude_session_rotation_for_tmux(tmux_session_name: &str) -> Option<ClaudeSessionRotation> {
    lock_rotations()
        .get(tmux_session_name.trim())
        .map(|entry| entry.rotation.clone())
}

pub fn pending_claude_session_rotations() -> Vec<ClaudeSessionRotation> {
    lock_rotations()
        .values()
        .map(|entry| entry.rotation.clone())
        .collect()
}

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

pub fn hook_adopted_claude_session_id(tmux_session_name: &str) -> Option<String> {
    lock_adopted_sessions()
        .get(tmux_session_name.trim())
        .map(|entry| entry.session_id.clone())
}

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

#[cfg(any(test, feature = "test-support"))]
static ROTATION_TEST_SERIAL: Mutex<()> = Mutex::new(());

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
