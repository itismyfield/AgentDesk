use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

#[cfg(unix)]
use crate::domain::file_sync::fsync_parent_dir;
use crate::services::platform::private_file::create_private;
#[cfg(unix)]
use crate::services::platform::private_file::private;
#[cfg(windows)]
use crate::services::platform::private_file::windows as private_windows;
pub(super) use crate::services::platform::private_file::{check_directory, open_private};
use crate::services::tui_o::store::{
    append_file, append_file_synced, replace_private, sync_file, sync_replacement,
};

pub const LOG: &str = "relay.log";
pub const SOCKET: &str = "control.sock";
pub(super) const SPEC: &str = "spec.json";
const FRONTIER: &str = "durable-end";
pub const FORMAT_VERSION: u16 = 1;
const VERSION: u16 = FORMAT_VERSION;
const LENGTH: usize = 8;
const HASH: usize = 32;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Header {
    pub log_id: Uuid,
    pub execution_nonce: Uuid,
    pub destination: u64,
    pub config_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_review: Option<bool>,
    pub wire_version: u16,
    pub log_version: u16,
    pub procedure_version: u16,
}

impl Header {
    pub fn new(destination: u64, execution_nonce: Uuid, config_id: String) -> Self {
        Self {
            log_id: Uuid::new_v4(),
            execution_nonce,
            destination,
            config_id,
            owner_node: None,
            lane_review: None,
            wire_version: VERSION,
            log_version: VERSION,
            procedure_version: VERSION,
        }
    }

    fn validate(&self) -> io::Result<()> {
        if self.wire_version != VERSION
            || self.log_version != VERSION
            || self.procedure_version != VERSION
            || self.log_id.is_nil()
            || self.execution_nonce.is_nil()
            || self.destination == 0
            || self.config_id.is_empty()
        {
            return Err(invalid("unsupported relay header"));
        }
        Ok(())
    }
}

pub(super) fn invalid(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

pub(super) fn exited(relay: &Path) -> io::Result<bool> {
    match lifetime_lock(relay.parent().unwrap_or(relay))?.try_lock() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

pub(super) fn lifetime_lock(base: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        File::open(base)
    }
    #[cfg(windows)]
    {
        open_private(&base.join(SPEC))
    }
}

pub(super) fn create_directory(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    fs::DirBuilder::new().mode(0o700).create(dir)?;
    #[cfg(windows)]
    private_windows::create_directory(dir)?;
    check_directory(dir)
}

pub(super) fn socket_address(dir: &Path) -> io::Result<PathBuf> {
    match crate::config::test_instance::current().map_err(io::Error::other)? {
        None => Ok(dir.join(SOCKET)),
        Some(instance) => instance_socket_address(
            dir,
            &instance.root,
            &std::env::current_dir()?,
            instance.claude_login_slot(),
        ),
    }
}

pub(super) fn instance_socket_address(
    dir: &Path,
    root: &Path,
    cwd: &Path,
    claude_slot: Option<&Path>,
) -> io::Result<PathBuf> {
    let relative = dir
        .strip_prefix(root)
        .map_err(|_| invalid("relay endpoint is outside the test instance"))?;
    let nonce = relative
        .parent()
        .and_then(Path::file_name)
        .and_then(std::ffi::OsStr::to_str)
        .and_then(|name| Uuid::parse_str(name).ok())
        .filter(|id| !id.is_nil())
        .ok_or_else(|| invalid("relay test execution nonce is invalid"))?;
    if relative
        != Path::new("ar")
            .join(nonce.simple().to_string())
            .join("relay")
    {
        return Err(invalid("relay test endpoint is not canonical"));
    }
    let (base, name) = if cwd.starts_with(root) {
        (root, SOCKET)
    } else if claude_slot.is_some_and(|slot| cwd == slot.join("workspace")) {
        let dev = root
            .ancestors()
            .nth(2)
            .ok_or_else(|| invalid("invalid instance root"))?;
        (dev, if cfg!(unix) { "s" } else { SOCKET })
    } else {
        return Err(invalid(
            "relay test working directory is outside the instance",
        ));
    };
    let depth = cwd
        .strip_prefix(base)
        .map_err(io::Error::other)?
        .components()
        .count();
    let mut address = PathBuf::new();
    address.extend(std::iter::repeat_n("..", depth));
    Ok(address
        .join(dir.strip_prefix(base).map_err(io::Error::other)?)
        .join(name))
}

#[cfg(windows)]
pub(super) fn publish_pipe(dir: &Path, id: Uuid) -> io::Result<()> {
    replace_private(&socket_address(dir)?, id.as_bytes())
}

#[cfg(windows)]
pub(super) fn pipe_id(dir: &Path) -> io::Result<Uuid> {
    check_directory(dir)?;
    let mut id = [0; 16];
    let mut endpoint = open_private(&socket_address(dir)?)?;
    if endpoint.metadata()?.len() != 16 {
        return Err(invalid("invalid relay endpoint"));
    }
    endpoint.read_exact(&mut id)?;
    Ok(Uuid::from_bytes(id))
}

#[cfg(windows)]
pub(super) fn check_socket(dir: &Path) -> io::Result<()> {
    pipe_id(dir).map(drop)
}

#[cfg(unix)]
pub(super) fn instance_tmp_dir(root: &Path, name: &str) -> io::Result<PathBuf> {
    let tmp = root.join("tmp");
    check_directory(&tmp)?;
    let path = tmp.join(name);
    match create_directory(&path) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => check_directory(&path)?,
        result => result?,
    }
    Ok(path)
}

