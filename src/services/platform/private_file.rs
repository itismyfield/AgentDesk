use std::fs::File;
use std::io;
use std::path::Path;

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

#[cfg(unix)]
pub(crate) fn private(meta: &std::fs::Metadata, mode: u32) -> io::Result<()> {
    if meta.permissions().mode() & 0o777 != mode || meta.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "invalid relay ownership or mode",
        ));
    }
    Ok(())
}

pub(crate) fn ensure_private_directory(dir: &Path) -> io::Result<()> {
    let parent = dir.parent().ok_or(io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(parent)?;
    let meta = std::fs::symlink_metadata(parent)?;
    if !meta.is_dir() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    #[cfg(windows)]
    if std::os::windows::fs::MetadataExt::file_attributes(&meta)
        & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
        != 0
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    #[cfg(unix)]
    let created =
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700).create(dir);
    #[cfg(windows)]
    let created = windows::create_directory_with_children(dir, true);
    if let Err(err) = created
        && err.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(err);
    }
    check_directory(dir)
}

pub(crate) fn check_directory(dir: &Path) -> io::Result<()> {
    #[cfg(windows)]
    let meta = windows::open(dir)?.metadata()?;
    #[cfg(unix)]
    let meta = std::fs::symlink_metadata(dir)?;
    #[cfg(unix)]
    private(&meta, 0o700)?;
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid private directory",
        ));
    }
    Ok(())
}

pub(crate) fn open_private(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    let file = windows::open(path)?;
    #[cfg(unix)]
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    #[cfg(unix)]
    private(&meta, 0o600)?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid relay file",
        ));
    }
    Ok(file)
}

#[cfg(unix)]
pub(crate) fn create_private(path: &Path, append: bool) -> io::Result<File> {
    std::fs::OpenOptions::new()
        .mode(0o600)
        .write(!append)
        .append(append)
        .create_new(true)
        .open(path)
}

#[cfg(windows)]
pub(crate) use windows::create_private;

#[cfg(windows)]
pub(crate) mod windows {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::{Component, Prefix};

