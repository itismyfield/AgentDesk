use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::sync::{LazyLock, Mutex, PoisonError};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;

use super::durable;

pub(super) const SCHEMA: u32 = 1;

#[derive(Debug, PartialEq, Eq)]
pub enum Appended {
    Durable,
    PublishedUnsynced(String),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Records<T> {
    pub(super) schema: u32,
    pub(super) records: Vec<T>,
}

type Versions = HashMap<(&'static str, u64), watch::Sender<u64>>;
static VERSIONS: LazyLock<Mutex<Versions>> = LazyLock::new(Mutex::default);

fn version(store: &'static str, channel: u64) -> watch::Sender<u64> {
    let mut versions = VERSIONS.lock().unwrap_or_else(PoisonError::into_inner);
    versions.entry((store, channel)).or_default().clone()
}

pub(super) fn subscribe(store: &'static str, channel: u64) -> watch::Receiver<u64> {
    version(store, channel).subscribe()
}

pub(super) fn announce(store: &'static str, channel: u64) {
    version(store, channel).send_modify(|version| *version += 1);
    super::wake::wake(channel);
}

pub(super) fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(super) fn read_bounded(
    opened: io::Result<fs::File>,
    max: u64,
) -> Result<Option<Vec<u8>>, String> {
    let file = match opened {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let mut bytes = Vec::new();
    let read = file.take(max + 1).read_to_end(&mut bytes);
    read.map_err(|error| error.to_string())?;
    bounded(bytes, max).map(Some)
}

pub(super) fn bounded(bytes: Vec<u8>, max: u64) -> Result<Vec<u8>, String> {
    if bytes.len() as u64 > max {
        return Err("end record exceeds its size limit".into());
    }
    Ok(bytes)
}

pub(super) fn decode<T: Serialize + DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    let raw: Value = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    let decoded: T = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    let model = serde_json::to_value(&decoded).map_err(|error| error.to_string())?;
    if !known_fields(&raw, &model) {
        return Err("end record has unknown fields".into());
    }
    Ok(decoded)
}

fn known_fields(read: &Value, model: &Value) -> bool {
    match (read, model) {
        (Value::Object(read), Value::Object(model)) => read.iter().all(|(key, value)| {
            let expected = model.get(key);
            expected.is_some_and(|expected| known_fields(value, expected))
        }),
        (Value::Array(read), Value::Array(model)) => {
            read.iter().zip(model).all(|(a, b)| known_fields(a, b))
        }
        _ => true,
    }
}

pub(super) fn replace(target: &Path, bytes: &[u8]) -> Result<Appended, String> {
    let dir = target.parent().ok_or("end record has no directory")?;
    durable::ensure_dir(dir).map_err(|error| error.to_string())?;
    durable::sweep_tmp(dir).map_err(|error| error.to_string())?;
    published(target, bytes, durable::replace(target, bytes))
}

pub(super) fn published(
    target: &Path,
    bytes: &[u8],
    written: io::Result<()>,
) -> Result<Appended, String> {
    match written {
        Ok(()) => Ok(Appended::Durable),
        Err(error) if fs::read(target).is_ok_and(|now| now == bytes) => {
            Ok(Appended::PublishedUnsynced(error.to_string()))
        }
        Err(error) => Err(error.to_string()),
    }
}
