use crate::services::session_host::HostLiveness;

pub struct SessionProbe {
    pub is_alive: Box<dyn Fn() -> bool + Send>,
    pub is_ready_for_input: Box<dyn Fn() -> bool + Send>,
}

impl SessionProbe {
    pub fn new(
        is_alive: impl Fn() -> bool + Send + 'static,
        is_ready_for_input: impl Fn() -> bool + Send + 'static,
    ) -> Self {
        Self {
            is_alive: Box::new(is_alive),
            is_ready_for_input: Box::new(is_ready_for_input),
        }
    }

    pub fn process(is_alive: impl Fn() -> bool + Send + 'static) -> Self {
        Self::new(is_alive, || false)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionLiveness {
    Alive,
    Missing,
    Unknown,
    ProbeFailed,
}

impl From<HostLiveness> for SessionLiveness {
    fn from(value: HostLiveness) -> Self {
        match value {
            HostLiveness::Live => Self::Alive,
            HostLiveness::DeadOrAbsent => Self::Missing,
            HostLiveness::ProbeError => Self::ProbeFailed,
        }
    }
}
