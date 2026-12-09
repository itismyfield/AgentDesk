//! A Herdr Claude turn a delivered stop met before any reply: Claude Code puts the input back in
//! the composer and records no interrupt marker, so the turn's own records never end it.

use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::time::Duration;

use crate::services::provider::cancel_token_claude_interrupt::HerdrInterruptState;

/// How long after its Escape an unanswered turn is read as stopped; a reply in the window keeps it.
pub const QUIET: Duration = Duration::from_secs(10);

/// The turn's first own record and the prompt it recorded, when nothing answered it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unanswered {
    pub start: u64,
    pub prompt: Option<String>,
}

/// From the first record stamped at or after the input to `len`: the turn while it holds at most
/// its own prompt and no reply, tool, result, interrupt or second prompt. A torn record is none.
pub fn read(
    file: &mut std::fs::File,
    submitted_at: chrono::DateTime<chrono::Utc>,
    len: u64,
) -> Option<Unanswered> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut reader = BufReader::new(file.take(len));
    let (mut line, mut offset, mut turn) = (Vec::new(), 0u64, None::<Unanswered>);
    while offset < len {
        line.clear();
        let read = reader.read_until(b'\n', &mut line).ok()?;
        if read == 0 || line.last() != Some(&b'\n') {
            return None;
        }
        let at = offset;
        offset += read as u64;
        let Ok(record) = serde_json::from_slice::<serde_json::Value>(&line) else {
            if turn.is_some() && !line.trim_ascii().is_empty() {
                return None;
            }
            continue;
        };
        if turn.is_none() {
            let stamped = record.get("timestamp").and_then(serde_json::Value::as_str);
            let own = stamped
                .and_then(|stamp| chrono::DateTime::parse_from_rfc3339(stamp).ok())
                .is_some_and(|stamp| stamp >= submitted_at);
            if !own {
                continue;
            }
            turn = Some(Unanswered {
                start: at,
                prompt: None,
            });
        }
        let turn = turn.as_mut()?;
        if !quiet_record(&record, &mut turn.prompt)? {
            return None;
        }
    }
    turn
}

/// `Some(true)` for a record that leaves the turn unanswered; a first prompt is kept in `prompt`.
fn quiet_record(record: &serde_json::Value, prompt: &mut Option<String>) -> Option<bool> {
    let kind = record.get("type").and_then(serde_json::Value::as_str);
    match kind {
        Some("assistant" | "result") => Some(false),
        Some("system") => {
            Some(record.get("subtype").and_then(serde_json::Value::as_str) != Some("turn_duration"))
        }
        Some("user") => {
            let meta = record.get("isMeta").and_then(serde_json::Value::as_bool) == Some(true);
            if meta || crate::services::tui_prompt_dedupe::is_claude_compact_summary(record) {
                return Some(true);
            }
            let text = prompt_text(record)?;
            let marker = crate::services::tui_turn_state::envelope_is_turn_end_terminator(
                &crate::services::provider::ProviderKind::Claude,
                record,
            );
            if marker || prompt.is_some() {
                return Some(false);
            }
            *prompt = Some(text);
            Some(true)
        }
        _ => Some(true),
    }
}

/// A user record's typed text; a tool result is no prompt and reads as `None`.
fn prompt_text(record: &serde_json::Value) -> Option<String> {
    match record.pointer("/message/content")? {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Array(blocks) => {
            let text = |block: &serde_json::Value| block.get("type") == Some(&"text".into());
            if !blocks.iter().all(text) {
                return None;
            }
            let texts = blocks
                .iter()
                .filter_map(|block| block.get("text")?.as_str());
            Some(texts.collect::<Vec<_>>().join("\n"))
        }
        _ => None,
    }
}

/// Whether this turn's stop Escape left at least [`QUIET`] ago and the transcript, read whole to
/// `read_to`, still holds the turn unanswered from `start`.
pub fn settles(state: &HerdrInterruptState, transcript: &str, start: u64, read_to: u64) -> bool {
    let sent = state.stop_sent.get();
    if !sent.is_some_and(|sent| sent.elapsed() >= QUIET) {
        return false;
    }
    let Some(submitted_at) = state.turn_start.get().and_then(|turn| turn.submitted_at) else {
        return false;
    };
    let Ok(mut file) = std::fs::File::open(transcript) else {
        return false;
    };
    let len = file.metadata().map(|meta| meta.len()).ok();
    len == Some(read_to)
        && read(&mut file, submitted_at, read_to).is_some_and(|turn| turn.start == start)
}

