//! Durable identities for frames whose visible bytes are the ordinary user prompt.
use crate::services::tui_o::shadow::capture::{file_identity, stat};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[cfg(test)]
mod checked_tests;
mod compat;
#[cfg(test)]
mod compat_tests;
#[cfg(all(test, unix))]
mod input_notice_memo_tests;
mod ledger_path;
pub mod notice_owner;
pub mod state_measure;
pub mod v2;
use v2::native::same_file_at_path;

pub const CAPACITY: usize = 4096;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Event {
    key: String,
    row: Option<String>,
    kind: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    id: String,
    provider: String,
    session: String,
    path: PathBuf,
    file: [u64; 2],
    offset: u64,
    author: String,
    hash: String,
    body_hash: String,
    class_hash: String,
    header: String,
    #[serde(default)]
    screen_prefix: String,
    events: Vec<Event>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    append: Option<serde_json::Value>,
}

#[derive(Default, Serialize, Deserialize)]
struct Store {
    entries: Vec<Entry>,
}

fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn fold(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn screen_prefix(frame: &str) -> String {
    let folded = fold(frame);
    let header = folded
        .find(']')
        .map_or(0, |end| folded[..=end].chars().count());
    folded.chars().take(256.max(header + 1)).collect()
}

pub(super) fn class_inner(text: &str) -> Option<&str> {
    let rest = text.trim().strip_prefix("<pasted_content id=\"")?;
    let (id, rest) = rest.split_at_checked(4)?;
    id.bytes()
        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        .then_some(())?;
    rest.strip_prefix("\">\n")?
        .strip_suffix(&format!("\n</pasted_content id=\"{id}\">"))
}

fn class_hashes(text: &str) -> Vec<String> {
    let text = text.trim();
    std::iter::once(hash(text))
        .chain(class_inner(text).map(|inner| hash(inner.trim())))
        .collect()
}

fn path() -> Result<PathBuf, String> {
    ledger_path::current(crate::config::runtime_root)
}

fn read(path: &Path) -> Result<Store, String> {
    compat::read_legacy(path)
}

/// What a non-scoped reader matches against: the V1 store, or a V2 history's owned entries.
fn readable(path: &Path) -> Result<std::sync::Arc<Store>, String> {
    if let Some(store) = v2::reader::unscoped_store(path)? {
        return Ok(store);
    }
    read(path).map(std::sync::Arc::new)
}

fn file_id(meta: &stat::Metadata) -> [u64; 2] {
    file_identity(meta).into()
}

pub fn validate_prepared_frame(
    (provider, session, nonce): (&str, &str, &str),
    path: &Path,
    offset: u64,
    frame: &str,
) -> Result<(), String> {
    let c = v2::context().ok_or("frame registration outside a channel attempt")?;
    let source = c.source()?;
    (c.matching_source(nonce, path, frame).is_some()
        && source.provider == provider
        && source.target["owner"] == session
        && offset >= source.offset)
        .then_some(())
        .ok_or_else(|| "adapter registration differs from prepared attempt".into())
}

pub fn matches_prepared_frame(id: &str, path: &Path, frame: &str) -> bool {
    v2::context().is_some_and(|c| c.matching_source(id, path, frame).is_some())
}

pub fn matches_prepared_frame_at(id: &str, path: &Path, offset: u64, frame: &str) -> bool {
    v2::context().is_some_and(|c| {
        c.matching_source(id, path, frame)
            .is_some_and(|source| offset >= source.offset)
    })
}

pub(crate) fn known(frame: &str) -> bool {
    // A rolled-back binary still recognizes frames a V2 history records; it never rewrites them.
    let hashes = class_hashes(frame);
    if let Some(known) = path().ok().and_then(|p| v2::reader::known(&p, &hashes)) {
        return known;
    }
    let Some(store) = path().ok().and_then(|path| read(&path).ok()) else {
        return false;
    };
    store
        .entries
        .iter()
        .any(|entry| hashes.contains(&entry.class_hash))
}

pub enum ObservedAttempt {
    Known(String),
    Pending,
    None,
}

pub(crate) fn observed_attempt(
    provider: &str,
    session: &str,
    prompts: &[String],
    row: Option<&str>,
) -> ObservedAttempt {
    observed_at(path(), provider, session, prompts, row)
}

/// Preserves unreadable evidence as an error; `logical_session` names the recorded input owner.
pub fn observed_attempt_checked(
    provider: &str,
    logical_session: &str,
    prompts: &[String],
    row: Option<&str>,
) -> Result<ObservedAttempt, String> {
    observed_at_checked(path(), provider, logical_session, prompts, row, || {})
}

fn observed_at(
    path: Result<PathBuf, String>,
    provider: &str,
    session: &str,
    prompts: &[String],
    row: Option<&str>,
) -> ObservedAttempt {
    observed_at_checked(path, provider, session, prompts, row, || {}).unwrap_or_else(|_| {
        let plain = prompts
            .iter()
            .flat_map(|prompt| std::iter::once(prompt.trim()).chain(class_inner(prompt)))
            .any(|prompt| {
                prompt
                    .trim()
                    .strip_prefix("[User: ")
                    .and_then(|rest| rest.split_once(']'))
                    .and_then(|(head, _)| super::untagged(head).0.strip_suffix(')'))
                    .and_then(|head| head.rsplit_once(" (ID: "))
                    .is_some_and(|(name, author)| {
                        !name.is_empty()
                            && !author.is_empty()
                            && author.bytes().all(|byte| byte.is_ascii_digit())
                    })
            });
        if plain {
            ObservedAttempt::Pending
        } else {
            ObservedAttempt::None
        }
    })
}

fn observed_at_checked(
    path: Result<PathBuf, String>,
    provider: &str,
    session: &str,
    prompts: &[String],
    row: Option<&str>,
    on_materialize: impl FnMut(),
) -> Result<ObservedAttempt, String> {
    if let Some(observed) = v2::scoped_observed(provider, session, prompts) {
        return Ok(observed);
    }
    let hashes: Vec<_> = prompts
        .iter()
        .flat_map(|prompt| class_hashes(prompt))
        .collect();
    let store = v2::reader::observed_store(&path?, provider, session, &hashes, on_materialize)?;
    let matching = |entry: &Entry| {
        entry.provider == provider && entry.session == session && hashes.contains(&entry.class_hash)
    };
    if let Some(row) = row
        && let Some(entry) = store.entries.iter().find(|entry| {
            matching(entry)
                && entry
                    .events
                    .iter()
                    .any(|event| event.row.as_deref() == Some(row))
        })
    {
        return Ok(ObservedAttempt::Known(entry.id.clone()));
    }
    Ok(if store.entries.iter().any(matching) {
        ObservedAttempt::Pending
    } else {
        ObservedAttempt::None
    })
}

/// Who took a native row that carries a registered frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowOwner {
    /// A non-meta user row: the attempt opened its own turn.
    User(String),
    /// A queued command the running turn took for the attempt.
    Command(String),
    /// No attempt registered before the row carries it.
    None,
    /// The transcript cannot be read now, so nothing is decided.
    Unread,
}

