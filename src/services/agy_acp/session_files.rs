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

pub(super) const HOME_KEY: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

pub(super) fn profile_dir(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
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

pub fn is_native_session_id(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|uuid| uuid.get_version_num() == 4 && id.len() == 36)
}
