use super::{InflightEpisodePin, InflightTurnState};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use tokio::sync::{Mutex as Lane, OwnedMutexGuard};

type Episode = (String, u64, String);
type Lanes = Mutex<HashMap<Episode, Weak<Lane<()>>>>;
static LANES: LazyLock<Lanes> = LazyLock::new(Default::default);

pub async fn joined_receipt_gate(row: &InflightTurnState) -> Option<OwnedMutexGuard<()>> {
    let nonce = row.turn_nonce.as_ref().filter(|nonce| !nonce.is_empty())?;
    let key = (row.provider.clone(), row.channel_id, nonce.clone());
    let lane = {
        let mut lanes = LANES.lock().unwrap_or_else(|error| error.into_inner());
        lanes.retain(|_, lane| lane.strong_count() != 0);
        if let Some(lane) = lanes.get(&key).and_then(Weak::upgrade) {
            lane
        } else {
            let lane = Arc::new(Lane::new(()));
            lanes.insert(key, Arc::downgrade(&lane));
            lane
        }
    };
    Some(lane.lock_owned().await)
}

fn same_birth(left: &InflightTurnState, right: &InflightTurnState) -> bool {
    left.turn_nonce
        .as_deref()
        .is_some_and(|nonce| !nonce.is_empty())
        && InflightEpisodePin::from_state(left)
            .is_same_episode_as(&InflightEpisodePin::from_state(right))
}

fn extend(target: &mut Vec<String>, source: &[String]) {
    for entry in source {
        if !target.contains(entry) {
            target.push(entry.clone());
        }
    }
}

pub(super) fn carry_forward(previous: Option<&InflightTurnState>, row: &mut InflightTurnState) {
    if let Some(previous) = previous.filter(|previous| same_birth(previous, row)) {
        extend(&mut row.input_origin_ids, &previous.input_origin_ids);
        extend(
            &mut row.joined_routine_turn_ids,
            &previous.joined_routine_turn_ids,
        );
        if previous.terminal_receipt.is_some() && !previous.joined_routine_turn_ids.is_empty() {
            row.terminal_receipt = previous.terminal_receipt;
            row.joined_routine_answer
                .clone_from(&previous.joined_routine_answer);
        }
    }
}

fn current(row: &InflightTurnState) -> Option<InflightTurnState> {
    let provider = row.provider_kind()?;
    super::load_inflight_state_read_only_result(&provider, row.channel_id)
        .ok()?
        .filter(|current| same_birth(current, row))
}

pub(in crate::services::discord) fn joined_receipt_state(
    row: &InflightTurnState,
) -> Cow<'_, InflightTurnState> {
    let Some(current) = current(row) else {
        return Cow::Borrowed(row);
    };
    if (current.terminal_receipt.is_none() || current.joined_routine_turn_ids.is_empty())
        && current
            .input_origin_ids
            .iter()
            .all(|id| row.input_origin_ids.contains(id))
        && current
            .joined_routine_turn_ids
            .iter()
            .all(|id| row.joined_routine_turn_ids.contains(id))
    {
        return Cow::Borrowed(row);
    }
    let mut merged = row.clone();
    carry_forward(Some(&current), &mut merged);
    Cow::Owned(merged)
}

#[cfg(unix)]
pub(in crate::services::discord) fn joined_native_projection(
    row: &InflightTurnState,
) -> Cow<'_, InflightTurnState> {
    let Some(current) = current(row) else {
        return Cow::Borrowed(row);
    };
    if row.save_generation == 0
        || current.save_generation <= row.save_generation
        || (current.input_origin_ids == row.input_origin_ids
            && current.joined_routine_turn_ids == row.joined_routine_turn_ids)
    {
        return Cow::Borrowed(row);
    }
    let mut expected = row.clone();
    extend(&mut expected.input_origin_ids, &current.input_origin_ids);
    extend(
        &mut expected.joined_routine_turn_ids,
        &current.joined_routine_turn_ids,
    );
    expected.save_generation = current.save_generation;
    expected.updated_at.clone_from(&current.updated_at);
    match (
        serde_json::to_value(&expected),
        serde_json::to_value(&current),
    ) {
        (Ok(before), Ok(after)) if before == after => Cow::Owned(current),
        _ => Cow::Borrowed(row),
    }
}

#[cfg(unix)]
pub fn can_join_receipts(row: &InflightTurnState) -> bool {
    current(row)
        .is_some_and(|row| row.terminal_receipt.is_none() && !row.terminal_delivery_completed())
}

#[cfg(unix)]
pub fn record_joined_receipts(
    row: &InflightTurnState,
    origins: &[String],
    routines: &[String],
) -> Result<(), String> {
    use super::{GuardedSaveOutcome, episode_guard::lock_inflight_birth_episode};
    let provider = row.provider_kind().ok_or("join provider unknown")?;
    let pin = InflightEpisodePin::from_state(row);
    let mut locked = lock_inflight_birth_episode(&provider, row.channel_id, &pin)
        .map_err(|error| format!("joined input lost its inflight episode: {error:?}"))?;
    let saved = locked.state();
    if origins
        .iter()
        .all(|origin| saved.input_origin_ids.contains(origin))
        && routines
            .iter()
            .all(|turn| saved.joined_routine_turn_ids.contains(turn))
    {
        return Ok(());
    }
    let mut updated = saved.clone();
    extend(&mut updated.input_origin_ids, origins);
    extend(&mut updated.joined_routine_turn_ids, routines);
    match locked.persist_verified_under_guard(&updated, "joined_input_receipts") {
        GuardedSaveOutcome::Saved => Ok(()),
        error => Err(format!("joined input receipt not persisted: {error:?}")),
    }
}