/// One row that took a frame: its byte offset, uuid, class hashes and whether it is a user row.
#[derive(Clone)]
struct Taken {
    offset: u64,
    uuid: String,
    hashes: Vec<String>,
    user: bool,
}

/// The rows after `from` that take a human frame: non-meta user rows and queued prompt commands.
fn taken_rows(path: &Path, file: [u64; 2], from: u64) -> Option<Vec<Taken>> {
    use std::io::{BufRead, Seek, SeekFrom};
    let mut handle = std::fs::File::open(path).ok()?;
    same_file_at_path(file_id(&stat::file(&handle).ok()?), file).then_some(())?;
    handle.seek(SeekFrom::Start(from)).ok()?;
    let mut reader = std::io::BufReader::new(handle);
    let (mut rows, mut line, mut at) = (Vec::new(), Vec::new(), from);
    while reader.read_until(b'\n', &mut line).ok()? > 0 {
        let offset = at;
        at += line.len() as u64;
        let record: serde_json::Value = match line.ends_with(b"\n") {
            true => serde_json::from_slice(&line).unwrap_or_default(),
            false => serde_json::Value::Null,
        };
        line.clear();
        if let Some(taken) = taken_record(&record, offset) {
            rows.push(taken);
        }
    }
    Some(rows)
}

