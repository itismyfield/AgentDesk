//! Startup and restart-gap recovery from Discord history.
//! Sweep phases preserve retry origins and unresolved message frontiers.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId};

use crate::services::channel_roles::{RegisteredChannelBinding, channels_owned_by_other_providers};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::SourceMessageQueuedGeneration;

#[cfg(test)]
use super::shared_state::catch_up_retry::take_catch_up_retry_checkpoint_after_queue_drain;
use super::shared_state::catch_up_retry::{
    CATCH_UP_RETRY_DEFERRED_REARM_LIMIT, CATCH_UP_RETRY_FETCH_FAILURE_LIMIT, CatchUpRetryState,
};
use super::shared_state::{PortFuture, RestartWork};
use super::*;

fn catch_up_intervention_text(text: &str) -> String {
    let (without_operational_alert_origin, _) =
        crate::domain::outbound::alert_origin::strip_operational_alert_origin(text);
    without_operational_alert_origin.trim().to_string()
}

mod api;
mod boot_scan;
mod classification;
mod clock;
pub(in crate::services::discord) mod consumed_commands;
mod deps;
mod frontier_evidence;
pub(in crate::services::discord) mod handled_command;
mod held_range;
mod o_threads;
mod phase1_sweep;
mod phase2;
mod phase2_sweep;
mod recovery;
mod restart_notice;
pub(in crate::services::discord) mod retry_state;
mod scan_progress;
use crate::services::maintenance::checkpoint_retention::prune_stale_checkpoint_files;
mod settled_frontier;
mod settled_ledger_consult;
pub(in crate::services::discord) mod tenure_gate;

#[cfg(test)]
#[path = "catch_up/classification_order_tests.rs"]
pub(in crate::services::discord) mod classification_order_tests;

use api::{CatchUpDiscordApi, CatchUpFetchRequest, SerenityCatchUpDiscordApi};
#[cfg(test)]
use classification::classify_catch_up_message;
use classification::{
    CatchUpClassification, CatchUpClassificationDecision, CatchUpMessageView, CatchUpScanStats,
    classify_catch_up_message_with_utility_resolution,
};
#[cfg(test)]
use clock::SystemClock;
use deps::{CatchUpDeps, RegisterCandidates};
use handled_command::{TextCommandEvidence, defer_unrecognized_command};
#[cfg(test)]
use phase2::catch_up_enqueue_accepted;
use phase2::{
    Phase2EnqueueCommit, Phase2PreGate, catch_up_last_item_dedup_is_checkpoint_safe,
    classify_phase2_enqueue_commit, log_catch_up_enqueue_not_accepted, log_catch_up_phase2_age_out,
    phase2_pre_gate,
};
#[cfg(test)]
use restart_notice::is_restart_gap_notice;
use retry_state::{
    CatchUpRetryScanDecision, arm_catch_up_retry_preserving_prior,
    catch_up_message_age_reference_time, catch_up_retry_prior,
    collect_catch_up_retry_pending_channels, consume_catch_up_retry_state_for_scan,
    finish_hold_scan, hold_utility_resolution, rearm_catch_up_retry_after_defer,
    rearm_catch_up_retry_after_fetch_failure, record_exhausted_hold_expiry, try_channel_scan,
};
use settled_frontier::{RetainedBarrier, SettledFrontier};

#[cfg(test)]
fn new_retry_state(checkpoint: u64) -> CatchUpRetryState {
    CatchUpRetryState::new_at(checkpoint, Instant::now())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CatchUpFetchMode {
    After(u64),
    Recent,
}

impl CatchUpFetchMode {
    fn checkpoint(self) -> Option<u64> {
        match self {
            Self::After(checkpoint) => Some(checkpoint),
            Self::Recent => None,
        }
    }
}

fn catch_up_fetch_mode_for_scan(progress: Option<u64>, retry: Option<u64>) -> CatchUpFetchMode {
    let after = match (progress, retry) {
        (Some(progress), Some(retry)) => Some(progress.min(retry)),
        (progress, retry) => retry.or(progress),
    };
    after.map_or(CatchUpFetchMode::Recent, CatchUpFetchMode::After)
}

#[derive(Debug, Clone)]
struct CatchUpChannelCandidate {
    channel_id: ChannelId,
    thread_created_at: Option<serenity::Timestamp>,
    fallback_name: Option<String>,
    checkpoint_path: Option<PathBuf>,
    disk_checkpoint: Option<u64>,
}

fn insert_configured_catch_up_candidate(
    candidates: &mut BTreeMap<u64, CatchUpChannelCandidate>,
    provider: &ProviderKind,
    owner_provider: &ProviderKind,
    channel_id: u64,
    fallback_name: Option<String>,
) -> bool {
    if owner_provider != provider {
        return false;
    }

    use std::collections::btree_map::Entry;
    match candidates.entry(channel_id) {
        Entry::Occupied(mut entry) => {
            if entry.get().fallback_name.is_none() {
                entry.get_mut().fallback_name = fallback_name;
            }
            false
        }
        Entry::Vacant(entry) => {
            entry.insert(CatchUpChannelCandidate {
                thread_created_at: None,
                channel_id: ChannelId::new(channel_id),
                fallback_name,
                checkpoint_path: None,
                disk_checkpoint: None,
            });
            true
        }
    }
}

fn collect_catch_up_channel_candidates(
    dir: &Path,
    provider: &ProviderKind,
    bindings: Vec<RegisteredChannelBinding>,
) -> BTreeMap<u64, CatchUpChannelCandidate> {
    let (candidates, configured_added) =
        collect_catch_up_channel_candidates_with_bindings(dir, provider, bindings);
    if configured_added > 0 {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] 🔍 catch-up: added {configured_added} configured channel(s) without checkpoint for recent-message scan"
        );
    }
    candidates
}

fn collect_catch_up_channel_candidates_with_bindings(
    dir: &Path,
    provider: &ProviderKind,
    bindings: Vec<RegisteredChannelBinding>,
) -> (BTreeMap<u64, CatchUpChannelCandidate>, usize) {
    let mut candidates = BTreeMap::new();
    let excluded = channels_owned_by_other_providers(&bindings, provider.as_str());

    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(channel_id) = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_suffix(".sweep.json"))
                .and_then(|name| name.parse::<u64>().ok())
                .filter(|id| *id != 0)
            {
                if !excluded.contains(&channel_id) {
                    insert_configured_catch_up_candidate(
                        &mut candidates,
                        provider,
                        provider,
                        channel_id,
                        None,
                    );
                }
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(channel_id_raw) = stem.parse::<u64>() else {
                continue;
            };
            if excluded.contains(&channel_id_raw) {
                continue;
            }
            let Ok(last_id_str) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(disk_checkpoint) = last_id_str.trim().parse::<u64>() else {
                continue;
            };

            candidates.insert(
                channel_id_raw,
                CatchUpChannelCandidate {
                    thread_created_at: None,
                    channel_id: ChannelId::new(channel_id_raw),
                    fallback_name: None,
                    checkpoint_path: Some(path),
                    disk_checkpoint: Some(disk_checkpoint),
                },
            );
        }
    }

    let mut configured_added = 0usize;
    for binding in bindings {
        if insert_configured_catch_up_candidate(
            &mut candidates,
            provider,
            &binding.owner_provider,
            binding.channel_id,
            binding.fallback_name,
        ) {
            configured_added += 1;
        }
    }

    (candidates, configured_added)
}

/// #1227: page size for catch-up REST fetch. Bumped from 10 → 50 because the
/// previous size was overrun by bursty bot output and silently dropped buried
/// user messages.
const CATCH_UP_FETCH_LIMIT: u8 = 50;

/// #3668 F3: max backward-pagination pages for the no-checkpoint `Recent` scan.
///
/// `Recent` mode (channels with no disk/live/retry checkpoint, e.g. after
/// `/clear` or stale-checkpoint pruning) previously fetched exactly one
/// `limit=50` page. Discord applies `limit` BEFORE author filtering and returns
/// newest-first, so a burst of newer bot/system noise can fill that single page
/// and push an age-window-eligible user message off the end — it is never
/// fetched, so catch-up silently fails to recover it. In `Recent` mode we now
/// page backward with `.before(cursor)` up to this budget, stopping early as
/// soon as a page's oldest message exceeds the age window (nothing older can
/// qualify). 4 pages × 50 = 200 messages of reach; well inside the Discord
/// per-channel rate limit (5 req / 5 s). The `After` (checkpoint) path is
/// unchanged — it already has a precise lower bound.
const CATCH_UP_RECENT_MAX_PAGES: u8 = 4;

