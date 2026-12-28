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
}
pub mod adopted;
pub use adopted::EXTERNAL_OWNED;
#[cfg(unix)]
mod call_failure;
#[cfg(unix)]
pub mod event_stream;
macro_rules! declare_host_modules {
    ($(($kind:ident, $storage:ident, $module:ident, $($rest:tt)*)),+ $(,)?) => {
        $(mod $module;)+
    };
}

adk_base::session_host_engines!(declare_host_modules);
pub mod host_action_gate;
pub mod host_decision;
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
pub mod terminal_choice;
pub mod thread_host;
pub mod thread_launch;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use recover::{
    HostedCurrentExecution, HostedMarkerEvidence, compare_hosted_execution, recover_in_effect,
};
#[cfg(unix)]
pub use recover::{
    HostedEndpointId, HostedExecutionMatch, HostedExecutionReader, HostedPaneEvidence,
    HostedPaneReading, NoHostedEndpoint, recover,
};
pub mod registry;
#[cfg(all(unix, any(test, feature = "test-support")))]
pub use registry::session_core_rig_tests::session_fixture_tests;
mod session_record;
mod source_fence;
#[cfg(unix)]
pub mod terminal_switch;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod traits;
#[cfg(any(test, feature = "test-support"))]
pub use host_action_gate::shut_execution_for_test;
pub use host_action_gate::{
    HostedGateRefusal, Mutation as HostedMutation, PaneProvider, PaneReading, TerminationFence,
};
pub use host_action_gate::{
    close_execution_fence, execution_closing, execution_detached, restore_execution_fence,
    try_notice_fence,
};
pub use hosted::contract::ServerWitness;
pub use hosted::observe::RestoreUnverified;
pub use hosted::pane_probe::START_SLACK;
pub use hosted::policy;
#[cfg(unix)]
pub use hosted::provenance::StartIdentity;
pub(crate) use hosted::provenance::process_stamp;
pub use idle_cleanup::IdleWorkspaceSweep;
pub use model::{
    CreateError, CreateSpec, CreatedSession, HostCapabilities, HostError, HostKey, HostKind,
    HostLiveness, HostMutation, HostOscEvent, HostPresence, HostRecovery, HostRefusal,
    HostResumeObservation, HostSessionRef, HostStatusObservation, HostedMismatch, HostedUnknown,
    InterruptOutcome, LiveSetting, Osc7501Record, Osc7501State, Osc7577ResumeRecord,
    SettingApplied, SettingError, SettingRequest, SubmitAck, TerminateOutcome,
};
pub use pane_state::{HostKindMarker, SessionPresence, read_host_kind_marker};
pub use session_record::{HostWitness, session_record_witness};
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