#[cfg(unix)]
pub(super) struct PaneSocket {
    path: PathBuf,
    identity: (u64, u64),
}

#[cfg(unix)]
impl Drop for PaneSocket {
    fn drop(&mut self) {
        if self
            .path
            .parent()
            .is_some_and(|folder| check_directory(folder).is_ok())
            && socket_identity(&self.path).ok() == Some(self.identity)
        {
            let _ = crate::runtime_layout::remove_file_if_present(&self.path);
        }
    }
}

#[cfg(unix)]
fn socket_identity(path: &Path) -> io::Result<(u64, u64)> {
    let meta = fs::symlink_metadata(path)?;
    private(&meta, 0o600)?;
    if !meta.file_type().is_socket() || meta.nlink() != 1 {
        return Err(invalid("invalid relay endpoint"));
    }
    Ok((meta.dev(), meta.ino()))
}

#[cfg(unix)]
fn pane_address(endpoint: &Path, pid: u32) -> io::Result<PathBuf> {
    let root = endpoint
        .ancestors()
        .nth(4)
        .ok_or_else(|| invalid("invalid relay endpoint"))?;
    Ok(root.join("tmp/cc-socks").join(format!("{pid}.sock")))
}

#[cfg(unix)]
pub(super) fn bind(
    dir: &Path,
) -> io::Result<(std::os::unix::net::UnixListener, Option<PaneSocket>)> {
    let endpoint = socket_address(dir)?;
    let instance = crate::config::test_instance::current().map_err(io::Error::other)?;
    let pid = std::process::id();
    let path = if let Some(instance) = instance {
        instance_tmp_dir(&instance.root, "cc-socks")?;
        pane_address(&endpoint, pid)?
    } else {
        endpoint
    };
    let listener = std::os::unix::net::UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    let pane = if let Some(instance) = instance {
        let pane = PaneSocket {
            identity: socket_identity(&path)?,
            path: instance
                .root
                .join("tmp/cc-socks")
                .join(format!("{pid}.sock")),
        };
        replace_json(&dir.join(SOCKET), &(pid, pane.identity))?;
        Some(pane)
    } else {
        None
    };
    Ok((listener, pane))
}

#[cfg(unix)]
pub(super) fn check_socket(dir: &Path) -> io::Result<PathBuf> {
    check_directory(dir)?;
    let endpoint = socket_address(dir)?;
    if let Some(instance) = crate::config::test_instance::current().map_err(io::Error::other)? {
        let (pid, identity): (u32, (u64, u64)) =
            serde_json::from_reader(open_private(&dir.join(SOCKET))?)?;
        check_directory(&instance.root.join("tmp"))?;
        check_directory(&instance.root.join("tmp/cc-socks"))?;
        let path = pane_address(&endpoint, pid)?;
        if pid <= 1 || socket_identity(&path)? != identity {
            return Err(invalid("test relay socket changed"));
        }
        return Ok(path);
    }
    let meta = fs::symlink_metadata(&endpoint)?;
    private(&meta, 0o600)?;
    if !meta.file_type().is_socket() {
        return Err(invalid("invalid relay endpoint"));
    }
    Ok(endpoint)
}

