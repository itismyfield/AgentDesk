use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use super::runtime_store::shared_agent_knowledge_path;

#[derive(Clone)]
struct SharedKnowledgeCacheEntry {
    path: PathBuf,
    mtime: Option<SystemTime>,
    rendered: Option<String>,
}

fn shared_knowledge_cache() -> &'static Mutex<Option<SharedKnowledgeCacheEntry>> {
    static CELL: OnceLock<Mutex<Option<SharedKnowledgeCacheEntry>>> = OnceLock::new();
    CELL.get_or_init(|| Mutex::new(None))
}

fn file_mtime(path: &std::path::Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|meta| meta.modified()).ok()
}

pub(crate) fn load_shared_knowledge() -> Option<String> {
    let inject = crate::config::runtime_config_optional()
        .is_none_or(|config| config.shared_knowledge_injection_enabled());
    if !inject {
        return None;
    }
    let path = shared_agent_knowledge_path()?;
    let current_mtime = file_mtime(&path);
    let mut guard = shared_knowledge_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    if let Some(entry) = guard.as_ref() {
        if entry.path == path && entry.mtime == current_mtime {
            return entry.rendered.clone();
        }
    }

    let rendered = match fs::read_to_string(&path) {
        Ok(content) => {
            let trimmed = content.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(format!("[Shared Agent Knowledge]\n{}", trimmed))
            }
        }
        Err(_) => None,
    };
    *guard = Some(SharedKnowledgeCacheEntry {
        path,
        mtime: current_mtime,
        rendered: rendered.clone(),
    });
    rendered
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn invalidate_shared_knowledge_cache_for_tests() {
    let mut guard = shared_knowledge_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = None;
}
