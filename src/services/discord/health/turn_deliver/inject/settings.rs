#[cfg(test)]
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, OnceLock};

use super::{INJECT_ENV, InjectMode};
use crate::services::discord::queue_io::queued_head_inject::queued_head_env_enabled;

pub(super) struct Readers {
    mode: OnceLock<InjectMode>,
    queued_head: OnceLock<bool>,
    read_mode: Box<dyn Fn() -> Option<String> + Send + Sync>,
    read_queued_head: Box<dyn Fn() -> bool + Send + Sync>,
}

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

static PROCESS: LazyLock<Arc<Readers>> = LazyLock::new(|| {
    Arc::new(Readers::new(
        || std::env::var(INJECT_ENV).ok(),
        queued_head_env_enabled,
    ))
});

#[derive(Clone, Default)]
pub(super) struct Overrides {
    pub(super) readers: Option<Arc<Readers>>,
    #[cfg(test)]
    pub(super) forced: Option<(InjectMode, PathBuf)>,
    pub(super) queued_head: Option<bool>,
    #[cfg(test)]
    pub(super) codex: bool,
}

pub(super) struct Channel {
    #[cfg(test)]
    pub(super) id: u64,
    pub(super) settings: Overrides,
    #[cfg(test)]
    pub(super) program: fn(Option<PathBuf>) -> PathBuf,
}

pub(super) fn channel(_id: u64) -> Channel {
    let channel = Channel {
        #[cfg(test)]
        id: _id,
        settings: Overrides {
            readers: Some(PROCESS.clone()),
            ..Overrides::default()
        },
        #[cfg(test)]
        program: |_| "agentdesk-no-tmux".into(),
    };
    #[cfg(test)]
    let channel = super::test_hook::isolate(channel);
    channel
}

impl Channel {
    pub(super) fn mode(&self) -> InjectMode {
        #[cfg(test)]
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

    #[cfg(test)]
    pub(super) fn program(self) -> PathBuf {
        (self.program)(self.settings.forced.map(|(_, path)| path))
    }
}