/// Text as the composer shows it back: line endings and trailing blanks never decide a match.
pub fn normalized(text: &str) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    lines.join("\n").trim_matches('\n').to_owned()
}

/// A stop admission settled: the transcript file's (dev, ino), the settled range's end and the
/// stopped turn's own prompt, the input Claude puts back in the composer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settlement {
    pub file: (u64, u64),
    pub end: u64,
    pub prompt: Option<String>,
}

type SettledMap = std::collections::HashMap<std::path::PathBuf, Settlement>;

/// Admitted unanswered stops by transcript. Its lock is held across each disk write, so memory
/// and disk change together and a late write never lands over a newer one.
static SETTLED: std::sync::LazyLock<std::sync::Mutex<SettledMap>> =
    std::sync::LazyLock::new(Default::default);

fn settled_map() -> std::sync::MutexGuard<'static, SettledMap> {
    SETTLED.lock().unwrap_or_else(|e| e.into_inner())
}

fn file_identity(meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

/// The settlement kept beside the session files, so a restarted daemon still reads it.
pub fn record_file(key: &std::path::Path) -> std::path::PathBuf {
    use sha2::{Digest, Sha256};
    let digest = format!("{:x}", Sha256::digest(key.as_os_str().as_encoded_bytes()));
    let dir = crate::services::tmux_common::agentdesk_temp_dir();
    std::path::Path::new(&dir).join(format!("claude-unanswered-stop-{}.json", &digest[..32]))
}

/// Writes the settlement, or with `None` a record that no settlement stands.
fn store(key: &std::path::Path, settled: Option<&Settlement>) -> Result<(), String> {
    let body = match settled {
        Some(settled) => serde_json::json!({"path": key, "dev": settled.file.0,
            "ino": settled.file.1, "end": settled.end, "prompt": settled.prompt}),
        None => serde_json::json!({"path": key, "cleared": true}),
    };
    let record = record_file(key);
    let written = crate::domain::atomic_write::prepare(&record, &body.to_string())
        .and_then(|prepared| prepared.publish());
    written.map(|_| ()).map_err(|failure| {
        tracing::warn!(path = %record.display(), error = %failure.error, "unanswered stop settlement not kept on disk");
        failure.error.to_string()
    })
}

fn load(key: &std::path::Path) -> Option<Settlement> {
    let text = std::fs::read_to_string(record_file(key)).ok()?;
    let body: serde_json::Value = serde_json::from_str(&text).ok()?;
    let field = |name: &str| body.get(name).and_then(serde_json::Value::as_u64);
    if body.get("path").and_then(serde_json::Value::as_str) != key.to_str() {
        return None;
    }
    Some(Settlement {
        file: (field("dev")?, field("ino")?),
        end: field("end")?,
        prompt: body
            .get("prompt")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
    })
}

/// Ends the settlement `expected`, read before its turn was seen to move on. A newer settlement
/// recorded meanwhile is the current one and stays, in memory and on disk.
fn forget(key: &std::path::Path, expected: &Settlement) {
    let mut map = settled_map();
    let on_disk = || load(key);
    let current = match map.get(key) {
        Some(settled) => Some(settled.clone()),
        None => on_disk(),
    };
    if current.as_ref() != Some(expected) {
        return;
    }
    map.remove(key);
    // A cleared record that did not land leaves the old one, which its own turn ends again.
    let _ = store(key, None);
}

/// Withdraws a settlement whose abort admission did not keep.
pub fn forget_settled(path: &std::path::Path, expected: &Settlement) {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    forget(&key, expected);
}

/// Admission took a stop that met its turn unanswered at `end` of `file`. A failed disk write never
/// costs the abort: the settlement still stands in memory. Readiness then spends that turn's fence.
pub fn record_settled(
    path: &std::path::Path,
    file: (u64, u64),
    end: u64,
    prompt: Option<String>,
) -> Settlement {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let settled = Settlement { file, end, prompt };
    {
        let mut map = settled_map();
        let _ = store(&key, Some(&settled));
        map.insert(key, settled.clone());
    }
    crate::services::claude_tui::readiness::settle_unanswered_stop(path, end);
    settled
}

/// What the transcript holds after a settled stop's end.
enum After {
    Quiet,
    /// A record not yet written whole: nothing is decided until it is.
    Torn,
    Turn,
}

/// The settled stop's end while the same file holds after it only records that start no turn;
/// a completed prompt, reply or result after it ends the settlement for good.
pub fn settled_end(path: &std::path::Path) -> Option<u64> {
    settled(path).map(|settled| settled.end)
}

/// The standing settlement of `path`, kept in memory or, after a restart, on disk.
pub fn settled(path: &std::path::Path) -> Option<Settlement> {
    let key = std::fs::canonicalize(path).ok()?;
    let settled = {
        let mut map = settled_map();
        match map.get(&key) {
            Some(settled) => settled.clone(),
            None => {
                let settled = load(&key)?;
                map.insert(key.clone(), settled.clone());
                settled
            }
        }
    };
    let after = (|| {
        let mut opened = std::fs::File::open(&key).ok()?;
        let meta = opened.metadata().ok()?;
        if file_identity(&meta) != Some(settled.file) || meta.len() < settled.end {
            return Some(After::Turn);
        }
        opened.seek(SeekFrom::Start(settled.end)).ok()?;
        let mut after = Vec::new();
        opened.read_to_end(&mut after).ok()?;
        let mut torn = false;
        for line in after.split_inclusive(|byte| *byte == b'\n') {
            if line.last() != Some(&b'\n') {
                torn = true;
            } else if starts_turn(&String::from_utf8_lossy(line)) {
                return Some(After::Turn);
            }
        }
        Some(if torn { After::Torn } else { After::Quiet })
    })();
    match after? {
        After::Quiet => Some(settled),
        After::Torn => None,
        After::Turn => {
            forget(&key, &settled);
            None
        }
    }
}

/// A record after a settled stop that belongs to a turn; unparsable text counts as one.
fn starts_turn(line: &str) -> bool {
    if line.trim().is_empty() {
        return false;
    }
    let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
        return true;
    };
    let field = |key: &str| record.get(key).and_then(serde_json::Value::as_str);
    match field("type") {
        Some("user" | "assistant" | "result") => true,
        Some("system") => field("subtype") == Some("scheduled_task_fire"),
        _ => false,
    }
}

