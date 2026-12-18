use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use uuid::Uuid;

use super::{Effect, LiveReplay, LiveTransport, Plan, Progress, Projection, Replay, TurnLease};
use crate::services::agy_acp::relay::{Header, launch::recover_prompt, output::RecordedPrompt};
use crate::services::provider::CancelToken;
use crate::services::session_host::HostRecovery;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::store::StoreError;
use crate::services::tui_o::store::agy_delivery::{Stage, TurnKey, survey};
use crate::services::tui_o::writer::DeliveryLease;

static CUSTODY_SCANNED: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);

pub fn record_custody_scan(root: &Path, channels: impl IntoIterator<Item = u64>) {
    if channels
        .into_iter()
        .any(|channel| survey(root, channel).is_err())
    {
        return;
    }
    CUSTODY_SCANNED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(root.to_owned());
}

pub fn idle_scan_complete(root: &Path) -> bool {
    CUSTODY_SCANNED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(root)
}

pub fn idle_clear(root: &Path, channel: u64, execution: Uuid) -> bool {
    execution_complete(root, channel, execution, false, None)
}

pub fn can_reattach(
    root: &Path,
    channel: u64,
    execution: Uuid,
    setup_only: bool,
    record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
) -> bool {
    execution_complete(root, channel, execution, setup_only, Some(record))
}

fn execution_complete(
    root: &Path,
    channel: u64,
    execution: Uuid,
    setup_only: bool,
    record: Option<&crate::db::dispatched_sessions::hosted_execution::HostedExecution>,
) -> bool {
    if !idle_scan_complete(root) || execution.is_nil() {
        return false;
    }
    let Ok(states) = survey(root, channel) else {
        return false;
    };
    let mut found = false;
    for state in states {
        if state.ended != Some(Stage::Complete)
            || !state.cards_settled()
            || state.restore_plan().is_err()
        {
            return false;
        }
        if let Some(live) = &state.live {
            if live.execution_nonce == execution {
                if setup_only && state.last_seq != 0 {
                    return false;
                }
                found = true;
            }
        }
    }
    found
        || record.is_some_and(
            crate::services::agy_acp::relay::launch::RelayLaunch::unadmitted_before_prompt,
        )
}

pub async fn recover_custody(
    root: &Path,
    channel: u64,
    relay: (
        &Path,
        &Header,
        Option<HostRecovery>,
        Option<&Arc<CancelToken>>,
    ),
    gate: &OwnershipGate,
    port: &impl LiveTransport,
    delivery: &impl DeliveryLease,
    projection: &impl Projection,
) -> Result<bool, StoreError> {
    let Some(epoch) = gate.current().epoch().filter(|_| idle_scan_complete(root)) else {
        return Ok(false);
    };
    let (dir, header, host, cancel) = relay;
    if header.destination != channel {
        return Ok(false);
    }
    let execution = header.execution_nonce;
    let states = survey(root, channel)?;
    let mut settled = true;
    for state in states {
        let Some(live) = state
            .live
            .as_ref()
            .filter(|live| live.execution_nonce == execution)
        else {
            settled &= state.ended == Some(Stage::Complete) && state.cards_settled();
            continue;
        };
        if state.ended == Some(Stage::Complete) && state.cards_settled() {
            continue;
        }
        let mut plan = None;
        if state.sealed() {
            plan = Some(state.restore_plan()?);
        }
        let origin = live.origin.as_ref();
        let mut activity =
            LiveReplay::open_recorded(root, gate, epoch, state.lease(), execution, origin)
                .map_err(|error| {
                    StoreError::Rejected(format!("agy activity custody held: {error:?}"))
                })?;
        if plan.is_none() {
            let key = state.lease().key;
            let (mut prompt, unsent) =
                snapshot(dir, header, key, host == Some(HostRecovery::Gone)).await?;
            let same_turn = cancel.is_none_or(|token| {
                token
                    .turn_nonce()
                    .and_then(|nonce| Uuid::parse_str(nonce).ok())
                    == Some(key.nonce)
            });
            if same_turn
                && host == Some(HostRecovery::SameExecution)
                && let Some(open) = prompt.as_ref().filter(|prompt| prompt.terminal.is_none())
            {
                match recover_prompt((dir, header, key), open, cancel, (gate, epoch)).await {
                    Ok(Some(terminal)) => prompt = Some(terminal),
                    Ok(None) => prompt = snapshot(dir, header, key, false).await?.0,
                    Err(error) => {
                        tracing::warn!(channel, %error, "agy live recovery controller held");
                        prompt = snapshot(dir, header, key, false).await?.0;
                    }
                }
            }
            if let Some(prompt) = prompt {
                for card in prompt.output.render_activity() {
                    activity.queue(card).map_err(|error| {
                        StoreError::Rejected(format!("agy activity capture held: {error:?}"))
                    })?;
                }
                if prompt.terminal.is_some() {
                    let members = projection
                        .steering_members(key, execution)
                        .await
                        .map_err(StoreError::Rejected)?;
                    plan = Some(activity.seal(&prompt, None, &members).map_err(|error| {
                        StoreError::Rejected(format!("agy source seal held: {error:?}"))
                    })?);
                }
            } else {
                let vacant = if !unsent
                    && same_turn
                    && host == Some(HostRecovery::SameExecution)
                    && state.last_seq == 0
                    && activity.slots() == 0
                {
                    RecordedPrompt::hold_if_unadmitted(dir, header, key).await?
                } else {
                    None
                };
                if unsent || vacant.is_some() {
                    plan = Some(activity.seal_unsent().map_err(|error| {
                        StoreError::Rejected(format!("agy unsent seal held: {error:?}"))
                    })?);
                }
                drop(vacant);
            }
        }
        match activity.drain_all(port, delivery).await {
            Ok(Progress::Complete) => {}
            progress => {
                tracing::warn!(channel, ?progress, "agy activity remains in custody");
                settled = false;
                continue;
            }
        }
        drop(activity);
        let Some(plan) = plan else {
            settled = false;
            continue;
        };
        settled &= finish_recorded(root, gate, epoch, &plan, port, delivery, projection).await?;
    }
    Ok(settled)
}

