//! A cursor advances only across complete, hash-linked records in the synced prefix.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::domain::file_sync::fsync_parent_dir;
use crate::services::tui_o::store::{append_file_synced, replace_private};

pub const LOG: &str = "relay.log";
pub const SOCKET: &str = "control.sock";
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

pub(super) fn create_directory(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    fs::DirBuilder::new().mode(0o700).create(dir)?;
    #[cfg(windows)]
    windows::create_directory(dir)?;
    check_directory(dir)
}

pub(super) fn create_private(path: &Path, append: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    options.mode(0o600);
    options
        .write(!append)
        .append(append)
        .create_new(true)
        .open(path)
}

pub(super) fn check_directory(dir: &Path) -> io::Result<()> {
    #[cfg(windows)]
    let meta = windows::open(dir)?.metadata()?;
    #[cfg(unix)]
    let meta = fs::symlink_metadata(dir)?;
    #[cfg(unix)]
    private(&meta, 0o700)?;
    if !meta.is_dir() {
        return Err(invalid("invalid relay directory"));
    }
    Ok(())
}

pub(super) fn socket_address(dir: &Path) -> io::Result<PathBuf> {
    let socket = dir.join(SOCKET);
    match crate::config::test_instance::current().map_err(io::Error::other)? {
        None => Ok(socket),
        Some(instance) => instance_socket_address(dir, &instance.root, &std::env::current_dir()?),
    }
}

pub(super) fn instance_socket_address(dir: &Path, root: &Path, cwd: &Path) -> io::Result<PathBuf> {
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
    let depth = cwd
        .strip_prefix(root)
        .map_err(|_| invalid("relay test working directory is outside the instance"))?
        .components()
        .count();
    let mut address = PathBuf::new();
    address.extend(std::iter::repeat_n("..", depth));
    Ok(address.join(relative).join(SOCKET))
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
pub(super) fn check_socket(dir: &Path) -> io::Result<()> {
    check_directory(dir)?;
    let meta = fs::symlink_metadata(dir.join(SOCKET))?;
    private(&meta, 0o600)?;
    if !meta.file_type().is_socket() {
        return Err(invalid("invalid relay endpoint"));
    }
    Ok(())
}

#[cfg(unix)]
fn private(meta: &fs::Metadata, mode: u32) -> io::Result<()> {
    if meta.permissions().mode() & 0o777 != mode || meta.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "invalid relay ownership or mode",
        ));
    }
    Ok(())
}

pub(super) fn open_private(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    let file = windows::open(path)?;
    #[cfg(unix)]
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    #[cfg(unix)]
    private(&meta, 0o600)?;
    if !meta.is_file() {
        return Err(invalid("invalid relay file"));
    }
    Ok(file)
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
    /// Start of the Intent or Inbound record which caused this action, in this log.
    pub cause: u64,
    pub members: Vec<String>,
    pub direction: Direction,
    pub rpc_id: Option<Value>,
    #[serde(rename = "raw_b64", with = "raw_bytes")]
    pub raw: Vec<u8>,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal_at: Option<chrono::DateTime<chrono::Utc>>,
        #[serde(rename = "raw_b64", with = "raw_bytes")]
        raw: Vec<u8>,
    },
    WriteResult {
        accepted_start: u64,
        complete: bool,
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
    held: bool,
}

impl Journal {
    pub(super) fn create(dir: &Path, header: &Header) -> io::Result<Self> {
        header.validate()?;
        create_directory(dir)?;
        fsync_parent_dir(dir)?;
        let path = dir.join(LOG);
        let file = create_private(&path, true)?;
        fsync_parent_dir(&path)?;
        let mut journal = Self {
            file,
            path,
            frontier_path: dir.join(FRONTIER),
            committed: Frontier::empty(header.log_id),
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
        if self.held {
            return Err(invalid("relay log is held"));
        }
        // A short write or an uncertain frontier publication forbids all later appends.
        self.held = true;
        let bytes = if observed_ms.is_some() {
            serde_json::to_vec(&TimedRecord {
                record,
                observed_ms,
            })?
        } else {
            serde_json::to_vec(record)?
        };
        let next = self.committed.advance(&bytes)?;
        let mut frame = Vec::with_capacity(LENGTH + bytes.len() + HASH);
        frame.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
        frame.extend_from_slice(&bytes);
        frame.extend_from_slice(&next.digest);
        append_file_synced(&mut self.file, &self.path, &frame)?;
        replace_private(&self.frontier_path, &serde_json::to_vec(&next)?)?;
        let span = Span {
            log_id: next.log_id,
            start: self.end(),
            end: next.end,
        };
        self.committed = next;
        self.held = false;
        Ok(span)
    }
}

pub(super) struct Scan(pub(super) Frontier);

/// Reads one execution. The header is checked on open and the first position is just after it.
pub struct Prefix {
    file: File,
    frontier_path: PathBuf,
    cursor: Scan,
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

