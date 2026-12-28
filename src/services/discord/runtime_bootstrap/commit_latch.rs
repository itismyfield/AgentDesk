use std::sync::OnceLock;

static COMMIT_LATCH: OnceLock<String> = OnceLock::new();

#[cfg(any(test, feature = "test-support"))]
pub const CHILD_ENV: &str = "AGENTDESK_RESTART_COMMIT_LATCH_CHILD";

fn with_commit_latch<R>(scope: impl FnOnce(&OnceLock<String>) -> R) -> R {
    #[cfg(any(test, feature = "test-support"))]
    if std::env::var_os(CHILD_ENV).is_none() {
        thread_local! {
            static ISOLATED: OnceLock<String> = const { OnceLock::new() };
        }
        return ISOLATED.with(scope);
    }
    scope(&COMMIT_LATCH)
}

pub fn latch_commit(nonce: &str) -> bool {
    with_commit_latch(|latch| latch.set(nonce.to_owned()).is_ok())
}

pub fn committed_nonce() -> Option<String> {
    with_commit_latch(|latch| latch.get().cloned())
}
