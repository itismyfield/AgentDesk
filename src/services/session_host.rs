//! Session host boundary: where an interactive provider session lives and the observation, input,
//! create, terminate and restart-read effects on it. Admission, identity and cancel routing stay
//! with owners.

pub mod herdr {
    #[cfg(unix)]
    pub mod autostart;
    pub mod contract;
    #[cfg(unix)]
    pub mod external_probe;
    #[cfg(unix)]
    pub mod launch_host;
    pub mod model;
    pub mod observe;
    pub mod pane_probe;
    pub mod policy;
    pub mod provenance;
    // Unix-socket only; no Windows transport exists.
    #[cfg(unix)]
    pub mod transport;
    pub mod wire;
}
pub mod adopted;
pub use adopted::EXTERNAL_OWNED;
#[cfg(unix)]
mod call_failure;
mod create;
#[cfg(any(test, feature = "test-support"))]
pub use create::create_in_effect;
pub use create::{HostCreate, create_herdr};
#[cfg(all(test, unix))]
mod contract_tests;
#[cfg(unix)]
pub mod event_stream;
#[cfg(unix)]
mod herdr_core;
pub mod herdr_gate;
pub mod herdr_host;
pub mod herdr_registry;
#[cfg(unix)]
mod herdr_settings;
pub mod host_decision;
#[cfg(unix)]
pub mod hosted_turn_launch;
mod idle_cleanup;
#[cfg(unix)]
pub mod idle_workspaces;
pub mod surface_policy;
pub mod thread_host;
pub mod thread_launch;
pub use herdr_registry::HerdrRegistry;
#[cfg(any(test, feature = "test-support"))]
pub mod herdr_socket_rig_tests;
pub mod model;
pub mod operation_policy;
mod pane_state;
// Only unix keeps a Herdr execution to read again after a restart.
#[cfg(unix)]
mod recover;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use recover::{
    HerdrCurrentExecution, HerdrMarkerEvidence, compare_herdr_execution, recover_in_effect,
};
#[cfg(unix)]
pub use recover::{
    HerdrEndpointId, HerdrExecutionMatch, HerdrExecutionReader, HerdrMismatch, HerdrPaneEvidence,
    HerdrPaneReading, HerdrUnknown, HostRecovery, NoHerdrEndpoint, SocketHerdrReader, recover,
};
pub mod registry;
mod resolve;
#[cfg(unix)]
mod rex;
#[cfg(any(test, feature = "test-support"))]
pub mod session_core_rig_tests;
mod session_record;
mod source_fence;
mod submit;
#[cfg(unix)]
pub mod terminal_switch;
pub(crate) use submit::{HERDR_UNSENT, herdr_written};
pub(crate) mod termination;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod traits;
// Test seams: the Herdr internals the session-host tests reach from their upper-crate hosts.
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod herdr_for_test {
    pub type WriteAdmission = super::herdr::contract::WriteAdmission;
    pub use super::herdr::{
        contract, launch_host, model, observe, pane_probe, policy, provenance, transport, wire,
    };
}
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod herdr_gate_for_test {
    pub use super::herdr_gate::*;
}
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod herdr_registry_for_test {
    pub use super::herdr_registry::*;
}
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use herdr_host::HerdrHost;
pub use idle_cleanup::IdleWorkspaceSweep;
#[cfg(unix)]
pub use idle_cleanup::agy_process_ended;

#[cfg(unix)]
pub use herdr::autostart;
pub use herdr::contract::ServerWitness;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use herdr::model::HerdrEndpoint;
pub use herdr::policy;
pub use herdr_gate::retired_execution;
#[cfg(any(test, feature = "test-support"))]
pub use herdr_gate::shut_execution_for_test;
pub use herdr_gate::{
    close_execution_fence, execution_closing, restore_execution_fence, try_notice_fence,
};
// The unix Herdr turn executor, behind its off-by-default switch, builds targets here.
#[cfg_attr(not(test), allow(unused_imports))]
pub use herdr_gate::{
    HerdrGateRefusal, HerdrPaneView, HerdrTarget, Mutation as HerdrMutation, PaneProvider,
    PaneReading, TerminationFence,
};
#[cfg_attr(not(test), allow(unused_imports))]
pub use herdr_registry::registry as herdr_endpoints;
// Dormant: activation constructs it for a configured endpoint.
#[cfg(unix)]
#[cfg_attr(not(test), allow(unused_imports))]
pub use herdr::launch_host::SocketHerdrLaunchHost;
#[cfg(unix)]
pub use herdr::launch_host::{GrantedServer, ReplacedServer};
pub use herdr::observe::RestoreUnverified;
pub use herdr::pane_probe::{EvidenceGap, PaneOccupant, START_SLACK};
#[cfg(unix)]
pub use herdr::provenance::{StartIdentity, boot_time};
pub use model::{
    CreateError, CreateSpec, CreatedSession, HostCapabilities, HostError, HostKey, HostKind,
    HostKindResolution, HostKindSource, HostLiveness, HostMutation, HostOscEvent, HostPresence,
    HostRefusal, HostResumeObservation, HostSessionRef, HostStatusObservation,
    HostedRuntimeLocator, InterruptOutcome, LiveSetting, Osc7501Record, Osc7501State,
    Osc7577ResumeRecord, SettingApplied, SettingRequest, SubmitAck, TerminateOutcome,
    TerminateRequest,
};
pub use pane_state::{HostKindMarker, SessionPresence, read_host_kind_marker};
pub use resolve::{HostEvidence, HostWitness, SessionTargetEvidence, resolve_host_kind};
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
pub use submit::{AuthorizedHostTarget, InputSource, SubmitPayload};
pub use traits::{HostOscEventStream, InteractiveSessionHost};
// Only the keyed teardown gate consumes the resolver and guard so far.
#[cfg_attr(not(test), allow(unused_imports))]
pub use {
    resolve::{
        ResolvedSessionTarget, SessionTargetEvidenceSource, SessionTargetInput, TargetHost,
        TargetSource, UnknownHost, resolve_session_target,
    },
    session_record::session_record_witness,
};
