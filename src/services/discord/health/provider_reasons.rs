pub const PROVIDER_DISCONNECTED: &str = "disconnected";
pub const PROVIDER_RESTART_PENDING: &str = "restart_pending";
pub const PROVIDER_RECONCILE_IN_PROGRESS: &str = "reconcile_in_progress";
pub const PROVIDER_RECONCILE_STALLED: &str = "reconcile_stalled";
pub const PROVIDER_GATEWAY_STANDBY: &str = "gateway_standby";
pub const PROVIDER_DEFERRED_HOOKS_BACKLOG: &str = "deferred_hooks_backlog";
pub const PROVIDER_RECOVERING_CHANNELS: &str = "recovering_channels";

pub const PROVIDER_BARE_REASONS: &[&str] = &[
    PROVIDER_DISCONNECTED,
    PROVIDER_RESTART_PENDING,
    PROVIDER_RECONCILE_IN_PROGRESS,
    PROVIDER_RECONCILE_STALLED,
    PROVIDER_GATEWAY_STANDBY,
    crate::services::tui_o::topology::TUI_OUTPUT_REQUIRES_GATEWAY,
];
pub const PROVIDER_COUNTED_REASONS: &[&str] = &[
    PROVIDER_DEFERRED_HOOKS_BACKLOG,
    PROVIDER_RECOVERING_CHANNELS,
];
