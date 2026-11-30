//! Narrow KE ports onto the provider runtimes the Discord health registry holds.
//! KE takes these instead of the registry, which implements them on its side.

mod turn_stop;
pub use turn_stop::{
    FINISH_UNOBSERVED_PATH, InflightDisposition, RuntimeTurnStopResult, TOKEN_SUPERSEDED_PATH,
};
pub use turn_stop::{PendingQueueView, TurnStopJudgement, TurnStopPort};

mod app_health;
mod headless_turn;
pub mod owner_input;
mod queue_cancel;
mod registry;
mod resume_runtime;
mod routine_process;
mod slot_reset;
mod stale_sweep;
pub use app_health::{AppHealth, AppHealthBinding, AppHealthRegistry};
pub use headless_turn::{
    HeadlessDmTurnStart, HeadlessTurnPort, HeadlessTurnReservationView, HeadlessTurnStart,
};
pub use owner_input::OwnerInputRuntimePort;
pub use queue_cancel::FinishCancelledMailboxResult;
pub use queue_cancel::QueueCancelPort;
pub use registry::{
    RuntimeRegistryPort, install_runtime_registry_accessor, published_runtime_registry,
};
pub use resume_runtime::{ResumePorts, ResumeRuntimePort};
pub use routine_process::RoutineProcessPort;
pub use slot_reset::{
    ManagedResetPort, SlotResetOutcome, SlotResetVerdict, SlotRowGuard, SlotRuntimeHealth,
    slot_runtime_health,
};
pub use stale_sweep::{AxisBSite, StaleSweepPort, stale_sweep_port};
