use super::IntakeWorkerLifecycle;
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;
use crate::services::cluster::intake_turn::{IntakeExecution, IntakeRequest};
use poise::serenity_prelude as serenity;
use serenity::ChannelId;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub type ShutdownProbe = Box<dyn Fn() -> bool + Send + Sync>;

pub trait IntakeHost: Send + Sync + 'static {
    fn intake_lifecycle(&self) -> &IntakeWorkerLifecycle;
    fn shutdown_probe(&self) -> ShutdownProbe;
}

pub struct IntakeWorkerRuntime<S> {
    pub http: Arc<serenity::Http>,
    pub shared: Arc<S>,
    pub token: String,
}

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
pub(crate) type ResolveRuntime<S> = for<'a> fn(&'a S, ChannelId) -> ResolveRuntimeFuture<'a, S>;

pub struct IntakeTurnPort<S, T = IntakeRequest> {
    pub execute: ExecuteIntakeTurn<S, T>,
    pub resolve_runtime: ResolveRuntime<S>,
}

impl<S, T> Clone for IntakeTurnPort<S, T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<S, T> Copy for IntakeTurnPort<S, T> {}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
