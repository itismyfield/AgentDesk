use super::*;
use crate::db::dispatched_sessions::hosted_execution::HostedObservation;
use crate::services::codex_tui::input::try_with_composer_mutation_lock;
use crate::services::codex_tui::warm_followup::evidence::LaunchOptionsMismatch;
use crate::services::termination_audit::host_terminate::{CloseAuthority, RetireFailure};

pub(super) struct Replacement<'a> {
    record: &'a HostedExecution,
    reason: LaunchOptionsMismatch,
}

fn preserves_session(reason: &LaunchOptionsMismatch) -> bool {
    reason.changed_field_names().is_some_and(|fields| {
        (fields.contains(&"model") || fields.contains(&"fast_mode_enabled"))
            && fields.iter().all(|name| {
                matches!(
                    *name,
                    "model" | "fast_mode_enabled" | "compact_token_limit" | "reasoning_effort"
                )
            })
    })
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
        evidence::judge_snapshot(self.logical, &self.snapshot, nonce)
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
        if record.external().is_some() {
            return Ok(None);
        }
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
    pane: Option<HerdrTarget>,
    cancel: Option<Arc<CancelToken>>,
}

impl ChangedOptions {
    pub fn row(&self) -> &HostedObservation {
        &self.bound.row
    }

    /// The Herdr pane the options changed for; `None` for an execution on a session core.
    pub fn pane(&self) -> Option<&HerdrTarget> {
        self.pane.as_ref()
    }

    pub(crate) fn cancelled(&self) -> bool {
        cancel_requested(self.cancel.as_deref())
    }
}

pub(super) fn retire<T: Seat>(
    turn: &CodexHerdrTurn<'_>,
    runtime: &Handle,
    ports: &dyn CodexHerdrPorts,
    Replacement { record, reason }: Replacement<'_>,
    home: &Path,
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
        let target = T::of(record)?;
        let operation = if preserves_session(&reason) {
            let (_, source) = restart_intent::live_source(turn.channel_id, record)?;
            let root = home
                .join("sessions")
                .canonicalize()
                .map_err(|e| e.to_string())?;
            if !source.path.starts_with(root) {
                return Err("Codex settings changed across provider homes".into());
            }
            Some(ports.save_settings_resume(record, source.session_id)?)
        } else {
            if let Some(idle) = ports.effort_resume()?
                && !idle.required
                && idle.retired_nonce == record.execution_nonce
            {
                ports.cancel_settings_resume(idle.operation)?;
            }
            None
        };
        let authority = match reason {
            LaunchOptionsMismatch::Changed(_) => CloseAuthority::Replacement(ChangedOptions {
                bound: bound.clone(),
                pane: gate(record).ok(),
                cancel: turn.cancel.clone(),
            }),
            _ => CloseAuthority::Operator,
        };
        let retire = (ports.owner_port().retire_bound)(turn.pool, &bound.row, authority);
        let Err(failure) = runtime.block_on(retire) else {
            return Ok(bound.lease.clone());
        };
        let confirmed = || target.confirmed();
        let still_bound = || ports.confirm_bound(&turn.owner, record, &confirmed).is_ok();
        let reason = match failure {
            RetireFailure::Refused(why) => why,
            RetireFailure::Unconfirmed(why) if operation.is_some() && still_bound() => why,
            RetireFailure::Unconfirmed(why) | RetireFailure::Ended(why) => return Err(why),
        };
        if let Some(operation) = operation {
            ports.cancel_settings_resume(operation)?;
        }
        Err(reason)
    })
    .ok_or("codex herdr replacement: composer busy")?
}
