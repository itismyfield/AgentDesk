//! Host kinds and marker observations; filesystem reads stay with their adapters.

enum_labels!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum HostKind {
        Process => "process",
        Herdr => "herdr",
        HerdrCore => "herdr_core",
        Rex => "rex",
    }
    /// Name written to disk (inflight locator, `.host_kind` marker).
    pub fn as_str(self) -> &'static str
);

impl HostKind {
    /// Exact inverse of `as_str`; any other text is `None`, never a tmux default.
    pub fn from_persisted(value: &str) -> Option<Self> {
        match value {
            "process" => Some(Self::Process),
            "herdr" => Some(Self::Herdr),
            "herdr_core" => Some(Self::HerdrCore),
            "rex" => Some(Self::Rex),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::HerdrCore => "hc",
            host => host.as_str(),
        }
    }

    pub fn is_hosted(self) -> bool {
        self != Self::Process
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffortResume {
    pub operation: String,
    pub native_session: String,
    pub retired_nonce: String,
    pub required: bool,
}

pub fn hosts_sessions(persisted: &str) -> bool {
    HostKind::from_persisted(persisted).is_some_and(HostKind::is_hosted)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKindMarker {
    Absent,
    Known(HostKind),
    /// Present but empty, truncated or naming a host this binary does not know.
    Unrecognized(String),
    /// Present but unreadable; never reported as absent.
    ReadFailed(String),
}

impl HostKindMarker {
    pub fn names_a_session_host(&self) -> bool {
        matches!(self, Self::Known(host) if host.is_hosted())
    }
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

impl From<HostLiveness> for HostPresence {
    fn from(seen: HostLiveness) -> Self {
        match seen {
            HostLiveness::Live => Self::Present,
            HostLiveness::DeadOrAbsent => Self::Missing,
            HostLiveness::ProbeError => Self::ProbeFailed,
        }
    }
}
