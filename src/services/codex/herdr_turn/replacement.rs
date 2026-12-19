use super::*;
use crate::db::dispatched_sessions::hosted_execution::HostedObservation;
use crate::services::codex_tui::input::try_with_composer_mutation_lock;
use crate::services::codex_tui::warm_followup::evidence::LaunchOptionsMismatch;
use crate::services::termination_audit::host_terminate::CloseAuthority;

pub(super) struct Replacement<'a> {
    record: &'a HostedExecution,
    reason: LaunchOptionsMismatch,
}

#[cfg(unix)]
impl<'a> Replacement<'a> {
    pub(super) fn resume_target(&self) -> Option<&'a HostedExecution> {
        let fields = self.reason.changed_field_names()?;
        let selected = fields.contains(&"model") || fields.contains(&"fast_mode_enabled");
        let compatible = fields.iter().all(|name| {
            matches!(
                *name,
                "model" | "fast_mode_enabled" | "compact_token_limit" | "reasoning_effort"
            )
        });
        (selected && compatible).then_some(self.record)
    }

    pub(super) fn nonce(&self) -> &'a str {
        &self.record.execution_nonce
    }
}

pub(super) struct TurnSettings<'a> {
    pub(super) logical: &'a str,
    pub(super) options: CodexLaunchOptions,
    pub(super) snapshot: evidence::LaunchOptionsSnapshot,
}

impl<'a> TurnSettings<'a> {
    pub(super) fn new(turn: &'a CodexHerdrTurn<'_>) -> Self {
        let options = launch_options(turn);
        Self {
            logical: &turn.owner.logical_key,
            snapshot: evidence::LaunchOptionsSnapshot::of(&options),
            options,
        }
    }

    fn compare(&self, nonce: &str) -> Result<(), LaunchOptionsMismatch> {
        evidence::judge_snapshot(self.logical, &self.snapshot, Some(nonce))
            .inspect_err(|why| why.log(self.logical, "Codex Herdr cannot reuse this execution"))
    }

    pub(super) fn kept(&self, nonce: &str) -> Result<(), String> {
        self.compare(nonce)
            .map_err(|_| refused(PromptRefused::LaunchOptionsChanged))
    }

    pub(super) fn replacement<'r>(
        &self,
        record: &'r HostedExecution,
    ) -> Result<Option<Replacement<'r>>, String> {
        match self.compare(&record.execution_nonce) {
            Ok(()) => Ok(None),
            Err(LaunchOptionsMismatch::Foreign) => {
                Err(refused(PromptRefused::LaunchOptionsChanged))
            }
            Err(reason) => Ok(Some(Replacement { record, reason })),
        }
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

    pub(crate) fn cancelled(&self) -> bool {
        cancel_requested(self.cancel.as_deref())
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
