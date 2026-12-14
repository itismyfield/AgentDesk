use crate::services::codex_tui::input::strip_ansi_escape_sequences;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DialogKind {
    SessionPaused,
    Numbered,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PauseMenu {
    pub switch: String,
    pub edit: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PauseChoice {
    Switch,
    Edit,
    Cancel,
}

pub fn pause_menu(pane: &str) -> Option<PauseMenu> {
    let plain = strip_ansi_escape_sequences(pane);
    owned_menu(&plain)
}

pub fn observe_pause_capture(
    session: &str,
    transcript: &Path,
    pane: &str,
) -> (Option<PauseMenu>, Option<u128>) {
    let plain = strip_ansi_escape_sequences(pane);
    let menu = owned_menu(&plain);
    let episode = keep_session_capture(session, transcript, &plain, menu.is_some());
    (menu, episode)
}

fn owned_menu(plain: &str) -> Option<PauseMenu> {
    let (switch, edit) = session_paused(plain)?;
    Some(PauseMenu {
        switch: switch.into(),
        edit: edit.into(),
    })
}

pub fn dialog_kind(pane: &str) -> Option<DialogKind> {
    plain_dialog_kind(&strip_ansi_escape_sequences(pane))
}

pub fn session_dialog_kind(session: &str, transcript: &Path, pane: &str) -> Option<DialogKind> {
    let plain = strip_ansi_escape_sequences(pane);
    let kind = plain_dialog_kind(&plain);
    let _ = keep_session_capture(
        session,
        transcript,
        &plain,
        kind == Some(DialogKind::SessionPaused),
    );
    kind
}

pub fn has_pause_capture(session: &str, transcript: &Path) -> bool {
    pause_capture_path(session, transcript).is_some_and(|path| path.is_file())
}

fn pause_capture_path(session: &str, transcript: &Path) -> Option<PathBuf> {
    let native = transcript.file_stem().unwrap_or_default().to_string_lossy();
    let name = format!("{session}-{native}").replace(['/', '\\'], "_");
    Some(
        crate::config::runtime_root()?
            .join("captures/session-paused")
            .join(format!("{name}.txt")),
    )
}

fn plain_dialog_kind(plain: &str) -> Option<DialogKind> {
    if session_paused(plain).is_some() {
        return Some(DialogKind::SessionPaused);
    }
    numbered_dialog(plain).then_some(DialogKind::Numbered)
}

fn keep_session_capture(
    session: &str,
    transcript: &Path,
    plain: &str,
    paused: bool,
) -> Option<u128> {
    static OPEN_CAPTURES: Mutex<()> = Mutex::new(());
    let Some(open) = pause_capture_path(session, transcript) else {
        if paused {
            tracing::warn!(session, "session paused screen not kept: no runtime root");
        }
        return None;
    };
    let dir = open.parent()?;
    let name = open.file_name()?.to_string_lossy();
    let _guard = OPEN_CAPTURES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let kept = if paused {
        std::fs::create_dir_all(dir)
            .and_then(|()| {
                std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(&open)
            })
            .and_then(|mut file| {
                if file.metadata()?.len() == 0 {
                    std::io::Write::write_all(&mut file, plain.as_bytes())?;
                }
                let meta = file.metadata()?;
                Ok(capture_episode(&meta, meta.modified()?))
            })
    } else {
        std::fs::metadata(&open)
            .and_then(|meta| {
                let opened = meta.modified()?;
                let stamp = chrono::DateTime::<chrono::Utc>::from(opened);
                let stamp = stamp.format("%Y%m%dT%H%M%S%.9fZ");
                let archive = dir.join(format!("{stamp}-{name}"));
                let archive = if archive.try_exists()? {
                    let id = uuid::Uuid::new_v4().simple();
                    dir.join(format!("{stamp}-{id}-{name}"))
                } else {
                    archive
                };
                std::fs::rename(&open, archive)
            })
            .map(|()| None)
    };
    match kept {
        Ok(episode) => episode,
        Err(error) if !paused && error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            tracing::warn!(session, %error, "session paused screen not kept");
            None
        }
    }
}

fn capture_episode(meta: &std::fs::Metadata, modified: SystemTime) -> Option<u128> {
    if meta.len() == 0 {
        return None;
    }
    let nanos = modified.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    #[cfg(unix)]
    let episode = {
        use std::os::unix::fs::MetadataExt as _;
        let nanos = u64::try_from(nanos).ok()?;
        (u128::from(nanos) << 64) | u128::from(meta.ino())
    };
    #[cfg(not(unix))]
    let episode = nanos;
    Some(episode)
}

fn session_paused(plain: &str) -> Option<(&str, &str)> {
    let mut rows = plain
        .lines()
        .rev()
        .map(panel_text)
        .filter(|row| !row.is_empty())
        .peekable();
    if rows.peek().is_some_and(|row| esc_to_cancel(row)) {
        rows.next();
    }
    let (edit, switch) = (rows.next()?, rows.next()?);
    if edit.starts_with('❯') == switch.starts_with('❯') {
        return None;
    }
    let edit = edit
        .trim_start_matches('❯')
        .trim_start()
        .strip_prefix("2. ")?;
    let switch = switch
        .trim_start_matches('❯')
        .trim_start()
        .strip_prefix("1. ")?;
    let edit_model = edit.strip_prefix("Edit prompt and retry")?;
    let switch_model = switch.strip_prefix("Switch to ")?;
    if switch_model.trim().is_empty()
        || !(edit_model.is_empty() || edit_model.starts_with(" with "))
    {
        return None;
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
                .contains("safeguards flagged this session")
                .then_some((switch, edit));
        }
        explanation.push(row);
    }
    None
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
    use super::{
        DialogKind, has_pause_capture, observe_pause_capture, pause_menu, session_dialog_kind,
    };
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

    fn observe_pause(transcript: &str) {
        assert_eq!(
            session_dialog_kind(SESSION, Path::new(transcript), PAUSED),
            Some(DialogKind::SessionPaused)
        );
    }

    #[test]
    fn paused_capture_episode_is_stable_until_the_visible_menu_leaves() {
        let root = crate::config::TestRuntimeRootGuard::new();
        let path = Path::new("episode.jsonl");
        let menu = pause_menu(PAUSED).unwrap();
        assert_eq!(menu.switch, "Switch to Sonnet 4.6");
        assert_eq!(menu.edit, "Edit prompt and retry");
        let (seen, first) = observe_pause_capture(SESSION, path, PAUSED);
        assert_eq!(seen.as_ref(), Some(&menu));
        assert!(first.is_some() && has_pause_capture(SESSION, path));
        let selected = PAUSED.replace("❯ 1.", "  1.").replace("  2.", "❯ 2.");
        assert_eq!(
            observe_pause_capture(SESSION, path, &selected),
            (seen, first)
        );
        assert_captures(root.path(), 1);

        let permission = "Bash command\nDo you want to proceed?\n❯ 1. Yes\n  2. No\nEsc to cancel";
        assert_eq!(
            observe_pause_capture(SESSION, path, permission),
            (None, None)
        );
        assert!(!has_pause_capture(SESSION, path));
        let (_, next) = observe_pause_capture(SESSION, path, PAUSED);
        assert!(next.is_some());
        #[cfg(unix)]
        assert_ne!(first, next);
        assert_captures(root.path(), 2);
    }

    #[tokio::test]
    async fn paused_capture_keeps_the_same_event_once_across_restart() {
        const CHILD: &str = "ADK_PAUSED_CAPTURE_CHILD";
        if std::env::var_os(CHILD).is_some() {
            observe_pause("s1.jsonl");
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
        observe_pause("s1.jsonl");
        observe_pause("s1.jsonl");
        assert_captures(root.path(), 1);
        let baked = session_dialog_kind(SESSION, Path::new("s1.jsonl"), "✻ Baked for 2s");
        assert_eq!(baked, None);
        observe_pause("s1.jsonl");
        assert_captures(root.path(), 2);
        observe_pause("s2.jsonl");
        assert_captures(root.path(), 3);
    }
}