/// #3668 F3: decide whether to fetch another backward page in `Recent` mode.
///
/// Pure so the budget / age-window early-exit contract is unit-testable without
/// a Discord runtime. Returns `true` only when (a) the page budget has room and
/// (b) the just-fetched page's oldest message is still within the age window
/// (i.e. an older page could still hold an eligible message). `oldest_age_secs`
/// is the age of the oldest message in the page just fetched; `None` means the
/// page was empty (no cursor to page before → stop).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecentPageDecision {
    FetchOlder,
    Complete,
    IncompleteBudget,
}

fn recent_page_decision(
    pages_fetched: u8,
    oldest_age_secs: Option<i64>,
    max_age_secs: i64,
) -> RecentPageDecision {
    match oldest_age_secs {
        None => RecentPageDecision::Complete,
        Some(age) if age > max_age_secs => RecentPageDecision::Complete,
        Some(_) if pages_fetched >= CATCH_UP_RECENT_MAX_PAGES => {
            RecentPageDecision::IncompleteBudget
        }
        Some(_) => RecentPageDecision::FetchOlder,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CatchUpFetchCompleteness {
    Complete,
    Incomplete,
}

/// Inter-channel pacing for the catch-up REST sweep.
///
/// Startup recovery and the periodic backstop scan every configured channel
/// back-to-back (two REST round-trips each — binding-status + message fetch).
/// On a fresh restart, dozens of channels are scanned with no checkpoint at
/// once, and that tight, un-paced burst monopolises the async executor and
/// Discord REST budget right as every background DB consumer is also spinning
/// up — starving DB-bound tasks of the time they need to acquire a pooled
/// connection within `acquire_timeout`. Spacing the per-channel scans by a
/// small delay spreads the burst so the rest of the runtime keeps making
/// progress. `AGENTDESK_CATCH_UP_SCAN_PACE_MS` overrides the gap (0 disables —
/// used by tests and by operators who want the old unthrottled behaviour).
const CATCH_UP_SCAN_PACE_DEFAULT_MS: u64 = 100;

/// Pure parse of the pacing override. Missing or unparseable values fall back
/// to the default; `0` is honoured and yields a zero (no-op) gap. Kept env-free
/// so it is deterministically unit-testable without touching process globals.
fn parse_catch_up_scan_pace(raw: Option<&str>) -> std::time::Duration {
    let ms = raw
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(CATCH_UP_SCAN_PACE_DEFAULT_MS);
    std::time::Duration::from_millis(ms)
}

fn catch_up_scan_pace() -> std::time::Duration {
    parse_catch_up_scan_pace(
        std::env::var("AGENTDESK_CATCH_UP_SCAN_PACE_MS")
            .ok()
            .as_deref(),
    )
}

/// Whether to wait the pacing gap before the next per-channel scan. The first
/// scan in a sweep runs immediately (`already_scanned == false`); every later
/// scan is paced. Extracted as a named predicate so the first-immediate /
/// subsequent-paced contract is covered by a unit test.
fn should_pace_before_scan(already_scanned: bool) -> bool {
    already_scanned
}

/// Sleep the configured catch-up pacing gap before the next per-channel scan.
/// No-op when pacing is disabled (0 ms) so test runs stay fast.
async fn catch_up_scan_pace_gap() {
    let pace = catch_up_scan_pace();
    if !pace.is_zero() {
        tokio::time::sleep(pace).await;
    }
}

fn catch_up_intervention_created_at(
    scan_wall_time: chrono::DateTime<chrono::Utc>,
    scan_instant: Instant,
    message_id: MessageId,
) -> Instant {
    let message_created_at = message_id.created_at();
    match scan_wall_time
        .signed_duration_since(*message_created_at)
        .to_std()
    {
        Ok(age) => scan_instant.checked_sub(age).unwrap_or(scan_instant),
        Err(_) => scan_instant,
    }
}

/// Startup catch-up polling: fetch messages that arrived during the catch-up
/// gap. Uses saved last_message_ids to query Discord REST API, classifies
/// sender eligibility/age/duplicates, and enqueues only safe recoveries.
pub(in crate::services::discord) async fn catch_up_missed_messages(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) {
    let api = SerenityCatchUpDiscordApi { http };
    catch_up_missed_messages_with_api(&api, shared, provider).await;
}

async fn catch_up_missed_messages_with_api<A: CatchUpDiscordApi + ?Sized>(
    api: &A,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) {
    let pending_retry_channels = collect_catch_up_retry_pending_channels(shared);
    let pending_count = pending_retry_channels.len();
    if pending_count > 0 {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] 🔁 catch-up: sweep observed {pending_count} pending retry checkpoint(s)"
        );
    }
    run_catch_up_sweep(
        CatchUpDeps::new(api, shared, provider)
            .with_pending_retry_channels(&pending_retry_channels),
    )
    .await;
}

async fn register_boot_catch_up_candidates(
    shared: &SharedData,
    provider: &ProviderKind,
    foreign: &HashSet<u64>,
    candidates: &BTreeMap<u64, CatchUpChannelCandidate>,
    active: &HashSet<ChannelId>,
    register_candidates: RegisterCandidates,
) {
    let settings = shared.settings.read().await;
    let history = candidates
        .values()
        .filter(|candidate| o_threads::candidate_allowed(&settings, provider, candidate, foreign))
        .map(|candidate| {
            let channel = candidate.channel_id;
            let has_history = candidate.disk_checkpoint.is_some()
                || scan_progress::has_file(provider, channel)
                || shared.catch_up_retry_pending.contains_key(&channel)
                || shared
                    .catch_up_scan_in_progress
                    .get(&channel)
                    .is_some_and(|slot| slot.1.is_some())
                || active.contains(&channel);
            (channel, has_history)
        })
        .collect();
    drop(settings);
    register_candidates(shared, provider, history);
}

fn finish_boot_history(shared: &Arc<SharedData>) {
    for channel in shared.remaining_restart_work(RestartWork::History) {
        shared.finish_restart_work(channel, RestartWork::History);
    }
}

async fn boot_catch_up<R: Future>(
    http: &Arc<serenity::Http>,
    gateway: &serenity::Cache,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    register_candidates: RegisterCandidates,
    restore: R,
) -> R::Output {
    let api = SerenityCatchUpDiscordApi { http };
    boot_catch_up_with_api(
        http,
        gateway,
        shared,
        provider,
        register_candidates,
        &api,
        restore,
    )
    .await
}

async fn boot_catch_up_with_api<A: CatchUpDiscordApi + ?Sized, R: Future>(
    http: &Arc<serenity::Http>,
    gateway: &serenity::Cache,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    register_candidates: RegisterCandidates,
    api: &A,
    restore: R,
) -> R::Output {
    use super::gateway_tenure::{history_allowed, system_sample, tenure_sequence};
    match history_allowed(shared, provider, system_sample()).await {
        Ok(()) => {
            let pending = collect_catch_up_retry_pending_channels(shared);
            let mut deps =
                CatchUpDeps::new(api, shared, provider).with_pending_retry_channels(&pending);
            deps.boot = Some(register_candidates);
            deps.gateway = Some(gateway);
            let restored = run_catch_up_sweep_after_registration(deps, restore).await;
            finish_boot_history(shared);
            return restored;
        }
        Err(Some(wait)) => {
            if let Some(seq) = tenure_sequence(shared) {
                let (http, shared, provider) = (http.clone(), shared.clone(), provider.clone());
                crate::services::discord::task_supervisor::spawn_observed(
                    "catch_up_after_provisional_tenure",
                    async move {
                        tokio::time::sleep(wait).await;
                        let current = tenure_sequence(&shared);
                        let stopping = shared
                            .restart
                            .shutting_down
                            .load(std::sync::atomic::Ordering::Acquire);
                        if current == Some(seq) && !stopping {
                            catch_up_missed_messages(&http, &shared, &provider).await;
                        }
                    },
                );
            }
        }
        Err(None) => {}
    }
    register_candidates(shared, provider, HashMap::new());
    restore.await
}

