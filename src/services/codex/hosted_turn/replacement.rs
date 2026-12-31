use std::io::{Read, Seek, SeekFrom};

use serde_json::Value;

use super::*;
use crate::db::dispatched_sessions::hosted_execution::{HostedObservation, record_model_switch_pg};
use crate::services::codex_tui::input::try_with_composer_mutation_lock;
use crate::services::codex_tui::warm_followup::evidence::LaunchOptionsMismatch;
use crate::services::termination_audit::host_terminate::{CloseAuthority, RetireFailure};

const SWITCH_WAIT: Duration = Duration::from_secs(5);

pub(super) struct Replacement<'a> {
    record: &'a HostedExecution,
    reason: LaunchOptionsMismatch,
}

pub(super) fn turn_open(turn: &CodexHostedTurn<'_>, record: &HostedExecution) -> bool {
    restart_intent::live_source(turn.channel_id, record)
        .ok()
        .and_then(|(_, source)| latest_snapshot(&source.path))
        .is_some_and(|(file, read)| {
            let quiet = file.modified().ok().and_then(|at| at.elapsed().ok());
            read.is_some_and(|read| read.end == NativeEnd::Open)
                && quiet.is_none_or(|quiet| quiet < STALE_OPEN_AFTER)
        })
}

fn preserves_session(reason: &LaunchOptionsMismatch) -> bool {
    reason.changed_field_names().is_some_and(|fields| {
        (fields.contains(&"model")
            || fields.contains(&"fast_mode_enabled")
            || fields.contains(&"reasoning_effort"))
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
    pub(super) fn new(turn: &'a CodexHostedTurn<'_>) -> Self {
        let options = launch_options(turn);
        Self {
            logical: &turn.owner.logical_key,
            snapshot: evidence::LaunchOptionsSnapshot::of(&options),
            options,
        }
    }

    fn compare(&self, nonce: &str) -> Result<(), LaunchOptionsMismatch> {
        evidence::judge_snapshot(self.logical, &self.snapshot, nonce)
            .inspect_err(|why| why.log(self.logical, "Codex cannot reuse this execution"))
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

struct Switch {
    model: Option<String>,
    effort: Option<String>,
    fast: Option<bool>,
}

impl Switch {
    fn command(&self) -> String {
        let mut command = "/model".to_owned();
        if let Some(model) = &self.model {
            command += &format!(" {model}");
        }
        if let Some(effort) = &self.effort {
            command += &format!(" --reasoning={effort}");
        }
        if let Some(fast) = self.fast {
            command += if fast {
                " --speed=fast"
            } else {
                " --speed=standard"
            };
        }
        command
    }

    fn recorded(&self, rollout: &Path, from: u64) -> std::io::Result<bool> {
        let mut file = std::fs::File::open(rollout)?;
        file.seek(SeekFrom::Start(from))?;
        let mut added = Vec::new();
        file.read_to_end(&mut added)?;
        let tier = self
            .fast
            .map(|fast| if fast { "priority" } else { "default" });
        Ok(added
            .split(|byte| *byte == b'\n')
            .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
            .map(|event| event["payload"].clone())
            .filter(|payload| payload["type"] == "thread_settings_applied")
            .next_back()
            .is_some_and(|payload| {
                [
                    ("model", self.model.as_deref()),
                    ("reasoning_effort", self.effort.as_deref()),
                    ("service_tier", tier),
                ]
                .into_iter()
                .filter_map(|(field, wanted)| Some((field, wanted?)))
                .all(|(field, wanted)| payload["thread_settings"][field] == wanted)
            }))
    }
}

fn configured_effort(home: &Path) -> Option<Option<String>> {
    match std::fs::read_to_string(home.join("config.toml")) {
        Ok(text) => {
            let config = text.parse::<toml_edit::DocumentMut>().ok()?;
            let effort = config.get("model_reasoning_effort");
            Some(effort.and_then(toml_edit::Item::as_str).map(str::to_owned))
        }
        Err(error) => (error.kind() == std::io::ErrorKind::NotFound).then_some(None),
    }
}

impl TurnSettings<'_> {
    fn switch(&self, reason: &LaunchOptionsMismatch) -> Option<Switch> {
        let fields = reason.changed_field_names()?;
        let changed = |name| fields.contains(&name);
        if !preserves_session(reason) || changed("compact_token_limit") {
            return None;
        }
        let model = match changed("model") {
            true => Some(self.options.model.clone()?),
            false => None,
        };
        let effort = match &self.options.reasoning_effort {
            None if changed("reasoning_effort") || model.is_some() => {
                configured_effort(&provider_home(self.logical)?)?
            }
            None => None,
            effort => effort.clone(),
        };
        if changed("reasoning_effort") && model.is_none() && effort.is_none() {
            return None;
        }
        let fast = match changed("fast_mode_enabled") {
            true => Some(self.options.fast_mode_enabled?),
            false => None,
        };
        let plain = |word: &String| {
            let allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte);
            !word.is_empty() && word.bytes().all(allowed)
        };
        if !model.iter().chain(&effort).all(plain) {
            return None;
        }
        Some(Switch {
            model,
            effort,
            fast,
        })
    }

    pub(super) fn switched(
        &self,
        turn: &CodexHostedTurn<'_>,
        ports: &dyn CodexHostedPorts,
        target: &impl CodexSeat,
        Replacement { record, reason }: &Replacement<'_>,
    ) -> Result<bool, String> {
        let Some(switch) = self.switch(reason).filter(|_| target.switches()) else {
            return Ok(false);
        };
        let Ok((_, source)) = restart_intent::live_source(turn.channel_id, record) else {
            return Ok(false);
        };
        let nonce = &record.execution_nonce;
        let _permit = clear_epoch::current()
            .ok_or("no launch epoch")?
            .check_epoch()?
            .begin_effect()?;
        try_with_composer_mutation_lock(self.logical, || {
            not_held(nonce)?;
            if cancel_requested(turn.cancel.as_deref()) {
                return Err(PROMPT_READY_CANCELLED_ERROR.into());
            }
            let from = std::fs::metadata(&source.path).map_err(|error| error.to_string())?;
            if !matches!(target.asks_approval(), Ok(false)) || !target.switch(&switch.command()) {
                return Ok(false);
            }
            let deadline = Instant::now() + SWITCH_WAIT;
            while !(switch.recorded(&source.path, from.len())).map_err(|error| error.to_string())? {
                if Instant::now() >= deadline {
                    tracing::warn!(
                        logical = self.logical,
                        "Codex did not record the new settings"
                    );
                    return Ok(false);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if let Some(model) = switch.model.as_deref() {
                runtime()?.block_on(record_model_switch_pg(turn.pool, record, model))?;
            }
            evidence::write_snapshot(self.logical, &self.snapshot, nonce)?;
            forget_idle_resume(ports, nonce)?;
            Ok(true)
        })
        .ok_or("codex hosted replacement: composer busy")?
    }
}

fn forget_idle_resume(ports: &dyn CodexHostedPorts, nonce: &str) -> Result<(), String> {
    match ports.effort_resume()? {
        Some(idle) if !idle.required && idle.retired_nonce == nonce => {
            ports.cancel_settings_resume(idle.operation)
        }
        _ => Ok(()),
    }
}

struct Bound {
    row: HostedObservation,
    lease: Arc<UnplacedLease>,
    _permit: clear_epoch::EffectPermit,
}

pub struct ChangedOptions {
    bound: Arc<Bound>,
    cancel: Option<Arc<CancelToken>>,
}

impl ChangedOptions {
    pub fn row(&self) -> &HostedObservation {
        &self.bound.row
    }

    pub(crate) fn cancelled(&self) -> bool {
        cancel_requested(self.cancel.as_deref())
    }
}

pub(super) fn retire<T: Seat>(
    turn: &CodexHostedTurn<'_>,
    runtime: &Handle,
    ports: &dyn CodexHostedPorts,
    Replacement { record, reason }: Replacement<'_>,
    home: &Path,
) -> Result<Arc<UnplacedLease>, String> {
    let lease = ports.unplaced_lease(&turn.owner)?;
    if !lease.covers(&turn.owner)
        || record.owner != turn.owner
        || turn.owner.provider != ProviderKind::Codex.as_str()
        || turn.owner.channel_id != turn.channel_id.to_string()
    {
        return Err("codex hosted replacement: owner changed".into());
    }
    let endpoint = &turn.endpoint;
    if !record.location.as_ref().is_some_and(|at| {
        at.execution_node == endpoint.execution_node
            && at.endpoint_config_key == endpoint.config_key
            && at.socket_addr == endpoint.socket_addr
            && at.named_session == endpoint.session_name
    }) {
        return Err("codex hosted replacement: endpoint changed".into());
    }
    let row = match runtime.block_on(load(turn.pool, &turn.owner)) {
        HostedLookup::Found(row) if Some(&row.record) == turn.row => row,
        _ => return Err("codex hosted replacement: bound execution changed".into()),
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
            forget_idle_resume(ports, &record.execution_nonce)?;
            None
        };
        let authority = match reason {
            LaunchOptionsMismatch::Changed(_) => CloseAuthority::Replacement(ChangedOptions {
                bound: bound.clone(),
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
    .ok_or("codex hosted replacement: composer busy")?
}
