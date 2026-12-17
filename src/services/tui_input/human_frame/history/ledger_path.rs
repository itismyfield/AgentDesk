use std::path::{Component, Path, PathBuf};

#[derive(Default)]
pub(super) struct Inputs {
    explicit: Option<PathBuf>,
    fallback: Option<fn() -> PathBuf>,
}

impl Inputs {
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn isolated(mut self, explicit: Option<PathBuf>) -> Self {
        self.explicit = explicit;
        self.fallback = Some(|| {
            thread_local! {
                static ROOT: tempfile::TempDir = tempfile::tempdir().expect("frame ledger test root");
            }
            ROOT.with(|root| root.path().join("injected_frames.json"))
        });
        self
    }

    pub(super) fn resolve(self, root: impl FnOnce() -> Option<PathBuf>) -> Result<PathBuf, String> {
        let in_temp = |path: &Path| {
            path.strip_prefix(std::env::temp_dir()).is_ok_and(|suffix| {
                !suffix
                    .components()
                    .any(|component| component == Component::ParentDir)
            })
        };
        if let Some(path) = self.explicit {
            return in_temp(&path)
                .then_some(path)
                .ok_or_else(|| "frame ledger test path outside temporary directory".into());
        }
        let root = root();
        if let Some(fallback) = self.fallback
            && !root.as_deref().is_some_and(in_temp)
        {
            return Ok(fallback());
        }
        root.map(|root| root.join("runtime/injected_frames.json"))
            .ok_or_else(|| "frame ledger root unavailable".into())
    }
}

pub(super) fn current(root: impl FnOnce() -> Option<PathBuf>) -> Result<PathBuf, String> {
    let input = Inputs::default();
    #[cfg(any(test, feature = "test-support"))]
    let input = input.isolated(std::env::var_os("ADK_TEST_FRAME_LEDGER_PATH").map(PathBuf::from));
    input.resolve(root)
}