/// #4165 queue-drain retry entry: the same sweep as [`catch_up_missed_messages`]
/// but seeded with caller-owned retry checkpoints (and no pending-channel
/// collection) so a single channel can be re-scanned after its queue drains.
pub(in crate::services::discord) fn catch_up_missed_messages_for_retry<'a>(
    http: &'a Arc<serenity::Http>,
    shared: &'a Arc<SharedData>,
    provider: &'a ProviderKind,
    retry_checkpoints: &'a HashMap<ChannelId, CatchUpRetryState>,
) -> PortFuture<'a, ()> {
    Box::pin(async move {
        let api = SerenityCatchUpDiscordApi { http };
        run_catch_up_sweep(
            CatchUpDeps::new(&api, shared, provider).with_retry_checkpoints(retry_checkpoints),
        )
        .await;
    })
}

struct SweepContext<'a, A: CatchUpDiscordApi + ?Sized> {
    deps: CatchUpDeps<'a, A>,
    scan_wall_time: chrono::DateTime<chrono::Utc>,
    scan_instant: Instant,
    max_age: std::time::Duration,
    current_bot_user_id: Option<u64>,
    foreign_channels: HashSet<u64>,
}

struct SweepBotIds {
    allowed: Vec<u64>,
    command: health::UtilityBotUserIdResolution,
    notify: health::UtilityBotUserIdResolution,
}

impl SweepBotIds {
    async fn resolve<A: CatchUpDiscordApi + ?Sized>(context: &SweepContext<'_, A>) -> Self {
        let shared = context.deps.shared;
        let allowed = shared.settings.read().await.allowed_bot_ids.clone();
        let (command, notify) = context.deps.api.utility_bot_user_ids(shared).await;
        Self {
            allowed,
            command,
            notify,
        }
    }
}

async fn resolve_scan_binding<A: CatchUpDiscordApi + ?Sized>(
    context: &SweepContext<'_, A>,
    channel: ChannelId,
    binding: &mut Option<RuntimeChannelBindingStatus>,
) -> RuntimeChannelBindingStatus {
    if let Some(status) = *binding {
        return status;
    }
    let status = context
        .deps
        .api
        .resolve_runtime_channel_binding_status(context.deps.provider, channel)
        .await;
    *binding = Some(status);
    status
}

#[derive(Default)]
struct SweepState {
    unowned_channels: HashSet<ChannelId>,
    // Phase two reuses retry budgets consumed in phase one.
    consumed_retry_states_this_cycle: HashMap<ChannelId, CatchUpRetryState>,
    // An incomplete Recent scan blocks later settlement across the unread gap.
    incomplete_recent_channels: HashSet<ChannelId>,
    ttl_retired_channels: HashSet<ChannelId>,
    // Open barriers bound phase 2's durable write and every retry cursor.
    open_barriers: HashMap<ChannelId, RetainedBarrier>,
    phase1_read_through: HashMap<ChannelId, u64>,
    fully_read_channels: HashSet<ChannelId>,
}

fn insert_retry_candidates<A: CatchUpDiscordApi + ?Sized>(
    deps: &CatchUpDeps<'_, A>,
    foreign_channels: &HashSet<u64>,
    candidates: &mut BTreeMap<u64, CatchUpChannelCandidate>,
) {
    let CatchUpDeps {
        shared,
        retry_checkpoints,
        pending_retry_channels,
        ..
    } = *deps;
    for channel_id in retry_checkpoints
        .keys()
        .copied()
        .chain(pending_retry_channels.iter().copied())
        .chain(
            shared
                .catch_up_retry_pending
                .iter()
                .filter(|entry| entry.is_exhausted_hold())
                .map(|entry| *entry.key()),
        )
        .chain(
            shared
                .catch_up_scan_in_progress
                .iter()
                .filter(|slot| slot.1.is_some())
                .map(|slot| *slot.key()),
        )
    {
        if o_threads::has_foreign_owner(foreign_channels, channel_id) {
            continue;
        }
        candidates
            .entry(channel_id.get())
            .or_insert_with(|| CatchUpChannelCandidate {
                thread_created_at: None,
                channel_id,
                fallback_name: None,
                checkpoint_path: None,
                disk_checkpoint: None,
            });
    }
}

fn retire_unowned_candidate(
    shared: &SharedData,
    provider: &ProviderKind,
    candidate: &CatchUpChannelCandidate,
    mut channel_scan: retry_state::CatchUpChannelScan<'_>,
) {
    channel_scan.discard_retry();
    let channel_id = candidate.channel_id;
    shared.last_message_ids.remove(&channel_id);
    shared.catch_up_retry_pending.remove(&channel_id);
    scan_progress::remove(provider, channel_id);
    let canonical_path = runtime_store::last_message_root().map(|root| {
        root.join(provider.as_str())
            .join(format!("{channel_id}.txt"))
    });
    if let Some(path) = candidate
        .checkpoint_path
        .as_deref()
        .or(canonical_path.as_deref())
    {
        let _ = fs::remove_file(path);
    }
}

async fn boot_active_channels(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) -> HashSet<ChannelId> {
    if matches!(provider, ProviderKind::Claude | ProviderKind::Codex) {
        return settled_turn_channels(shared).await.channels;
    }
    HashSet::new()
}

