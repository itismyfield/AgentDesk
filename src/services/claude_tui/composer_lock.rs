//! Per-pane Claude TUI input locks.
//!
//! A session-turn lock serializes full hosted turns, while the composer lock
//! protects only the short snapshot → key mutation → confirmation interval.
//! Keeping them distinct lets an auto `/compact` steer a busy pane without
//! waiting behind a normal turn's readiness phase.

use std::collections::HashMap;
#[cfg(unix)]
use std::sync::Arc;
use std::sync::{LazyLock, Mutex, MutexGuard};

#[cfg(unix)]
static SESSION_TURN_LOCKS: LazyLock<dashmap::DashMap<String, Arc<Mutex<()>>>> =
    LazyLock::new(dashmap::DashMap::new);

#[cfg(unix)]
static COMPOSER_MUTATION_LOCKS: LazyLock<dashmap::DashMap<String, Arc<Mutex<()>>>> =
    LazyLock::new(dashmap::DashMap::new);

/// Return the turn-lifetime lock for one hosted Claude pane.
#[cfg(unix)]
pub(crate) fn session_turn_lock(tmux_session_name: &str) -> Arc<Mutex<()>> {
    SESSION_TURN_LOCKS
        .entry(tmux_session_name.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// Run one narrow composer mutation atomically with other mutations for the
/// same pane. Readiness waits deliberately stay outside this helper so a normal
/// follow-up cannot block a busy-turn `/compact` for its whole wait interval.
#[cfg(unix)]
pub fn with_composer_mutation_lock<R>(tmux_session_name: &str, f: impl FnOnce() -> R) -> R {
    let composer_lock = COMPOSER_MUTATION_LOCKS
        .entry(tmux_session_name.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone();
    let _composer_guard = composer_lock
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    f()
}

#[cfg(not(unix))]
pub fn with_composer_mutation_lock<R>(_tmux_session_name: &str, f: impl FnOnce() -> R) -> R {
    f()
}

/// Try the existing composer fence; contention or poison leaves the callback unrun.
#[cfg(unix)]
#[allow(dead_code)]
pub fn try_with_composer_mutation_lock<R>(
    tmux_session_name: &str,
    operation: impl FnOnce() -> R,
) -> Option<R> {
    let composer_lock = COMPOSER_MUTATION_LOCKS
        .try_entry(tmux_session_name.to_string())?
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone();
    let _composer_guard = composer_lock.try_lock().ok()?;
    Some(operation())
}

#[cfg(not(unix))]
#[allow(dead_code)]
pub fn try_with_composer_mutation_lock<R>(
    _tmux_session_name: &str,
    _operation: impl FnOnce() -> R,
) -> Option<R> {
    None
}

mod permit {
    /// A private, non-sendable witness exists only while the actual composer lock is held.
    pub struct ComposerPermit<'a> {
        pub(super) _local: std::marker::PhantomData<(&'a str, std::rc::Rc<()>)>,
    }
}

#[cfg(not(any(test, feature = "test-support")))]
pub(crate) use permit::ComposerPermit;
#[cfg(any(test, feature = "test-support"))]
pub use permit::ComposerPermit;

/// Passes a witness only while the same blocking composer fence is held.
pub(crate) fn with_composer_permit<R>(
    session: &str,
    operation: impl for<'a> FnOnce(ComposerPermit<'a>) -> R,
) -> R {
    with_composer_mutation_lock(session, || {
        operation(ComposerPermit {
            _local: std::marker::PhantomData,
        })
    })
}

pub(crate) fn try_with_composer_permit<R>(
    session: &str,
    operation: impl for<'a> FnOnce(ComposerPermit<'a>) -> R,
) -> Option<R> {
    try_with_composer_mutation_lock(session, || {
        operation(ComposerPermit {
            _local: std::marker::PhantomData,
        })
    })
}

/// Why a pane's composer is protected; in memory only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftGuard {
    /// Where the person's draft went is not known.
    RecoveryRequired,
    /// The person's draft is back in the composer, theirs to send or clear.
    DraftRestored,
}

