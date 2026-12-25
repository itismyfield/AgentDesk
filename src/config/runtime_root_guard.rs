use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Clone, Copy)]
pub(super) struct HomePolicy {
    pub(super) allow_config_home: bool,
    isolate_root: bool,
}

impl HomePolicy {
    pub(super) fn new(test_build: bool, test_process: bool) -> Self {
        Self {
            allow_config_home: !test_build,
            isolate_root: test_build || test_process,
        }
    }

    pub(super) fn current() -> Self {
        Self::new(
            cfg!(any(test, feature = "test-support")),
            std::env::var_os("AGENTDESK_TEST_RUNTIME").is_some(),
        )
    }
}

pub(super) fn resolve(home: impl FnOnce() -> Option<PathBuf>) -> Option<PathBuf> {
    static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    resolve_with_policy(HomePolicy::current(), home, &ROOT)
}

pub(super) fn resolve_with_policy(
    policy: HomePolicy,
    home: impl FnOnce() -> Option<PathBuf>,
    temporary_root: &OnceLock<Option<PathBuf>>,
) -> Option<PathBuf> {
    if let Ok(override_root) = std::env::var("AGENTDESK_ROOT_DIR") {
        let trimmed = override_root.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    if policy.isolate_root {
        return temporary_root
            .get_or_init(|| {
                let temp = std::env::temp_dir();
                let physical_temp = temp.canonicalize().ok()?;
                if let Some(release) = home().map(|home| home.join(".adk").join("release")) {
                    let physical_release = release.canonicalize().unwrap_or(release);
                    if physical_temp.starts_with(physical_release) {
                        return None;
                    }
                }
                // Keep fallback paths stable across threads without changing the process environment.
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos();
                Some(temp.join(format!(
                    "agentdesk-test-runtime-{}-{stamp}",
                    std::process::id()
                )))
            })
            .clone();
    }
    home().map(|h| h.join(".adk").join("release"))
}

#[cfg(test)]
#[path = "runtime_root_guard/test_process.rs"]
mod test_process;
