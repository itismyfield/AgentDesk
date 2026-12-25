use super::host_reconcile::HostReconcile;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HerdrSourceAttach {
    NotHerdr,
    Refused(HostReconcile),
    OutsideScope,
    NoBaseline,
    AwaitingClear,
    NotPublished,
    SourceUnproven,
    Published {
        bound: bool,
        agent_agrees: Option<bool>,
    },
}