async fn prioritize_candidates<A: CatchUpDiscordApi + ?Sized>(
    deps: &CatchUpDeps<'_, A>,
    candidates: BTreeMap<u64, CatchUpChannelCandidate>,
    active: &HashSet<ChannelId>,
) -> (usize, VecDeque<CatchUpChannelCandidate>) {
    use std::cmp::Reverse;
    if deps.boot.is_none() {
        return (0, candidates.into_values().collect());
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(100);
    let mut ranked =
        futures::future::join_all(candidates.into_values().map(|candidate| async move {
            let channel = candidate.channel_id;
            let busy = if active.contains(&channel) {
                true
            } else if let Some(mailbox) = deps.shared.mailbox_peek(channel) {
                tokio::time::timeout_at(deadline, mailbox.try_snapshot())
                    .await
                    .is_ok_and(|reply| {
                        reply.is_ok_and(|s| {
                            s.cancel_token.is_some()
                                || s.pending_user_dispatch.is_some()
                                || s.queue_depth() != 0
                                || s.v2_queue.is_some_and(|(_, held)| held)
                        })
                    })
            } else {
                false
            };
            let announced = deps.announced(channel);
            let read_through = scan_progress::read(deps.provider, channel);
            let unread = boot_scan::holds_unread(announced, read_through, channel);
            let recent = [
                announced,
                read_through,
                deps.shared.last_message_ids.get(&channel).map(|id| *id),
                candidate.disk_checkpoint,
                deps.shared
                    .catch_up_retry_pending
                    .get(&channel)
                    .map(|state| state.checkpoint),
                deps.retry_checkpoints
                    .get(&channel)
                    .map(|state| state.checkpoint),
                deps.shared
                    .catch_up_scan_in_progress
                    .get(&channel)
                    .and_then(|slot| slot.1.map(|state| state.checkpoint)),
            ]
            .into_iter()
            .flatten()
            .max();
            let rank = (Reverse(unread), Reverse(busy), Reverse(recent), channel);
            (rank, candidate)
        }))
        .await;
    ranked.sort_unstable_by_key(|(key, _)| *key);
    let dirty = ranked.partition_point(|((Reverse(unread), ..), _)| *unread);
    let pending = ranked.into_iter().map(|(_, candidate)| candidate).collect();
    (dirty, pending)
}

async fn run_catch_up_sweep<A: CatchUpDiscordApi + ?Sized>(deps: CatchUpDeps<'_, A>) {
    run_catch_up_sweep_after_registration(deps, std::future::ready(())).await;
}

async fn run_catch_up_sweep_after_registration<A: CatchUpDiscordApi + ?Sized, R: Future>(
    deps: CatchUpDeps<'_, A>,
    restore: R,
) -> R::Output {
    let CatchUpDeps {
        boot,
        api,
        shared,
        provider,
        clock,
        ..
    } = deps;
    let (scan_wall_time, scan_instant) = clock.sample();
    let root = runtime_store::last_message_root();
    let allowed =
        tenure_gate::sweep_allowed_at(shared, provider, (scan_wall_time, scan_instant)).await;
    let Some(root) = root.filter(|_| allowed) else {
        if let Some(register) = boot {
            register(shared, provider, HashMap::new());
        }
        return restore.await;
    };
    let dir = root.join(provider.as_str());

    let max_age = std::time::Duration::from_secs(300);
    let max_checkpoint_age = std::time::Duration::from_secs(600); // 10 minutes
    let (bindings, complete) = crate::services::channel_roles::registered_channel_snapshot();
    let pruned = prune_stale_checkpoint_files(
        &dir,
        max_checkpoint_age,
        complete.then_some(bindings.as_slice()),
    );
    if pruned > 0 {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!("  [{ts}] 🧹 catch-up: pruned {pruned} stale checkpoint(s) (>10min old)");
    }

    let foreign_channels = channels_owned_by_other_providers(&bindings, provider.as_str());
    let mut candidates = collect_catch_up_channel_candidates(&dir, provider, bindings);
    insert_retry_candidates(&deps, &foreign_channels, &mut candidates);
    candidates.retain(|_, candidate| {
        if !o_threads::has_foreign_owner(&foreign_channels, candidate.channel_id) {
            return true;
        }
        if let Some(scan) = try_channel_scan(shared, candidate.channel_id, None) {
            retire_unowned_candidate(shared, provider, candidate, scan);
        }
        false
    });
    let boot_tenure = super::gateway_tenure::tenure_sequence(shared);
    let active = if boot.is_some() {
        let active = boot_active_channels(shared, provider).await;
        for &channel in &active {
            if !o_threads::has_foreign_owner(&foreign_channels, channel) {
                insert_configured_catch_up_candidate(
                    &mut candidates,
                    provider,
                    provider,
                    channel.get(),
                    None,
                );
            }
        }
        active
    } else {
        HashSet::new()
    };
    o_threads::collect(api, shared, provider, &foreign_channels, &mut candidates).await;
    if let Some(register) = boot {
        register_boot_catch_up_candidates(
            shared,
            provider,
            &foreign_channels,
            &candidates,
            &active,
            register,
        )
        .await;
    }
    let restored = restore.await;
    let boot_allowed = async || {
        boot_tenure == super::gateway_tenure::tenure_sequence(shared)
            && tenure_gate::sweep_allowed_at(shared, provider, clock.sample()).await
    };
    if boot.is_some() && !boot_allowed().await || candidates.is_empty() {
        return restored;
    }
    let current_bot_user_id = match deps.gateway.filter(|cache| cache.current_user().bot) {
        Some(cache) => Some(cache.current_user().id.get()),
        _ => match api.current_user_id().await {
            Ok(user_id) => user_id,
            Err(err) => {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::warn!("  [{ts}] ⚠ catch-up: failed to resolve current bot user id: {err}");
                None
            }
        },
    };

    let context = SweepContext {
        deps,
        scan_wall_time,
        scan_instant,
        max_age,
        current_bot_user_id,
        foreign_channels,
    };
    let bots = SweepBotIds::resolve(&context).await;
    let mut total_recovered = 0;
    let mut phase2_recovered = 0;
    let mut scanned = false;
    let mut boot_scans = boot_scan::BootScans::default();
    let sweep_started = Instant::now();
    let (mut dirty, mut pending) = prioritize_candidates(&context.deps, candidates, &active).await;
    let mut deferred = VecDeque::<(CatchUpChannelCandidate, _, _, _)>::new();
    while !pending.is_empty() || !deferred.is_empty() {
        let paced = boot.is_some() && should_pace_before_scan(scanned);
        if paced {
            catch_up_scan_pace_gap().await;
            scanned = false;
        }
        let live = if paced {
            let mut hints = shared.restart.live_history_waiters();
            std::iter::from_fn(|| hints.pop_front()).find_map(|id| {
                let held = deferred.iter().position(|(c, ..)| c.channel_id == id);
                let unread = pending.iter().position(|c| c.channel_id == id);
                held.or(unread).map(|_| (held, unread))
            })
        } else {
            None
        };
        let (held, unread) = live.unwrap_or(((dirty == 0).then_some(0), None));
        let (candidate, prior, announced, _finished) = if let Some(work) =
            held.and_then(|at| deferred.remove(at))
        {
            work
        } else {
            let next = unread.unwrap_or(0);
            let candidate = pending.remove(next).unwrap();
            dirty -= usize::from(next < dirty);
            let channel = candidate.channel_id;
            let finished = boot.map(|_| shared.finishing_restart(channel, RestartWork::History));
            (candidate, None, context.deps.announced(channel), finished)
        };
        let channel = candidate.channel_id;
        if boot.is_none()
            && shared.restart.channel_recovery.get().is_some()
            && shared.restart_work_in_scope(channel, RestartWork::History)
        {
            continue;
        }
        if prior.is_some() && !boot_allowed().await
            || !o_threads::candidate_allowed(
                &*shared.settings.read().await,
                provider,
                &candidate,
                &context.foreign_channels,
            )
        {
            continue;
        }
        if prior.is_none()
            && boot.is_some()
            && boot_scans.skips(
                announced,
                scan_progress::read(provider, channel),
                context.deps.retry_owed(channel),
            )
        {
            continue;
        }
        if boot.is_none() && should_pace_before_scan(scanned) {
            catch_up_scan_pace_gap().await;
        }
        scanned = true;
        let (mut state, recent, mut binding) = if let Some(prior) = prior {
            prior
        } else {
            let mut binding = None;
            let mut state = SweepState::default();
            let first =
                phase1_sweep::scan_channel(&context, &candidate, &mut state, &mut binding, &bots)
                    .await;
            total_recovered += first.recovered;
            if live.is_none()
                && dirty != 0
                && state.open_barriers.is_empty()
                && state.consumed_retry_states_this_cycle.is_empty()
                && !context.deps.retry_owed(channel)
            {
                let prior = Some((state, first.recent, binding));
                deferred.push_back((candidate, prior, announced, _finished));
                continue;
            }
            (state, first.recent, binding)
        };
        phase2_recovered += phase2_sweep::scan_channel(
            &context,
            &candidate,
            &mut state,
            &mut binding,
            &bots,
            recent,
        )
        .await;
        if let Some(announced) = announced
            && state.fully_read_channels.contains(&channel)
        {
            scan_progress::advance(
                provider,
                channel,
                announced,
                scan_progress::Origin::ObservedFrontier,
            );
        }
        if let Some(retained) = state.open_barriers.get(&channel)
            && !retained.exhausted
        {
            arm_catch_up_retry_preserving_prior(
                shared,
                channel,
                retained.retry_after,
                state
                    .consumed_retry_states_this_cycle
                    .get(&channel)
                    .copied(),
                clock,
            );
        }
    }
    if boot.is_some() {
        boot_scans.log(provider.as_str(), sweep_started.elapsed());
    }
    if total_recovered > 0 {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(target: "agentdesk::services::discord::catch_up",
            "  [{ts}] 🔍 CATCH-UP: total {total_recovered} message(s) recovered across channels"
        );
    }
    if phase2_recovered > 0 {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(target: "agentdesk::services::discord::catch_up",
            "  [{ts}] 🔍 CATCH-UP phase2: total {phase2_recovered} unanswered message(s) recovered"
        );
    }
    restored
}

#[cfg(test)]
mod catch_up_recovery_tests {
    use super::classification_order_tests::{
        discord_message, message_id_with_age as recent_message_id_with_age, scoped_runtime_root,
        write_checkpoint as write_last_message_checkpoint,
    };
    use super::retry_state::merge_catch_up_retry_checkpoint;
    use super::{
        CATCH_UP_RECENT_MAX_PAGES, CATCH_UP_RETRY_DEFERRED_REARM_LIMIT,
        CATCH_UP_SCAN_PACE_DEFAULT_MS, CatchUpClassification, CatchUpDeps, CatchUpDiscordApi,
        CatchUpFetchMode, CatchUpMessageView, CatchUpRetryScanDecision, CatchUpRetryState,
        ChannelId, MessageId, ProviderKind, RecentPageDecision, RuntimeChannelBindingStatus,
        SystemClock, catch_up_enqueue_accepted, catch_up_fetch_mode_for_scan,
        catch_up_intervention_created_at, catch_up_last_item_dedup_is_checkpoint_safe,
        classify_catch_up_message, collect_catch_up_retry_pending_channels,
        consume_catch_up_retry_state_for_scan, insert_configured_catch_up_candidate,
        is_restart_gap_notice, parse_catch_up_scan_pace, prune_stale_checkpoint_files,
        rearm_catch_up_retry_after_defer, recent_page_decision, run_catch_up_sweep,
        should_pace_before_scan, take_catch_up_retry_checkpoint_after_queue_drain,
    };
    use crate::config::snapshot_reader_support::{Fixture, isolated};
    use crate::services::channel_roles::RegisteredChannelBinding;
    use crate::services::turn_orchestrator::{
        Intervention, InterventionMode, MAX_INTERVENTIONS_PER_CHANNEL,
    };
    use futures::future::BoxFuture;
    use poise::serenity_prelude as serenity;
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    /// Satisfies the owner requirement without being any author, so fixtures
    /// stay authorized through `allow_all_users`.
    const OTHER_OWNER_ID: u64 = 990_000_000_000_000_103;

    type CleanupHook =
        Arc<dyn Fn(&Arc<super::super::SharedData>, ChannelId, MessageId) + Send + Sync>;

    struct TestCatchUpDiscordApi {
        current_user_id: Option<u64>,
        binding_status: RuntimeChannelBindingStatus,
        fetch_error: Option<&'static str>,
        messages: Vec<serenity::Message>,
        fetch_attempts: Option<Arc<AtomicUsize>>,
        empty_after_first_fetch: bool,
        cleanup_hook: Option<CleanupHook>,
    }

    impl TestCatchUpDiscordApi {
        fn failure(
            binding_status: RuntimeChannelBindingStatus,
            fetch_error: Option<&'static str>,
        ) -> Self {
            Self {
                current_user_id: Some(9001),
                binding_status,
                fetch_error,
                messages: Vec::new(),
                fetch_attempts: None,
                empty_after_first_fetch: false,
                cleanup_hook: None,
            }
        }
    }

    impl CatchUpDiscordApi for TestCatchUpDiscordApi {
        fn current_user_id(&self) -> BoxFuture<'_, Result<Option<u64>, String>> {
            Box::pin(async move { Ok(self.current_user_id) })
        }

        fn resolve_runtime_channel_binding_status<'a>(
            &'a self,
            _provider: &'a ProviderKind,
            channel_id: ChannelId,
        ) -> BoxFuture<'a, RuntimeChannelBindingStatus> {
            Box::pin(async move {
                let _ = (channel_id,);
                self.binding_status
            })
        }

        fn fetch_messages(
            &self,
            channel_id: ChannelId,
            request: super::CatchUpFetchRequest,
        ) -> BoxFuture<'_, Result<Vec<serenity::Message>, String>> {
            Box::pin(async move {
                let _ = (channel_id, request);
                let fetch_attempt = self
                    .fetch_attempts
                    .as_ref()
                    .map(|attempts| attempts.fetch_add(1, Ordering::SeqCst))
                    .unwrap_or_default();
                if self.empty_after_first_fetch && fetch_attempt > 0 {
                    return Ok(Vec::new());
                }
                match self.fetch_error {
                    Some(error) => Err(error.to_string()),
                    None => Ok(self.messages.clone()),
                }
            })
        }

        fn cleanup_recovered_catch_up_hourglass(
            &self,
            shared: &Arc<super::super::SharedData>,
            msg: &serenity::Message,
        ) {
            if let Some(hook) = &self.cleanup_hook {
                hook(shared, msg.channel_id, msg.id);
            }
        }
    }

    fn recent_message_id(sequence: u64) -> MessageId {
        recent_message_id_with_age(sequence, Duration::from_secs(30))
    }

    fn catch_up_test_message(
        channel_id: ChannelId,
        message_id: MessageId,
        author_id: u64,
        text: &str,
    ) -> serenity::Message {
        discord_message(channel_id, message_id, author_id, false, text)
    }

    #[test]
    fn scan_pace_parses_valid_zero_invalid_and_missing() {
        // Explicit value is honoured.
        assert_eq!(
            parse_catch_up_scan_pace(Some("250")).as_millis(),
            250,
            "valid value should be used verbatim"
        );
        // 0 is honoured and yields a no-op (zero) gap — the documented disable.
        assert!(
            parse_catch_up_scan_pace(Some("0")).is_zero(),
            "0 must disable pacing"
        );
        // Surrounding whitespace is tolerated.
        assert_eq!(parse_catch_up_scan_pace(Some("  75 ")).as_millis(), 75);
        // Unparseable and missing both fall back to the default.
        assert_eq!(
            parse_catch_up_scan_pace(Some("abc")).as_millis(),
            CATCH_UP_SCAN_PACE_DEFAULT_MS as u128,
            "garbage falls back to default"
        );
        assert_eq!(
            parse_catch_up_scan_pace(None).as_millis(),
            CATCH_UP_SCAN_PACE_DEFAULT_MS as u128,
            "missing env falls back to default"
        );
    }

    #[test]
    fn first_scan_runs_immediately_then_subsequent_scans_pace() {
        // 7ebeb06100: an unpaced post-restart sweep exhausted the PG pool. The
        // first eligible channel scans with no delay; every later one is paced.
        assert!(!should_pace_before_scan(false), "first scan must not wait");
        assert!(
            should_pace_before_scan(true),
            "subsequent scans must wait the pacing gap"
        );
    }

    #[test]
    fn retry_checkpoint_overrides_live_cursor_for_recent_scan_retry() {
        assert_eq!(
            catch_up_fetch_mode_for_scan(Some(1508467034483000000), Some(1505210482759000000)),
            CatchUpFetchMode::After(1505210482759000000)
        );
    }

    #[test]
    fn stale_checkpoint_prune_preserves_last_message_lock_sidecars() {
        let root = scoped_runtime_root();
        let provider = ProviderKind::Codex;
        let channel_id = ChannelId::new(990000000000000101);
        write_last_message_checkpoint(root.path(), &provider, channel_id, 1506513103449000000);

        let dir = root
            .path()
            .join("runtime")
            .join("last_message")
            .join(provider.as_str());
        let checkpoint_path = dir.join(format!("{}.txt", channel_id.get()));
        let lock_path = dir.join(format!("{}.txt.lock", channel_id.get()));
        std::fs::write(&lock_path, "lock").expect("write lock sidecar");

        let old_mtime = filetime::FileTime::from_system_time(
            std::time::SystemTime::now() - Duration::from_secs(700),
        );
        filetime::set_file_mtime(&checkpoint_path, old_mtime).expect("age checkpoint");
        filetime::set_file_mtime(&lock_path, old_mtime).expect("age lock sidecar");

        let pruned = prune_stale_checkpoint_files(&dir, Duration::from_secs(600), Some(&[]));

        assert_eq!(pruned, 1, "only the stale .txt checkpoint is pruned");
        assert!(
            !checkpoint_path.exists(),
            "stale checkpoint file should be pruned"
        );
        assert!(
            lock_path.exists(),
            ".txt.lock flock sidecar must not be pruned"
        );
    }

    #[test]
    fn configured_channel_is_scanned_without_checkpoint_file() {
        let channel_id = ChannelId::new(990000000000000101);
        let path = std::path::PathBuf::from("runtime/last_message/claude/990000000000000101.txt");
        for has_checkpoint in [false, true] {
            let mut candidates = BTreeMap::new();
            let expected_path = has_checkpoint.then(|| path.clone());
            let expected_checkpoint = has_checkpoint.then_some(1506513103449000000);
            if has_checkpoint {
                candidates.insert(
                    channel_id.get(),
                    super::CatchUpChannelCandidate {
                        thread_created_at: None,
                        channel_id,
                        fallback_name: None,
                        checkpoint_path: expected_path.clone(),
                        disk_checkpoint: expected_checkpoint,
                    },
                );
            }

            assert_eq!(
                insert_configured_catch_up_candidate(
                    &mut candidates,
                    &ProviderKind::Claude,
                    &ProviderKind::Claude,
                    channel_id.get(),
                    Some("adk-cc".to_string()),
                ),
                !has_checkpoint,
            );

            let candidate = candidates.get(&channel_id.get()).unwrap();
            assert_eq!(candidate.channel_id, channel_id);
            assert_eq!(candidate.fallback_name.as_deref(), Some("adk-cc"));
            assert_eq!(candidate.checkpoint_path, expected_path);
            assert_eq!(candidate.disk_checkpoint, expected_checkpoint);
        }
        assert_eq!(
            catch_up_fetch_mode_for_scan(None, None),
            CatchUpFetchMode::Recent
        );
    }

    #[test]
    fn checkpoint_owner_filter_excludes_transferred_files_and_keeps_unbound_threads() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("claude");
        std::fs::create_dir(&dir).unwrap();
        let bindings = [101, 102].map(|channel_id| RegisteredChannelBinding {
            channel_id,
            owner_provider: ProviderKind::Antigravity,
            fallback_name: None,
        });
        for (txt_channel, sweep_channel) in [(101, 102), (103, 104)] {
            std::fs::write(dir.join(format!("{txt_channel}.txt")), "9001").unwrap();
            let sweep = serde_json::json!({
                "version": 1, "provider": "claude", "channel_id": sweep_channel,
                "after": 9001, "origin": "observed_frontier"
            });
            std::fs::write(
                dir.join(format!("{sweep_channel}.sweep.json")),
                sweep.to_string(),
            )
            .unwrap();
        }

        let (candidates, _) = super::collect_catch_up_channel_candidates_with_bindings(
            &dir,
            &ProviderKind::Claude,
            bindings.into(),
        );
        assert_eq!(candidates[&103].disk_checkpoint, Some(9001));
        assert!(
            candidates.contains_key(&104),
            "unbound sweep thread is kept"
        );
        assert_eq!(
            candidates.keys().copied().collect::<Vec<_>>(),
            [103, 104],
            "transferred channels must be excluded for both checkpoint formats"
        );
    }

    #[test]
    fn checkpoint_owner_filter_skips_transferred_channels_during_bulk_save() {
        isolated(|| {
            let fixture = Fixture::new();
            fixture.write(
                "agents:\n\
                 - {id: moved, name: Moved, provider: antigravity, channels: {antigravity: {id: '101'}}}\n\
                 - {id: local, name: Local, provider: claude, channels: {claude: {id: '102'}}}\n",
            );
            let ids = HashMap::from([(101, 9001), (102, 9002), (103, 9003)]);
            super::runtime_store::save_all_last_message_ids("claude", &ids);

            let dir = fixture.root().join("runtime/last_message/claude");
            assert_eq!(
                std::fs::read_to_string(dir.join("102.txt")).unwrap(),
                "9002"
            );
            assert_eq!(
                std::fs::read_to_string(dir.join("103.txt")).unwrap(),
                "9003"
            );
            assert_eq!(
                std::fs::read_to_string(dir.join("101.txt"))
                    .err()
                    .map(|error| error.kind()),
                Some(std::io::ErrorKind::NotFound),
                "the transferred channel checkpoint must stay absent"
            );
        });
    }

    #[test]
    fn restart_gap_notice_from_allowed_bot_is_never_recollected() {
        // Historical notices from allowed bots remain terminal at every age.
        let notice_bot_id = 1481946848290000000;
        let notice_text = "⚠️ 재시작 공백으로 1건이 5분 초과로 미처리되었습니다. 필요하면 다시 보내주세요:\n• `42`: 예전 요청".to_string();
        let mut view = CatchUpMessageView {
            message_id: 1509769655180000000,
            author_id: notice_bot_id,
            author_is_bot: true,
            deferred_human_rejection: Default::default(),
            age_secs: 3600, // far beyond max_age — would be TooOld without the guard
            trimmed_text: notice_text,
        };
        let existing = HashSet::new();

        assert_eq!(
            classify_catch_up_message(
                &view,
                &existing,
                &HashSet::new(),
                300,
                &[notice_bot_id],
                None,
                None,
            ),
            CatchUpClassification::SelfAuthored,
            "aged notice must be classified out before the TooOld drop path"
        );
        view.age_secs = 60;
        assert_eq!(
            classify_catch_up_message(
                &view,
                &existing,
                &HashSet::new(),
                300,
                &[notice_bot_id],
                None,
                None,
            ),
            CatchUpClassification::SelfAuthored,
            "young notice must not be recovered as a turn input either"
        );

        assert!(is_restart_gap_notice(&view.trimmed_text));
        // A human message that merely mentions the marker mid-text still
        // recovers — the guard is prefix + bot-author scoped.
        let human = CatchUpMessageView {
            message_id: 1509769655180000001,
            author_id: 990000000000000102,
            author_is_bot: false,
            deferred_human_rejection: Default::default(),
            age_secs: 60,
            trimmed_text: "어제 '⚠️ 재시작 공백으로' 카드 왜 떴어?".to_string(),
        };
        assert_eq!(
            classify_catch_up_message(&human, &existing, &HashSet::new(), 300, &[], None, None),
            CatchUpClassification::Recover
        );
    }

    #[test]
    fn expiry_notice_is_recognized_without_hiding_a_users_quoted_or_similar_text() {
        for agy in [true, false] {
            let notice = super::restart_notice::expired(agy, 2);
            assert!(is_restart_gap_notice(&notice));
            assert!(!is_restart_gap_notice(&format!("지난 안내: {notice}")));
            assert!(!is_restart_gap_notice(&format!("{notice} 왜 그런가요?")));
            assert!(!is_restart_gap_notice(&notice.replace("2건", "무슨 일")));
        }
    }

    #[test]
    fn announce_bot_message_recovers_without_dispatch_marker() {
        // #3576: a catch-up scan must recover announce-authored trigger
        // traffic even without the DISPATCH:/monitor marker.
        let command_id = 7777;
        let view = CatchUpMessageView {
            message_id: 1509118344830000001,
            author_id: command_id,
            author_is_bot: true,
            deferred_human_rejection: Default::default(),
            age_secs: 60,
            trimmed_text: "PM triage: claude, please pick up #42".to_string(),
        };
        let existing = HashSet::new();

        assert_eq!(
            classify_catch_up_message(&view, &existing, &HashSet::new(), 300, &[], None, None),
            CatchUpClassification::NotAllowed
        );
        assert_eq!(
            classify_catch_up_message(
                &view,
                &existing,
                &HashSet::new(),
                300,
                &[],
                Some(command_id),
                None,
            ),
            CatchUpClassification::Recover
        );
    }

    #[test]
    fn recent_pagination_stops_when_oldest_exceeds_age_window() {
        // The oldest message in the page is already older than the window —
        // nothing older can qualify, so stop without another fetch.
        assert_eq!(
            recent_page_decision(1, Some(301), 300),
            RecentPageDecision::Complete,
            "out-of-window oldest must prove the gap complete",
        );
    }

    #[test]
    fn recent_pagination_budget_is_incomplete_not_checkpoint_safe() {
        // The REST budget still caps backward reach, but it cannot claim that
        // an unbounded gap is complete while the oldest row remains in-window.
        assert_eq!(
            recent_page_decision(CATCH_UP_RECENT_MAX_PAGES, Some(10), 300),
            RecentPageDecision::IncompleteBudget,
            "page budget exhaustion must preserve the unknown older gap",
        );
        // One below the budget still pages.
        assert_eq!(
            recent_page_decision(CATCH_UP_RECENT_MAX_PAGES - 1, Some(10), 300),
            RecentPageDecision::FetchOlder,
            "below-budget in-window page should continue",
        );
    }

    #[test]
    fn retry_pending_preserves_oldest_unrecovered_checkpoint() {
        assert_eq!(merge_catch_up_retry_checkpoint(None, 150), 150);
        assert_eq!(merge_catch_up_retry_checkpoint(Some(100), 150), 100);
        assert_eq!(merge_catch_up_retry_checkpoint(Some(200), 150), 150);
    }

    #[test]
    fn periodic_sweep_consumes_pending_retry_checkpoints() {
        let shared = super::super::make_shared_data_for_tests();
        let channel_id = ChannelId::new(990000000000000101);
        let older_armed_at = Instant::now()
            .checked_sub(Duration::from_secs(30))
            .expect("test instant can subtract old arm age");
        let newer_armed_at = Instant::now()
            .checked_sub(Duration::from_secs(5))
            .expect("test instant can subtract fresh arm age");
        shared.catch_up_retry_pending.insert(
            channel_id,
            CatchUpRetryState {
                checkpoint: 1507164413794000000,
                fetch_failures: 2,
                deferred_rearms: 0,
                armed_at: older_armed_at,
                phase2_range: None,
            },
        );

        let retry_checkpoints = HashMap::from([(
            channel_id,
            CatchUpRetryState {
                checkpoint: 1507815724138000000,
                fetch_failures: 1,
                deferred_rearms: 0,
                armed_at: newer_armed_at,
                phase2_range: None,
            },
        )]);

        let pending_retry_channels = collect_catch_up_retry_pending_channels(&shared);
        assert_eq!(pending_retry_channels.len(), 1);
        assert!(shared.catch_up_retry_pending.contains_key(&channel_id));

        let merged = match consume_catch_up_retry_state_for_scan(
            &shared,
            channel_id,
            &retry_checkpoints,
            &pending_retry_channels,
        ) {
            CatchUpRetryScanDecision::Proceed(Some(retry_state)) => retry_state,
            other => panic!("expected pending retry to be consumed for scan, got {other:?}"),
        };
        assert!(!shared.catch_up_retry_pending.contains_key(&channel_id));
        assert_eq!(merged.checkpoint, 1507164413794000000);
        assert_eq!(merged.fetch_failures, 2);
        assert_eq!(merged.armed_at, older_armed_at);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn phase1_deferred_commit_arms_retry_and_stops_before_later_message() {
        let root = scoped_runtime_root();
        let shared = super::super::make_shared_data_for_tests();
        // Default settings reject fresh messages before the sweep reaches queue persistence.
        {
            let mut settings = shared.settings.write().await;
            settings.owner_user_id = Some(OTHER_OWNER_ID);
            settings.allow_all_users = true;
        }
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(990000000000000101);
        let author_id = 990000000000000102;
        let first_id = recent_message_id(1);
        let deferred_id = recent_message_id(2);
        let later_id = recent_message_id(3);
        let checkpoint = first_id.get() - 1;
        write_last_message_checkpoint(root.path(), &provider, channel_id, checkpoint);
        let pending_queue_dir = root
            .path()
            .join("runtime")
            .join("discord_pending_queue")
            .join(provider.as_str())
            .join(&shared.token_hash);
        // Replace the queue directory with a file after the first commit so later
        // persistence fails on every platform, preserving the committed contents.
        std::fs::create_dir_all(&pending_queue_dir).expect("pre-create pending queue dir");
        let blocked_dir = pending_queue_dir.clone();
        let saved_dir = pending_queue_dir.with_extension("saved");
        let saved_dir_for_hook = saved_dir.clone();
        let cleanup_calls = Arc::new(AtomicUsize::new(0));
        let cleanup_calls_for_hook = Arc::clone(&cleanup_calls);

        let api = TestCatchUpDiscordApi {
            current_user_id: Some(9001),
            binding_status: RuntimeChannelBindingStatus::Owned,
            fetch_error: None,
            messages: vec![
                catch_up_test_message(channel_id, first_id, author_id, "repeat turn"),
                catch_up_test_message(channel_id, deferred_id, author_id, "deferred turn"),
                catch_up_test_message(channel_id, later_id, author_id, "later turn"),
            ],
            fetch_attempts: None,
            empty_after_first_fetch: false,
            cleanup_hook: Some(Arc::new(move |_shared, _channel_id, _message_id| {
                if cleanup_calls_for_hook.fetch_add(1, Ordering::SeqCst) == 0 {
                    std::fs::rename(&blocked_dir, &saved_dir_for_hook)
                        .expect("preserve committed queue directory");
                    std::fs::write(&blocked_dir, b"not a directory")
                        .expect("block subsequent queue persistence");
                }
            })),
        };
        run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider)).await;
        std::fs::remove_file(&pending_queue_dir).expect("remove queue persistence blocker");
        std::fs::rename(&saved_dir, &pending_queue_dir).expect("restore committed queue directory");
        assert!(
            cleanup_calls.load(Ordering::SeqCst) == 1
                && shared.settings.read().await.owner_user_id == Some(990_000_000_000_000_103),
            "expected one cleanup call with the synthetic non-author owner"
        );

        let saved_checkpoint = *shared
            .last_message_ids
            .get(&channel_id)
            .expect("phase1 should checkpoint the first committed message");
        assert_eq!(saved_checkpoint, first_id.get());
        assert!(
            saved_checkpoint < deferred_id.get(),
            "phase1 checkpoint must stay below the deferred message"
        );

        let pending = shared
            .catch_up_retry_pending
            .get(&channel_id)
            .expect("phase1 deferred commit should arm catch-up retry");
        assert_eq!(pending.checkpoint, first_id.get());
        assert!(pending.checkpoint < deferred_id.get());
        assert_eq!(pending.fetch_failures, 0);

        let snapshot = super::super::mailbox_snapshot(&shared, channel_id).await;
        assert_eq!(
            snapshot.intervention_queue.len(),
            1,
            "phase1 must stop before committing the later message"
        );
        assert_eq!(snapshot.intervention_queue[0].message_id, first_id);
        assert_eq!(
            snapshot.intervention_queue[0].source_message_ids,
            vec![first_id]
        );
        assert!(
            !snapshot.intervention_queue[0]
                .source_message_ids
                .contains(&later_id),
            "later message must not be merged or committed in the deferred pass"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn phase1_recent_queue_cap_arms_retry_without_checkpoint() {
        let root = scoped_runtime_root();
        let shared = super::super::make_shared_data_for_tests();
        // #6042: phase 1 now gates on `author_is_authorized`, and
        // `user_is_authorized` is false for every id under default test
        // settings. Without this the fresh human message classifies
        // `NotAllowed` and the sweep never reaches the behaviour this test
        // exists to pin.
        {
            let mut settings = shared.settings.write().await;
            settings.owner_user_id = Some(OTHER_OWNER_ID);
            settings.allow_all_users = true;
        }
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(990000000000000101);
        let author_id = 990000000000000102;
        let capped_id = recent_message_id(1);
        super::agentdesk_config::write_bindings_for_test(
            root.path(),
            serde_json::json!([{"id": "adk-cc", "name": "Catch up", "provider": "claude",
                "channels": {"claude": {"id": channel_id.to_string(), "prompt_file": "prompt.md"}}}]),
        );

        for index in 0..MAX_INTERVENTIONS_PER_CHANNEL {
            let message_id = recent_message_id(100 + index as u64);
            let enqueue = super::super::mailbox_enqueue_intervention(
                &shared,
                &provider,
                channel_id,
                Intervention {
                    author_id: serenity::UserId::new(author_id),
                    author_is_bot: false,
                    message_id,
                    queued_generation: crate::services::discord::runtime_store::process_generation(
                    ),
                    source_message_ids: vec![message_id],
                    source_message_queued_generations: Vec::new(),
                    source_text_segments: Vec::new(),
                    text: format!("queued turn {index}"),
                    mode: InterventionMode::Soft,
                    created_at: Instant::now(),
                    reply_context: None,
                    has_reply_boundary: false,
                    merge_consecutive: false,
                    pending_uploads: Vec::new(),
                },
            )
            .await;
            assert!(catch_up_enqueue_accepted(&enqueue));
        }

        let snapshot = super::super::mailbox_snapshot(&shared, channel_id).await;
        assert_eq!(
            snapshot.intervention_queue.len(),
            MAX_INTERVENTIONS_PER_CHANNEL
        );
        assert!(shared.last_message_ids.get(&channel_id).is_none());

        let fetch_attempts = Arc::new(AtomicUsize::new(0));
        let api = TestCatchUpDiscordApi {
            current_user_id: Some(9001),
            binding_status: RuntimeChannelBindingStatus::Owned,
            fetch_error: None,
            messages: vec![catch_up_test_message(
                channel_id,
                capped_id,
                author_id,
                "queued after clear",
            )],
            fetch_attempts: Some(Arc::clone(&fetch_attempts)),
            empty_after_first_fetch: true,
            cleanup_hook: None,
        };
        run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider)).await;

        assert!(shared.last_message_ids.get(&channel_id).is_none());
        let pending = shared
            .catch_up_retry_pending
            .get(&channel_id)
            .expect("Recent queue cap should arm catch-up retry");
        assert_eq!(pending.checkpoint, capped_id.get().saturating_sub(1));
        assert_eq!(pending.fetch_failures, 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn phase1_resend_after_real_dedup_window_survives_catch_up() {
        for (first_age, resent_age, text, rapid) in
            [(240, 60, "진행해줘", false), (35, 30, "repeat turn", true)]
        {
            let root = scoped_runtime_root();
            let shared = super::super::make_shared_data_for_tests();
            // #6042: phase 1 now gates on `author_is_authorized`, and
            // `user_is_authorized` is false for every id under default test
            // settings. Without this the fresh human message classifies
            // `NotAllowed` and the sweep never reaches the behaviour this test
            // exists to pin.
            {
                let mut settings = shared.settings.write().await;
                settings.owner_user_id = Some(OTHER_OWNER_ID);
                settings.allow_all_users = true;
            }
            let provider = ProviderKind::Claude;
            let channel_id = ChannelId::new(990000000000000101);
            let author_id = 990000000000000102;
            let scan_wall_time = chrono::Utc::now();
            let scan_instant = Instant::now();
            let first_id = recent_message_id_with_age(1, Duration::from_secs(first_age));
            let resent_id = recent_message_id_with_age(2, Duration::from_secs(resent_age));
            if !rapid {
                let first_created_at =
                    catch_up_intervention_created_at(scan_wall_time, scan_instant, first_id);
                let resent_created_at =
                    catch_up_intervention_created_at(scan_wall_time, scan_instant, resent_id);
                let gap = resent_created_at.duration_since(first_created_at);
                assert!(
                    (Duration::from_secs(179)..=Duration::from_secs(181)).contains(&gap),
                    "catch-up should preserve the real inter-message gap, got {gap:?}",
                );
            }
            let checkpoint = first_id.get() - 1;
            write_last_message_checkpoint(root.path(), &provider, channel_id, checkpoint);

            let api = TestCatchUpDiscordApi {
                current_user_id: Some(9001),
                binding_status: RuntimeChannelBindingStatus::Owned,
                fetch_error: None,
                messages: vec![
                    catch_up_test_message(channel_id, first_id, author_id, text),
                    catch_up_test_message(channel_id, resent_id, author_id, text),
                ],
                fetch_attempts: None,
                empty_after_first_fetch: false,
                cleanup_hook: None,
            };
            run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider)).await;

            let saved_checkpoint = *shared
                .last_message_ids
                .get(&channel_id)
                .expect("phase1 should checkpoint through the committed resend");
            assert_eq!(saved_checkpoint, resent_id.get());
            assert!(!shared.catch_up_retry_pending.contains_key(&channel_id));

            let snapshot = super::super::mailbox_snapshot(&shared, channel_id).await;
            let queued: Vec<_> = snapshot
                .intervention_queue
                .iter()
                .flat_map(|item| item.source_message_ids.iter().copied())
                .collect();
            if rapid {
                assert_eq!(queued, vec![first_id]);
                assert!(catch_up_last_item_dedup_is_checkpoint_safe(
                    snapshot.intervention_queue.last(),
                    resent_id
                ));
            } else {
                assert_eq!(queued, vec![first_id, resent_id]);
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn catch_up_inner_rearms_pending_on_retry_fetch_failure() {
        for (binding_status, fetch_error) in [
            (
                RuntimeChannelBindingStatus::Owned,
                Some("temporary test fetch failure"),
            ),
            (RuntimeChannelBindingStatus::Unknown, None),
        ] {
            let root = scoped_runtime_root();
            let shared = super::super::make_shared_data_for_tests();
            let provider = ProviderKind::Claude;
            let channel_id = ChannelId::new(990000000000000101);
            let checkpoint = 1505861793104000000;
            write_last_message_checkpoint(root.path(), &provider, channel_id, checkpoint);
            let armed_at = Instant::now()
                .checked_sub(Duration::from_secs(20))
                .expect("test instant can subtract retry age");
            let retry_state = CatchUpRetryState {
                checkpoint,
                fetch_failures: 1,
                deferred_rearms: 0,
                armed_at,
                phase2_range: None,
            };
            let retry_checkpoints = HashMap::from([(channel_id, retry_state)]);

            run_catch_up_sweep(
                CatchUpDeps::new(
                    &TestCatchUpDiscordApi::failure(binding_status, fetch_error),
                    &shared,
                    &provider,
                )
                .with_retry_checkpoints(&retry_checkpoints),
            )
            .await;

            let pending = shared
                .catch_up_retry_pending
                .get(&channel_id)
                .unwrap_or_else(|| panic!("{binding_status:?} should re-arm pending retry"));
            assert_eq!(pending.checkpoint, checkpoint);
            assert_eq!(pending.fetch_failures, 2);
            assert_eq!(pending.armed_at, armed_at);
        }
    }

    // #4156: a channel whose fetch keeps succeeding but whose messages keep
    // being Deferred must not re-arm the catch-up retry forever.
    #[test]
    fn deferred_rearm_gives_up_after_bounded_attempts_and_preserves_arm_time() {
        let shared = super::super::make_shared_data_for_tests();
        let channel_id = ChannelId::new(990000000000000101);
        let checkpoint = 1505861793104000000;
        let armed_at = Instant::now();

        // At the cap, the original arm remains held but cannot trigger a retry.
        let exhausted = CatchUpRetryState {
            checkpoint,
            fetch_failures: 0,
            deferred_rearms: CATCH_UP_RETRY_DEFERRED_REARM_LIMIT,
            armed_at,
            phase2_range: None,
        };
        assert!(
            rearm_catch_up_retry_after_defer(
                &shared,
                channel_id,
                checkpoint,
                Some(exhausted),
                &SystemClock
            )
            .is_none(),
            "deferred re-arms must not spin forever"
        );
        let hold = *shared
            .catch_up_retry_pending
            .get(&channel_id)
            .expect("exhausted hold");
        assert!(hold.is_exhausted_hold());
        assert_eq!((hold.checkpoint, hold.armed_at), (checkpoint, armed_at));
        assert!(collect_catch_up_retry_pending_channels(&shared).is_empty());
        assert!(take_catch_up_retry_checkpoint_after_queue_drain(&shared, channel_id, 0).is_none());
        shared.catch_up_retry_pending.remove(&channel_id);

        // One below the cap ⇒ re-arms, carrying the incremented Deferred budget
        // and the ORIGINAL arm time forward (the age window must not reset).
        let almost = CatchUpRetryState {
            checkpoint,
            fetch_failures: 0,
            deferred_rearms: CATCH_UP_RETRY_DEFERRED_REARM_LIMIT - 1,
            armed_at,
            phase2_range: None,
        };
        assert_eq!(
            rearm_catch_up_retry_after_defer(
                &shared,
                channel_id,
                checkpoint,
                Some(almost),
                &SystemClock
            ),
            Some(checkpoint),
        );
        let pending = *shared
            .catch_up_retry_pending
            .get(&channel_id)
            .expect("re-arm below cap should stay pending");
        assert_eq!(pending.deferred_rearms, CATCH_UP_RETRY_DEFERRED_REARM_LIMIT);
        assert_eq!(pending.armed_at, armed_at);
    }

    #[test]
    fn exhausted_recovery_release_requires_durable_progress_past_remaining_cursor() {
        let shared = super::super::make_shared_data_for_tests();
        let channel_id = ChannelId::new(6_813_294);
        let hold = CatchUpRetryState {
            checkpoint: 100,
            fetch_failures: 0,
            deferred_rearms: CATCH_UP_RETRY_DEFERRED_REARM_LIMIT + 1,
            armed_at: Instant::now(),
            phase2_range: None,
        };
        shared.catch_up_retry_pending.insert(channel_id, hold);
        let finish = super::retry_state::finish_hold_scan;
        finish(&shared, channel_id, Some(hold), None, None);
        assert_eq!(
            shared
                .catch_up_retry_pending
                .get(&channel_id)
                .map(|entry| *entry),
            Some(hold)
        );
        let mut frontier = super::SettledFrontier::default();
        frontier.settle(150);
        frontier.seal(200);
        assert_eq!(frontier.newest(), Some(150));
        let barrier = frontier.retained_barrier(Some(100), false).unwrap();
        assert_eq!((barrier.barrier, barrier.retry_after), (200, 150));
        let behind_scan = frontier.retained_barrier(Some(180), false).unwrap();
        assert_eq!(behind_scan.retry_after, 180);
        finish(
            &shared,
            channel_id,
            Some(hold),
            frontier.newest(),
            Some(barrier),
        );
        let advanced = CatchUpRetryState {
            checkpoint: 150,
            ..hold
        };
        assert_eq!(
            shared
                .catch_up_retry_pending
                .get(&channel_id)
                .map(|entry| *entry),
            Some(advanced)
        );
        assert!(advanced.hold_expired_at(hold.armed_at + Duration::from_secs(86_400)));
        finish(&shared, channel_id, Some(advanced), None, None);
        assert_eq!(
            shared
                .catch_up_retry_pending
                .get(&channel_id)
                .map(|entry| *entry),
            Some(advanced)
        );
        finish(&shared, channel_id, Some(advanced), Some(200), None);
        assert!(!shared.catch_up_retry_pending.contains_key(&channel_id));
    }
}
