// Ported from pingdotgg/t3code (MIT): apps/server/src/provider/acp/AntigravitySessionFiles.ts

//! Removes a closed session's files from agy's profile, only when the session's recorded
//! workspace proves it was ours.

use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};

use serde_json::Value;
use uuid::Uuid;

// Field numbers from the runtime's TrajectoryMetadata proto in trajectory_metadata_blob.
const TRAJECTORY_WORKSPACES: u64 = 1;
const WORKSPACE_URI: u64 = 1;
const TRAJECTORY_SESSION_ID: u64 = 6;
const TRAJECTORY_WORKSPACE_URIS: u64 = 7;
/// Larger metadata blobs are not read.
pub const MAX_METADATA_BLOB_BYTES: usize = 1024 * 1024;

const DATABASE_SUFFIXES: [&str; 5] = [".db", ".db-wal", ".db-shm", ".db-journal", ".meta"];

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

/// The length-delimited fields of one protobuf message; `None` for a malformed message.
pub fn proto_fields(bytes: &[u8]) -> Option<Vec<(u64, &[u8])>> {
    let mut fields = Vec::new();
    let mut offset = 0usize;
    let varint = |offset: &mut usize| -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = *bytes.get(*offset)?;
            *offset += 1;
            value |= u64::from(byte & 0x7f).checked_shl(shift)?;
            if byte < 0x80 {
                return Some(value);
            }
        }
        None
    };
    while offset < bytes.len() {
        let key = varint(&mut offset)?;
        match key % 8 {
            0 => {
                varint(&mut offset)?;
            }
            1 => offset += 8,
            5 => offset += 4,
            2 => {
                let length = usize::try_from(varint(&mut offset)?).ok()?;
                let end = offset
                    .checked_add(length)
                    .filter(|end| *end <= bytes.len())?;
                fields.push((key / 8, &bytes[offset..end]));
                offset = end;
            }
            _ => return None,
        }
    }
    (offset <= bytes.len()).then_some(fields)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ownership {
    pub session_id: Option<String>,
    pub workspace_uris: Vec<String>,
}

pub fn decode_trajectory_ownership(blob: &[u8]) -> Option<Ownership> {
    let text = |value: &[u8]| std::str::from_utf8(value).ok().map(|s| s.trim().to_owned());
    let mut ownership = Ownership::default();
    for (field, value) in proto_fields(blob)? {
        match field {
            TRAJECTORY_SESSION_ID if ownership.session_id.is_none() => {
                let id = text(value)?;
                if !id.is_empty() {
                    ownership.session_id = Some(id);
                }
            }
            TRAJECTORY_WORKSPACES => {
                for (nested, value) in proto_fields(value)? {
                    let uri = if nested == WORKSPACE_URI {
                        text(value)?
                    } else {
                        continue;
                    };
                    if !uri.is_empty() {
                        ownership.workspace_uris.push(uri);
                    }
                }
            }
            TRAJECTORY_WORKSPACE_URIS => {
                let uri = text(value)?;
                if !uri.is_empty() {
                    ownership.workspace_uris.push(uri);
                }
            }
            _ => {}
        }
    }
    Some(ownership)
}

/// The workspace paths a session's single metadata row names, if it is this session's.
pub fn database_workspace_paths(session: &str, blob: &[u8]) -> Option<Vec<PathBuf>> {
    if blob.len() > MAX_METADATA_BLOB_BYTES {
        return None;
    }
    let ownership = decode_trajectory_ownership(blob)?;
    if ownership.workspace_uris.is_empty()
        || ownership
            .session_id
            .as_deref()
            .is_some_and(|id| id != session)
    {
        return None;
    }
    ownership
        .workspace_uris
        .iter()
        .map(|uri| {
            let url = url::Url::parse(uri)
                .ok()
                .filter(|url| url.scheme() == "file" && !encoded_separator(url.path()))?;
            url.to_file_path().ok()
        })
        .collect()
}

/// Like Node's `fileURLToPath`, an encoded path separator is refused rather than decoded.
fn encoded_separator(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    path.contains("%2f") || (cfg!(windows) && path.contains("%5c"))
}

/// The workspaces named by the database's single small metadata row; any other shape proves nothing.
fn database_workspaces(profile: &Path, session: &str) -> Option<Vec<PathBuf>> {
    let name = format!("{session}.db");
    let (path, _) = managed_path(profile, &["antigravity-acp", "conversations", &name], true)?;
    let connection = open_read_only(&path).ok()?;
    let mut rows = connection
        .prepare(
            "SELECT CASE WHEN length(data) <= ?1 THEN data END FROM trajectory_metadata_blob LIMIT 2",
        )
        .ok()?;
    let blobs = rows
        .query_map([MAX_METADATA_BLOB_BYTES as i64], |row| {
            Ok(match row.get_ref(0)? {
                ValueRef::Blob(blob) => Some(blob.to_vec()),
                _ => None,
            })
        })
        .ok()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .ok()?;
    match blobs.as_slice() {
        [Some(blob)] => database_workspace_paths(session, blob),
        _ => None,
    }
}

