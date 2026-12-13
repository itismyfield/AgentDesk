use super::*;
use crate::db::dispatched_sessions::hosted_execution::HostedObservation;
use crate::services::codex_tui::input::try_with_composer_mutation_lock;
use crate::services::termination_audit::host_terminate::CloseAuthority;

pub(super) struct Replacement<'a> {
    record: &'a HostedExecution,
    reason: LaunchOptionsMismatch,
}

pub(super) fn required<'a>(
    turn: &CodexHerdrTurn<'_>,
    record: &'a HostedExecution,
) -> Result<Option<Replacement<'a>>, String> {
    match compare_options(turn, &record.execution_nonce) {
        Ok(()) => Ok(None),
        Err(LaunchOptionsMismatch::Foreign) => Err(refused(PromptRefused::LaunchOptionsChanged)),
        Err(reason) => Ok(Some(Replacement { record, reason })),
    }
}

struct Bound {
    row: HostedObservation,
    lease: Arc<UnplacedLease>,
    _permit: clear_epoch::EffectPermit,
}

pub struct ChangedOptions {
    bound: Arc<Bound>,
    target: HerdrTarget,
    cancel: Option<Arc<CancelToken>>,
}

impl ChangedOptions {
    pub fn row(&self) -> &HostedObservation {
        &self.bound.row
    }

    pub fn target(&self) -> &HerdrTarget {
        &self.target
    }

    pub(crate) fn admitted(&self) -> bool {
        !cancel_requested(self.cancel.as_deref())
            && crate::services::turn_host::herdr_turn_switched_on_for(&ProviderKind::Codex)
            && crate::services::herdr_admission::check().is_ok()
    }
}

pub(super) fn retire(
    turn: &CodexHerdrTurn<'_>,
    runtime: &Handle,
    ports: &dyn CodexHerdrPorts,
    Replacement { record, reason }: Replacement<'_>,
) -> Result<Arc<UnplacedLease>, String> {
    let lease = ports.unplaced_lease(&turn.owner)?;
    if !lease.covers(&turn.owner)
        || record.owner != turn.owner
        || turn.owner.provider != ProviderKind::Codex.as_str()
        || turn.owner.channel_id != turn.channel_id.to_string()
    {
        return Err("codex herdr replacement: owner changed".into());
    }
    let endpoint = &turn.endpoint;
    if !record.location.as_ref().is_some_and(|at| {
        at.execution_node == endpoint.execution_node
            && at.endpoint_config_key == endpoint.config_key
            && at.socket_addr == endpoint.socket_addr
            && at.named_session == endpoint.herdr_session
    }) {
        return Err("codex herdr replacement: endpoint changed".into());
    }
    let row = match runtime.block_on(load(turn.pool, &turn.owner)) {
        HostedLookup::Found(row) if Some(&row.record) == turn.row => row,
        _ => return Err("codex herdr replacement: bound execution changed".into()),
    };
    let bound = Arc::new(Bound {
        row,
        lease: Arc::new(lease),
        _permit: clear_epoch::current()
            .ok_or("no launch epoch")?
            .check_epoch()?
            .begin_effect()?,
    });
    try_with_composer_mutation_lock(&turn.owner.logical_key, || {
        not_held(&record.execution_nonce)?;
        if cancel_requested(turn.cancel.as_deref()) {
            return Err(PROMPT_READY_CANCELLED_ERROR.into());
        }
        let authority = match reason {
            LaunchOptionsMismatch::Changed(_) => CloseAuthority::Replacement(ChangedOptions {
                bound: bound.clone(),
                target: gate(record)?,
                cancel: turn.cancel.clone(),
            }),
            _ => CloseAuthority::Operator,
        };
        runtime.block_on((ports.owner_port().retire_bound)(
            turn.pool, &bound.row, authority,
        ))?;
        Ok(bound.lease.clone())
    })
    .ok_or("codex herdr replacement: composer busy")?
}
