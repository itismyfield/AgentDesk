//! Captures the inflight save path's invariant severity and message in thread-local storage.
//! Test and `test-support` builds use this capture to avoid shared tracing subscriber and callsite state.

use std::cell::RefCell;

use super::ObsSeverity;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapturedInvariant {
    pub(super) invariant: &'static str,
    pub(super) severity: ObsSeverity,
    pub(super) message: &'static str,
}

thread_local! {
    static CAPTURE: RefCell<Option<Vec<CapturedInvariant>>> = const { RefCell::new(None) };
}

pub struct CaptureGuard {
    active: bool,
}

impl CaptureGuard {
    pub fn begin() -> Self {
        CAPTURE.with(|slot| {
            let previous = slot.borrow_mut().replace(Vec::new());
            assert!(previous.is_none(), "nested inflight invariant test capture");
        });
        Self { active: true }
    }

    pub fn finish(mut self) -> Vec<CapturedInvariant> {
        self.active = false;
        CAPTURE.with(|slot| slot.borrow_mut().take().unwrap_or_default())
    }
}

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        if self.active {
            CAPTURE.with(|slot| {
                slot.borrow_mut().take();
            });
        }
    }
}

pub(super) fn record(invariant: &'static str, severity: ObsSeverity, message: &'static str) {
    CAPTURE.with(|slot| {
        if let Some(events) = slot.borrow_mut().as_mut() {
            events.push(CapturedInvariant {
                invariant,
                severity,
                message,
            });
        }
    });
}

pub fn capture<T>(run: impl FnOnce() -> T) -> (T, Vec<CapturedInvariant>) {
    let guard = CaptureGuard::begin();
    let result = run();
    (result, guard.finish())
}
