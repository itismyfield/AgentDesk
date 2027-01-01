use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
};

#[derive(Debug, Clone)]
pub struct Metadata {
    inner: std::fs::Metadata,
    pub identity: (u64, u64),
    pub links: u64,
}

impl std::ops::Deref for Metadata {
    type Target = std::fs::Metadata;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

pub fn file(file: &File) -> io::Result<Metadata> {
    let info = winapi_util::file::information(file)?;
    let identity = (info.volume_serial_number(), info.file_index());
    if identity == (0, 0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing file identity",
        ));
    }
    Ok(Metadata {
        inner: file.metadata()?,
        identity,
        links: info.number_of_links(),
    })
}

fn open(path: &Path, flags: u32) -> io::Result<Metadata> {
    file(
        &OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | flags)
            .open(path)?,
    )
}

pub fn path(path: impl AsRef<Path>) -> io::Result<Metadata> {
    open(path.as_ref(), 0)
}

pub fn link(path: impl AsRef<Path>) -> io::Result<Metadata> {
    open(path.as_ref(), FILE_FLAG_OPEN_REPARSE_POINT)
}

pub fn transcript_handle(path: &Path, delete: bool, pinned: bool) -> io::Result<File> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let share = if pinned || delete {
        FILE_SHARE_READ
    } else {
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
    };
    let file = OpenOptions::new()
        .access_mode(FILE_GENERIC_READ | if delete { DELETE } else { 0 })
        .share_mode(share)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}

pub fn transcript_owned(file: &File) -> bool {
    super::private_file::windows::check_owner(file, false).is_ok()
}

pub fn unlink_transcript(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
    };
    let disposition = FILE_DISPOSITION_INFO {
        DeleteFile: true.into(),
    };
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            std::ptr::from_ref(&disposition).cast(),
            std::mem::size_of_val(&disposition) as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
