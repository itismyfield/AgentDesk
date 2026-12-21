//! What the worker needs from the runtime it polls for and from the runtime that owns a channel;
//! the Discord layer implements the host and hands the port in when it starts the loop.

use super::IntakeWorkerLifecycle;
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;
use crate::services::cluster::intake_turn::{IntakeExecution, IntakeRequest};
use poise::serenity_prelude as serenity;
use serenity::ChannelId;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// A live read of one runtime's shutdown flag; it cannot set the flag.
pub type ShutdownProbe = Box<dyn Fn() -> bool + Send + Sync>;

/// One runtime as the worker sees it: its tick admission gate and its shutdown flag.
pub trait IntakeHost: Send + Sync + 'static {
    fn intake_lifecycle(&self) -> &IntakeWorkerLifecycle;
    fn shutdown_probe(&self) -> ShutdownProbe;
}

/// The channel owner's runtime with the REST client and credentials of that same runtime.
pub struct IntakeWorkerRuntime<S> {
    pub http: Arc<serenity::Http>,
    pub shared: Arc<S>,
    pub token: String,
}

/// The router's admission check for a channel, consulted before replay sources are trusted.
pub type CheckpointWaits = fn(ChannelId) -> bool;
pub type IntakeTurnFuture<'a> = Pin<
    Box<
        dyn Future<Output = Result<IntakeExecution, Box<dyn std::error::Error + Send + Sync>>>
            + Send
            + 'a,
    >,
>;
pub struct WorkerTurn {
    pub(super) request: IntakeRequest,
    #[cfg(unix)]
    pub(super) waits: CheckpointWaits,
    #[cfg(unix)]
    pub(super) proof: super::BeforeEffects,
}

#[cfg(any(test, feature = "test-support"))]
impl From<WorkerTurn> for IntakeRequest {
    fn from(turn: WorkerTurn) -> Self {
        turn.request
    }
}

pub type ExecuteIntakeTurn<S, T> = for<'a> fn(
    &'a Arc<serenity::http::Http>,
    &'a Arc<S>,
    &'a str,
    T,
    PendingUploads,
) -> IntakeTurnFuture<'a>;
pub type ResolveRuntimeFuture<'a, S> =
    Pin<Box<dyn Future<Output = Result<IntakeWorkerRuntime<S>, String>> + Send + 'a>>;
/// Finds the runtime that owns a channel, starting from the runtime that claimed the row.
pub(crate) type ResolveRuntime<S> = for<'a> fn(&'a S, ChannelId) -> ResolveRuntimeFuture<'a, S>;

/// Router decisions the worker needs; the Discord runtime hands them in when it starts the loop.
pub struct IntakeTurnPort<S, T = IntakeRequest> {
    pub checkpoint_waits: CheckpointWaits,
    pub execute: ExecuteIntakeTurn<S, T>,
    pub resolve_runtime: ResolveRuntime<S>,
}

// Function pointers copy whatever the host is, so the host needs neither `Clone` nor `Copy`.
impl<S, T> Clone for IntakeTurnPort<S, T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<S, T> Copy for IntakeTurnPort<S, T> {}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
