//! The requester's capabilities on this host: one 256-bit secret per asked request, kept in a
//! private directory under the runtime root. A capability is never printed.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::services::discord::decisions::requester::well_formed;

/// What one capability belongs to: the asking agent, its target channel id and the ask's key.
pub(super) struct Scope {
    agent: String,
    channel: String,
    key: String,
}

impl Scope {
    /// The scope an ask body names; its idempotency key is the ref when none is given.
    pub(super) fn of(body: &Value) -> Result<Self, String> {
        fn text(value: &Value) -> Option<&str> {
            value
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
        }
        fn field(name: &str, value: Option<&str>) -> Result<String, String> {
            let missing = || format!("decision ask: the body needs {name}");
            value.map(str::to_string).ok_or_else(missing)
        }
        let key = text(&body["idempotency_key"]).or_else(|| text(&body["ref"]));
        // The server reads the channel as a number, so one channel is one scope however spelled.
        let channel = match text(&body["target"]["channel_id"]) {
            Some(channel) => (channel.parse::<u64>())
                .map_err(|_| "decision ask: target.channel_id must be a numeric channel id")?
                .to_string(),
            None if body["target"].is_null() && body["record_only"] == true => String::new(),
            None => return Err("decision ask: the body needs target.channel_id".into()),
        };
        Ok(Self {
            agent: field("agent_id", text(&body["agent_id"]))?,
            channel,
            key: field("ref", key)?,
        })
    }

    /// The file of this scope: hashed names, so no part of the body becomes a path.
    fn path(&self, root: &Path) -> PathBuf {
        let name = |parts: &[&str]| hex::encode(Sha256::digest(parts.join("\0").as_bytes()));
        root.join("decision-owner")
            .join(name(&[self.agent.as_str(), self.channel.as_str()]))
            .join(format!("{}.cap", name(&[self.key.as_str()])))
    }
}

/// The capability of `scope`: the cached one when this ask was prepared before, otherwise a new
/// one that is on disk, readable by this user only, before it is returned.
pub(super) fn prepare(root: &Path, scope: &Scope) -> Result<String, String> {
    let fresh = hex::encode(rand::random::<[u8; 32]>());
    install(&scope.path(root), &fresh)
}

fn by_request(root: &Path, request_id: uuid::Uuid) -> PathBuf {
    let name = format!("{request_id}.cap");
    root.join("decision-owner").join("requests").join(name)
}

/// Links the request the server answered to the capability it was asked under.
pub(super) fn remember(
    root: &Path,
    (request_id, request_ref): (uuid::Uuid, &str),
    capability: &str,
) -> Result<(), String> {
    install(&by_request(root, request_id), capability)?;
    let name = format!("{}.{request_id}", ref_name(request_ref));
    install(
        &root.join("decision-owner").join("refs").join(name),
        capability,
    )
    .map(drop)
}

fn ref_name(request_ref: &str) -> String {
    hex::encode(Sha256::digest(request_ref.trim().as_bytes()))
}

pub(super) fn named(root: &Path, request: &str) -> Result<uuid::Uuid, String> {
    if let Ok(id) = uuid::Uuid::parse_str(request.trim()) {
        return Ok(id);
    }
    let wanted = ref_name(request);
    let unknown = || format!("decision: this host did not ask {request:?}");
    let refs = std::fs::read_dir(root.join("decision-owner").join("refs"));
    let ids: Vec<uuid::Uuid> = (refs.map_err(|_| unknown())?.flatten())
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let (held, id) = name.split_once('.')?;
            (held == wanted).then(|| id.parse().ok()).flatten()
        })
        .collect();
    match ids.as_slice() {
        [id] => Ok(*id),
        [] => Err(unknown()),
        many => Err(format!(
            "decision: {request:?} names {} requests; use an id",
            many.len()
        )),
    }
}

/// The capability this host asked `request_id` under; without one the request is not ours.
pub(super) fn of_request(root: &Path, request_id: uuid::Uuid) -> Result<String, String> {
    let unknown = |_| "decision get: this host did not ask that request".to_string();
    let saved = std::fs::read_to_string(by_request(root, request_id)).map_err(unknown)?;
    checked(saved.trim())
}

fn checked(saved: &str) -> Result<String, String> {
    match well_formed(saved) {
        true => Ok(saved.to_string()),
        false => Err("decision owner cache: the cached file is not a capability".into()),
    }
}

/// Puts `capability` at `path` in a private directory unless a file is already there, and
/// answers the capability the file holds. The file appears complete or not at all.
fn install(path: &Path, capability: &str) -> Result<String, String> {
    let failed =
        |what: &str, error: std::io::Error| format!("decision owner cache: {what}: {error}");
    let dir = path.parent().ok_or("decision owner cache: no directory")?;
    std::fs::create_dir_all(dir).map_err(|error| failed("create", error))?;
    for private_dir in [dir.parent().unwrap_or(dir), dir] {
        private(private_dir, 0o700).map_err(|error| failed("protect", error))?;
    }
    // Written and synced under a name of its own, then installed without replacing: a file
    // another asker installed first stays, and this draft is dropped.
    let mut draft =
        tempfile::NamedTempFile::new_in(dir).map_err(|error| failed("create", error))?;
    let written = draft
        .write_all(capability.as_bytes())
        .and_then(|()| draft.as_file().sync_all());
    written.map_err(|error| failed("write", error))?;
    match draft.persist_noclobber(path) {
        Ok(_) => Ok(capability.to_string()),
        Err(lost) if lost.error.kind() == std::io::ErrorKind::AlreadyExists => {
            let saved = std::fs::read_to_string(path).map_err(|error| failed("read", error))?;
            checked(saved.trim())
        }
        Err(lost) => Err(failed("install", lost.error)),
    }
}

/// Restricts `path` to this user where the platform has modes.
fn private(path: &Path, mode: u32) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}
