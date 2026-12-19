use crate::services::agent_protocol::RuntimeHandoffKind;

pub(super) type Ready = fn(u64, RuntimeHandoffKind) -> bool;
pub(super) type WriterPolicy = fn(u64) -> Option<String>;

pub struct ChildLaunchPermit {
    parent: u64,
}

pub(super) fn writer_kind(provider: &str) -> RuntimeHandoffKind {
    if provider == "codex" {
        RuntimeHandoffKind::CodexTui
    } else {
        RuntimeHandoffKind::ClaudeTui
    }
}

#[cfg(unix)]
impl ChildLaunchPermit {
    pub(super) fn fresh(
        channel: u64,
        parent: u64,
        writer_policy: WriterPolicy,
        ready: Ready,
        expected: String,
    ) -> Option<Self> {
        (writer_policy(channel) == Some(expected)
            && !ready(channel, RuntimeHandoffKind::ClaudeTui)
            && ready(parent, RuntimeHandoffKind::ClaudeTui))
        .then_some(Self { parent })
    }

    pub(super) fn parent(&self) -> u64 {
        self.parent
    }
}
