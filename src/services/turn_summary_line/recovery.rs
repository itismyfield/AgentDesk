use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use chrono::{DateTime, Utc};

struct Restored {
    at: DateTime<Utc>,
    pairs: usize,
    first_turn: Option<String>,
}

static RESTORED: LazyLock<Mutex<HashMap<(String, u64), Restored>>> = LazyLock::new(Mutex::default);

pub fn notice(pairs: usize, cancelled: bool) -> String {
    let suffix = if cancelled {
        ""
    } else {
        " 따로 하실 일은 없어요."
    };
    format!("최근 대화 {pairs}개를 불러왔어요.{suffix}")
}

pub fn publish(provider: &str, channel: u64, pairs: usize) {
    let mut restored = RESTORED.lock().unwrap_or_else(|p| p.into_inner());
    let key = (provider.to_owned(), channel);
    if pairs == 0 {
        restored.remove(&key);
        return;
    }
    restored.insert(
        key,
        Restored {
            at: Utc::now(),
            pairs,
            first_turn: None,
        },
    );
}

pub fn for_turn(provider: &str, channel: u64, started: DateTime<Utc>, turn: &str) -> Option<usize> {
    let mut restored = RESTORED.lock().unwrap_or_else(|p| p.into_inner());
    let entry = restored.get_mut(&(provider.to_owned(), channel))?;
    if started < entry.at {
        return None;
    }
    let first = entry.first_turn.get_or_insert_with(|| turn.to_owned());
    (first == turn).then_some(entry.pairs)
}
