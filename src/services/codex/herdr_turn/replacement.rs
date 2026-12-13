use super::*;
use crate::db::dispatched_sessions::hosted_execution::{HostedCasOutcome, retire_pg};
use crate::services::claude::herdr_return::HerdrPane;
use crate::services::claude::session_handoff::{
    EXIT_WAIT, EarlierExecution, ExitSend, Liveness, end_by_exit, exit_sent,
};
use crate::services::codex_tui::input::try_with_composer_mutation_lock;

pub(super) fn required(turn: &CodexHerdrTurn<'_>, nonce: &str) -> Result<bool, String> {
    use LaunchOptionsMismatch::{Changed, Foreign, Missing, Unreadable};
    match compare_options(turn, nonce) {
        Ok(()) => Ok(false),
        Err(Foreign) => Err(refused(PromptRefused::LaunchOptionsChanged)),
        Err(Changed(_) | Missing | Unreadable(_)) => Ok(true),
    }
}

struct Previous<'a> {
    pane: HerdrPane<'a>,
    target: &'a HerdrTarget,
    cancel: Option<&'a CancelToken>,
}

impl EarlierExecution for Previous<'_> {
    fn liveness(&mut self) -> Liveness {
        self.pane.liveness()
    }

    fn send_exit(&mut self) -> ExitSend {
        if let Err(error) = empty_composer(self.target, self.cancel) {
            return ExitSend::Untouched(error);
        }
        let plan = match plan_prompt_submit("/exit") {
            Ok(plan) => plan,
            Err(error) => return ExitSend::Untouched(error),
        };
        exit_sent(run_herdr(self.target, &plan, self.cancel).run)
    }
}

pub(super) fn retire(
    turn: &CodexHerdrTurn<'_>,
    runtime: &Handle,
    ports: &dyn CodexHerdrPorts,
    record: &HostedExecution,
    target: &HerdrTarget,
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
        let mut previous = Previous {
            pane: HerdrPane::of(record),
            target,
            cancel: turn.cancel.as_deref(),
        };
        end_by_exit(&mut previous, EXIT_WAIT)?;
        match runtime.block_on(retire_pg(turn.pool, &row, &turn.owner, nonce)) {
            Ok(HostedCasOutcome::Written) => {
                crate::services::tui_prompt_dedupe::withhold_herdr_execution(logical, Some(nonce));
                Ok(lease)
            }
            other => Err(format!("codex herdr replacement: retire failed: {other:?}")),
        }
    })
    .ok_or("codex herdr replacement: composer busy")?
}