/// What a capture of a protected pane shows: no stash with an empty composer, no stash with the
/// person's text, or anything else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftSighting {
    Settled,
    PersonDraft,
    Unsettled,
}

/// What automatic writers may do to a pane now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComposerAdmission {
    Any,
    /// Only a verified stash transaction, which hands the person's draft back.
    StashOnly,
    Held,
}

type DraftKey = (
    String,
    Option<crate::services::tui_input::target_epoch::PaneEpoch>,
);
type DraftGuards = HashMap<DraftKey, DraftGuard>;
static DRAFT_GUARDS: LazyLock<Mutex<DraftGuards>> = LazyLock::new(Default::default);

/// An automatic composer write refused because the pane protects a person's draft.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DraftRecoveryHold;

fn draft_guards() -> MutexGuard<'static, DraftGuards> {
    DRAFT_GUARDS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

/// Protects this pane's composer until a capture shows no stash and an empty composer.
fn draft_key(session: &str) -> DraftKey {
    (session.into(), super::owner_input::epoch())
}
pub fn guard_draft(tmux_session_name: &str, guard: DraftGuard) {
    draft_guards().insert(draft_key(tmux_session_name), guard);
}

/// Decides one automatic write under the composer lock, before any key. Only a protected pane is
/// captured: an empty composer without a stash releases it, the person's text allows a stash.
pub fn composer_admission(
    tmux_session_name: &str,
    capture: impl FnOnce() -> Option<String>,
) -> ComposerAdmission {
    let key = draft_key(tmux_session_name);
    if !super::owner_input::active()
        && draft_guards()
            .keys()
            .any(|(name, epoch)| name == tmux_session_name && epoch.is_some())
    {
        return ComposerAdmission::Held;
    }
    if super::owner_input::active()
        && draft_guards().contains_key(&(tmux_session_name.into(), None))
    {
        return ComposerAdmission::Held;
    }
    if !draft_guards().contains_key(&key) {
        return ComposerAdmission::Any;
    }
    let Some(capture) = capture() else {
        return ComposerAdmission::Any;
    };
    let sighting = super::busy_inject::draft_sighting_in_session(tmux_session_name, &capture);
    // An unrecognized footer leaves the sighting unsettled; an empty, unstashed box still ends it.
    if sighting == DraftSighting::Unsettled && super::busy_inject::empty_without_stash(&capture) {
        draft_guards().remove(&key);
        return ComposerAdmission::Any;
    }
    if sighting == DraftSighting::Unsettled
        && super::busy_inject::composer_owner_in_session(tmux_session_name, &capture)
            == super::busy_inject::ComposerOwner::Unread
    {
        return ComposerAdmission::Any;
    }
    match sighting {
        DraftSighting::Settled => {
            draft_guards().remove(&key);
            ComposerAdmission::Any
        }
        DraftSighting::PersonDraft => {
            guard_draft(tmux_session_name, DraftGuard::DraftRestored);
            ComposerAdmission::StashOnly
        }
        DraftSighting::Unsettled => ComposerAdmission::Held,
    }
}

/// Whether this pane protects a person's draft now; reads no pane.
pub fn draft_guarded(tmux_session_name: &str) -> bool {
    if super::owner_input::active() {
        draft_guards().contains_key(&draft_key(tmux_session_name))
    } else {
        draft_guards()
            .keys()
            .any(|(name, _)| name == tmux_session_name)
    }
}

/// One look, between composer mutations, for whether automatic writes may run again; a pane
/// another writer holds right now counts as still protected.
pub fn draft_released(tmux_session_name: &str) -> bool {
    let capture = || super::host_input::observe_draft(tmux_session_name);
    let admit = || composer_admission(tmux_session_name, capture) == ComposerAdmission::Any;
    try_with_composer_mutation_lock(tmux_session_name, admit).unwrap_or(false)
}

