//! `agentdesk o replay`: re-derives recent transcripts through the writer's own capture and
//! unit derivation, read-only. Only the derivation is exercised (`scope=derive`); notices, cards,
//! summaries, store recovery and Discord delivery are not. Transcript bytes stay in memory and the
//! report names only counters, never a path, a reason or any record text.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use clap::{Args, Subcommand, ValueEnum};

use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::shadow::capture::SourceCapture;
use crate::services::tui_o::shadow::{
    CaptureOutcome, CaptureSource, IDENTITY_VERSION, MAX_READ_BYTES, ShadowProvider,
};
use crate::services::tui_o::writer::pieces::{Derived, UnitDeriver};

#[derive(Args)]
#[command(about = "Read-only checks of the O writer against local transcripts")]
pub(crate) struct OArgs {
    #[command(subcommand)]
    command: OCommand,
}

#[derive(Subcommand)]
enum OCommand {
    /// Re-derive recent transcripts through the writer's parser, seals and block rules
    Replay(ReplayArgs),
}

#[derive(Args)]
struct ReplayArgs {
    /// Transcript provider; picks the default root under the home directory
    #[arg(long, value_enum, default_value_t = ReplayProvider::Claude)]
    provider: ReplayProvider,
    /// Transcript directory inside the home directory (repeatable)
    #[arg(long)]
    root: Vec<PathBuf>,
    /// Only transcripts modified within this many days
    #[arg(long, default_value_t = 7)]
    days: u64,
}

#[derive(Clone, Copy, ValueEnum)]
enum ReplayProvider {
    Claude,
    Codex,
}

impl ReplayProvider {
    fn shadow(self) -> ShadowProvider {
        match self {
            Self::Claude => ShadowProvider::Claude,
            Self::Codex => ShadowProvider::Codex,
        }
    }

    fn default_root(self, home: &Path) -> PathBuf {
        match self {
            Self::Claude => home.join(".claude/projects"),
            Self::Codex => home.join(".codex/sessions"),
        }
    }
}

pub(crate) fn run(args: OArgs) -> Result<(), String> {
    let home = dirs::home_dir().ok_or("o replay: no home directory")?;
    match args.command {
        OCommand::Replay(args) => replay_to(&args, &home, &mut io::stdout().lock()),
    }
}

/// Prints the one-line report; anything short of a clean run is an error so the exit code says so.
fn replay_to(args: &ReplayArgs, home: &Path, out: &mut dyn Write) -> Result<(), String> {
    let report = replay(args, home)?;
    writeln!(out, "{}", report.line()).map_err(|_| "o replay: stdout closed".to_string())?;
    match report.status() {
        "CLEAN" => Ok(()),
        status => Err(format!("o replay: status {status}")),
    }
}

#[derive(Default)]
struct Report {
    files: u64,
    checked: u64,
    records: u64,
    units: u64,
    blocked: u64,
    missing: u64,
    read_failures: u64,
    partial_tails: u64,
    elapsed: Duration,
}

impl Report {
    /// A blocked unit outranks an unobserved target, which outranks having nothing to check.
    fn status(&self) -> &'static str {
        if self.blocked > 0 {
            "BLOCKED"
        } else if self.missing > 0 || self.read_failures > 0 {
            "INCOMPLETE"
        } else if self.records == 0 {
            "NO_DATA"
        } else {
            "CLEAN"
        }
    }

    fn line(&self) -> String {
        format!(
            "scope=derive status={} files={} checked={} records={} units={} blocked={} \
             missing={} read_failures={} partial_tails={} elapsed_ms={} version={} \
             identity_version={IDENTITY_VERSION}",
            self.status(),
            self.files,
            self.checked,
            self.records,
            self.units,
            self.blocked,
            self.missing,
            self.read_failures,
            self.partial_tails,
            self.elapsed.as_millis(),
            super::VERSION,
        )
    }

    fn unreadable(&mut self, error: &io::Error) {
        if error.kind() == io::ErrorKind::NotFound {
            self.missing += 1;
        } else {
            self.read_failures += 1;
        }
    }
}