    use std::ptr::addr_of_mut;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};

    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };

    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Security::*;
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ALL_ACCESS, FILE_ATTRIBUTE_NORMAL,
        FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_DATA,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    #[repr(C)]
    #[derive(Default)]
    pub(crate) struct User {
        token: TOKEN_USER,
        sid: [u32; SECURITY_MAX_SID_SIZE as usize / 4],
    }

    pub(crate) fn current_user(user: &mut User) -> io::Result<PSID> {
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

    pub(crate) fn owner_only<T>(
        operation: impl FnOnce(&mut SECURITY_ATTRIBUTES) -> io::Result<T>,
    ) -> io::Result<T> {
        owner_attributes(0, operation)
    }

    fn owner_attributes<T>(
        inheritance: u32,
        operation: impl FnOnce(&mut SECURITY_ATTRIBUTES) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut user = User::default();
        let sid = current_user(&mut user)?;
        let mut storage = [0u32; 32];
        let acl = storage.as_mut_ptr().cast();
        let mut descriptor = SECURITY_DESCRIPTOR::default();
        let sd = std::ptr::from_mut(&mut descriptor).cast();
        // SAFETY: the SID, aligned single-ACE ACL and absolute descriptor live through creation.
        unsafe {
            if InitializeAcl(acl, std::mem::size_of_val(&storage) as u32, ACL_REVISION) == 0
                || AddAccessAllowedAceEx(acl, ACL_REVISION, inheritance, FILE_ALL_ACCESS, sid) == 0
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

    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        let path = std::path::absolute(path)?;
        let disk = matches!(path.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_)));
        let verbatim = if disk { r"\\?\" } else { "" };
        let mut wide: Vec<_> = verbatim.encode_utf16().collect();
        wide.extend(path.as_os_str().encode_wide());
        if wide.contains(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        wide.push(0);
        Ok(wide)
    }

    pub(crate) fn create_directory(path: &Path) -> io::Result<()> {
        create_directory_with_children(path, false)
    }

    pub(super) fn create_directory_with_children(path: &Path, inherit: bool) -> io::Result<()> {
        let path = wide(path)?;
        let inheritance = if inherit {
            CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE
        } else {
            0
        };
        owner_attributes(inheritance, |attrs| {
            // SAFETY: path is terminated and attrs borrows a live descriptor.
            if unsafe { CreateDirectoryW(path.as_ptr(), attrs) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })
    }

    pub(crate) fn create_private(path: &Path, append: bool) -> io::Result<File> {
        let path = wide(path)?;
        let denied = if append { FILE_WRITE_DATA } else { 0 };
        owner_only(|attrs| {
            // SAFETY: path is terminated, attrs borrows a live descriptor, and File solely owns the new handle.
            unsafe {
                let handle = CreateFileW(
                    path.as_ptr(),
                    FILE_GENERIC_WRITE & !denied,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    attrs,
                    CREATE_NEW,
                    FILE_ATTRIBUTE_NORMAL,
                    null_mut(),
                );
                if handle == INVALID_HANDLE_VALUE {
                    return Err(io::Error::last_os_error());
                }
                Ok(File::from_raw_handle(handle))
            }
        })
    }

    pub(crate) fn verify(handle: &impl AsRawHandle) -> io::Result<()> {
        check_owner(handle, true)
    }

    pub(crate) fn check_owner(handle: &impl AsRawHandle, private_acl: bool) -> io::Result<()> {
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
            let trusted = [WinBuiltinAdministratorsSid, WinLocalSystemSid];
            let private = !owner.is_null()
                && (EqualSid(owner, sid) != 0
                    || (!private_acl
                        && trusted
                            .into_iter()
                            .any(|kind| IsWellKnownSid(owner, kind) != 0)))
                && (!private_acl
                    || (!acl.is_null()
                        && (*acl).AceCount == 1
                        && GetAce(acl, 0, &mut ace) != 0
                        && (*ace.cast::<ACE_HEADER>()).AceType == 0
                        && EqualSid(
                            addr_of_mut!((*ace.cast::<ACCESS_ALLOWED_ACE>()).SidStart).cast(),
                            sid,
                        ) != 0));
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

    pub(crate) fn open(path: &Path) -> io::Result<File> {
        open_owned(path, true, false)
    }

    pub fn open_owned(path: &Path, private_acl: bool, lock: bool) -> io::Result<File> {
        let mut options = std::fs::OpenOptions::new();
        if lock {
            options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
        }
        let file = options
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "reparse point",
            ));
        }
        check_owner(&file, private_acl)?;
        Ok(file)
    }

    pub(crate) fn rename_write_through(from: &Path, to: &Path) -> io::Result<()> {
        use std::time::{Duration, Instant};
        use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
        use windows_sys::Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };
        if let Err(error) = open_owned(to, false, false)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error);
        }
        let (from, to) = (wide(from)?, wide(to)?);
        let deadline = Instant::now() + Duration::from_secs(1);
        while unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            let error = io::Error::last_os_error();
            let busy = [ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION]
                .into_iter()
                .any(|code| error.raw_os_error() == Some(code as i32));
            if !busy || Instant::now() >= deadline {
                return Err(error);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::windows::{create_private, open, rename_write_through};
    use std::io::{Read, Write};

    #[test]
    fn private_file_is_replaced_while_another_reader_keeps_opening_it() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("durable-end");
        let publish = |round: u32| {
            let next = root.path().join("next");
            let mut file = create_private(&next, false)?;
            file.write_all(&round.to_be_bytes())?;
            drop(file);
            rename_write_through(&next, &path)
        };
        publish(0).unwrap();
        std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                let mut seen = 0;
                while seen < 300 {
                    let mut bytes = [0; 4];
                    open(&path)?.read_exact(&mut bytes)?;
                    seen = u32::from_be_bytes(bytes);
                }
                std::io::Result::Ok(())
            });
            let written = (1..=300).try_for_each(publish);
            if written.is_err() {
                std::fs::write(&path, 300_u32.to_be_bytes()).unwrap();
            }
            let read = reader.join().unwrap();
            written.unwrap();
            read.unwrap();
        });
    }
}
