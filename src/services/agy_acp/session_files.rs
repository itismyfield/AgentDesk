// Ported from pingdotgg/t3code (MIT): apps/server/src/provider/acp/AntigravitySessionFiles.ts

use std::ffi::OsString;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

use uuid::Uuid;

pub(super) fn open_read_only(path: &Path) -> rusqlite::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection = Connection::open_with_flags(path, flags)?;
    connection.busy_timeout(Duration::from_millis(100))?;
    Ok(connection)
}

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

pub fn agy_profile() -> Option<PathBuf> {
    let login = crate::config::test_instance::environment::provider_home("antigravity").ok()?;
    profile_dir(|key| match &login {
        Some(home) => (key == HOME_KEY).then(|| home.into()),
        None => std::env::var_os(key),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Folder {
    Own,
    Shared,
}

impl Folder {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Own => "antigravity-acp",
            Self::Shared => "antigravity-cli",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        FOLDERS.into_iter().find(|folder| folder.name() == name)
    }
}

pub(super) fn log_path(folder: &Path, session: &str, log: &str) -> Option<PathBuf> {
    let logs = Path::new("brain")
        .join(session)
        .join(".system_generated/logs");
    is_native_session_id(session).then(|| folder.join(logs).join(log))
}

const FOLDERS: [Folder; 2] = [Folder::Shared, Folder::Own];

fn transcripts(profile: &Path, session: &str) -> impl Iterator<Item = PathBuf> {
    FOLDERS.into_iter().filter_map(move |folder| {
        log_path(&profile.join(folder.name()), session, "transcript.jsonl")
    })
}

pub fn transcript_path(profile: &Path, session: &str) -> Option<PathBuf> {
    let known = transcripts(profile, session).find(|path| path.is_file());
    known.or_else(|| transcripts(profile, session).last())
}

pub fn is_transcript(path: &Path, session: &str) -> bool {
    transcripts(Path::new(""), session).any(|expected| path.ends_with(expected))
}

pub fn homes(profile: &Path, session: &str) -> Vec<Folder> {
    let kept = |folder: &Folder| {
        let folder = profile.join(folder.name());
        let database = folder.join("conversations").join(format!("{session}.db"));
        let log = log_path(&folder, session, "transcript.jsonl");
        log.is_some_and(|log| log.is_file() || database.is_file())
    };
    FOLDERS.into_iter().filter(kept).collect()
}

pub struct Conversation {
    pub id: String,
    pub cwd: String,
    pub title: String,
}

pub fn conversations(profile: &Path, folder: Folder) -> rusqlite::Result<Vec<Conversation>> {
    let summaries = [folder.name(), "conversation_summaries.db"];
    let Some((path, _)) = managed_path(profile, &summaries, true) else {
        return Ok(Vec::new());
    };
    let db = open_read_only(&path)?;
    let mut query = db.prepare(
        "SELECT conversation_id, COALESCE(NULLIF(TRIM(title), ''), preview), workspace_uris
         FROM conversation_summaries WHERE parent_conversation_id = ''
         ORDER BY last_modified_time DESC",
    )?;
    let rows = query.query_map([], |row| {
        let (id, title, folders): (String, String, String) =
            (row.get(0)?, row.get(1)?, row.get(2)?);
        let cwd = conversation_folder(&folders).filter(|_| is_native_session_id(&id));
        Ok(cwd.map(|cwd| Conversation { id, cwd, title }))
    })?;
    rows.filter_map(Result::transpose).collect()
}

fn conversation_folder(uris: &str) -> Option<String> {
    let uris: Vec<String> = serde_json::from_str(uris).ok()?;
    let folder = |uri: &String| url::Url::parse(uri).ok()?.to_file_path().ok();
    let folders: Vec<PathBuf> = uris.iter().map(folder).collect::<Option<_>>()?;
    let (first, aliases) = folders.split_first()?;
    let real = |path: &PathBuf| std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
    let same = aliases.iter().all(|alias| real(alias) == real(first));
    same.then(|| first.to_str().map(str::to_owned))?
}

#[cfg(any(test, feature = "test-support"))]
pub fn record_conversation_for_tests(
    profile: &Path,
    id: &str,
    cwds: &[&Path],
    title: &str,
) -> PathBuf {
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
    let folders: Vec<_> = cwds
        .iter()
        .map(|cwd| String::from(url::Url::from_file_path(cwd).unwrap()))
        .collect();
    let folders = serde_json::to_string(&folders).unwrap();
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

pub fn presence(profile: &Path, id: &str) -> PathBuf {
    profile
        .join(Folder::Shared.name())
        .join("presence")
        .join(format!("{id}.lock"))
}

pub fn open_conversation(profile: &Path, paths: Vec<PathBuf>) -> Option<String> {
    let profile = profile.canonicalize().ok()?;
    let mut ids = std::collections::BTreeSet::new();
    for path in paths {
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let id = name.strip_suffix(".lock").unwrap_or(name);
        if is_native_session_id(id)
            && (path == presence(&profile, id)
                || FOLDERS
                    .into_iter()
                    .any(|f| path == profile.join(f.name()).join("brain").join(id)))
        {
            ids.insert(id.to_owned());
        }
    }
    (ids.len() == 1).then(|| ids.pop_first())?
}