pub(super) fn replace_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    replace_private(path, &serde_json::to_vec(value)?)
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub enum Direction {
    Request,
    Notification,
    Response,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Action {
    pub key: String,
    pub cause: u64,
    pub members: Vec<String>,
    pub direction: Direction,
    pub rpc_id: Option<Value>,
    #[serde(rename = "raw_b64", with = "raw_bytes")]
    pub raw: Vec<u8>,
}

impl Action {
    pub(super) fn dedup_key(&self) -> &str {
        self.key.strip_prefix("expired:").unwrap_or(&self.key)
    }

    pub(super) fn expired(&self) -> bool {
        self.key.starts_with("expired:reply:")
    }

    pub(super) fn is_choice(&self) -> bool {
        self.direction == Direction::Response
            && self.dedup_key() == format!("reply:{}", self.cause)
            && serde_json::from_slice::<Value>(&self.raw).is_ok_and(|frame| {
                let result = &frame["result"];
                matches!(result["action"].as_str(), Some("accept" | "decline"))
                    || result["outcome"]["outcome"] == "selected"
            })
    }
}

mod raw_bytes {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(raw: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&base64::display::Base64Display::new(raw, &STANDARD))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Vec<u8>, D::Error> {
        STANDARD
            .decode(String::deserialize(input)?)
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Record {
    Header {
        header: Header,
    },
    Intent {
        epoch: u64,
        body: Value,
    },
    Accepted {
        epoch: u64,
        action: Action,
    },
    Inbound {
        #[serde(default, skip_serializing_if = "Value::is_null")]
        tool_images: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal_at: Option<chrono::DateTime<chrono::Utc>>,
        #[serde(rename = "raw_b64", with = "raw_bytes")]
        raw: Vec<u8>,
    },
    WriteResult {
        accepted_start: u64,
        complete: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        unsent: bool,
    },
    Barrier {
        frozen_epoch: u64,
        epoch: u64,
    },
    Exit {
        code: Option<i32>,
        signal: Option<i32>,
    },
    Seal,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Span {
    pub log_id: Uuid,
    pub start: u64,
    pub end: u64,
}

#[derive(Debug)]
pub struct Entry {
    pub observed_ms: Option<i64>,
    pub span: Span,
    pub record: Record,
}

#[derive(Deserialize, Serialize)]
struct TimedRecord<T> {
    #[serde(flatten)]
    record: T,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    observed_ms: Option<i64>,
    #[serde(flatten)]
    streamed: Streamed,
}

#[derive(Deserialize, Serialize)]
struct Streamed {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    streamed: bool,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(super) struct Frontier {
    pub(super) log_id: Uuid,
    pub(super) end: u64,
    digest: [u8; HASH],
}

impl Frontier {
    fn empty(log_id: Uuid) -> Self {
        Self {
            log_id,
            end: 0,
            digest: [0; HASH],
        }
    }

    fn advance(&self, payload: &[u8]) -> io::Result<Self> {
        let len = payload.len() as u64;
        let end = self
            .end
            .checked_add(len)
            .and_then(|n| n.checked_add((LENGTH + HASH) as u64))
            .ok_or_else(|| invalid("relay offset overflow"))?;
        let mut hash = blake3::Hasher::new();
        hash.update(&self.digest);
        hash.update(&len.to_be_bytes());
        hash.update(payload);
        Ok(Self {
            log_id: self.log_id,
            end,
            digest: *hash.finalize().as_bytes(),
        })
    }
}

pub(super) struct Journal {
    file: File,
    path: PathBuf,
    frontier_path: PathBuf,
    committed: Frontier,
    unsaved: bool,
    held: bool,
}

impl Journal {
    pub(super) fn create(dir: &Path, header: &Header) -> io::Result<Self> {
        header.validate()?;
        create_directory(dir)?;
        #[cfg(unix)]
        fsync_parent_dir(dir)?;
        let path = dir.join(LOG);
        let file = create_private(&path, true)?;
        #[cfg(unix)]
        fsync_parent_dir(&path)?;
        let mut journal = Self {
            file,
            path,
            frontier_path: dir.join(FRONTIER),
            committed: Frontier::empty(header.log_id),
            unsaved: false,
            held: false,
        };
        journal.append(&Record::Header {
            header: header.clone(),
        })?;
        Ok(journal)
    }

    pub(super) fn digest(&self) -> [u8; HASH] {
        self.committed.digest
    }

    pub(super) fn end(&self) -> u64 {
        self.committed.end
    }

    pub(super) fn confirmed_end(&self) -> io::Result<u64> {
        if self.held {
            return Err(invalid("relay log is held"));
        }
        Ok(self.end())
    }

    pub(super) fn append(&mut self, record: &Record) -> io::Result<Span> {
        self.append_at(record, None)
    }

    pub(super) fn append_at(
        &mut self,
        record: &Record,
        observed_ms: Option<i64>,
    ) -> io::Result<Span> {
        let mut spans = self.append_all([(record, observed_ms, false)])?;
        spans
            .pop()
            .ok_or_else(|| invalid("relay log append is empty"))
    }

    pub(super) fn append_all<'a>(
        &mut self,
        records: impl IntoIterator<Item = (&'a Record, Option<i64>, bool)>,
    ) -> io::Result<Vec<Span>> {
        if self.held {
            return Err(invalid("relay log is held"));
        }
        self.held = true;
        let (mut next, mut frames, mut spans) = (self.committed, Vec::new(), Vec::new());
        let mut must_save = false;
        for (record, observed_ms, streamed) in records {
            must_save |= !streamed;
            let bytes = if observed_ms.is_some() || streamed {
                serde_json::to_vec(&TimedRecord {
                    record,
                    observed_ms,
                    streamed: Streamed { streamed },
                })?
            } else {
                serde_json::to_vec(record)?
            };
            let start = next.end;
            next = next.advance(&bytes)?;
            frames.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
            frames.extend_from_slice(&bytes);
            frames.extend_from_slice(&next.digest);
            spans.push(Span {
                log_id: next.log_id,
                start,
                end: next.end,
            });
        }
        if must_save {
            append_file_synced(&mut self.file, &self.path, &frames)?;
            replace_private(&self.frontier_path, &serde_json::to_vec(&next)?)?;
        } else {
            append_file(&mut self.file, &self.path, &frames)?;
        }
        self.unsaved = !must_save;
        self.committed = next;
        self.held = false;
        Ok(spans)
    }

    pub(super) fn unsaved(&self) -> bool {
        self.unsaved
    }

    pub(super) fn save(&mut self) -> io::Result<()> {
        if !self.unsaved {
            return Ok(());
        }
        if self.held {
            return Err(invalid("relay log is held"));
        }
        self.held = true;
        sync_file(&self.file, &self.path)?;
        self.unsaved = false;
        self.held = false;
        Ok(())
    }
}

pub(super) struct Scan(pub(super) Frontier);

pub struct Prefix {
    file: File,
    frontier_path: PathBuf,
    cursor: Scan,
    saved: Frontier,
    limit: Frontier,
}

impl Prefix {
    pub fn open(dir: &Path, expected: &Header) -> io::Result<Self> {
        expected.validate()?;
        match Self::first(dir, expected.log_id)? {
            (reader, header) if header == *expected => Ok(reader),
            _ => Err(invalid("relay header mismatch")),
        }
    }

    pub fn header(dir: &Path, log_id: Uuid) -> io::Result<Header> {
        let (_, header) = Self::first(dir, log_id)?;
        header.validate()?;
        Ok(header)
    }

    pub fn at(dir: &Path, offset: u64) -> io::Result<Self> {
        check_directory(dir)?;
        let frontier: Frontier = serde_json::from_reader(open_private(&dir.join(FRONTIER))?)
            .map_err(|_| invalid("invalid relay frontier"))?;
        let (mut reader, header) = Self::first(dir, frontier.log_id)?;
        header.validate()?;
        if offset > reader.position() {
            let mut digest = [0; HASH];
            reader.file.seek(SeekFrom::Start(offset - HASH as u64))?;
            reader.file.read_exact(&mut digest)?;
            reader.cursor = Scan(Frontier {
                log_id: frontier.log_id,
                end: offset,
                digest,
            });
        }
        Ok(reader)
    }

    fn first(dir: &Path, log_id: Uuid) -> io::Result<(Self, Header)> {
        check_directory(dir)?;
        let cursor = Frontier::empty(log_id);
        let mut reader = Self {
            file: open_private(&dir.join(LOG))?,
            frontier_path: dir.join(FRONTIER),
            cursor: Scan(cursor),
            saved: cursor,
            limit: cursor,
        };
        reader.read_saved()?;
        match reader.next_until(reader.limit.end)? {
            Some(Entry {
                record: Record::Header { header },
                ..
            }) => Ok((reader, header)),
            _ => Err(invalid("relay header mismatch")),
        }
    }

    pub(super) fn digest(&self) -> [u8; HASH] {
        self.cursor.0.digest
    }

    pub(super) fn changed(&self, dir: &Path) -> io::Result<bool> {
        check_directory(dir)?;
        let current = open_private(&dir.join(LOG))?;
        #[cfg(unix)]
        let identity = |file: &File| -> io::Result<_> {
            let meta = file.metadata()?;
            Ok((meta.dev(), meta.ino()))
        };
        #[cfg(windows)]
        let identity = |file: &File| {
            crate::services::platform::windows_file_stat::file(file).map(|s| s.identity)
        };
        Ok(identity(&current)? != identity(&self.file)?
            || current.metadata()?.len() < self.limit.end)
    }

    pub(super) fn fork(&self) -> io::Result<Self> {
        Ok(Self {
            file: self.file.try_clone()?,
            frontier_path: self.frontier_path.clone(),
            cursor: Scan(self.cursor.0),
            saved: self.saved,
            limit: self.limit,
        })
    }

    pub(super) fn replay_before(
        &mut self,
        end: u64,
        mut observe: impl FnMut(Entry) -> io::Result<()>,
    ) -> io::Result<()> {
        let start = Frontier::empty(self.cursor.0.log_id);
        let saved = std::mem::replace(&mut self.cursor, Scan(start));
        while let Some(entry) = self.next_until(end)? {
            observe(entry)?;
        }
        self.cursor = saved;
        Ok(())
    }

    pub fn position(&self) -> u64 {
        self.cursor.0.end
    }

    fn read_saved(&mut self) -> io::Result<()> {
        let next: Frontier = serde_json::from_reader(open_private(&self.frontier_path)?)
            .map_err(|_| invalid("invalid relay frontier"))?;
        if next.log_id != self.cursor.0.log_id
            || next.end < self.saved.end
            || (next.end == self.saved.end && next.digest != self.saved.digest)
            || (next.end == self.limit.end && next.digest != self.limit.digest)
            || next.end > self.file.metadata()?.len()
        {
            return Err(invalid("invalid relay frontier"));
        }
        if next.end > self.saved.end {
            sync_replacement(&self.frontier_path)?;
            self.saved = next;
        }
        if next.end > self.limit.end {
            self.limit = next;
        }
        Ok(())
    }

    pub fn durable_end(&mut self) -> io::Result<u64> {
        self.read_saved()?;
        if self.position() > self.limit.end {
            self.limit = self.cursor.0;
        }
        let end = self.file.metadata()?.len();
        while self.limit.end < end {
            let (next, bytes) = match self.frame(self.limit, end) {
                Err(error) if error.kind() == io::ErrorKind::InvalidData => break,
                frame => frame?,
            };
            if !serde_json::from_slice::<Streamed>(&bytes).is_ok_and(|record| record.streamed) {
                break;
            }
            self.limit = next;
        }
        Ok(self.limit.end)
    }

    fn frame(&mut self, at: Frontier, end: u64) -> io::Result<(Frontier, Vec<u8>)> {
        let room = end
            .checked_sub(at.end)
            .and_then(|n| n.checked_sub((LENGTH + HASH) as u64))
            .ok_or_else(|| invalid("incomplete relay record"))?;
        self.file.seek(SeekFrom::Start(at.end))?;
        let mut length = [0; LENGTH];
        self.file.read_exact(&mut length)?;
        let len = u64::from_be_bytes(length);
        if len > room {
            return Err(invalid("incomplete relay payload"));
        }
        let mut bytes = Vec::new();
        (&mut self.file).take(len).read_to_end(&mut bytes)?;
        let mut digest = [0; HASH];
        self.file.read_exact(&mut digest)?;
        let next = at.advance(&bytes)?;
        if next.digest != digest {
            return Err(invalid("damaged relay prefix"));
        }
        Ok((next, bytes))
    }

    pub fn next_until(&mut self, end: u64) -> io::Result<Option<Entry>> {
        if end > self.limit.end && end > self.durable_end()? {
            return Err(invalid("beyond durable relay frontier"));
        }
        let start = self.position();
        if start == end {
            return Ok(None);
        }
        let (next, bytes) = self.frame(self.cursor.0, end)?;
        if next.end == self.limit.end && next.digest != self.limit.digest {
            return Err(invalid("damaged relay prefix"));
        }
        let TimedRecord {
            record,
            observed_ms,
            ..
        } = serde_json::from_slice(&bytes).map_err(|_| invalid("invalid relay record"))?;
        self.cursor.0 = next;
        Ok(Some(Entry {
            observed_ms,
            span: Span {
                log_id: next.log_id,
                start,
                end: next.end,
            },
            record,
        }))
    }
}
