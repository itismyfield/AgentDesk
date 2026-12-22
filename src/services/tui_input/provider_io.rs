use std::{
    fs::{File, OpenOptions},
    io,
    path::Path,
};
pub(crate) enum ReadMode {
    Transcript,
    Receipt,
    Observation,
}
impl ReadMode {
    pub(crate) fn open(self, path: impl AsRef<Path>) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(match self {
                Self::Transcript => libc::O_NOFOLLOW | libc::O_NONBLOCK,
                Self::Receipt => libc::O_NOFOLLOW,
                Self::Observation => libc::O_NONBLOCK,
            });
        }
        options.open(path)
    }
    pub(crate) fn open_regular_readonly(self, path: impl AsRef<Path>) -> io::Result<File> {
        let file = self.open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("transcript is not a regular file"));
        }
        Ok(file)
    }
}
