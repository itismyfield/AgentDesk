use std::cell::RefCell;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreSubmitPersistenceRefused {
    pub reason: String,
}

impl std::fmt::Display for PreSubmitPersistenceRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "claude tui prompt held before submit: {}", self.reason)
    }
}

pub trait SubmissionFence: Send + Sync {
    fn before_first_payload(&self) -> Result<(), PreSubmitPersistenceRefused>;
    fn refusal(&self) -> Option<PreSubmitPersistenceRefused>;
}

thread_local! {
    static SCOPE: RefCell<Option<Arc<dyn SubmissionFence>>> = const { RefCell::new(None) };
}

struct ScopeReset(Option<Arc<dyn SubmissionFence>>);

impl Drop for ScopeReset {
    fn drop(&mut self) {
        let previous = self.0.take();
        SCOPE.with(|slot| *slot.borrow_mut() = previous);
    }
}

pub fn with_scope<R>(fence: Option<Arc<dyn SubmissionFence>>, run: impl FnOnce() -> R) -> R {
    let previous = SCOPE.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), fence));
    let _reset = ScopeReset(previous);
    run()
}

fn current() -> Option<Arc<dyn SubmissionFence>> {
    SCOPE.with(|slot| slot.borrow().clone())
}

pub fn before_first_payload() -> Result<(), String> {
    match current() {
        Some(fence) => fence
            .before_first_payload()
            .map_err(|refused| refused.to_string()),
        None => Ok(()),
    }
}
