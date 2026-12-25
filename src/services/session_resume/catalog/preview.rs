use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use crate::services::tui_prompt_dedupe::extract_codex_rollout_user_prompt;

const WINDOW: usize = 64 * 1024;
const CODEX_PROMPT_PREFIX: u64 = 4 * 1024 * 1024;
const CACHE_TTL: Duration = Duration::from_secs(10);

#[derive(Clone, Default)]
pub(super) struct Preview {
    pub(super) title: String,
    pub(super) tui: bool,
}

struct CachedPreview {
    modified: SystemTime,
    len: u64,
    cached_at: Instant,
    preview: Preview,
}

static PREVIEWS: OnceLock<Mutex<HashMap<PathBuf, CachedPreview>>> = OnceLock::new();

#[cfg(any(test, feature = "test-support"))]
static PREVIEW_DELAYS: OnceLock<Mutex<HashMap<PathBuf, Duration>>> = OnceLock::new();

#[cfg(any(test, feature = "test-support"))]
pub struct PreviewDelay(PathBuf);

#[cfg(any(test, feature = "test-support"))]
impl Drop for PreviewDelay {
    fn drop(&mut self) {
        PREVIEW_DELAYS
            .get()
            .unwrap()
            .lock()
            .unwrap()
            .remove(&self.0);
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn delay_previews_for_tests(root: PathBuf, delay: Duration) -> PreviewDelay {
    PREVIEW_DELAYS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap()
        .insert(root.clone(), delay);
    PreviewDelay(root)
}

pub(super) fn preview(path: &Path, modified: SystemTime, len: u64) -> Preview {
    cached_preview(path, modified, len, read_preview)
}

pub(super) fn codex_preview(path: &Path, modified: SystemTime, len: u64) -> Preview {
    cached_preview(path, modified, len, read_codex_preview)
}

fn cached_preview(
    path: &Path,
    modified: SystemTime,
    len: u64,
    read: fn(File) -> std::io::Result<Preview>,
) -> Preview {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(delays) = PREVIEW_DELAYS.get() {
        let delay = delays
            .lock()
            .unwrap()
            .iter()
            .find_map(|(root, delay)| path.starts_with(root).then_some(*delay));
        if let Some(delay) = delay {
            std::thread::sleep(delay);
        }
    }
    let cache = PREVIEWS.get_or_init(Mutex::default);
    if let Ok(guard) = cache.lock()
        && let Some(cached) = guard.get(path)
        && cached.modified == modified
        && cached.len == len
        && cached.cached_at.elapsed() < CACHE_TTL
    {
        return cached.preview.clone();
    }
    let result = File::open(path).and_then(read).unwrap_or_default();
    if let Ok(mut guard) = cache.lock() {
        guard.retain(|_, entry| entry.cached_at.elapsed() < CACHE_TTL);
        if guard.len() >= 128 {
            guard.clear();
        }
        guard.insert(
            path.to_path_buf(),
            CachedPreview {
                modified,
                len,
                cached_at: Instant::now(),
                preview: result.clone(),
            },
        );
    }
    result
}

pub(super) fn read_preview(mut reader: impl Read + Seek) -> std::io::Result<Preview> {
    let len = reader.seek(SeekFrom::End(0))?;
    reader.seek(SeekFrom::Start(0))?;
    let mut head = Vec::new();
    reader.by_ref().take(WINDOW as u64).read_to_end(&mut head)?;
    let mut tail = Vec::new();
    if len > WINDOW as u64 {
        reader.seek(SeekFrom::Start(
            len.saturating_sub(WINDOW as u64).max(WINDOW as u64),
        ))?;
        reader.take(WINDOW as u64).read_to_end(&mut tail)?;
    }
    let mut title = None;
    let mut prompt = None;
    let mut entrypoint = None;
    for (bytes, skip_first) in [(&head, false), (&tail, len > (2 * WINDOW) as u64)] {
        for line in bytes.split(|b| *b == b'\n').skip(usize::from(skip_first)) {
            let Ok(record) = serde_json::from_slice::<serde_json::Value>(line) else {
                continue;
            };
            if entrypoint.is_none() {
                entrypoint = record["entrypoint"].as_str().map(str::to_owned);
            }
            if record["type"] == "ai-title" {
                title = record["aiTitle"]
                    .as_str()
                    .or(record["title"].as_str())
                    .map(short_title);
            }
            if prompt.is_none() && record["type"] == "user" {
                let content = &record["message"]["content"];
                prompt = content
                    .as_str()
                    .or_else(|| {
                        content.as_array()?.iter().find_map(|block| {
                            if block["type"] == "text" {
                                block["text"].as_str()
                            } else {
                                None
                            }
                        })
                    })
                    .map(short_title);
            }
        }
    }
    Ok(Preview {
        title: title.or(prompt).unwrap_or_default(),
        tui: entrypoint.map_or(len <= WINDOW as u64, |value| !value.starts_with("sdk-")),
    })
}

fn read_codex_preview(file: File) -> std::io::Result<Preview> {
    let mut reader = BufReader::new(file.take(CODEX_PROMPT_PREFIX));
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? > 0 {
        let prompt = serde_json::from_slice(&line)
            .ok()
            .and_then(|record| extract_codex_rollout_user_prompt(&record));
        if let Some(prompt) = prompt {
            return Ok(Preview {
                title: short_title(without_author(&prompt)),
                tui: true,
            });
        }
        line.clear();
    }
    Ok(Preview::default())
}

fn without_author(prompt: &str) -> &str {
    prompt
        .split_once("[User: ")
        .and_then(|(_, framed)| framed.split_once(']'))
        .filter(|(author, _)| author.contains(" (ID: "))
        .map_or(prompt, |(_, body)| body.trim_start())
}

pub(super) fn short_title(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(40)
        .collect()
}
