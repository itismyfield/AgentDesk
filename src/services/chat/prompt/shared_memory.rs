use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::SystemTime;

use super::runtime_store::shared_agent_knowledge_path;

struct SharedKnowledgeCacheEntry {
    path: PathBuf,
    mtime: Option<SystemTime>,
    rendered: Option<String>,
}

static SHARED_KNOWLEDGE: Mutex<Option<SharedKnowledgeCacheEntry>> = Mutex::new(None);

pub fn load_shared_knowledge() -> Option<String> {
    let inject = crate::config::runtime_config_optional()
        .is_none_or(|config| config.shared_knowledge_injection_enabled());
    if !inject {
        return None;
    }
    let path = shared_agent_knowledge_path()?;
    let mtime = fs::metadata(&path).and_then(|meta| meta.modified()).ok();
    let mut guard = SHARED_KNOWLEDGE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    if let Some(entry) = guard.as_ref()
        && entry.path == path
        && entry.mtime == mtime
    {
        return entry.rendered.clone();
    }

    let rendered = fs::read_to_string(&path).ok().and_then(|content| {
        let text = content.trim();
        (!text.is_empty()).then(|| format!("[Shared Agent Knowledge]\n{text}"))
    });
    *guard = Some(SharedKnowledgeCacheEntry {
        path,
        mtime,
        rendered: rendered.clone(),
    });
    rendered
}

#[cfg(any(test, feature = "test-support"))]
pub fn invalidate_shared_knowledge_cache_for_tests() {
    let mut guard = SHARED_KNOWLEDGE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = None;
}