/// A Claude transcript's turn state, read as idle while a settled stop is its last turn.
pub fn or_idle(
    path: &std::path::Path,
    read: fn(&std::path::Path) -> crate::services::tui_turn_state::TuiTurnState,
) -> crate::services::tui_turn_state::TuiTurnState {
    match settled_end(path) {
        Some(_) => crate::services::tui_turn_state::TuiTurnState::Idle,
        None => read(path),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedExecution, HostedLocation, HostedOwner, HostedState, SourceRef,
    };
    use crate::services::claude::herdr_turn::composer::run_ready;
    use crate::services::claude_tui::host_input::InputRun;
    use crate::services::claude_tui::input::TuiInputAction;
    use crate::services::session_host::herdr_socket_rig_tests::{
        HerdrRig, KEY, NODE, PANE, SESSION,
    };
    use crate::services::session_host::{HerdrTarget, herdr_endpoints};
    use crate::services::tui_turn_state::{
        TuiTurnState, observe_claude_jsonl_running_turn_state, observe_claude_jsonl_turn_state,
    };
    use std::io::Write;

    const NONCE: &str = "00112233445566778899aabbccddee81";

    fn bound_target(rig: &HerdrRig, logical: &str) -> HerdrTarget {
        let owner = HostedOwner {
            provider: "claude".into(),
            discord_token_hash: "hash".into(),
            channel_id: "1".into(),
            logical_key: logical.into(),
            owner_node: NODE.into(),
            runtime_root: "test".into(),
        };
        let record = HostedExecution {
            schema: 1,
            state: HostedState::Bound,
            execution_nonce: NONCE.into(),
            owner,
            location: Some(HostedLocation {
                host: "herdr".into(),
                execution_node: NODE.into(),
                endpoint_config_key: KEY.into(),
                socket_addr: rig.socket().display().to_string(),
                named_session: SESSION.into(),
                pane_id: PANE.into(),
            }),
            expected: Some(rig.expected(NONCE)),
            source_ref: SourceRef {
                runtime_root: "test".into(),
                channel: "1".into(),
                provider: "claude".into(),
                logical_key: logical.into(),
                execution_nonce: NONCE.into(),
                initial_source: None,
                baseline_event_seq: None,
            },
        };
        herdr_endpoints().target(&record).unwrap()
    }

    fn append(path: &std::path::Path, records: &[serde_json::Value]) {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        for record in records {
            writeln!(file, "{record}").unwrap();
        }
    }

    /// After a stop settled an unanswered turn, readiness and both turn-state readers see the
    /// session idle, and the first and second inputs each go in through the composer wait.
    #[test]
    fn a_settled_unanswered_stop_lets_the_next_inputs_through() {
        use serde_json::json;
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let rig = HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        let context = rig.context(NONCE);
        rig.run_provider(&context, false);
        let logical = "unanswered-stop-next-input";
        std::fs::write(
            crate::services::tmux_common::session_temp_path(logical, "host_kind"),
            "herdr",
        )
        .unwrap();
        let target = bound_target(&rig, logical);
        let _admission = crate::services::herdr_admission::force_for_test(
            crate::services::herdr_admission::Admission::new(
                true,
                Some(root.path().join("no-stop")),
            ),
        );
        let wait = &crate::services::claude::herdr_turn::composer::READY_WAIT_FOR_TESTS;
        wait.with(|budget| budget.set(Some(Duration::from_millis(500))));
        let border = "─".repeat(52);
        let empty = format!(
            "\n\n{border}\n❯ \n{border}\n  🤖 Opus(H) │ 7% │ MCP: 2\n  ⏵⏵ bypass permissions on (shift+tab to cycle)"
        );
        rig.answer(
            "pane.read",
            json!({"type":"pane_read", "read":{"pane_id":PANE, "source":"recent_unwrapped",
                "text":empty, "revision":1, "truncated":false}}),
        );
        let plan = [
            TuiInputAction::PasteBuffer("input".into()),
            TuiInputAction::Enter,
        ];
        let path = root.path().join("unanswered-stop.jsonl");
        crate::services::claude_tui::readiness::test_support::pre_source(logical, &path);
        let reply = json!({"type":"assistant","message":{"content":"done"}});
        let end = json!({"type":"system","subtype":"turn_duration"});
        append(&path, &[reply.clone(), end.clone()]);
        // The stopped turn's own input took the composer and left only its prompt behind.
        assert_eq!(
            run_ready(logical, &path, &target, &plan, None),
            InputRun::Applied
        );
        let prompt = json!({"type":"user","message":{"role":"user","content":"[User: a] 멈춰"}});
        append(
            &path,
            &[
                prompt.clone(),
                json!({"type":"system","subtype":"api_request"}),
            ],
        );
        assert_eq!(
            observe_claude_jsonl_turn_state(&path),
            TuiTurnState::UserSubmitted
        );

        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(&path).unwrap();
        record_settled(&path, (meta.dev(), meta.ino()), meta.len(), None);
        // A daemon restart loses what it held in memory; the settlement still stands.
        settled_map().clear();
        assert_eq!(observe_claude_jsonl_turn_state(&path), TuiTurnState::Idle);
        assert_eq!(
            observe_claude_jsonl_running_turn_state(&path),
            TuiTurnState::Idle
        );
        assert!(crate::services::claude_tui::readiness::observe(logical, Some(&path)).is_some());
        let sends = rig.sends().len();
        assert_eq!(
            run_ready(logical, &path, &target, &plan, None),
            InputRun::Applied
        );
        assert_eq!(rig.sends().len(), sends + 2, "the first input goes in");

        // Its prompt ends the settlement; its reply makes room for the second input.
        append(&path, &[prompt]);
        assert_eq!(settled_end(&path), None);
        assert_eq!(
            observe_claude_jsonl_turn_state(&path),
            TuiTurnState::UserSubmitted
        );
        append(&path, &[reply, end]);
        assert_eq!(
            run_ready(logical, &path, &target, &plan, None),
            InputRun::Applied
        );
        assert_eq!(rig.sends().len(), sends + 4, "the second input goes in");
        wait.with(|budget| budget.set(None));
    }

    /// A housekeeping record still being written after a settled stop leaves the settlement in
    /// place; only a completed record that starts a turn ends it, on disk as well.
    #[test]
    fn a_torn_record_after_a_settled_stop_never_ends_the_settlement() {
        use std::os::unix::fs::MetadataExt;
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let path = root.path().join("torn-after-stop.jsonl");
        let prompt = serde_json::json!({"type":"user","message":{"role":"user","content":"멈춰"}});
        append(&path, std::slice::from_ref(&prompt));
        let meta = std::fs::metadata(&path).unwrap();
        record_settled(&path, (meta.dev(), meta.ino()), meta.len(), None);
        let write = |text: &str| {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            file.write_all(text.as_bytes()).unwrap();
        };

        write(r#"{"type":"permission-mode","permissionMode":"#);
        assert_eq!(settled_end(&path), None, "a torn record is not read yet");
        write("\"bypassPermissions\"}\n");
        assert_eq!(settled_end(&path), Some(meta.len()));
        settled_map().clear();
        assert_eq!(
            settled_end(&path),
            Some(meta.len()),
            "the disk record holds it"
        );

        append(&path, &[prompt]);
        assert_eq!(settled_end(&path), None);
        settled_map().clear();
        assert_eq!(settled_end(&path), None, "the disk record went with it");
    }

    /// A later turn's settlement outlives a late end of the earlier one: an observer that read
    /// turn A and only then ends it never erases turn B's settlement, in memory or on disk.
    #[test]
    fn a_late_end_of_an_earlier_settlement_never_erases_a_later_one() {
        use std::os::unix::fs::MetadataExt;
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let path = root.path().join("two-stops.jsonl");
        let prompt = |text: &str| serde_json::json!({"type":"user","message":{"role":"user","content":text}});
        append(&path, &[prompt("[User: a] 하나")]);
        let meta = std::fs::metadata(&path).unwrap();
        let file = (meta.dev(), meta.ino());
        let a = record_settled(&path, file, meta.len(), Some("[User: a] 하나".into()));
        append(&path, &[prompt("[User: a] 둘")]);
        let end = std::fs::metadata(&path).unwrap().len();
        let b = record_settled(&path, file, end, Some("[User: a] 둘".into()));

        let key = std::fs::canonicalize(&path).unwrap();
        forget(&key, &a);
        settled_map().clear();
        assert_eq!(
            load(&key),
            Some(b.clone()),
            "turn B's settlement stays on disk"
        );
        assert_eq!(settled(&path), Some(b));
    }

    /// After a settled stop a pane with no composer box to read (absent, garbled, or only leftover
    /// confirm text) holds no input, live or on a held input's recheck; a read person's draft under
    /// a stash marker stays held with no key sent.
    #[test]
    fn an_unread_pane_after_a_settled_stop_never_holds_the_next_input() {
        use crate::services::claude_tui::busy_inject::Screen;
        let read = |text: &str| {
            serde_json::json!({"type":"pane_read", "read":{"pane_id":PANE,
                "source":"recent_unwrapped", "text":text, "revision":1, "truncated":false}})
        };
        let border = "─".repeat(52);
        let stashed = format!(
            "\n\n{border}\n❯ 사람 초안 B\n{border}\n  🤖 Opus(H) │ 7% │ MCP: 2\n  › stashed (ctrl+s to restore)"
        );
        let cases = [
            ("none", serde_json::json!({"type":"ok"}), true),
            (
                "garbled",
                read("unparseable pane without prompt or border"),
                true,
            ),
            (
                "confirm",
                read("earlier output\n  Press Enter to confirm"),
                true,
            ),
            ("stashed", read(&stashed), false),
        ];
        for (case, pane, passes) in cases {
            let (screen, run, keys) = after_settled_stop(case, pane);
            if passes {
                assert_eq!(
                    (screen, run, keys),
                    (Screen::Ready, InputRun::Applied, 2),
                    "{case}"
                );
            } else {
                assert_eq!((screen, keys), (Screen::Unknown, 0), "{case}");
                assert_ne!(run, InputRun::Applied, "{case}");
            }
        }
    }

    /// Once a stop settled and the pane answers `pane`: a held input's recheck, then the next
    /// input's run, and the keys both sent.
    fn after_settled_stop(
        case: &str,
        pane: serde_json::Value,
    ) -> (
        crate::services::claude_tui::busy_inject::Screen,
        InputRun,
        usize,
    ) {
        use serde_json::json;
        use std::os::unix::fs::MetadataExt;
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let rig = HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        let context = rig.context(NONCE);
        rig.run_provider(&context, false);
        let logical = &format!("unanswered-stop-unread-{case}");
        std::fs::write(
            crate::services::tmux_common::session_temp_path(logical, "host_kind"),
            "herdr",
        )
        .unwrap();
        let target = bound_target(&rig, logical);
        let _admission = crate::services::herdr_admission::force_for_test(
            crate::services::herdr_admission::Admission::new(
                true,
                Some(root.path().join("no-stop")),
            ),
        );
        let wait = &crate::services::claude::herdr_turn::composer::READY_WAIT_FOR_TESTS;
        wait.with(|budget| budget.set(Some(Duration::from_millis(500))));
        let border = "─".repeat(52);
        let screen = |input: &str| {
            let text = format!(
                "\n\n{border}\n❯ {input}\n{border}\n  🤖 Opus(H) │ 7% │ MCP: 2\n  ⏵⏵ bypass permissions on (shift+tab to cycle)"
            );
            json!({"type":"pane_read", "read":{"pane_id":PANE, "source":"recent_unwrapped",
                "text":text, "revision":1, "truncated":false}})
        };
        rig.answer("pane.read", screen(""));
        let plan = [
            TuiInputAction::PasteBuffer("input".into()),
            TuiInputAction::Enter,
        ];
        let path = root.path().join(format!("unread-{case}.jsonl"));
        crate::services::claude_tui::readiness::test_support::pre_source(logical, &path);
        append(
            &path,
            &[
                json!({"type":"assistant","message":{"content":"done"}}),
                json!({"type":"system","subtype":"turn_duration"}),
            ],
        );
        assert_eq!(
            run_ready(logical, &path, &target, &plan, None),
            InputRun::Applied
        );
        let sent = "[User: a] 멈춰";
        append(
            &path,
            &[
                json!({"type":"user","message":{"role":"user","content":sent}}),
                json!({"type":"system","subtype":"api_request"}),
            ],
        );
        let meta = std::fs::metadata(&path).unwrap();
        record_settled(
            &path,
            (meta.dev(), meta.ino()),
            meta.len(),
            Some(sent.into()),
        );
        settled_map().clear();

        let sends = rig.sends().len();
        rig.answer("pane.read", pane);
        let recheck = crate::services::claude::herdr_turn::first_input::held_input_screen(
            logical, &target, false, NONCE, &path, &path,
        );
        let run = run_ready(logical, &path, &target, &plan, None);
        wait.with(|budget| budget.set(None));
        (recheck, run, rig.sends().len() - sends)
    }

    /// A settled stop whose own prompt is still in the composer, as when the cleanup could not read
    /// the pane, does not hold the next input: that exact text is cleared and the input goes in.
    #[test]
    fn the_next_input_clears_a_settled_stops_own_prompt_left_in_the_composer() {
        use serde_json::json;
        use std::os::unix::fs::MetadataExt;
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let rig = HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        let context = rig.context(NONCE);
        rig.run_provider(&context, false);
        let logical = "unanswered-stop-left-prompt";
        std::fs::write(
            crate::services::tmux_common::session_temp_path(logical, "host_kind"),
            "herdr",
        )
        .unwrap();
        let target = bound_target(&rig, logical);
        let _admission = crate::services::herdr_admission::force_for_test(
            crate::services::herdr_admission::Admission::new(
                true,
                Some(root.path().join("no-stop")),
            ),
        );
        let wait = &crate::services::claude::herdr_turn::composer::READY_WAIT_FOR_TESTS;
        wait.with(|budget| budget.set(Some(Duration::from_millis(500))));
        let border = "─".repeat(52);
        let screen = |input: &str| {
            let text = format!(
                "\n\n{border}\n❯ {input}\n{border}\n  🤖 Opus(H) │ 7% │ MCP: 2\n  ⏵⏵ bypass permissions on (shift+tab to cycle)"
            );
            json!({"type":"pane_read", "read":{"pane_id":PANE, "source":"recent_unwrapped",
                "text":text, "revision":1, "truncated":false}})
        };
        rig.answer("pane.read", screen(""));
        let plan = [
            TuiInputAction::PasteBuffer("input".into()),
            TuiInputAction::Enter,
        ];
        let path = root.path().join("left-prompt.jsonl");
        crate::services::claude_tui::readiness::test_support::pre_source(logical, &path);
        append(
            &path,
            &[
                json!({"type":"assistant","message":{"content":"done"}}),
                json!({"type":"system","subtype":"turn_duration"}),
            ],
        );
        assert_eq!(
            run_ready(logical, &path, &target, &plan, None),
            InputRun::Applied
        );
        let sent = "[User: a] 멈춰";
        append(
            &path,
            &[
                json!({"type":"user","message":{"role":"user","content":sent}}),
                json!({"type":"system","subtype":"api_request"}),
            ],
        );
        let meta = std::fs::metadata(&path).unwrap();
        record_settled(
            &path,
            (meta.dev(), meta.ino()),
            meta.len(),
            Some(sent.into()),
        );
        settled_map().clear();

        // An unreadable pane gets no Backspace.
        let sends = rig.sends().len();
        rig.answer("pane.read", json!({"type":"ok"}));
        use crate::services::claude::herdr_stop_restored::{self as restored, Restored};
        assert_eq!(
            restored::clear_settled(&path, &restored::pane(&target)),
            Some(Restored::Unread)
        );
        assert_eq!(rig.sends().len(), sends, "no Backspace on an unread pane");
        // A cancelled input neither reads the pane nor clears it.
        rig.answer("pane.read", screen(sent));
        let cancel = crate::services::provider::CancelToken::new();
        cancel
            .cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let reads = |rig: &HerdrRig| {
            let requests = rig.requests();
            requests
                .iter()
                .filter(|request| request["method"] == "pane.read")
                .count()
        };
        let before = reads(&rig);
        assert!(matches!(
            run_ready(logical, &path, &target, &plan, Some(&cancel)),
            InputRun::Cancelled { .. }
        ));
        assert_eq!((reads(&rig), rig.sends().len()), (before, sends));

        rig.answer_after_send("pane.read", screen(""));
        assert_eq!(
            run_ready(logical, &path, &target, &plan, None),
            InputRun::Applied
        );
        assert_eq!(
            rig.sends().len(),
            sends + 3,
            "the left prompt is cleared, then the input goes in"
        );
        wait.with(|budget| budget.set(None));
    }

    /// Input, recorded prompt, UserPromptSubmit fence, then a stop settling the turn unanswered:
    /// the next two inputs go in without waiting on that spent fence.
    #[test]
    fn a_settled_stop_spends_the_fence_its_own_submit_hook_raised() {
        use crate::services::claude_tui::{hook_server::HookEventKind, readiness};
        use crate::services::tui_prompt_dedupe::{self, TuiRuntimeBinding, binding_context};
        use serde_json::json;
        use std::os::unix::fs::MetadataExt;
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        readiness::initialize();
        let rig = HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        let logical = format!("unanswered-stop-hook-{}", uuid::Uuid::new_v4().simple());
        let native = uuid::Uuid::new_v4().to_string();
        let projects = root.path().join("projects");
        let path = projects.join("workspace").join(format!("{native}.jsonl"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let rows = |rows: &[serde_json::Value]| {
            let rows: Vec<_> = rows
                .iter()
                .map(|row| {
                    let mut row = row.clone();
                    row["sessionId"] = json!(native);
                    row
                })
                .collect();
            append(&path, &rows);
        };
        let reply = json!({"type":"assistant","message":{"role":"assistant",
            "content":[{"type":"text","text":"done"}]}});
        let end = json!({"type":"system","subtype":"turn_duration"});
        rows(&[reply.clone(), end.clone()]);
        let context: binding_context::BindingContext = serde_json::from_value(json!({
            "schema":1,"provider":"claude","created_at":chrono::Utc::now(),"execution_nonce":NONCE,
            "tmux_session":logical,"channel_id":1,"owner_runtime_root":"test","host":null,
            "expected_native_session_id":native,"launch_mode":"resume","provider_root":projects
        }))
        .unwrap();
        let launch = binding_context::PreparedIncarnation::create(context.clone()).unwrap();
        rig.run_provider(&launch.path, false);
        for (marker, value) in [("host_kind", "herdr"), ("spawn_nonce", NONCE)] {
            let marker = crate::services::tmux_common::session_temp_path(&logical, marker);
            std::fs::write(marker, value).unwrap();
        }
        let target = bound_target(&rig, &logical);
        let _admission = crate::services::herdr_admission::force_for_test(
            crate::services::herdr_admission::Admission::new(
                true,
                Some(root.path().join("no-stop")),
            ),
        );
        let hook = |kind: HookEventKind, payload: serde_json::Value| {
            readiness::note_hook(
                "claude",
                &kind,
                &logical,
                &payload,
                Some(&context),
                Some(chrono::Utc::now()),
                false,
            );
        };
        hook(
            HookEventKind::SessionStart,
            json!({"session_id":native,"transcript_path":path,"source":"resume"}),
        );
        tui_prompt_dedupe::register_tmux_runtime_binding(
            &logical,
            TuiRuntimeBinding {
                runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
                output_path: path.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(native.clone()),
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        let wait = &crate::services::claude::herdr_turn::composer::READY_WAIT_FOR_TESTS;
        wait.with(|budget| budget.set(Some(Duration::from_millis(500))));
        let border = "─".repeat(52);
        let empty = format!(
            "\n\n{border}\n❯ \n{border}\n  🤖 Opus(H) │ 7% │ MCP: 2\n  ⏵⏵ bypass permissions on (shift+tab to cycle)"
        );
        rig.answer(
            "pane.read",
            json!({"type":"pane_read", "read":{"pane_id":PANE, "source":"recent_unwrapped",
                "text":empty, "revision":1, "truncated":false}}),
        );
        let plan = [
            TuiInputAction::PasteBuffer("input".into()),
            TuiInputAction::Enter,
        ];
        assert_eq!(
            run_ready(&logical, &path, &target, &plan, None),
            InputRun::Applied
        );
        let prompt = json!({"type":"user","message":{"role":"user","content":"[User: a] 멈춰"}});
        rows(std::slice::from_ref(&prompt));
        hook(
            HookEventKind::UserPromptSubmit,
            json!({"session_id":native,"transcript_path":path}),
        );
        // The stop met the turn with its prompt as the last record: the fence is at the end.
        let meta = std::fs::metadata(&path).unwrap();
        record_settled(
            &path,
            (meta.dev(), meta.ino()),
            meta.len(),
            Some("[User: a] 멈춰".into()),
        );

        let sends = rig.sends().len();
        assert_eq!(
            run_ready(&logical, &path, &target, &plan, None),
            InputRun::Applied,
            "the first input after the stop"
        );
        assert_eq!(rig.sends().len(), sends + 2);
        rows(&[prompt]);
        hook(
            HookEventKind::UserPromptSubmit,
            json!({"session_id":native,"transcript_path":path}),
        );
        rows(&[reply, end]);
        assert_eq!(
            run_ready(&logical, &path, &target, &plan, None),
            InputRun::Applied,
            "the second input after the stop"
        );
        assert_eq!(rig.sends().len(), sends + 4);
        wait.with(|budget| budget.set(None));
        tui_prompt_dedupe::clear_tmux_runtime_binding(&logical);
    }
}
