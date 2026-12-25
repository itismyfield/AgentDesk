// Ported from pingdotgg/t3code (MIT): apps/server/src/provider/acp/AntigravitySessionFiles.ts

use std::ffi::OsString;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

use uuid::Uuid;

/// Opens agy's session database without writing to it or waiting long on its lock.
pub(super) fn open_read_only(path: &Path) -> rusqlite::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection = Connection::open_with_flags(path, flags)?;
    connection.busy_timeout(Duration::from_millis(100))?;
    Ok(connection)
}

/// `root/segments…` when every segment is a real directory and the last a real file (or
/// directory); a link or other foreign entry anywhere on the way is refused.
pub(super) fn managed_path(
    root: &Path,
    segments: &[&str],
    file: bool,
) -> Option<(PathBuf, Metadata)> {
    let mut path = root.to_path_buf();
    for (index, segment) in segments.iter().enumerate() {
        path.push(segment);
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if index + 1 == segments.len() {
            return (if file { meta.is_file() } else { meta.is_dir() }).then_some((path, meta));
        }
        if !meta.is_dir() {
            return None;
        }
    }
    None
}

pub const HOME_KEY: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

pub fn profile_dir(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    if ["GEMINI_HOME", "GEMINI_CLI_HOME"]
        .into_iter()
        .any(|key| env(key).is_some_and(|value| !value.is_empty()))
    {
        return None;
    }
    let home = PathBuf::from(env(HOME_KEY)?);
    home.is_absolute().then(|| home.join(".gemini"))
}

pub fn conversations_root(profile: &Path) -> PathBuf {
    profile.join("antigravity-acp").join("brain")
}

pub fn transcript_path(profile: &Path, session: &str) -> Option<PathBuf> {
    is_native_session_id(session).then(|| {
        let logs = Path::new(session).join(".system_generated").join("logs");
        conversations_root(profile)
            .join(logs)
            .join("transcript.jsonl")
    })
}

#[cfg(any(test, feature = "test-support"))]
pub fn record_conversation_for_tests(profile: &Path, id: &str, cwd: &Path, title: &str) -> PathBuf {
    let transcript = transcript_path(profile, id).unwrap();
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(&transcript, "{}\n").unwrap();
    let db = Connection::open(profile.join("antigravity-acp/conversation_summaries.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS conversation_summaries (conversation_id text PRIMARY KEY,
             title text NOT NULL DEFAULT '', preview text NOT NULL DEFAULT '',
             last_modified_time datetime NOT NULL, workspace_uris text NOT NULL,
             parent_conversation_id text NOT NULL DEFAULT '')",
    )
    .unwrap();
    let folders = serde_json::json!([url::Url::from_file_path(cwd).unwrap()]).to_string();
    db.execute(
        "INSERT INTO conversation_summaries
             (conversation_id, title, last_modified_time, workspace_uris)
         VALUES (?1, ?2, '2026-12-24 23:45:27.851877654+00:00', ?3)",
        [id, title, &folders],
    )
    .unwrap();
    transcript
}

pub fn is_native_session_id(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|uuid| uuid.get_version_num() == 4 && id.len() == 36)
}
