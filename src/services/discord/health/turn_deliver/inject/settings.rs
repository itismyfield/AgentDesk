use std::path::PathBuf;
#[cfg(test)]
use std::sync::Arc;
use std::sync::OnceLock;

#[cfg(not(test))]
use super::INJECT_ENV;
use super::InjectMode;
#[cfg(not(test))]
use crate::services::discord::queue_io::queued_head_inject::queued_head_env_enabled;

#[cfg(test)]
pub(super) struct Readers {
    mode: OnceLock<InjectMode>,
    queued_head: OnceLock<bool>,
    read_mode: Box<dyn Fn() -> Option<String> + Send + Sync>,
    read_queued_head: Box<dyn Fn() -> bool + Send + Sync>,
}

#[cfg(test)]
impl Readers {
    pub(super) fn new(
        mode: impl Fn() -> Option<String> + Send + Sync + 'static,
        queued_head: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            mode: OnceLock::new(),
            queued_head: OnceLock::new(),
            read_mode: Box::new(mode),
            read_queued_head: Box::new(queued_head),
        }
    }

    fn mode(&self) -> InjectMode {
        *self
            .mode
            .get_or_init(|| InjectMode::parse((self.read_mode)().as_deref()))
    }

    fn queued_head(&self) -> bool {
        *self.queued_head.get_or_init(&self.read_queued_head)
    }
}

#[cfg(not(test))]
pub(super) struct Channel;

#[cfg(not(test))]
pub(super) fn channel(_: u64) -> Channel {
    Channel
}

#[cfg(not(test))]
impl Channel {
    pub(super) fn mode(&self) -> InjectMode {
        static MODE: OnceLock<InjectMode> = OnceLock::new();
        *MODE.get_or_init(|| InjectMode::parse(std::env::var(INJECT_ENV).ok().as_deref()))
    }

    pub(super) fn queued_head_enabled(&self) -> bool {
        static QUEUED_HEAD: OnceLock<bool> = OnceLock::new();
        *QUEUED_HEAD.get_or_init(queued_head_env_enabled)
    }

    pub(super) fn program(self) -> PathBuf {
        "tmux".into()
    }
}

#[cfg(test)]
#[derive(Clone, Default)]
pub(super) struct Overrides {
    pub(super) readers: Option<Arc<Readers>>,
    pub(super) forced: Option<(InjectMode, PathBuf)>,
    pub(super) queued_head: Option<bool>,
    pub(super) codex: bool,
}

#[cfg(test)]
pub(super) struct Channel {
    pub(super) settings: Overrides,
    pub(super) program: fn(Option<PathBuf>) -> PathBuf,
}

#[cfg(test)]
pub(super) fn channel(id: u64) -> Channel {
    super::test_hook::isolate(id)
}

#[cfg(test)]
impl Channel {
    pub(super) fn mode(&self) -> InjectMode {
        if let Some((mode, _)) = self.settings.forced {
            return mode;
        }
        self.settings
            .readers
            .as_ref()
            .map_or(InjectMode::Off, |readers| readers.mode())
    }

    pub(super) fn queued_head_enabled(&self) -> bool {
        self.settings.queued_head.unwrap_or_else(|| {
            self.settings
                .readers
                .as_ref()
                .is_some_and(|readers| readers.queued_head())
        })
    }

    pub(super) fn program(self) -> PathBuf {
        (self.program)(self.settings.forced.map(|(_, path)| path))
    }
}
