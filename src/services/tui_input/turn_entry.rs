use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLookup, HostedOwner, HostedRecord,
};
use crate::services::{
    claude::herdr_turn::{launched, load},
    discord::session_transition::UnplacedLease,
    herdr_launch::{
        ChildLaunchPlan, HerdrLaunch, HerdrLaunchEndpoint, HerdrLaunchHost, OwnerPort,
        launch_herdr_session,
        unplaced::{self, Resolution, Unplaced},
    },
    provider::{
        CancelToken, ProviderKind, cancel_token_claude_interrupt::herdr_stop_settlement_available,
    },
};
use sqlx::PgPool;
use std::sync::Arc;
use tokio::runtime::Handle;

pub(crate) fn check_child(
    child: Option<&ChildLaunchPlan>,
    owner: &HostedOwner,
    endpoint: &HerdrLaunchEndpoint,
    row: Option<&HostedRecord>,
    fresh: bool,
    error: &str,
) -> Result<(), String> {
    if let Some(plan) = child {
        plan.check(owner, endpoint)?;
        if !fresh || !plan.admits(row.unwrap_or(&HostedRecord::Legacy)) {
            return Err(error.into());
        }
    }
    Ok(())
}
pub(crate) fn prepare_interrupt(
    provider: ProviderKind,
    owner: &HostedOwner,
    cancel: Option<&CancelToken>,
    cancelled: &str,
) -> Result<(), String> {
    if (herdr_stop_settlement_available()
        || crate::services::tui_o::exact_submission::logical_key().is_some())
        && let Some(token) = cancel
        && token.try_prepare_herdr_interrupt(provider, owner).is_none()
    {
        return Err(
            match token.cancelled.load(std::sync::atomic::Ordering::Acquire) {
                true => cancelled.to_string(),
                false => "herdr turn: the token holds another turn's stop state".to_string(),
            },
        );
    }
    Ok(())
}
pub(crate) fn load_execution_for_nonce(
    runtime: &Handle,
    pool: &PgPool,
    owner: &HostedOwner,
    nonce: &str,
    accept: impl FnOnce(&HostedExecution) -> bool,
) -> Result<HostedExecution, String> {
    match runtime.block_on(load(pool, owner)) {
        HostedLookup::Found(found) => match found.record {
            HostedRecord::Known(record) if record.execution_nonce == nonce && accept(&record) => {
                Ok(record)
            }
            other => Err(format!("herdr turn: row moved on: {other:?}")),
        },
        other => Err(format!("herdr turn: row unreadable: {other:?}")),
    }
}

pub(crate) fn reprobe_pending_pane(
    runtime: &Handle,
    pool: &PgPool,
    launch: HerdrLaunch,
    host: Arc<dyn HerdrLaunchHost>,
) -> Result<String, String> {
    launched(runtime.block_on(launch_herdr_session(
        pool,
        launch,
        |_| Err("a pending pane is never created again".into()),
        host,
    )))
}
pub(crate) fn resolve_unplaced_for_turn(
    runtime: &Handle,
    pool: &PgPool,
    owner: &HostedOwner,
    nonce: &str,
    endpoint: &HerdrLaunchEndpoint,
    ports: (Arc<dyn HerdrLaunchHost>, OwnerPort),
    lease: impl FnOnce() -> Result<UnplacedLease, String>,
) -> Result<Resolution, String> {
    let target = Unplaced {
        pool,
        owner,
        nonce,
        endpoint,
        host: ports.0,
        quiet: unplaced::quiet(),
        close_unrecorded: ports.1.close_unrecorded,
    };
    unplaced::resolve_for_turn(runtime, lease(), target)
}
