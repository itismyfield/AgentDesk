use std::collections::BTreeMap;
use std::sync::{
    Mutex, PoisonError,
    atomic::{AtomicU64, Ordering},
};

use crate::services::claude_tui::owner_input;

static HELD: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());

pub(crate) fn key(host: &str, physical: &str) -> String {
    format!("{host}:{physical}")
}

pub(crate) struct Holder {
    id: u64,
    keys: Mutex<Vec<String>>,
}

impl Default for Holder {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            keys: Mutex::default(),
        }
    }
}

impl Holder {
    pub(crate) fn hold(&self, key: &str) -> Result<(), String> {
        let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        match held.get(key) {
            Some(id) if *id == self.id => return Ok(()),
            Some(_) => return Err(format!("{key} is held by another owner")),
            None => {}
        }
        held.insert(key.to_string(), self.id);
        let mut keys = self.keys.lock().unwrap_or_else(PoisonError::into_inner);
        keys.push(key.to_string());
        Ok(())
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        let keys = self.keys.get_mut().unwrap_or_else(PoisonError::into_inner);
        for key in keys.drain(..) {
            if held.get(&key) == Some(&self.id) {
                held.remove(&key);
            }
        }
    }
}

pub(crate) fn admits(host: &str, physical: &str) -> Result<bool, String> {
    let key = key(host, physical);
    match owner_input::hold_content(host, physical, &key) {
        Some(held) => held.map(|()| true),
        None if HELD
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&key) =>
        {
            Err(format!("{key} is held by an owner on another thread"))
        }
        None => Ok(false),
    }
}

pub(crate) fn content<R>(
    host: &str,
    physical: &str,
    send: impl FnOnce() -> Result<R, String>,
) -> Result<R, String> {
    if admits(host, physical)? {
        owner_input::payload(send)
    } else {
        send()
    }
}

#[cfg(all(test, unix))]
#[path = "writer_lease_tests.rs"]
mod tests;
