//! The common TUI input owner as callers outside the actor see it; test-only until its ingress is
//! wired. Each later slice adds its own `mod` line here and nothing else.
pub(crate) mod admission;
pub(crate) mod claude_handoff;
pub(crate) mod closed;
#[cfg(unix)]
pub(crate) mod cold;
pub(crate) mod delay_notice;
pub(crate) mod drive;
pub(crate) mod effect;
pub(crate) mod effort_continue;
pub(crate) mod held_watch;
pub(crate) mod ingress;
#[cfg(all(test, unix))]
mod native_intent_tests;
pub(crate) mod notice;
pub(crate) mod origin;
pub(crate) mod pending_recovery;
pub(crate) mod pump;
pub(crate) mod recovery;
pub(crate) mod restart_gate;
pub(crate) mod restart_seed;
pub(crate) mod routine;
pub(crate) mod start;
pub(crate) mod target;

#[cfg(test)]
mod effort_close_tests;
#[cfg(test)]
mod effort_continue_tests;