fn replay(args: &ReplayArgs, home: &Path) -> Result<Report, String> {
    let started = Instant::now();
    let home = home
        .canonicalize()
        .map_err(|_| "o replay: home directory unreadable")?;
    let roots = if args.root.is_empty() {
        vec![args.provider.default_root(&home)]
    } else {
        args.root.clone()
    };
    let cutoff = SystemTime::now()
        .checked_sub(Duration::from_secs(args.days.saturating_mul(86_400)))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut report = Report::default();
    let mut targets = Vec::new();
    for root in roots {
        match root.canonicalize() {
            Ok(root) if root.starts_with(&home) => {
                list(&root, &home, cutoff, &mut targets, &mut report)
            }
            Ok(_) => return Err("o replay: root is outside the home directory".into()),
            // An absent default root means nothing to check yet; a named root that is gone is unread.
            Err(error) if error.kind() == io::ErrorKind::NotFound && args.root.is_empty() => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => report.missing += 1,
            Err(_) => report.read_failures += 1,
        }
    }
    targets.sort();
    targets.dedup();
    report.files = targets.len() as u64;
    for path in targets {
        derive_file(&path, args.provider.shadow(), &mut report);
    }
    report.elapsed = started.elapsed();
    Ok(report)
}

/// Collects `*.jsonl` files modified since `cutoff`; a listed file that cannot be stat'ed is
/// counted as unobserved rather than skipped.
fn list(
    dir: &Path,
    home: &Path,
    cutoff: SystemTime,
    targets: &mut Vec<PathBuf>,
    report: &mut Report,
) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => return report.unreadable(&error),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                report.unreadable(&error);
                continue;
            }
        };
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            list(&path, home, cutoff, targets, report);
            continue;
        }
        if path.extension().is_none_or(|ext| ext != "jsonl") {
            continue;
        }
        // Targets are named by their resolved path, so a link out of the home is never read.
        let path = match path.canonicalize() {
            Ok(path) if path.starts_with(home) => path,
            Ok(_) => {
                report.read_failures += 1;
                continue;
            }
            Err(error) => {
                report.unreadable(&error);
                continue;
            }
        };
        match std::fs::metadata(&path) {
            Ok(meta) if !meta.is_file() => report.read_failures += 1,
            Ok(meta) if meta.modified().is_ok_and(|modified| modified < cutoff) => {}
            Ok(_) => targets.push(path),
            Err(error) => report.unreadable(&error),
        }
    }
}

/// Feeds every complete record to a fresh deriver, as a writer reading the file from its start
/// would; a trailing line still missing its newline is left out, as the writer leaves it.
fn derive_file(path: &Path, provider: ShadowProvider, report: &mut Report) {
    let session = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("");
    let mut capture = match source_id_for(session, path).and_then(|id| SourceCapture::open(id, 0)) {
        Ok(capture) => capture,
        Err(error) => return report.unreadable(&error),
    };
    let mut deriver = UnitDeriver::new(0, provider);
    loop {
        let before = capture.read_through();
        let batch = match capture.poll(MAX_READ_BYTES) {
            CaptureOutcome::Batch(batch) => batch,
            CaptureOutcome::Anomaly(_) => {
                report.read_failures += 1;
                return;
            }
        };
        for record in &batch.records {
            report.records += 1;
            for derived in deriver.derive(record) {
                report.units += 1;
                report.blocked += u64::from(matches!(derived, Derived::Blocked { .. }));
            }
        }
        if capture.read_through() == before {
            break;
        }
    }
    report.checked += 1;
    if capture.read_through() > capture.captured_through() {
        report.partial_tails += 1;
    }
}

#[cfg(test)]
mod removal_tests {
    use clap::{CommandFactory, Parser, error::ErrorKind};

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: crate::cli::args::Commands,
    }

    #[test]
    fn retired_o_store_commands_are_rejected() {
        for args in [
            vec!["agentdesk", "o", "status", "--channel", "7"],
            vec![
                "agentdesk",
                "o",
                "resume",
                "--channel",
                "7",
                "--rejected-serial",
                "0",
                "--reason",
                "restored",
            ],
            vec![
                "agentdesk",
                "o",
                "boundary",
                "resolve",
                "--channel",
                "7",
                "--source",
                "old",
                "--from",
                "0",
            ],
        ] {
            let result = Cli::command().try_get_matches_from(&args);
            assert!(result.is_err(), "retired command accepted: {args:?}");
            assert_eq!(result.unwrap_err().kind(), ErrorKind::InvalidSubcommand);
        }
    }
}

