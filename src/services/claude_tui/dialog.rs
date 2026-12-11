use crate::services::codex_tui::input::strip_ansi_escape_sequences;
use std::fs::File;
use std::io::Write;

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

fn keep_paused_screen(session: &str, plain: &str, paused: bool) {
    let Some(root) = crate::config::runtime_root() else {
        if paused {
            tracing::warn!(session, "session paused screen not kept: no runtime root");
        }
        return;
    };
    let dir = root.join("captures").join("session-paused");
    let name = session.replace(['/', '\\'], "_");
    let open = dir.join(format!("{name}.txt"));
    let kept = if paused {
        std::fs::create_dir_all(&dir)
            .and_then(|()| File::create_new(&open))
            .and_then(|mut file| file.write_all(plain.as_bytes()))
    } else {
        let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%.3fZ");
        std::fs::rename(&open, dir.join(format!("{stamp}-{name}.txt")))
    };
    if let Err(error) = kept.or_else(|error| match error.kind() {
        std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(error),
    }) {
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
