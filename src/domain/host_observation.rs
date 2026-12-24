enum_labels!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum HostKind {
        Process => "process",
        Herdr => "herdr",
    }
    pub fn as_str(self) -> &'static str
);

impl HostKind {
    pub fn from_persisted(value: &str) -> Option<Self> {
        match value {
            "process" => Some(Self::Process),
            "herdr" => Some(Self::Herdr),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKindMarker {
    Absent,
    Known(HostKind),
    Unrecognized(String),
    ReadFailed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostPresence {
    Present,
    Missing,
    ProbeFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostLiveness {
    Live,
    DeadOrAbsent,
    ProbeError,
}

impl From<bool> for HostLiveness {
    fn from(live: bool) -> Self {
        if live { Self::Live } else { Self::DeadOrAbsent }
    }
}
