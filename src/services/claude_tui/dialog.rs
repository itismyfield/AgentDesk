use crate::services::codex_tui::input::strip_ansi_escape_sequences;
use std::collections::HashSet;
use std::sync::{LazyLock, Mutex, PoisonError};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DialogKind {
    SessionPaused,
    Numbered,
}

pub fn dialog_kind(pane: &str) -> Option<DialogKind> {
    plain_dialog_kind(&strip_ansi_escape_sequences(pane))
}

pub fn session_dialog_kind(session: &str, pane: &str) -> Option<DialogKind> {
    let plain = strip_ansi_escape_sequences(pane);
    let kind = plain_dialog_kind(&plain);
    keep_paused_screen(session, &plain, kind == Some(DialogKind::SessionPaused));
    kind
}

fn plain_dialog_kind(plain: &str) -> Option<DialogKind> {
    if session_paused(plain) {
        return Some(DialogKind::SessionPaused);
    }
    numbered_dialog(plain).then_some(DialogKind::Numbered)
}

static PAUSED_SESSIONS: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

fn keep_paused_screen(session: &str, plain: &str, paused: bool) {
    let mut sessions = PAUSED_SESSIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if !paused {
        sessions.remove(session);
        return;
    }
    if !sessions.insert(session.to_owned()) {
        return;
    }
    drop(sessions);
    let Some(dir) = crate::config::runtime_root() else {
        tracing::warn!(session, "session paused screen not kept: no runtime root");
        return;
    };
    let dir = dir.join("captures").join("session-paused");
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%.3fZ");
    let file = dir.join(format!("{stamp}-{}.txt", session.replace(['/', '\\'], "_")));
    if let Err(error) = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&file, plain)) {
        tracing::warn!(session, %error, "session paused screen not kept");
    }
}

fn session_paused(plain: &str) -> bool {
    let mut rows = plain
        .lines()
        .rev()
        .map(panel_text)
        .filter(|row| !row.is_empty())
        .peekable();
    if rows.peek().is_some_and(|row| esc_to_cancel(row)) {
        rows.next();
    }
    let (Some(edit), Some(switch)) = (rows.next(), rows.next()) else {
        return false;
    };
    if edit.starts_with('❯') == switch.starts_with('❯')
        || !edit
            .trim_start_matches('❯')
            .trim_start()
            .strip_prefix("2. Edit prompt and retry")
            .is_some_and(|label| label.is_empty() || label.starts_with(" with "))
        || !switch
            .trim_start_matches('❯')
            .trim_start()
            .starts_with("1. Switch to ")
    {
        return false;
    }
    let mut explanation = Vec::new();
    for row in rows.take(12) {
        if row == "Session paused"
            || row
                .strip_prefix("Session paused  ")
                .is_some_and(esc_to_cancel)
        {
            explanation.reverse();
            return explanation
                .join(" ")
                .contains("safeguards flagged this session");
        }
        explanation.push(row);
    }
    false
}

fn panel_text(row: &str) -> &str {
    row.trim_matches(|ch: char| ch.is_whitespace() || "─│╭╮╰╯┌┐└┘".contains(ch))
}

fn esc_to_cancel(row: &str) -> bool {
    row.split('·')
        .any(|hint| hint.trim().eq_ignore_ascii_case("Esc to cancel"))
}

fn numbered_dialog(plain: &str) -> bool {
    let lines: Vec<&str> = plain
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let footer = lines
        .iter()
        .rposition(|line| line.to_ascii_lowercase().contains("esc to cancel"));
    let Some(footer) = footer.filter(|at| lines.len() - at <= 2) else {
        return false;
    };
    let above = &lines[footer.saturating_sub(12)..footer];
    let Some(question) = above.iter().rposition(|line| line.ends_with('?')) else {
        return false;
    };
    let numbers: Vec<&str> = (above[question + 1..].iter())
        .filter_map(|line| {
            let line = line.trim_start_matches('\u{276f}').trim_start();
            let (number, rest) = line.split_once(". ")?;
            (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) && !rest.is_empty())
                .then_some(number)
        })
        .collect();
    numbers.len() >= 2
        && numbers[0] == "1"
        && !(lines[footer + 1..].iter()).any(|line| line.starts_with('\u{276f}'))
}
