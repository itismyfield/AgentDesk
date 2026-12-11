use crate::services::codex_tui::input::strip_ansi_escape_sequences;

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
    let name = session.replace(['/', '\\'], "_");
    let open = root
        .join("captures")
        .join("session-paused-open")
        .join(&name);
    if !paused {
        if let Err(error) = std::fs::remove_file(&open)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(session, %error, "session paused event not closed");
        }
        return;
    }
    let opened = open
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&open)
        });
    match opened {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return,
        Err(error) => {
            tracing::warn!(session, %error, "session paused screen not kept");
            return;
        }
    }
    let dir = root.join("captures").join("session-paused");
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%.9fZ");
    let file = dir.join(format!("{stamp}-{name}.txt"));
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

#[cfg(test)]
mod tests {
    use super::{DialogKind, session_dialog_kind};
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use std::path::Path;

    const SESSION: &str = "paused-capture-fixture";
    const PAUSED: &str = "Session paused\nSonnet's safeguards flagged this session.\n\
                          ❯ 1. Switch to Sonnet 4.6\n  2. Edit prompt and retry";

    fn assert_captures(root: &Path, count: usize) {
        let captures: Vec<_> = std::fs::read_dir(root.join("captures/session-paused"))
            .unwrap()
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect();
        assert_eq!(captures, vec![PAUSED; count]);
    }

    fn observe_pause() {
        assert_eq!(
            session_dialog_kind(SESSION, PAUSED),
            Some(DialogKind::SessionPaused)
        );
    }

    #[tokio::test]
    async fn paused_capture_keeps_the_same_event_once_across_restart() {
        const CHILD: &str = "ADK_PAUSED_CAPTURE_CHILD";
        if std::env::var_os(CHILD).is_some() {
            observe_pause();
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let test = "services::claude_tui::dialog::tests::paused_capture_keeps_the_same_event_once_across_restart";
        for _ in 0..2 {
            let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", test])
                .env(CHILD, "1")
                .env("AGENTDESK_ROOT_DIR", root.path())
                .kill_on_drop(true);
            let output = await_within(child.output(), WAIT_CAP).await.unwrap();
            assert!(output.status.success(), "{output:?}");
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"));
            assert_captures(root.path(), 1);
        }
    }

    #[test]
    fn paused_capture_keeps_a_new_event_without_transcript_growth() {
        let root = crate::config::TestRuntimeRootGuard::new();
        observe_pause();
        observe_pause();
        assert_captures(root.path(), 1);
        assert_eq!(session_dialog_kind(SESSION, "✻ Baked for 2s"), None);
        observe_pause();
        assert_captures(root.path(), 2);
    }
}
