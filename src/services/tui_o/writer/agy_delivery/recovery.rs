use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

use uuid::Uuid;

use super::{LiveReplay, LiveTransport, Plan, Progress, Projection, Replay};
use crate::services::agy_acp::relay::{Header, output::recorded_prompt};
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::store::StoreError;
use crate::services::tui_o::store::agy_delivery::{Stage, survey};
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
    execution_complete(root, channel, execution, true)
}

pub(super) fn can_reattach(root: &Path, channel: u64, execution: Uuid) -> bool {
    execution_complete(root, channel, execution, false)
}

fn execution_complete(root: &Path, channel: u64, execution: Uuid, require_cards: bool) -> bool {
    if !idle_scan_complete(root) || execution.is_nil() {
        return false;
    }
    let Ok(states) = survey(root, channel) else {
        return false;
    };
    let mut found = false;
    for state in states {
        if state.ended != Some(Stage::Complete) || state.restore_plan().is_err() {
            return false;
        }
        if let Some(live) = &state.live {
            if require_cards && live.cards.iter().any(|card| card.pending.is_some()) {
                return false;
            }
            found |= live.execution_nonce == execution;
        }
    }
    found
}

pub async fn recover_custody(
    root: &Path,
    channel: u64,
    relay: (&Path, &Header),
    gate: &OwnershipGate,
    port: &impl LiveTransport,
    delivery: &impl DeliveryLease,
    projection: &impl Projection,
) -> Result<bool, StoreError> {
    let Some(epoch) = gate.current().epoch().filter(|_| idle_scan_complete(root)) else {
        return Ok(false);
    };
    let (dir, header) = relay;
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
            settled &= state.ended == Some(Stage::Complete);
            continue;
        };
        if state.ended == Some(Stage::Complete)
            && live.cards.iter().all(|card| card.pending.is_none())
        {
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
            let (dir, header, key) = (dir.to_owned(), header.clone(), state.lease().key);
            let prompt = tokio::task::spawn_blocking(move || recorded_prompt(&dir, &header, key))
                .await
                .map_err(|error| StoreError::Rejected(error.to_string()))??;
            if let Some(prompt) = prompt {
                for card in prompt.output.render_activity() {
                    activity.queue(card).map_err(|error| {
                        StoreError::Rejected(format!("agy activity capture held: {error:?}"))
                    })?;
                }
                if prompt.terminal.is_some() {
                    plan = Some(activity.seal(&prompt, None).map_err(|error| {
                        StoreError::Rejected(format!("agy source seal held: {error:?}"))
                    })?);
                }
            }
        }
        for index in 0..activity.slots() {
            if !matches!(
                activity.advance(index, port, delivery).await,
                Ok(Progress::More | Progress::Complete)
            ) {
                settled = false;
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

pub async fn finish_recorded(
    root: &Path,
    gate: &OwnershipGate,
    epoch: u64,
    plan: &Plan,
    port: &impl LiveTransport,
    delivery: &impl DeliveryLease,
    projection: &impl Projection,
) -> Result<bool, StoreError> {
    let mut replay = Replay::recover_recorded(root, gate, epoch, plan)
        .map_err(|error| StoreError::Rejected(format!("agy replay custody held: {error:?}")))?;
    for _ in 0..(plan.body.len().min(16) * 2 + 8) {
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
