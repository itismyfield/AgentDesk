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
        let inherited = std::env::var_os("AGENTDESK_TEST_RUNTIME").is_some();
        let policy = Self::new(false, inherited);
        #[cfg(any(test, feature = "test-support"))]
        let policy = Self::new(true, policy.isolate_root);
        policy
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
    let release = std::cell::LazyCell::new(|| home().map(|h| h.join(".adk").join("release")));
    if let Ok(override_root) = std::env::var("AGENTDESK_ROOT_DIR") {
        let trimmed = override_root.trim();
        if !trimmed.is_empty() {
            let root = PathBuf::from(trimmed);
            if !policy.isolate_root
                || !root.ends_with(".adk/release")
                || release.as_ref() != Some(&root)
            {
                return Some(root);
            }
        }
    }
    if policy.isolate_root {
        return temporary_root
            .get_or_init(|| {
                let temp = std::env::temp_dir();
                let physical_temp = temp.canonicalize().ok()?;
                if let Some(release) = release.as_ref() {
                    let physical_release =
                        release.canonicalize().unwrap_or_else(|_| release.clone());
                    if physical_temp.starts_with(physical_release) {
                        return None;
                    }
                }
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos();
                let root = temp.join(format!(
                    "agentdesk-test-runtime-{}-{stamp}",
                    std::process::id()
                ));
                let mut builder = std::fs::DirBuilder::new();
                #[cfg(unix)]
                std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
                builder.recursive(false).create(&root).ok()?;
                Some(root)
            })
            .clone();
    }
    release.clone()
}

#[cfg(test)]
#[path = "runtime_root_guard/test_process.rs"]
mod test_process;
