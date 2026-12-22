pub(crate) const PROVIDER_DISCONNECTED: &str = "disconnected";
pub(crate) const PROVIDER_RESTART_PENDING: &str = "restart_pending";
pub(crate) const PROVIDER_RECONCILE_IN_PROGRESS: &str = "reconcile_in_progress";
pub(crate) const PROVIDER_RECONCILE_STALLED: &str = "reconcile_stalled";
pub(crate) const PROVIDER_GATEWAY_STANDBY: &str = "gateway_standby";
pub(crate) const PROVIDER_DEFERRED_HOOKS_BACKLOG: &str = "deferred_hooks_backlog";
pub(crate) const PROVIDER_PENDING_QUEUE_DEPTH: &str = "pending_queue_depth";
pub(crate) const PROVIDER_RECOVERING_CHANNELS: &str = "recovering_channels";

pub(crate) const PROVIDER_BARE_REASONS: &[&str] = &[
    PROVIDER_DISCONNECTED,
    PROVIDER_RESTART_PENDING,
    PROVIDER_RECONCILE_IN_PROGRESS,
    PROVIDER_RECONCILE_STALLED,
    PROVIDER_GATEWAY_STANDBY,
    crate::services::tui_o::topology::TUI_OUTPUT_REQUIRES_GATEWAY,
];
pub(crate) const PROVIDER_COUNTED_REASONS: &[&str] = &[
    PROVIDER_DEFERRED_HOOKS_BACKLOG,
    PROVIDER_PENDING_QUEUE_DEPTH,
    PROVIDER_RECOVERING_CHANNELS,
];