pub fn is_native_session_id(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|uuid| uuid.get_version_num() == 4 && id.len() == 36)
}

/// The runtime may store the resolved path (macOS `/var` → `/private/var`) or another drive case.
fn path_key(target: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(target)
        .or_else(|_| std::path::absolute(target))
        .unwrap_or_else(|_| target.to_path_buf());
    if cfg!(windows) {
        PathBuf::from(resolved.to_string_lossy().to_lowercase())
    } else {
        resolved
    }
}

fn remove(path: &Path, directory: bool) -> io::Result<()> {
    let removed = if directory {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    match removed {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Call after the process closes; the session's unique cwd proves which session we own.
/// Returns whether the files were removed.
pub fn remove_session_files(profile: &Path, session: Option<&str>, cwd: &Path) -> io::Result<bool> {
    let Some(session) = session.filter(|id| is_native_session_id(id)) else {
        return Ok(false);
    };
    // Every directory on the way must be real: a link could lead outside the profile.
    let managed = |dir: &str, name: &str, file: bool| {
        managed_path(profile, &["antigravity-acp", dir, name], file).map(|(path, _)| path)
    };
    let file = |suffix: &str| managed("conversations", &format!("{session}{suffix}"), true);
    if let Some(meta) = file(".meta") {
        let recorded: Value = serde_json::from_str(&std::fs::read_to_string(&meta)?)?;
        let recorded = recorded.get("cwd").and_then(Value::as_str).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "session metadata has no cwd")
        })?;
        if cwd.to_str() != Some(recorded) {
            return Ok(false);
        }
    } else {
        // agy 1.5+ writes no `.meta` sidecar; the workspace URIs live in the session database.
        let Some(paths) = database_workspaces(profile, session).filter(|paths| !paths.is_empty())
        else {
            return Ok(false);
        };
        let own = path_key(cwd);
        if paths.iter().any(|path| path_key(path) != own) {
            return Ok(false);
        }
    }
    for path in DATABASE_SUFFIXES.into_iter().filter_map(file) {
        remove(&path, false)?;
    }
    if let Some(brain) = managed("brain", session, false) {
        remove(&brain, true)?;
    }
    if let Some(annotation) = managed("annotations", &format!("{session}.pbtxt"), true) {
        remove(&annotation, false)?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";

    fn field(number: u64, value: &[u8]) -> Vec<u8> {
        let mut out = vec![(number << 3 | 2) as u8, value.len() as u8];
        out.extend_from_slice(value);
        out
    }

    fn ownership_blob(uri: &str) -> Vec<u8> {
        let mut blob = field(6, SESSION.as_bytes());
        blob.extend(field(1, &field(1, uri.as_bytes())));
        blob
    }

    /// `meta` writes a `.meta` sidecar; `rows` makes the `.db` a real database with those rows.
    fn profile_at(profile: &Path, meta: Option<&str>, rows: Option<&[Vec<u8>]>) -> PathBuf {
        let acp = profile.join("antigravity-acp");
        let conversations = acp.join("conversations");
        std::fs::create_dir_all(&conversations).unwrap();
        std::fs::create_dir_all(acp.join("brain").join(SESSION)).unwrap();
        std::fs::create_dir_all(acp.join("annotations")).unwrap();
        std::fs::write(acp.join("annotations").join(format!("{SESSION}.pbtxt")), "").unwrap();
        let db = conversations.join(format!("{SESSION}.db"));
        std::fs::write(conversations.join(format!("{SESSION}.db-wal")), "").unwrap();
        match rows {
            Some(rows) => {
                let connection = Connection::open(&db).unwrap();
                connection
                    .execute("CREATE TABLE trajectory_metadata_blob (data BLOB)", [])
                    .unwrap();
                for row in rows {
                    connection
                        .execute("INSERT INTO trajectory_metadata_blob VALUES (?1)", [row])
                        .unwrap();
                }
            }
            None => std::fs::write(&db, "").unwrap(),
        }
        if let Some(cwd) = meta {
            let meta = serde_json::json!({ "cwd": cwd }).to_string();
            std::fs::write(conversations.join(format!("{SESSION}.meta")), meta).unwrap();
        }
        db
    }

    fn profile_with(meta: Option<&str>, rows: Option<&[Vec<u8>]>) -> (tempfile::TempDir, PathBuf) {
        let profile = tempfile::tempdir().unwrap();
        let db = profile_at(profile.path(), meta, rows);
        (profile, db)
    }

    #[test]
    fn a_meta_sidecar_decides_ownership_by_its_exact_cwd() {
        let cwd = tempfile::tempdir().unwrap();
        let (other, db) = profile_with(Some("/someone/else"), None);
        assert!(!remove_session_files(other.path(), Some(SESSION), cwd.path()).unwrap());
        assert!(db.exists());
        assert!(!remove_session_files(other.path(), Some("not-a-uuid"), cwd.path()).unwrap());
        assert!(!remove_session_files(other.path(), None, cwd.path()).unwrap());

        let (ours, db) = profile_with(Some(cwd.path().to_str().unwrap()), None);
        assert!(remove_session_files(ours.path(), Some(SESSION), cwd.path()).unwrap());
        let acp = ours.path().join("antigravity-acp");
        assert!(!db.exists() && !acp.join("brain").join(SESSION).exists());
        assert!(
            !acp.join("annotations")
                .join(format!("{SESSION}.pbtxt"))
                .exists()
        );
    }

    #[test]
    fn without_a_sidecar_only_one_metadata_row_naming_the_cwd_proves_ownership() {
        let cwd = tempfile::tempdir().unwrap();
        let uri = url::Url::from_file_path(cwd.path()).unwrap().to_string();
        let ours = ownership_blob(&uri);
        // An empty database, an empty table or two rows prove nothing.
        let large = vec![0; MAX_METADATA_BLOB_BYTES + 1];
        for rows in [None, Some(&[][..]), Some(&[ours.clone(), ours.clone()][..])]
            .into_iter()
            .chain([Some(&[ours.clone(), large][..])])
        {
            let (profile, db) = profile_with(None, rows);
            assert!(!remove_session_files(profile.path(), Some(SESSION), cwd.path()).unwrap());
            assert!(db.exists());
        }
        let (profile, db) = profile_with(None, Some(std::slice::from_ref(&ours)));
        assert!(remove_session_files(profile.path(), Some(SESSION), cwd.path()).unwrap());
        assert!(!db.exists());

        let path = cwd.path().to_str().unwrap();
        assert_eq!(
            database_workspace_paths(SESSION, &ours),
            Some(vec![cwd.path().to_path_buf()])
        );
        let web = ownership_blob(&format!("https://localhost{path}"));
        assert_eq!(database_workspace_paths(SESSION, &web), None);
        let (profile, db) = profile_with(None, Some(&[web]));
        assert!(!remove_session_files(profile.path(), Some(SESSION), cwd.path()).unwrap());
        assert!(db.exists());
        assert_eq!(
            database_workspace_paths("1f8fad5b-d9cb-469f-a165-70867728950e", &ours),
            None
        );
        assert_eq!(decode_trajectory_ownership(&ours[..ours.len() - 1]), None);
        // An encoded separator is refused, not decoded into the cwd.
        let (head, tail) = uri.rsplit_once('/').unwrap();
        let separator = if cfg!(windows) { "%5C" } else { "%2F" };
        let encoded = ownership_blob(&format!("{head}{separator}{tail}"));
        assert_eq!(database_workspace_paths(SESSION, &encoded), None);
        let (profile, db) = profile_with(None, Some(&[encoded]));
        assert!(!remove_session_files(profile.path(), Some(SESSION), cwd.path()).unwrap());
        assert!(db.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_profile_path_removes_the_files_it_names() {
        use std::os::unix::ffi::OsStrExt;
        let cwd = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let profile = root
            .path()
            .join(std::ffi::OsStr::from_bytes(b"profile-\xff"));
        let db = profile_at(&profile, Some(cwd.path().to_str().unwrap()), None);
        assert!(remove_session_files(&profile, Some(SESSION), cwd.path()).unwrap());
        assert!(!db.exists());
        assert!(!db.with_extension("db-wal").exists());
    }

    #[cfg(unix)]
    #[test]
    fn linked_profile_directories_are_never_followed() {
        let cwd = tempfile::tempdir().unwrap();
        let owned = Some(cwd.path().to_str().unwrap());
        let outside = tempfile::tempdir().unwrap();
        let db = profile_at(outside.path(), owned, None);
        let foreign = outside.path().join("antigravity-acp");
        let (profile, _) = profile_with(owned, None);
        let acp = profile.path().join("antigravity-acp");
        let link = |dir: &str| {
            std::fs::remove_dir_all(acp.join(dir)).unwrap();
            std::os::unix::fs::symlink(foreign.join(dir), acp.join(dir)).unwrap();
        };
        link("brain");
        link("annotations");
        assert!(remove_session_files(profile.path(), Some(SESSION), cwd.path()).unwrap());
        link("conversations");
        assert!(!remove_session_files(profile.path(), Some(SESSION), cwd.path()).unwrap());
        let annotation = foreign.join(format!("annotations/{SESSION}.pbtxt"));
        assert!(db.exists() && foreign.join("brain").join(SESSION).exists() && annotation.exists());
    }
}
