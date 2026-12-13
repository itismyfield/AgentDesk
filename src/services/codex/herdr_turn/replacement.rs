use super::*;
use crate::services::codex_tui::input::try_with_composer_mutation_lock;

pub(super) fn required(turn: &CodexHerdrTurn<'_>, nonce: &str) -> Result<bool, String> {
    use LaunchOptionsMismatch::{Changed, Foreign, Missing, Unreadable};
    match compare_options(turn, nonce) {
        Ok(()) => Ok(false),
        Err(Foreign) => Err(refused(PromptRefused::LaunchOptionsChanged)),
        Err(Changed(_) | Missing | Unreadable(_)) => Ok(true),
    }
}

pub(super) fn retire(
    turn: &CodexHerdrTurn<'_>,
    runtime: &Handle,
    ports: &dyn CodexHerdrPorts,
    record: &HostedExecution,
) -> Result<UnplacedLease, String> {
    let lease = ports.unplaced_lease(&turn.owner)?;
    if !lease.covers(&turn.owner) || record.owner != turn.owner {
        return Err("codex herdr replacement: owner changed".into());
    }
    let logical = &turn.owner.logical_key;
    let nonce = &record.execution_nonce;
    let row = match runtime.block_on(load(turn.pool, &turn.owner)) {
        HostedLookup::Found(row) if Some(&row.record) == turn.row => row,
        _ => return Err("codex herdr replacement: bound execution changed".into()),
    };
    let _permit = clear_epoch::current()
        .ok_or("no launch epoch")?
        .check_epoch()?
        .begin_effect()?;
    try_with_composer_mutation_lock(logical, || {
        not_held(nonce)?;
        if cancel_requested(turn.cancel.as_deref()) {
            return Err(PROMPT_READY_CANCELLED_ERROR.into());
        }
        runtime.block_on((ports.owner_port().retire_bound)(turn.pool, &row))?;
        Ok(lease)
    })
    .ok_or("codex herdr replacement: composer busy")?
}
