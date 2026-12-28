pub const RETIRED_HOST: &str = "herdr";

#[macro_export]
macro_rules! session_host_engines {
    ($define:ident) => {
        $define! {
            (HerdrCore, herdr_core, hc, b"HC_", ["HC_SOCKET"]),
            (Rex, rex, rex, b"REX_", ["REX_SERVER", "REX_RUNTIME_DIR"]),
        }
    };
}

macro_rules! define_host_kinds {
    ($(($kind:ident, $storage:ident, $module:ident, $prefix:literal, [$($var:literal),*])),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum HostKind {
            Retired,
            $($kind,)+
        }

        impl HostKind {
            pub fn as_str(self) -> &'static str {
                match self {
                    Self::Retired => RETIRED_HOST,
                    $(Self::$kind => stringify!($storage),)+
                }
            }

            pub fn label(self) -> &'static str {
                match self {
                    Self::Retired => RETIRED_HOST,
                    $(Self::$kind => stringify!($module),)+
                }
            }
        }

        const ENGINES: &[(HostKind, &[u8], &[&str])] = &[
            $((HostKind::$kind, $prefix, &[$($var),*]),)+
        ];
    };
}

session_host_engines!(define_host_kinds);

pub fn hosted_kinds() -> impl Iterator<Item = HostKind> {
    ENGINES.iter().map(|&(kind, _, _)| kind)
}

pub fn supported_session_host_names() -> Vec<&'static str> {
    hosted_kinds().map(HostKind::as_str).collect()
}

pub fn endpoint_vars() -> impl Iterator<Item = &'static str> {
    ENGINES.iter().flat_map(|&(_, _, vars)| vars).copied()
}

pub fn terminal_env(key: &[u8]) -> bool {
    ENGINES.iter().any(|&(_, p, _)| key.starts_with(p))
}

impl HostKind {
    pub fn from_persisted(value: &str) -> Option<Self> {
        hosted_kinds()
            .chain([Self::Retired])
            .find(|kind| kind.as_str() == value)
    }

    pub fn from_label(value: &str) -> Option<Self> {
        hosted_kinds().find(|kind| kind.label() == value)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EffortResume {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<Box<OriginalSession>>,
    pub operation: String,
    pub native_session: String,
    pub retired_nonce: String,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessStamp {
    pub pid: u32,
    pub start: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OriginalSession {
    pub process: ProcessStamp,
    pub path: std::path::PathBuf,
    pub cwd: std::path::PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<std::path::PathBuf>,
    pub node: String,
}

pub fn hosts_sessions(persisted: &str) -> bool {
    session_host_name(persisted).is_some()
}

pub fn session_host_name(persisted: &str) -> Option<&'static str> {
    HostKind::from_persisted(persisted).map(HostKind::as_str)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKindMarker {
    Absent,
    Known(HostKind),
    Unrecognized(String),
    ReadFailed(String),
}

impl HostKindMarker {
    pub fn is_retired(&self) -> bool {
        matches!(self, Self::Known(HostKind::Retired))
    }

    pub fn names_a_session_host(&self) -> bool {
        matches!(self, Self::Known(_))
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