fn taken_text(record: &serde_json::Value) -> Option<String> {
    match record["type"].as_str() {
        Some("user")
            if record["isMeta"] != true
                && !crate::services::tui_o::shadow::identity::record_is_compact_summary(record) =>
        {
            match &record["message"]["content"] {
                serde_json::Value::String(text) => Some(text.clone()),
                serde_json::Value::Array(blocks) => blocks
                    .iter()
                    .map(|block| (block["type"] == "text").then(|| block["text"].as_str()))
                    .collect::<Option<Option<Vec<_>>>>()
                    .flatten()
                    .map(|texts| texts.join("\n")),
                _ => None,
            }
        }
        Some("attachment") if record["attachment"]["type"] == "queued_command" => {
            record["attachment"]["prompt"].as_str().map(str::to_string)
        }
        _ => None,
    }
}

fn taken_record(record: &serde_json::Value, offset: u64) -> Option<Taken> {
    let text = taken_text(record)?;
    let uuid = record["uuid"].as_str()?;
    Some(Taken {
        offset,
        uuid: uuid.into(),
        hashes: class_hashes(&text),
        user: record["type"] == "user",
    })
}

/// The attempt `row` took: a receipt's own row, else same-frame rows paired with attempts in
/// registration order, read afresh each time so rescans and later identical inputs agree.
pub fn row_owner(provider: &str, session: &str, prompts: &[String], row: &str) -> RowOwner {
    let Ok(store) = path().and_then(|path| readable(&path)) else {
        return RowOwner::Unread;
    };
    let hashes: Vec<_> = prompts.iter().flat_map(|p| class_hashes(p)).collect();
    owner_in(&store, (provider, session), &hashes, row)
}

fn owner_in(
    store: &Store,
    (provider, session): (&str, &str),
    hashes: &[String],
    row: &str,
) -> RowOwner {
    let same = |entry: &&Entry| {
        entry.provider == provider && entry.session == session && hashes.contains(&entry.class_hash)
    };
    let mut files: Vec<(&Path, [u64; 2])> = Vec::new();
    for entry in store.entries.iter().filter(same) {
        if !files.contains(&(entry.path.as_path(), entry.file)) {
            files.push((entry.path.as_path(), entry.file));
        }
    }
    for (path, file) in files {
        let mut entries: Vec<&Entry> = (store.entries.iter().filter(same))
            .filter(|entry| entry.path == path && same_file_at_path(entry.file, file))
            .collect();
        entries.sort_by_key(|entry| entry.offset);
        let from = entries.first().map_or(0, |entry| entry.offset);
        let Some(rows) = taken_rows(path, file, from) else {
            return RowOwner::Unread;
        };
        let Some(this) = rows.iter().find(|taken| taken.uuid == row) else {
            continue;
        };
        return match pair(&entries, &rows, row) {
            Some(entry) if this.user => RowOwner::User(entry.id.clone()),
            Some(entry) => RowOwner::Command(entry.id.clone()),
            None => RowOwner::None,
        };
    }
    RowOwner::None
}

