// Ported from pingdotgg/t3code (MIT): apps/server/src/provider/acp/AntigravitySessionFiles.ts
//! Removes a closed session's files from agy's profile, only when the session's recorded
//! workspace proves it was ours. The session database query is left to the caller.

use std::io;
use std::path::{Path, PathBuf};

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
        .map(|uri| url::Url::parse(uri).ok()?.to_file_path().ok())
        .collect()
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
/// `workspaces` reads the database metadata when agy 1.5+ wrote no `.meta` sidecar.
/// Returns whether the files were removed.
pub fn remove_session_files(
    profile: &Path,
    session: Option<&str>,
    cwd: &Path,
    workspaces: impl FnOnce(&str) -> Option<Vec<PathBuf>>,
) -> io::Result<bool> {
    let Some(session) = session.filter(|id| is_native_session_id(id)) else {
        return Ok(false);
    };
    let acp = profile.join("antigravity-acp");
    let base = acp.join("conversations").join(session);
    let with = |suffix: &str| PathBuf::from(format!("{}{suffix}", base.display()));
    let meta = with(".meta");
    if meta.exists() {
        let recorded: Value = serde_json::from_str(&std::fs::read_to_string(&meta)?)?;
        let recorded = recorded.get("cwd").and_then(Value::as_str).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "session metadata has no cwd")
        })?;
        if recorded != cwd.to_string_lossy() {
            return Ok(false);
        }
    } else {
        let Some(paths) = workspaces(session).filter(|paths| !paths.is_empty()) else {
            return Ok(false);
        };
        let own = path_key(cwd);
        if paths.iter().any(|path| path_key(path) != own) {
            return Ok(false);
        }
    }
    for suffix in DATABASE_SUFFIXES {
        remove(&with(suffix), false)?;
    }
    remove(&acp.join("brain").join(session), true)?;
    remove(
        &acp.join("annotations").join(format!("{session}.pbtxt")),
        false,
    )?;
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

    fn profile_with_session(meta_cwd: Option<&str>) -> (tempfile::TempDir, PathBuf) {
        let profile = tempfile::tempdir().unwrap();
        let acp = profile.path().join("antigravity-acp");
        let conversations = acp.join("conversations");
        std::fs::create_dir_all(&conversations).unwrap();
        std::fs::create_dir_all(acp.join("brain").join(SESSION)).unwrap();
        std::fs::create_dir_all(acp.join("annotations")).unwrap();
        std::fs::write(acp.join("annotations").join(format!("{SESSION}.pbtxt")), "").unwrap();
        for suffix in [".db", ".db-wal"] {
            std::fs::write(conversations.join(format!("{SESSION}{suffix}")), "").unwrap();
        }
        if let Some(cwd) = meta_cwd {
            let meta = serde_json::json!({ "cwd": cwd }).to_string();
            std::fs::write(conversations.join(format!("{SESSION}.meta")), meta).unwrap();
        }
        let db = conversations.join(format!("{SESSION}.db"));
        (profile, db)
    }

    #[test]
    fn session_files_are_removed_only_when_the_workspace_proves_ownership() {
        let cwd = tempfile::tempdir().unwrap();
        let cwd_text = cwd.path().to_str().unwrap();
        let none = |_: &str| -> Option<Vec<PathBuf>> { panic!("a .meta sidecar decides alone") };

        let (other, db) = profile_with_session(Some("/someone/else"));
        assert!(!remove_session_files(other.path(), Some(SESSION), cwd.path(), none).unwrap());
        assert!(db.exists());
        assert!(!remove_session_files(other.path(), Some("not-a-uuid"), cwd.path(), none).unwrap());
        assert!(!remove_session_files(other.path(), None, cwd.path(), none).unwrap());

        let (ours, db) = profile_with_session(Some(cwd_text));
        assert!(remove_session_files(ours.path(), Some(SESSION), cwd.path(), none).unwrap());
        let acp = ours.path().join("antigravity-acp");
        assert!(!db.exists() && !acp.join("brain").join(SESSION).exists());
        assert!(
            !acp.join("annotations")
                .join(format!("{SESSION}.pbtxt"))
                .exists()
        );

        // agy 1.5+ writes no `.meta`; the trajectory metadata names the workspace.
        let uri = url::Url::from_file_path(cwd.path()).unwrap().to_string();
        let mut blob = field(6, SESSION.as_bytes());
        blob.extend(field(1, &field(1, uri.as_bytes())));
        let paths = database_workspace_paths(SESSION, &blob).unwrap();
        assert_eq!(paths, vec![cwd.path().to_path_buf()]);
        assert_eq!(
            database_workspace_paths("1f8fad5b-d9cb-469f-a165-70867728950e", &blob),
            None
        );
        assert_eq!(decode_trajectory_ownership(&blob[..blob.len() - 1]), None);
        let (blobbed, db) = profile_with_session(None);
        let read = |_: &str| database_workspace_paths(SESSION, &blob);
        assert!(remove_session_files(blobbed.path(), Some(SESSION), cwd.path(), read).unwrap());
        assert!(!db.exists());
        let (unproven, db) = profile_with_session(None);
        assert!(
            !remove_session_files(unproven.path(), Some(SESSION), cwd.path(), |_| None).unwrap()
        );
        assert!(db.exists());
    }
}
