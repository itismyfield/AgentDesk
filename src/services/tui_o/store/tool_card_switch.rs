//! Node-local card preferences; published replacements immediately update every channel reader.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};

use chrono::{DateTime, Utc};
use poise::serenity_prelude::ChannelId;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use super::durable;
use crate::services::channel_roles::config_projection::inherited_settings_parent;

const DIR_NAME: &str = "o_tool_card_switch";
const MAX_BYTES: u64 = 4 << 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Detail,
    Minimal,
    Off,
}

impl From<bool> for Level {
    fn from(enabled: bool) -> Self {
        if enabled { Self::Detail } else { Self::Off }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Override<T = Level> {
    schema: u32,
    pub enabled: T,
    pub by: u64,
    pub at: DateTime<Utc>,
}

impl<T> Override<T> {
    fn map<U>(self, f: impl FnOnce(T) -> U) -> Override<U> {
        Override {
            schema: self.schema,
            by: self.by,
            at: self.at,
            enabled: f(self.enabled),
        }
    }
}

pub type Value = Result<Option<Override>, String>;
type Versions = HashMap<PathBuf, watch::Sender<Value>>;
static VERSIONS: LazyLock<Mutex<Versions>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static WRITE: Mutex<()> = Mutex::new(());

/// An error before publication changes nothing; a rename followed by a failed sync is distinct.
#[derive(Debug, PartialEq, Eq)]
pub enum Published {
    Durable,
    PublishedUnsynced(String),
}

fn path(root: &Path, channel: u64, kind: ToolCardSwitch) -> PathBuf {
    let suffix = match kind {
        ToolCardSwitch::Tool => "",
        ToolCardSwitch::Thinking => ".thinking",
    };
    root.join(DIR_NAME).join(format!("{channel}{suffix}.json"))
}

fn read(path: &Path, kind: ToolCardSwitch) -> Value {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("tool card preference exceeds its size limit".into());
    }
    let value: Override = match kind {
        ToolCardSwitch::Tool => serde_json::from_slice(&bytes),
        ToolCardSwitch::Thinking => {
            serde_json::from_slice::<Override<bool>>(&bytes).map(|value| value.map(Level::from))
        }
    }
    .map_err(|error| error.to_string())?;
    if value.schema != 1 {
        return Err(format!("tool card preference schema {}", value.schema));
    }
    Ok(Some(value))
}

fn sender(root: &Path, channel: u64, kind: ToolCardSwitch) -> watch::Sender<Value> {
    let mut versions = VERSIONS.lock().unwrap_or_else(PoisonError::into_inner);
    versions
        .entry(path(root, channel, kind))
        .or_insert_with_key(|path| {
            let value = read(path, kind);
            if let Err(error) = &value {
                tracing::warn!(channel, %error, "tool card preference unreadable; cards disabled");
            }
            watch::channel(value).0
        })
        .clone()
}

fn subscribe(root: &Path, channel: u64, kind: ToolCardSwitch) -> watch::Receiver<Value> {
    let preference = sender(root, channel, kind);
    let unreadable = preference.borrow().is_err();
    if unreadable {
        let _write = WRITE.lock().unwrap_or_else(PoisonError::into_inner);
        let still_unreadable = preference.borrow().is_err();
        if still_unreadable {
            let _ = preference.send_replace(read(&path(root, channel, kind), kind));
        }
    }
    preference.subscribe()
}

fn inherited_from(channel: u64, own: &Value) -> Option<u64> {
    if !matches!(own, Ok(None)) {
        return None;
    }
    inherited_settings_parent(ChannelId::new(channel)).map(|(parent, _)| parent.get())
}

pub fn effective(global: bool, value: &Value) -> Level {
    match value {
        Ok(value) if global => value.as_ref().map_or(Level::Detail, |v| v.enabled),
        _ => Level::Off,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolCardSwitch {
    Tool,
    Thinking,
}

impl ToolCardSwitch {
    pub fn status(self, root: &Path, channel: u64) -> Value {
        let own = sender(root, channel, self).borrow().clone();
        match inherited_from(channel, &own) {
            Some(parent) => sender(root, parent, self).borrow().clone(),
            None => own,
        }
    }

    pub fn global_enabled(self) -> bool {
        self == Self::Thinking
            || crate::config_live_reload::current()
                .and_then(|config| config.tui_o.as_ref().map(|o| o.tool_cards.enabled))
                .unwrap_or(true)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn for_channel_for_test(channel: u64) -> Arc<dyn Fn() -> bool + Send + Sync> {
        Self::Tool.for_channel(channel)
    }

    pub(crate) fn for_channel(self, channel: u64) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let level = self.level_for_channel(channel);
        Arc::new(move || level() != Level::Off)
    }

    pub(crate) fn level_for_channel(self, channel: u64) -> Arc<dyn Fn() -> Level + Send + Sync> {
        let Some(root) = crate::config::runtime_root() else {
            tracing::warn!(
                channel,
                "tool card runtime root unavailable; cards disabled"
            );
            return Arc::new(|| Level::Off);
        };
        self.for_root(&root, channel, Arc::new(move || self.global_enabled()))
    }

    fn for_root(
        self,
        root: &Path,
        channel: u64,
        global: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Arc<dyn Fn() -> Level + Send + Sync> {
        let value = subscribe(root, channel, self);
        let inherited = OnceLock::new();
        let root = root.to_path_buf();
        Arc::new(move || {
            let own = value.borrow().clone();
            let shown = match inherited_from(channel, &own) {
                Some(parent) => inherited
                    .get_or_init(|| subscribe(&root, parent, self))
                    .borrow()
                    .clone(),
                None => own,
            };
            effective(global(), &shown)
        })
    }

    pub fn set(
        self,
        root: &Path,
        channel: u64,
        enabled: impl Into<Level>,
        by: u64,
    ) -> Result<Published, String> {
        let _write = WRITE.lock().unwrap_or_else(PoisonError::into_inner);
        let value = Override {
            schema: 1,
            enabled: enabled.into(),
            by,
            at: Utc::now(),
        };
        let bytes = match self {
            Self::Tool => serde_json::to_vec(&value),
            Self::Thinking => serde_json::to_vec(&value.clone().map(|mode| mode != Level::Off)),
        }
        .map_err(|error| error.to_string())?;
        let dir = root.join(DIR_NAME);
        durable::ensure_dir(&dir).map_err(|error| error.to_string())?;
        durable::sweep_tmp(&dir).map_err(|error| error.to_string())?;
        let target = path(root, channel, self);
        let published = match durable::replace(&target, &bytes) {
            Ok(()) => Published::Durable,
            Err(error) if fs::read(&target).is_ok_and(|now| now == bytes) => {
                Published::PublishedUnsynced(error.to_string())
            }
            Err(error) => return Err(error.to_string()),
        };
        let _ = sender(root, channel, self).send_replace(Ok(Some(value)));
        Ok(published)
    }
}

#[cfg(test)]
#[path = "tool_card_switch_tests.rs"]
mod tests;
