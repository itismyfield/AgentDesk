use crate::services::agent_protocol::claude_record::{ClaudeKind as Kind, ClaudeRecord};
use crate::services::session_host::agentdesk_temp_dir;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::time::Duration;

use crate::services::provider::cancel_token_claude_interrupt::HostedInterruptState;

pub const QUIET: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unanswered {
    pub start: u64,
    pub prompt: Option<String>,
}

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

fn quiet_record(record: &serde_json::Value, prompt: &mut Option<String>) -> Option<bool> {
    let row = ClaudeRecord::new(record);
    match row.kind {
        Kind::Assistant | Kind::Result | Kind::TurnDuration => Some(false),
        Kind::User => {
            if row.meta || row.compact_summary {
                return Some(true);
            }
            let text = prompt_text(row.content)?;
            if row.turn_end() || prompt.is_some() {
                return Some(false);
            }
            *prompt = Some(text);
            Some(true)
        }
        _ => Some(true),
    }
}

fn prompt_text(content: &serde_json::Value) -> Option<String> {
    match content {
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

pub fn settles(state: &HostedInterruptState, transcript: &str, start: u64, read_to: u64) -> bool {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settlement {
    pub file: (u64, u64),
    pub end: u64,
}

type SettledMap = std::collections::HashMap<std::path::PathBuf, Settlement>;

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

pub fn record_file(key: &std::path::Path) -> std::path::PathBuf {
    use sha2::{Digest, Sha256};
    let digest = format!("{:x}", Sha256::digest(key.as_os_str().as_encoded_bytes()));
    let dir = agentdesk_temp_dir();
    std::path::Path::new(&dir).join(format!("claude-unanswered-stop-{}.json", &digest[..32]))
}

fn store(key: &std::path::Path, settled: Option<&Settlement>) -> Result<(), String> {
    let body = match settled {
        Some(settled) => serde_json::json!({"path": key, "dev": settled.file.0,
            "ino": settled.file.1, "end": settled.end}),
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
    })
}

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
    let _ = store(key, None);
}

#[cfg(any(test, feature = "test-support"))]
pub fn record_settled(path: &std::path::Path, file: (u64, u64), end: u64) -> Settlement {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let settled = Settlement { file, end };
    {
        let mut map = settled_map();
        let _ = store(&key, Some(&settled));
        map.insert(key, settled.clone());
    }
    settled
}

enum After {
    Quiet,
    Torn,
    Turn,
}

pub fn settled_end(path: &std::path::Path) -> Option<u64> {
    settled(path).map(|settled| settled.end)
}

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
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    use crate::services::claude::hosted_turn::composer::when_idle;
    use crate::services::claude_tui::host_input::HostedPane;
    use crate::services::claude_tui::host_input::InputRun;
    use crate::services::provider::ProviderKind;
    use crate::services::session_host::session_temp_path;
    use crate::services::session_host::{
        HostKind,
        registry::{CoreExecution, session_core_rig_tests::FakeCore},
    };
    use crate::services::tui_turn_state::{
        TuiTurnState, observe_claude_jsonl_running_turn_state, observe_claude_jsonl_turn_state,
    };
    use std::io::Write;

    const NONCE: &str = "00112233445566778899aabbccddee81";

    fn bound_target(
        rig: &FakeCore,
        logical: &str,
    ) -> (
        crate::config::session_hosts::ForcedSessionHosts,
        CoreExecution,
    ) {
        let mut owner = test_support::owner("1");
        owner.logical_key = logical.to_owned();
        let mut row = test_support::record(&owner, NONCE, HostedState::Bound);
        let hosts = rig.take_over(&mut row, &[]);
        (hosts, CoreExecution::of(&row).unwrap())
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

    #[test]
    fn a_settled_unanswered_stop_lets_the_next_inputs_through() {
        use serde_json::json;
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
        let rig = FakeCore::start(HostKind::HerdrCore);
        let logical = "unanswered-stop-next-input";
        std::fs::write(session_temp_path(logical, "host_kind"), "herdr_core").unwrap();
        let (_hosts, target) = bound_target(&rig, logical);
        let _admission = crate::services::hosted_admission::force_for_test(
            crate::services::hosted_admission::Admission::new(
                true,
                Some(root.path().join("no-stop")),
            ),
        );
        let wait = &crate::services::claude::hosted_turn::composer::READY_WAIT_FOR_TESTS;
        wait.with(|budget| budget.set(Some(Duration::from_millis(500))));
        let send = || target.paste(&ProviderKind::Claude, "input");
        let path = root.path().join("unanswered-stop.jsonl");
        crate::services::claude_tui::readiness::test_support::pre_source(logical, &path);
        let reply = json!({"type":"assistant","message":{"content":"done"}});
        let end = json!({"type":"system","subtype":"turn_duration"});
        append(&path, &[reply.clone(), end.clone()]);
        assert_eq!(when_idle(logical, &path, None, send), InputRun::Applied);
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
        record_settled(&path, (meta.dev(), meta.ino()), meta.len());
        settled_map().clear();
        assert_eq!(observe_claude_jsonl_turn_state(&path), TuiTurnState::Idle);
        assert_eq!(
            observe_claude_jsonl_running_turn_state(&path),
            TuiTurnState::Idle
        );
        assert!(crate::services::claude_tui::readiness::observe(logical, Some(&path)).is_some());
        let sends = rig.world().sessions[0].typed.len();
        assert_eq!(when_idle(logical, &path, None, send), InputRun::Applied);
        assert_eq!(
            rig.world().sessions[0].typed.len(),
            sends + 1,
            "the first input goes in"
        );

        append(&path, &[prompt]);
        assert_eq!(settled_end(&path), None);
        assert_eq!(
            observe_claude_jsonl_turn_state(&path),
            TuiTurnState::UserSubmitted
        );
        append(&path, &[reply, end]);
        assert_eq!(when_idle(logical, &path, None, send), InputRun::Applied);
        assert_eq!(
            rig.world().sessions[0].typed.len(),
            sends + 2,
            "the second input goes in"
        );
        wait.with(|budget| budget.set(None));
    }

    #[test]
    fn a_torn_record_after_a_settled_stop_never_ends_the_settlement() {
        use std::os::unix::fs::MetadataExt;
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let path = root.path().join("torn-after-stop.jsonl");
        let prompt = serde_json::json!({"type":"user","message":{"role":"user","content":"멈춰"}});
        append(&path, std::slice::from_ref(&prompt));
        let meta = std::fs::metadata(&path).unwrap();
        record_settled(&path, (meta.dev(), meta.ino()), meta.len());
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
        let a = record_settled(&path, file, meta.len());
        append(&path, &[prompt("[User: a] 둘")]);
        let end = std::fs::metadata(&path).unwrap().len();
        let b = record_settled(&path, file, end);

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

    #[test]
    fn a_stop_clears_only_the_prompt_that_claude_put_back() {
        use crate::services::claude::hosted_stop_restored::clear_put_back;
        use serde_json::json;
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
        let rig = FakeCore::start(HostKind::HerdrCore);
        let logical = "unanswered-stop-put-back";
        std::fs::write(session_temp_path(logical, "host_kind"), "herdr_core").unwrap();
        let (_hosts, target) = bound_target(&rig, logical);
        let _admission = crate::services::hosted_admission::force_for_test(
            crate::services::hosted_admission::Admission::new(
                true,
                Some(root.path().join("no-stop")),
            ),
        );
        let submitted_at = chrono::Utc::now();
        let user = |text: &str| {
            json!({"type":"user","timestamp":chrono::Utc::now(),
                "message":{"role":"user","content":[{"type":"text","text":text}]}})
        };
        let path = root.path().join("put-back.jsonl");
        append(&path, &[user("[User: a] 멈춰")]);
        let clear = || {
            let path = path.to_str().unwrap();
            clear_put_back(&target, logical, path, submitted_at)
        };
        assert_eq!(clear(), Some(InputRun::Applied));
        let sends = rig.world().sessions[0].keys.clone();
        assert!(!sends.is_empty());

        append(&path, &[user("[Request interrupted by user]")]);
        assert_eq!(clear(), None, "the composer holds a person's draft");
        assert_eq!(rig.world().sessions[0].keys, sends);
    }
}
