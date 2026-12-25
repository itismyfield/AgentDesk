use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, TryLockError};

use serde_json::{Map, Value};

use crate::domain::atomic_write::prepare_with_permissions;
use crate::services::tui_prompt_dedupe::binding_context::execution_context;

static COMMAND: Mutex<()> = Mutex::new(());

pub(crate) fn try_command() -> Option<MutexGuard<'static, ()>> {
    match COMMAND.try_lock() {
        Ok(held) => Some(held),
        Err(TryLockError::Poisoned(held)) => Some(held.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

pub(crate) struct SharedSettings {
    file: PathBuf,
    raw: String,
    before: Map<String, Value>,
    keys: &'static [&'static str],
}

impl SharedSettings {
    pub(crate) fn before(nonce: &str, keys: &'static [&'static str]) -> io::Result<Self> {
        let context = execution_context("claude", nonce).map_err(io::Error::other)?;
        let home = context.provider_root.as_deref().and_then(Path::parent);
        let path = home
            .ok_or_else(|| io::Error::other("execution names no Claude home"))?
            .join("settings.json");
        let file = crate::utils::secret_file::replacement_target(&path)?;
        let (raw, before) = read(&file)?;
        Ok(Self {
            file,
            raw,
            before,
            keys,
        })
    }

    fn differs(&self, now: &Map<String, Value>) -> bool {
        self.keys
            .iter()
            .any(|&key| now.get(key) != self.before.get(key))
    }

    pub(crate) fn changed(&self) -> bool {
        read(&self.file).is_ok_and(|(_, now)| self.differs(&now))
    }

    pub(crate) fn restore(self) -> io::Result<()> {
        let (_, mut now) = read(&self.file)?;
        if !self.differs(&now) {
            return Ok(());
        }
        for &key in self.keys {
            match self.before.get(key) {
                Some(value) => now.insert(key.to_owned(), value.clone()),
                None => now.remove(key),
            };
        }
        let text = if now == self.before {
            self.raw
        } else {
            serde_json::to_string_pretty(&now)?
        };
        let permissions = std::fs::metadata(&self.file)?.permissions();
        prepare_with_permissions(&self.file, &text, permissions)
            .and_then(|prepared| prepared.publish())
            .map(drop)
            .map_err(|failure| failure.error)
    }
}

fn read(file: &Path) -> io::Result<(String, Map<String, Value>)> {
    let raw = match std::fs::read_to_string(file) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => "{}".to_owned(),
        Err(error) => return Err(error),
    };
    let cells = serde_json::from_str(&raw)?;
    Ok((raw, cells))
}
