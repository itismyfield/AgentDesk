//! The common TUI input owner as callers outside the actor see it; test-only until its ingress is
//! wired. Each later slice adds its own `mod` line here and nothing else.
pub mod admission;
pub mod claude_handoff;
pub mod closed;
#[cfg(unix)]
pub mod cold;
pub mod delay_notice;
pub mod drive;
#[cfg(unix)]
pub mod early_pending;
pub mod effect;
pub(crate) mod effort_continue;
pub mod held_watch;
#[cfg(unix)]
pub mod hold_once;
pub mod ingress;
#[cfg(all(test, unix))]
mod native_intent_tests;
pub mod notice;
pub mod origin;
pub mod pending_recovery;
pub mod pump;
pub mod recovery;
pub(in crate::services::discord) mod refusal;
pub mod restart_gate;
pub mod restart_seed;
pub mod routine;
pub mod start;
pub mod target;

#[cfg(test)]
mod effort_close_tests;
#[cfg(test)]
mod effort_continue_tests;
