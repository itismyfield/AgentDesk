//! The common TUI input owner as callers outside the actor see it; test-only until its ingress is
//! wired. Each later slice adds its own `mod` line here and nothing else.
pub mod admission;
pub mod claude_handoff;
pub mod closed;
#[cfg(unix)]
pub(crate) mod cold;
pub(crate) mod delay_notice;
pub(crate) mod drive;
pub(crate) mod effect;
pub(crate) mod effort_continue;
pub mod held_watch;
pub mod ingress;
#[cfg(all(test, unix))]
mod native_intent_tests;
pub mod notice;
pub mod origin;
pub mod pending_recovery;
pub mod pump;
pub mod recovery;
pub mod restart_gate;
pub mod restart_seed;
pub mod routine;
pub mod start;
pub mod target;

#[cfg(test)]
mod effort_close_tests;
#[cfg(test)]
mod effort_continue_tests;
