
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceFileIdentity {
    #[cfg(unix)]
    Unix {
        dev: u64,
        ino: u64,
    },
    Unavailable,
}

impl SourceFileIdentity {
    #[cfg(unix)]
    pub(crate) fn from_metadata(metadata: &std::fs::Metadata) -> Self {
        let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(metadata);
        Self::Unix { dev, ino }
    }

    pub fn from_open_file(file: &std::fs::File) -> Self {
        #[cfg(unix)]
        if let Ok(metadata) = file.metadata() {
            return Self::from_metadata(&metadata);
        }
        let _ = file;
        Self::Unavailable
    }
}