/// The entry that took `row`: the one whose receipt names it, else the earliest free entry each
/// earlier unreceipted row did not take.
fn pair<'a>(entries: &[&'a Entry], rows: &[Taken], row: &str) -> Option<&'a Entry> {
    let receipt = |entry: &Entry, uuid: &str| {
        (entry.events.iter()).any(|event| {
            matches!(event.kind.as_str(), "user" | "command") && event.row.as_deref() == Some(uuid)
        })
    };
    if let Some(entry) = entries.iter().find(|entry| receipt(entry, row)) {
        return Some(entry);
    }
    // An entry a receipt paired with another row takes no other row.
    let mut free: Vec<&Entry> = (entries.iter().copied())
        .filter(|entry| !rows.iter().any(|taken| receipt(entry, &taken.uuid)))
        .collect();
    for taken in rows
        .iter()
        .filter(|taken| !entries.iter().any(|e| receipt(e, &taken.uuid)))
    {
        let at = free.iter().position(|entry| {
            entry.offset <= taken.offset && taken.hashes.contains(&entry.class_hash)
        });
        let Some(at) = at else {
            continue;
        };
        let entry = free.remove(at);
        if taken.uuid == row {
            return Some(entry);
        }
    }
    None
}

#[cfg(any(test, feature = "test-support"))]
pub fn receipt_row(id: &str, transcript: &Path) -> Option<String> {
    // A V2 history's owned entries hold what a non-scoped writer recorded there.
    let store = readable(&path().ok()?).ok()?;
    store
        .entries
        .iter()
        .find(|entry| entry.id == id && entry.path == transcript)?
        .events
        .iter()
        .find_map(|event| event.row.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(label: &str) -> (tempfile::TempDir, PathBuf, String, String) {
        let root = tempfile::tempdir().unwrap();
        let transcript = root.path().join("native.jsonl");
        std::fs::write(&transcript, "").unwrap();
        let session = format!("{label}-{}", uuid::Uuid::new_v4());
        let frame = super::super::idle("ann", "720101", &session);
        (root, transcript, session, frame)
    }

    fn assert_replayed(session: &str, frame: &str) {
        use crate::services::tui_prompt_dedupe::{
            PromptObservation, observe_prompt_by_tmux_with_entry_id_at,
        };
        let wrapped =
            format!("<pasted_content id=\"dfd9\">\n{frame}\n</pasted_content id=\"dfd9\">");
        let forms = [
            frame.to_string(),
            wrapped.clone(),
            format!("\n\n{wrapped}\n"),
        ];
        for (index, form) in forms.iter().enumerate() {
            assert!(known(form), "replay form {index}");
            assert!(matches!(
                observed_attempt("claude", session, std::slice::from_ref(form), None),
                ObservedAttempt::Pending
            ));
            assert_eq!(
                observe_prompt_by_tmux_with_entry_id_at(
                    "claude",
                    session,
                    form,
                    Some(&format!("replay-row-{index}")),
                    chrono::Utc::now()
                ),
                PromptObservation::InjectedSteer,
                "actual observer replay form {index}"
            );
        }
        assert!(super::super::opens_inject(frame));
        assert!(!super::super::opens_inject(session));
        assert!(matches!(
            observed_attempt("claude", session, &[session.to_string()], None),
            ObservedAttempt::None
        ));
        for foreign in [
            format!("{frame}\n</pasted_content id=\"dfd9\">"),
            wrapped.replace(
                "</pasted_content id=\"dfd9\">",
                "</pasted_content id=\"aaaa\">",
            ),
            format!("{frame}\nforeign input"),
            wrapped.replace(frame, &format!("foreign input\n{frame}")),
            format!("{wrapped}\n{wrapped}"),
            frame.replace("(ID: 720101)", "(ID: 720102)"),
        ] {
            assert!(!known(&foreign), "foreign input is not our exact frame");
            assert!(matches!(
                observed_attempt("claude", session, std::slice::from_ref(&foreign), None),
                ObservedAttempt::None
            ));
            assert!(!matches!(
                observe_prompt_by_tmux_with_entry_id_at(
                    "claude",
                    session,
                    &foreign,
                    None,
                    chrono::Utc::now()
                ),
                PromptObservation::InjectedSteer | PromptObservation::InjectedDeferred
            ));
        }
    }

    #[test]
    fn durable_frame_replay_is_injected_and_headerless_human_is_not() {
        let _runtime = crate::config::TestRuntimeRootGuard::new();
        if let Ok(probe) = std::env::var("ADK_TEST_FRAME_REPLAY_ONLY") {
            let (session, frame): (String, String) = serde_json::from_str(&probe).unwrap();
            assert_replayed(&session, &frame);
            return;
        }
        let (_root, transcript, session, frame) = setup("claude-replay");
        v2::seed_old_entry(
            ("claude", &session, "ca720101", "720101"),
            &transcript,
            0,
            &frame,
        )
        .unwrap();
        assert_replayed(&session, &frame);
        let persisted = readable(&path().unwrap()).unwrap();
        let entry = persisted
            .entries
            .iter()
            .find(|entry| entry.id == "ca720101" && entry.path == transcript)
            .unwrap();
        assert_eq!(entry.author, "720101");
        assert_eq!(entry.body_hash, hash(&session));
        assert_ne!(entry.hash, entry.body_hash);
        assert!(
            known(&frame),
            "classification reloads durable state without a process registry"
        );
        let restarted = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "services::tui_input::human_frame::history::tests::durable_frame_replay_is_injected_and_headerless_human_is_not",
                "--nocapture",
            ])
            .env("ADK_TEST_FRAME_LEDGER_PATH", path().unwrap())
            .env(
                "ADK_TEST_FRAME_REPLAY_ONLY",
                serde_json::to_string(&(&session, &frame)).unwrap(),
            )
            .output()
            .unwrap();
        assert!(
            restarted.status.success(),
            "fresh-process observer failed: {}{}",
            String::from_utf8_lossy(&restarted.stdout),
            String::from_utf8_lossy(&restarted.stderr)
        );
        assert!(
            String::from_utf8_lossy(&restarted.stdout).contains("1 passed"),
            "fresh-process replay test was not selected"
        );
    }

    #[test]
    fn codex_receipt_identity_selects_each_identical_attempt_and_replays_its_own_entry() {
        use crate::services::tui_prompt_dedupe::{
            PromptObservation, observe_codex_prompt_in_turn_at,
        };
        let _runtime = crate::config::TestRuntimeRootGuard::new();
        let (_root, transcript, session, frame) = setup("codex-order");
        for (offset, id) in ["ca720102", "ca720103"].into_iter().enumerate() {
            std::fs::write(&transcript, vec![b'\n'; offset]).unwrap();
            let owner = ("codex", session.as_str(), id, "720101");
            v2::seed_old_entry(owner, &transcript, offset as u64, &frame).unwrap();
        }
        v2::seed_old_receipt("ca720102", "codex", "row-a").unwrap();
        v2::seed_old_receipt("ca720103", "codex", "row-b").unwrap();
        let observed = |row: &str| {
            observed_attempt("codex", &session, std::slice::from_ref(&frame), Some(row))
        };
        for (row, id) in [("row-a", "ca720102"), ("row-b", "ca720103")] {
            assert!(matches!(observed(row), ObservedAttempt::Known(known) if known == id));
        }
        assert!(matches!(observed("unknown-row"), ObservedAttempt::Pending));
        for row in ["row-a", "row-b", "unknown-row", "row-a"] {
            assert_eq!(
                observe_codex_prompt_in_turn_at(
                    &session,
                    &frame,
                    Some(row),
                    Some("target"),
                    chrono::Utc::now()
                ),
                PromptObservation::InjectedDeferred,
                "a row of an older release's input never opens a direct turn"
            );
        }
    }
}
