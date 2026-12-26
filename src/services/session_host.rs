pub mod hosted {
    pub mod contract;
    #[cfg(unix)]
    pub mod external_probe;
    pub mod observe;
    pub mod pane_probe;
    pub mod policy;
    pub mod provenance;
    #[cfg(unix)]
    pub mod server_env;
    #[cfg(unix)]
    pub mod transport;
}
pub mod adopted;
pub use adopted::EXTERNAL_OWNED;
#[cfg(unix)]
mod call_failure;
#[cfg(unix)]
pub mod event_stream;
#[cfg(unix)]
mod herdr_core;
pub mod host_decision;
pub mod hosted_gate;
pub mod hosted_run;
#[cfg(unix)]
pub mod hosted_turn_launch;
pub mod idle_cleanup;
pub mod model;
pub mod operation_policy;
mod pane_state;
#[cfg(unix)]
mod recover;
pub mod surface_policy;
pub(crate) mod terminal_choice;
pub mod thread_host;
pub mod thread_launch;
#[cfg(unix)]
pub use recover::{
    HostRecovery, HostedEndpointId, HostedExecutionMatch, HostedExecutionReader, HostedMismatch,
    HostedPaneEvidence, HostedPaneReading, HostedUnknown, NoHostedEndpoint, recover,
};
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use recover::{
    HostedCurrentExecution, HostedMarkerEvidence, compare_hosted_execution, recover_in_effect,
};
pub mod registry;
mod resolve;
#[cfg(unix)]
mod rex;
#[cfg(all(unix, any(test, feature = "test-support")))]
pub mod session_fixture_tests;
mod session_record;
mod source_fence;
#[cfg(unix)]
pub mod terminal_switch;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod traits;
pub use hosted::contract::ServerWitness;
pub use hosted::observe::RestoreUnverified;
pub use hosted::pane_probe::START_SLACK;
pub use hosted::policy;
#[cfg(unix)]
pub use hosted::provenance::{StartIdentity, boot_time};
#[cfg(any(test, feature = "test-support"))]
pub use hosted_gate::shut_execution_for_test;
pub use hosted_gate::{
    HostedGateRefusal, Mutation as HostedMutation, PaneProvider, PaneReading, TerminationFence,
};
pub use hosted_gate::{
    close_execution_fence, execution_closing, execution_detached, restore_execution_fence,
    try_notice_fence,
};
pub use idle_cleanup::IdleWorkspaceSweep;
#[cfg(unix)]
pub use idle_cleanup::agy_process_ended;
pub use model::{
    CreateError, CreateSpec, CreatedSession, HostCapabilities, HostError, HostKey, HostKind,
    HostLiveness, HostMutation, HostOscEvent, HostPresence, HostRefusal, HostResumeObservation,
    HostSessionRef, HostStatusObservation, HostedRuntimeLocator, InterruptOutcome, LiveSetting,
    Osc7501Record, Osc7501State, Osc7577ResumeRecord, SettingApplied, SettingError, SettingRequest,
    SubmitAck, TerminateOutcome,
};
pub use pane_state::{HostKindMarker, SessionPresence, read_host_kind_marker};
pub use resolve::{HostWitness, SessionTargetEvidence};
pub use session_record::session_record_witness;
pub(crate) use source_fence::session_temp_prefix;
pub use source_fence::{
    CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT, TmuxSourceAuthority, agentdesk_temp_dir,
    current_tmux_owner_marker, ensure_sessions_dir_on_startup, invalidate_session_temp_source,
    legacy_tmp_session_path, persistent_sessions_dir, resolve_session_temp_path, session_temp_path,
    session_temp_path_read_only, try_with_tmux_source_authority,
    with_session_temp_source_authority, with_tmux_source_authority,
};
#[cfg(any(test, feature = "test-support"))]
pub use source_fence::{SOURCE_AUTHORITY_CONTENDED, source_authority_contention_key_for_tests};
pub use traits::{HostOscEventStream, InteractiveSessionHost};
