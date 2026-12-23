//! A generation-bound compact waits for current terminal evidence and never replays a mutation.
pub(super) mod completion;
use super::{evidence, source::Source};
use crate::services::claude_tui::{composer_lock, host_input, input};
use host_input::CompactPane;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Pending,
    Submitted,
    Completed,
    Ambiguous,
    Obsolete,
}

pub(crate) struct Pending {
    source: Source,
    target: CompactPane,
    file: Option<(u64, u64)>,
    start: Option<chrono::DateTime<chrono::Utc>>,
    finished: bool,
    submitted: Option<super::Reservation>,
}
impl Pending {
    pub(crate) fn capture(session: &str, target: CompactPane) -> Option<Self> {
        let source = Source::current(session, None)?;
        if source.nonce.as_deref() != Some(target.0.execution_nonce()) {
            return None;
        }
        let file = evidence::Stamp::read(&source.path).map(|stamp| stamp.file);
        let start = source.nonce.as_ref().and_then(|nonce| {
            super::ledger()
                .starts
                .get(&(source.session.clone(), nonce.clone()))
                .map(|(at, _)| *at)
        });
        Some(Self {
            source,
            target,
            file,
            start,
            finished: false,
            submitted: None,
        })
    }

    pub(crate) fn completing(&self) -> bool {
        self.submitted.is_some()
    }

    pub(crate) fn poll(
        &mut self,
        _permit: composer_lock::ComposerPermit<'_>,
        complete: impl FnOnce(&mut dyn FnMut() -> bool) -> bool,
    ) -> Outcome {
        let session = &self.source.session;
        if self.finished && self.submitted.is_none() {
            return Outcome::Obsolete;
        }
        if super::source::nonce(session).is_some_and(|nonce| nonce != self.source.nonce)
            || Source::current(session, None).is_some_and(|source| source != self.source)
        {
            return Outcome::Obsolete;
        }
        let start = self.source.nonce.as_ref().and_then(|nonce| {
            super::ledger()
                .starts
                .get(&(session.clone(), nonce.clone()))
                .map(|(at, _)| *at)
        });
        if start != self.start {
            return Outcome::Obsolete;
        }
        let stamp = evidence::Stamp::read(&self.source.path);
        if self.file.is_some()
            && stamp
                .as_ref()
                .is_some_and(|stamp| Some(stamp.file) != self.file)
        {
            return Outcome::Obsolete;
        }
        if self.file.is_none() {
            self.file = stamp.map(|stamp| stamp.file);
        }
        if let Some(reservation) = &self.submitted {
            let Some(floor) = &reservation.stamp else {
                return Outcome::Obsolete;
            };
            let Some(result) =
                completion::read(&self.source.path, floor, &self.source.native, false)
            else {
                return Outcome::Pending;
            };
            if Source::current(session, None).as_ref() != Some(&self.source) {
                return Outcome::Obsolete;
            }
            if !complete(&mut || reservation.finish_compact(floor, self.start)) {
                return Outcome::Obsolete;
            }
            tracing::info!(tmux_session_name = %session, success = result,
                "Claude local compact control finished");
            self.submitted = None;
            return Outcome::Completed;
        }
        let proof = super::observe(session, Some(&self.source.path)).filter(|proof| {
            !proof.resumed
                && evidence::read(&self.source.path).is_some_and(|tail| {
                    Some(tail.stamp) == proof.stamp && tail.terminal > 0 && !tail.empty
                })
        });
        let controls_clear = || {
            self.target
                .0
                .capture_checked(-80)
                .ok()
                .is_some_and(|capture| !super::idle::focus_modal(&capture))
        };
        let editable =
            self.target
                .0
                .capture_checked(-80)
                .ok()
                .is_some_and(|capture| {
                    !super::idle::focus_modal(&capture)
                        && input::final_prompt_ready(
                            &input::prompt_readiness_snapshot_from_capture(Some(&capture), true),
                        )
                });
        if !editable {
            return Outcome::Pending;
        }
        let reservation = proof.and_then(super::reserve);
        if reservation
            .as_ref()
            .is_none_or(|reservation| !reservation.current())
        {
            if let Some(reservation) = reservation {
                reservation.not_sent();
            }
            return Outcome::Pending;
        }
        let host = host_input::InputTarget::Herdr(self.target.0.clone());
        let current = || {
            reservation
                .as_ref()
                .is_some_and(|reserved| reserved.current())
        };
        let gate = host_input::CurrentPane {
            pane: &self.target.0,
            current: &current,
        };
        match host_input::run_plan(
            &host,
            &gate,
            &[input::TuiInputAction::Literal("/compact".into())],
            None,
        ) {
            host_input::InputRun::Applied => {}
            host_input::InputRun::Refused(_) => {
                if let Some(reservation) = reservation {
                    reservation.not_sent();
                }
                return Outcome::Pending;
            }
            _ => {
                self.finished = true;
                return Outcome::Ambiguous;
            }
        }
        self.finished = true;
        std::thread::sleep(Duration::from_millis(120));
        if !controls_clear()
            || reservation
                .as_ref()
                .is_none_or(|reservation| !reservation.current())
        {
            return Outcome::Ambiguous;
        }
        if host_input::run_plan(&host, &gate, &[input::TuiInputAction::Enter], None)
            != host_input::InputRun::Applied
        {
            return Outcome::Ambiguous;
        }
        if let Some(reservation) = reservation {
            self.submitted = Some(reservation.compact_submitted());
        }
        Outcome::Submitted
    }
}

pub(crate) fn spawn(
    session: &str,
    target: CompactPane,
    poll: impl Fn(&mut Pending) -> Option<Outcome> + Send + Sync + 'static,
) -> bool {
    let Some(mut pending) = Pending::capture(session, target) else {
        return false;
    };
    let poll = Arc::new(poll);
    tokio::spawn(async move {
        loop {
            let callback = Arc::clone(&poll);
            let Ok((returned, outcome)) = tokio::task::spawn_blocking(move || {
                let outcome = callback(&mut pending);
                (pending, outcome)
            })
            .await
            else {
                return;
            };
            pending = returned;
            if !matches!(outcome, Some(Outcome::Pending | Outcome::Submitted)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });
    true
}

pub trait CompactTurnIdentity: Send + Sync + 'static {
    fn channel_id(&self) -> u64;
    fn tmux_session_name(&self) -> &str;
    fn pending_turn_matches(&self) -> Result<bool, String>;
    fn herdr_target(&self) -> Option<CompactPane> {
        None
    }
}