    fn first(dir: &Path, log_id: Uuid) -> io::Result<(Self, Header)> {
        check_directory(dir)?;
        let cursor = Frontier::empty(log_id);
        let mut reader = Self {
            file: open_private(&dir.join(LOG))?,
            frontier_path: dir.join(FRONTIER),
            cursor: Scan(cursor),
            limit: cursor,
        };
        let end = reader.durable_end()?;
        match reader.next_until(end)? {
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

    pub fn durable_end(&mut self) -> io::Result<u64> {
        let next: Frontier = serde_json::from_reader(open_private(&self.frontier_path)?)
            .map_err(|_| invalid("invalid relay frontier"))?;
        if next.log_id != self.cursor.0.log_id
            || next.end < self.limit.end
            || (next.end == self.limit.end && next.digest != self.limit.digest)
            || next.end > self.file.metadata()?.len()
        {
            return Err(invalid("invalid relay frontier"));
        }
        // Rename becomes visible before its directory sync. An independent reader also
        // confirms that entry before publishing its snapshot, including after a writer crash.
        fsync_parent_dir(&self.frontier_path)?;
        self.limit = next;
        Ok(next.end)
    }

    pub fn next_until(&mut self, end: u64) -> io::Result<Option<Entry>> {
        if end > self.limit.end && end > self.durable_end()? {
            return Err(invalid("beyond durable relay frontier"));
        }
        let start = self.position();
        if start == end {
            return Ok(None);
        }
        let room = end
            .checked_sub(start)
            .and_then(|n| n.checked_sub((LENGTH + HASH) as u64))
            .ok_or_else(|| invalid("incomplete relay record"))?;
        self.file.seek(SeekFrom::Start(start))?;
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
        let next = self.cursor.0.advance(&bytes)?;
        if next.digest != digest || (next.end == self.limit.end && digest != self.limit.digest) {
            return Err(invalid("damaged relay prefix"));
        }
        let TimedRecord {
            record,
            observed_ms,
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

#[cfg(windows)]
pub(super) mod windows {
    use super::*;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::ptr::{addr_of_mut, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::*;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ALL_ACCESS, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    #[repr(C)]
    #[derive(Default)]
    struct User {
        token: TOKEN_USER,
        sid: [u32; SECURITY_MAX_SID_SIZE as usize / 4],
    }

    fn current_user(user: &mut User) -> io::Result<PSID> {
        let mut token = null_mut();
        // SAFETY: the token is owned on success and the aligned output includes the maximum SID.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let token = OwnedHandle::from_raw_handle(token);
            if GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                std::ptr::from_mut(user).cast(),
                size_of::<User>() as u32,
                &mut 0,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(user.token.User.Sid)
    }

    pub(in crate::services::agy_acp::relay) fn create<T>(
        inherit: bool,
        operation: impl FnOnce(&mut SECURITY_ATTRIBUTES) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut user = User::default();
        let sid = current_user(&mut user)?;
        let mut storage = [0u32; 32];
        let acl = storage.as_mut_ptr().cast();
        let mut descriptor = SECURITY_DESCRIPTOR::default();
        let sd = std::ptr::from_mut(&mut descriptor).cast();
        let flags = if inherit {
            OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
        } else {
            0
        };
        // SAFETY: the SID, aligned single-ACE ACL and absolute descriptor live through creation.
        unsafe {
            if InitializeAcl(acl, std::mem::size_of_val(&storage) as u32, ACL_REVISION) == 0
                || AddAccessAllowedAceEx(acl, ACL_REVISION, flags, FILE_ALL_ACCESS, sid) == 0
                || InitializeSecurityDescriptor(sd, 1) == 0
                || SetSecurityDescriptorOwner(sd, sid, 0) == 0
                || SetSecurityDescriptorDacl(sd, 1, acl, 0) == 0
                || SetSecurityDescriptorControl(sd, SE_DACL_PROTECTED, SE_DACL_PROTECTED) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        operation(&mut SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        })
    }

    pub(super) fn create_directory(path: &Path) -> io::Result<()> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
        let mut path: Vec<_> = path.as_os_str().encode_wide().collect();
        if path.contains(&0) {
            return Err(invalid("invalid relay directory"));
        }
        path.push(0);
        create(true, |attrs| {
            // SAFETY: path is terminated and attrs borrows a live descriptor.
            if unsafe { CreateDirectoryW(path.as_ptr(), attrs) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })
    }

    pub(in crate::services::agy_acp::relay) fn verify(handle: &impl AsRawHandle) -> io::Result<()> {
        let mut user = User::default();
        let sid = current_user(&mut user)?;
        let (mut owner, mut acl, mut sd, mut ace) =
            (null_mut(), null_mut(), null_mut(), null_mut());
        // SAFETY: GetSecurityInfo owns the returned descriptor, including its ACL and owner, until LocalFree.
        unsafe {
            let rc = GetSecurityInfo(
                handle.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut acl,
                null_mut(),
                &mut sd,
            );
            if rc != 0 {
                return Err(io::Error::from_raw_os_error(rc as i32));
            }
            let private = !owner.is_null()
                && EqualSid(owner, sid) != 0
                && !acl.is_null()
                && (*acl).AceCount == 1
                && GetAce(acl, 0, &mut ace) != 0
                && (*ace.cast::<ACE_HEADER>()).AceType == 0
                && EqualSid(
                    addr_of_mut!((*ace.cast::<ACCESS_ALLOWED_ACE>()).SidStart).cast(),
                    sid,
                ) != 0;
            LocalFree(sd);
            if !private {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "invalid relay owner or ACL",
                ));
            }
        }
        Ok(())
    }

    pub(super) fn open(path: &Path) -> io::Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(invalid("relay reparse point"));
        }
        verify(&file)?;
        Ok(file)
    }
}