async fn snapshot(
    dir: &Path,
    header: &Header,
    key: TurnKey,
    relay_ended: bool,
) -> Result<(Option<RecordedPrompt>, bool), StoreError> {
    let (dir, header) = (dir.to_owned(), header.clone());
    tokio::task::spawn_blocking(move || {
        RecordedPrompt::read_for_recovery(&dir, &header, key, relay_ended)
    })
    .await
    .map_err(|error| StoreError::Rejected(error.to_string()))?
    .map_err(Into::into)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unfinished {
    pub lease: TurnLease,
    pub execution: Uuid,
    pub sealed: bool,
}

pub fn unfinished(root: &Path, channel: u64) -> Result<Vec<Unfinished>, StoreError> {
    Ok(survey(root, channel)?
        .into_iter()
        .filter(|state| state.ended != Some(Stage::Complete) || !state.cards_settled())
        .filter_map(|state| {
            let execution = state.live.as_ref()?.execution_nonce;
            Some(Unfinished {
                lease: state.lease(),
                execution,
                sealed: state.sealed(),
            })
        })
        .collect())
}

pub fn custody_open(channel: u64) -> bool {
    crate::config::runtime_root()
        .is_some_and(|root| !unfinished(&root, channel).is_ok_and(|turns| turns.is_empty()))
}

pub(super) fn seal_unbound(
    root: &Path,
    gate: &OwnershipGate,
    epoch: u64,
    lease: TurnLease,
    execution: Uuid,
) -> Result<(), StoreError> {
    let states = survey(root, lease.key.destination.get())?;
    let Some(state) = states.iter().find(|state| state.lease() == lease) else {
        return Ok(());
    };
    let Some(live) = state
        .live
        .as_ref()
        .filter(|live| live.execution_nonce == execution && live.cards.is_empty())
    else {
        return Ok(());
    };
    if state.last_seq != 0 || state.sealed() {
        return Ok(());
    }
    LiveReplay::open_recorded(root, gate, epoch, lease, execution, live.origin.as_ref())
        .and_then(|mut activity| activity.seal_unsent())
        .map_err(|error| StoreError::Rejected(format!("agy unbound seal held: {error:?}")))?;
    Ok(())
}

pub(super) fn sealed_plans(root: &Path, channel: u64) -> Result<Vec<Plan>, StoreError> {
    survey(root, channel)?
        .into_iter()
        .filter(|state| {
            state.live.is_some()
                && state.sealed()
                && (state.ended != Some(Stage::Complete) || !state.cards_settled())
        })
        .map(|state| state.restore_plan())
        .collect()
}

pub async fn finish_unreserved(
    gate: &OwnershipGate,
    epoch: u64,
    (lease, execution): (TurnLease, Option<Uuid>),
    projection: &impl Projection,
) -> Result<(), String> {
    let finish = async {
        projection
            .apply(lease, Effect::SettleSession(execution))
            .await?;
        projection.apply(lease, Effect::ReleaseLease).await?;
        projection.wake_queue(lease).await?;
        Ok(())
    };
    super::guarded(gate, epoch, finish, || Ok(()))
        .await
        .map_err(|error| format!("agy unreserved settlement held: {error:?}"))?
}

pub async fn finish_recorded(
    root: &Path,
    gate: &OwnershipGate,
    epoch: u64,
    plan: &Plan,
    port: &impl LiveTransport,
    delivery: &impl DeliveryLease,
    projection: &impl Projection,
) -> Result<bool, StoreError> {
    let replay = Replay::recover_recorded(root, gate, epoch, plan)
        .map_err(|error| StoreError::Rejected(format!("agy replay custody held: {error:?}")))?;
    let (progress, mut replay) = LiveReplay::drain_sealed(replay, port, delivery)
        .await
        .map_err(|error| StoreError::Rejected(format!("agy activity drain held: {error:?}")))?;
    if progress != Progress::Complete {
        return Ok(false);
    }
    for _ in 0..plan.body.len().saturating_mul(2).saturating_add(8) {
        match replay.advance(port, delivery, projection).await {
            Ok(Progress::More) => {}
            Ok(Progress::Complete) => return Ok(true),
            Ok(Progress::Held(reason)) => {
                tracing::warn!(channel=plan.key.destination.get(), %reason, "agy terminal delivery held");
                return Ok(false);
            }
            Err(error) => {
                return Err(StoreError::Rejected(format!(
                    "agy replay failed: {error:?}"
                )));
            }
        }
    }
    Ok(false)
}
