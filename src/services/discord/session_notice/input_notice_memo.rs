//! An input notice keeps the frame ownership answers it used during classification.
use crate::services::tui_input::human_frame::opens_inject;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

/// A few hundred pending notices at most; a full memo starts over rather than growing.
const ENTRY_LIMIT: usize = 512;
const BYTE_LIMIT: usize = 8 << 20;

#[derive(Default)]
struct Memo {
    answers: HashMap<String, Arc<Answer>>,
    bytes: usize,
}

struct Answer {
    dependencies: Vec<(String, bool)>,
    content: Option<String>,
    size: usize,
}

static MEMO: LazyLock<Mutex<Memo>> = LazyLock::new(Mutex::default);

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Classifier runs on this thread, for the cost tests.
    pub static RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Reuse a classification while each frame ownership decision it consulted still holds.
pub(in crate::services::discord) fn content(
    prompt: &str,
    classify: impl FnOnce(&str, &mut dyn FnMut(&str) -> bool) -> Option<String>,
) -> Option<String> {
    let memo = || MEMO.lock().unwrap_or_else(PoisonError::into_inner);
    let previous = memo().answers.get(prompt).cloned();
    if let Some(previous) = previous
        && previous
            .dependencies
            .iter()
            .all(|(text, known)| opens_inject(text) == *known)
    {
        return previous.content.clone();
    }
    #[cfg(any(test, feature = "test-support"))]
    RUNS.with(|runs| runs.set(runs.get() + 1));
    let mut dependencies = Vec::new();
    let content = classify(prompt, &mut |text| {
        let known = opens_inject(text);
        dependencies.push((text.to_owned(), known));
        known
    });
    let size = prompt.len()
        + content.as_ref().map_or(0, String::len)
        + dependencies
            .iter()
            .map(|(text, _)| text.len())
            .sum::<usize>();
    if size <= BYTE_LIMIT / 16 {
        let answer = Arc::new(Answer {
            dependencies,
            content: content.clone(),
            size,
        });
        let mut memo = memo();
        if memo.answers.len() >= ENTRY_LIMIT || memo.bytes + size > BYTE_LIMIT {
            *memo = Memo::default();
        }
        memo.bytes += size;
        if let Some(old) = memo.answers.insert(prompt.to_owned(), answer) {
            memo.bytes -= old.size;
        }
    }
    content
}