/// Admits a write that is not a stash transaction: submits, cleanups, clears and plain keys.
pub(crate) fn admit_composer_write(
    tmux_session_name: &str,
    capture: impl FnOnce() -> Option<String>,
) -> Result<(), DraftRecoveryHold> {
    match composer_admission(tmux_session_name, capture) {
        ComposerAdmission::Any => Ok(()),
        ComposerAdmission::StashOnly | ComposerAdmission::Held => Err(DraftRecoveryHold),
    }
}

#[cfg(all(test, unix))]
mod claude_tui_composer_lock_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    const LIVENESS: Duration = Duration::from_secs(10);

    #[test]
    fn try_composer_lock_rejects_held_and_poisoned_lock() {
        let session = format!("composer-try-{}", uuid::Uuid::new_v4());
        let (sent, received) = mpsc::channel();
        let result = with_composer_mutation_lock(&session, || {
            let session = session.clone();
            std::thread::spawn(move || {
                let _ = sent.send(try_with_composer_mutation_lock(&session, || 7));
            });
            received.recv_timeout(LIVENESS)
        });
        assert_eq!(result, Ok(None));
        let _ = std::panic::catch_unwind(|| {
            with_composer_mutation_lock(&session, || panic!("poison composer"));
        });
        assert_eq!(try_with_composer_mutation_lock(&session, || 7), None);
        assert_eq!(with_composer_mutation_lock(&session, || 7), 7);
    }

    /// A guarded pane whose footer reads unrecognized is released by an empty, unstashed box.
    #[test]
    fn empty_box_under_an_unread_footer_releases_the_draft_guard() {
        let session = format!("composer-footer-{}", uuid::Uuid::new_v4());
        let border = "─".repeat(52);
        let empty = format!("{border}\n❯ \n{border}\n  🤖 Opus(H) │ 7% │ update available");
        guard_draft(&session, DraftGuard::DraftRestored);
        assert_eq!(
            composer_admission(&session, || Some(empty)),
            ComposerAdmission::Any
        );
        assert!(!draft_guarded(&session));
        // Rows the layout reader does not know above the box, or a placeholder it never measured,
        // leave an empty box empty, also right after the shown text is deleted.
        for above in [
            format!("{:>50}", "● high · /effort"),
            format!("{:>44}", "● high · /effort"),
            format!("{:>50}", "✔ Update installed · Restart"),
        ] {
            let pane = |composer: &str| {
                format!(
                    "{above}\n{border}\n{composer}\n{border}\n  🤖 Opus(H) │ 7%\n  ⏵⏵ bypass permissions on"
                )
            };
            guard_draft(&session, DraftGuard::DraftRestored);
            let typed = pane("❯ typed then deleted");
            assert_eq!(
                super::super::busy_inject::composer_owner(&typed),
                super::super::busy_inject::ComposerOwner::Person
            );
            assert!(matches!(
                composer_admission(&session, || Some(typed)),
                ComposerAdmission::Held | ComposerAdmission::StashOnly
            ));
            guard_draft(&session, DraftGuard::DraftRestored);
            assert_eq!(
                composer_admission(&session, || Some(pane("❯ "))),
                ComposerAdmission::Any,
                "{above}"
            );
            assert!(!draft_guarded(&session), "{above}");
        }
        let faint = format!("{border}\n❯ \x1b[2mTry \"fix\"\x1b[22m\n{border}\n  🤖 Opus(H) │ 7%");
        guard_draft(&session, DraftGuard::DraftRestored);
        assert_eq!(
            composer_admission(&session, || Some(faint)),
            ComposerAdmission::Any
        );
        for stashed in [
            format!("› stashed\n{border}\n❯ \n{border}"),
            format!("  › stashed (ctrl+s to restore)\n{border}\n❯ \n{border}"),
            format!("{border}\n❯ \n{border}\n  › stashed (ctrl+s to restore)"),
        ] {
            guard_draft(&session, DraftGuard::DraftRestored);
            assert_eq!(
                composer_admission(&session, || Some(stashed)),
                ComposerAdmission::Held
            );
            assert!(draft_guarded(&session));
        }
    }
}