#[cfg(all(test, unix))]
mod replay_tests {
    use super::*;
    use serde_json::json;

    const SECRET: &str = "private-alpha-7731";

    fn assistant(id: &str, text: &str) -> serde_json::Value {
        json!({"type": "assistant", "uuid": format!("u-{id}"), "apiBlockIndex": 0,
            "message": {"id": id, "content": [{"type": "text", "text": text}]}})
    }

    fn tool_result(id: &str, text: &str) -> serde_json::Value {
        json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": id, "is_error": true, "content": text}]}})
    }

    fn transcript(home: &Path, name: &str, rows: &[serde_json::Value], tail: &str) -> PathBuf {
        let dir = home.join(".claude/projects/p");
        std::fs::create_dir_all(&dir).unwrap();
        let mut bytes = Vec::new();
        for row in rows {
            serde_json::to_writer(&mut bytes, row).unwrap();
            bytes.push(b'\n');
        }
        bytes.extend_from_slice(tail.as_bytes());
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn replay_in(home: &Path) -> (String, Result<(), String>) {
        replay_roots(home, Vec::new())
    }

    fn replay_roots(home: &Path, root: Vec<PathBuf>) -> (String, Result<(), String>) {
        let args = ReplayArgs {
            provider: ReplayProvider::Claude,
            root,
            days: 7,
        };
        let mut out = Vec::new();
        let result = replay_to(&args, home, &mut out);
        (String::from_utf8(out).unwrap(), result)
    }

    fn field<'a>(line: &'a str, name: &str) -> &'a str {
        let prefix = format!("{name}=");
        line.split_whitespace()
            .find_map(|pair| pair.strip_prefix(prefix.as_str()))
            .unwrap_or_else(|| panic!("{name} missing from {line}"))
    }

    #[test]
    fn interrupt_placeholder_then_real_result_replays_clean_but_a_changed_unit_stays_blocked() {
        let home = tempfile::tempdir().unwrap();
        let placeholder = "[Tool call interrupted: the session ended before this call's result \
                           was recorded]";
        transcript(
            home.path(),
            "a.jsonl",
            &[
                tool_result("t", placeholder),
                tool_result("t", "Exit code 137"),
            ],
            "",
        );
        let (line, result) = replay_in(home.path());
        assert_eq!(result, Ok(()), "{line}");
        assert_eq!(field(&line, "scope"), "derive");
        assert_eq!(field(&line, "status"), "CLEAN");
        assert_eq!(
            (field(&line, "blocked"), field(&line, "records")),
            ("0", "2")
        );

        transcript(
            home.path(),
            "b.jsonl",
            &[assistant("m", "first"), assistant("m", "changed")],
            "",
        );
        let (line, result) = replay_in(home.path());
        assert_eq!(field(&line, "status"), "BLOCKED");
        assert_eq!(
            (field(&line, "blocked"), field(&line, "checked")),
            ("1", "2")
        );
        assert_eq!(result, Err("o replay: status BLOCKED".into()));
    }

    #[test]
    fn a_torn_last_line_is_left_out_and_the_complete_prefix_still_derives() {
        let home = tempfile::tempdir().unwrap();
        transcript(
            home.path(),
            "a.jsonl",
            &[assistant("m", "done")],
            r#"{"type":"assistant","uuid":"#,
        );
        let (line, result) = replay_in(home.path());
        assert_eq!(result, Ok(()), "{line}");
        assert_eq!(field(&line, "records"), "1");
        assert_eq!(field(&line, "partial_tails"), "1");
        assert_eq!(field(&line, "blocked"), "0");

        // A file holding only an unfinished first record gave the deriver nothing to check.
        let empty = tempfile::tempdir().unwrap();
        transcript(empty.path(), "a.jsonl", &[], r#"{"type":"assistant","#);
        let (line, result) = replay_in(empty.path());
        assert_eq!(field(&line, "status"), "NO_DATA", "{line}");
        assert_eq!(field(&line, "records"), "0");
        assert_eq!(result, Err("o replay: status NO_DATA".into()));
    }

    #[test]
    fn a_named_root_that_is_gone_is_unread_and_overlapping_roots_count_each_file_once() {
        let home = tempfile::tempdir().unwrap();
        transcript(home.path(), "a.jsonl", &[assistant("m", "x")], "");
        let projects = home.path().join(".claude/projects");
        let roots = vec![projects.clone(), projects.join("p"), projects.clone()];
        let (line, result) = replay_roots(home.path(), roots.clone());
        assert_eq!(result, Ok(()), "{line}");
        assert_eq!((field(&line, "files"), field(&line, "records")), ("1", "1"));

        let gone = [roots, vec![home.path().join("gone")]].concat();
        let (line, result) = replay_roots(home.path(), gone);
        assert_eq!(field(&line, "status"), "INCOMPLETE", "{line}");
        assert_eq!(field(&line, "missing"), "1");
        assert_eq!(result, Err("o replay: status INCOMPLETE".into()));
    }

    #[test]
    fn no_target_is_no_data_and_unread_targets_are_never_counted_as_checked() {
        let home = tempfile::tempdir().unwrap();
        let (line, result) = replay_in(home.path());
        assert_eq!(field(&line, "status"), "NO_DATA", "absent root: {line}");
        assert_eq!(result, Err("o replay: status NO_DATA".into()));

        let good = transcript(home.path(), "a.jsonl", &[assistant("m", "x")], "");
        std::fs::remove_file(&good).unwrap();
        let (line, result) = replay_in(home.path());
        assert_eq!(field(&line, "status"), "NO_DATA", "{line}");
        assert_eq!(result, Err("o replay: status NO_DATA".into()));

        transcript(home.path(), "a.jsonl", &[assistant("m", "x")], "");
        let dir = home.path().join(".claude/projects/p");
        std::os::unix::fs::symlink(dir.join("gone"), dir.join("dangling.jsonl")).unwrap();
        std::os::unix::fs::symlink(&dir, dir.join("a-directory.jsonl")).unwrap();
        let (line, result) = replay_in(home.path());
        assert_eq!(field(&line, "status"), "INCOMPLETE", "{line}");
        assert_eq!(field(&line, "checked"), "1");
        assert_eq!(field(&line, "missing"), "1");
        assert_eq!(field(&line, "read_failures"), "1");
        assert_eq!(result, Err("o replay: status INCOMPLETE".into()));
    }

    #[test]
    fn the_report_and_errors_carry_counters_only_never_transcript_text_or_paths() {
        let home = tempfile::tempdir().unwrap();
        let rows = [
            assistant(SECRET, &format!("body {SECRET}")),
            assistant(SECRET, &format!("changed {SECRET}")),
        ];
        transcript(
            home.path(),
            &format!("{SECRET}.jsonl"),
            &rows,
            &format!("{SECRET} not json\n{{\"{SECRET}\":"),
        );
        let (line, result) = replay_in(home.path());
        let error = result.unwrap_err();
        assert_eq!(field(&line, "status"), "BLOCKED", "{line}");
        for text in [line.as_str(), error.as_str()] {
            assert!(!text.contains(SECRET), "{text}");
            assert!(!text.contains(home.path().to_str().unwrap()), "{text}");
        }

        let outside = tempfile::tempdir().unwrap();
        let args = ReplayArgs {
            provider: ReplayProvider::Claude,
            root: vec![outside.path().to_path_buf()],
            days: 7,
        };
        let mut out = Vec::new();
        let error = replay_to(&args, home.path(), &mut out).unwrap_err();
        assert!(out.is_empty());
        assert!(!error.contains(outside.path().to_str().unwrap()), "{error}");

        // A transcript link leading out of the home is refused before it is opened.
        let linked = tempfile::tempdir().unwrap();
        let away = transcript(outside.path(), "away.jsonl", &[assistant("m", "x")], "");
        let dir = linked.path().join(".claude/projects");
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(away, dir.join("link.jsonl")).unwrap();
        let (line, result) = replay_in(linked.path());
        assert_eq!(field(&line, "status"), "INCOMPLETE", "{line}");
        assert_eq!(
            (field(&line, "read_failures"), field(&line, "records")),
            ("1", "0")
        );
        assert!(result.is_err());
    }
}
