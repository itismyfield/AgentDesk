use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedRecord, HostedState,
};
use crate::services::provider::ProviderKind;
use serde_json::Value;
use uuid::Uuid;

use super::live::{
    CardChanges, LatePort, LiveReplay, LiveTransport, VisibleCard, finish_translations,
    visible_cards,
};
use super::plan::Plan;
use super::replay::{self, Error, Progress, Projection, Replay, TurnLease};
use super::translate::{ThoughtPiece, Translations};
use crate::domain::provider_error::FailureCause;
use crate::services::agy_acp::relay::{
    Header,
    launch::{RecordedObserver, Screen, recover_prompt},
    output::RecordedPrompt,
};
use crate::services::provider::CancelToken;
use crate::services::session_host::HostRecovery;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::store::StoreError;
use crate::services::tui_o::store::agy_delivery::{Journal, TurnKey, survey};
use crate::services::tui_o::writer::DeliveryLease;

static CUSTODY_SCANNED: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);

fn failed(step: &str) -> impl FnOnce(Error) -> StoreError + '_ {
    move |error| StoreError::Rejected(format!("agy {step}: {error:?}"))
}

fn try_custody<T>(result: Result<T, Error>, step: &str) -> Result<Option<T>, StoreError> {
    match result {
        Err(Error::Store(error)) if error.would_block() => Ok(None),
        other => other.map(Some).map_err(failed(step)),
    }
}

#[cfg(windows)]
pub fn scan_recorded_custody(root: &Path) -> Result<(), StoreError> {
    let channels = crate::services::tui_o::store::agy_delivery::journal_channels(root)?;
    scan_channels(root, channels)
}

pub fn record_custody_scan(root: &Path, channels: impl IntoIterator<Item = u64>) {
    if let Err(error) = scan_channels(root, channels) {
        tracing::warn!(?error, "recorded journal scan failed");
    }
}

fn scan_channels(root: &Path, channels: impl IntoIterator<Item = u64>) -> Result<(), StoreError> {
    let mut scanned = CUSTODY_SCANNED
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    scanned.remove(root);
    for channel in channels {
        survey(root, channel)?;
    }
    scanned.insert(root.to_owned());
    Ok(())
}

pub fn idle_scan_complete(root: &Path) -> bool {
    CUSTODY_SCANNED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(root)
}

pub fn idle_clear(root: &Path, channel: u64, execution: Uuid) -> bool {
    execution_complete(root, channel, execution, false, || false)
}

pub(super) fn execution_complete(
    root: &Path,
    channel: u64,
    execution: Uuid,
    setup_only: bool,
    unadmitted: impl FnOnce() -> bool,
) -> bool {
    if !idle_scan_complete(root) || execution.is_nil() {
        return false;
    }
    let Ok(states) = survey(root, channel) else {
        return false;
    };
    let mut found = false;
    for state in states.into_iter().filter(|state| !state.autonomous()) {
        if !Plan::delivered(&state) {
            return false;
        }
        if state
            .live
            .as_ref()
            .is_some_and(|live| live.execution_nonce == execution)
        {
            if setup_only && state.last_seq != 0 {
                return false;
            }
            found = true;
        }
    }
    found || unadmitted()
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
    port: &impl LatePort,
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
    let mut settled = true;
    for state in survey(root, channel)? {
        if state.autonomous() || state.is_terminal() {
            continue;
        }
        let owner = state.live.as_ref();
        let Some(live) = owner.filter(|live| live.execution_nonce == execution) else {
            settled = false;
            continue;
        };
        let mut plan = state.sealed().then(|| Plan::restore(&state)).transpose()?;
        let origin = live.origin.as_ref();
        let open = LiveReplay::open_recorded(root, gate, epoch, state.lease(), execution, origin);
        let Some(mut activity) = try_custody(open, "activity custody held")? else {
            settled = false;
            continue;
        };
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
            let translations = Translations::of((key, execution));
            let mut translations = translations.lock().await;
            if same_turn
                && host == Some(HostRecovery::SameExecution)
                && let Some(open) = prompt.as_ref().filter(|prompt| prompt.terminal.is_none())
            {
                let relay = (dir, header, key);
                let (steps, observed) = tokio::sync::mpsc::unbounded_channel();
                let mut resumed = ResumedTurn {
                    screen: None,
                    root,
                    channel,
                    changes: activity.changes(),
                    translations: &mut translations,
                    steps,
                };
                let (recovered, delivered) = tokio::join!(
                    async move {
                        recover_prompt(relay, open, cancel, (gate, epoch), &mut resumed).await
                    },
                    deliver_resumed(&mut activity, observed, port, delivery),
                );
                delivered.map_err(failed("resumed activity held"))?;
                match recovered {
                    Ok(Some(terminal)) => prompt = Some(terminal),
                    Ok(None) => prompt = snapshot(dir, header, key, false).await?.0,
                    Err(error) => {
                        tracing::warn!(channel, %error, "agy live recovery controller held");
                        prompt = snapshot(dir, header, key, false).await?.0;
                    }
                }
            }
            if let Some(prompt) = prompt {
                if prompt.terminal.is_none() {
                    activity
                        .capture(root, &prompt.output, None)
                        .map_err(failed("activity capture held"))?;
                    activity
                        .apply_translations(&mut translations)
                        .map_err(failed("thinking edit held"))?;
                } else {
                    if same_turn && host == Some(HostRecovery::SameExecution) {
                        prompt.recover_display(dir, header, (gate, epoch));
                    }
                    plan = Some(
                        seal_resumed(
                            root,
                            &prompt,
                            live.transcript.as_ref(),
                            &mut activity,
                            &mut translations,
                            projection,
                        )
                        .await?,
                    );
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
                    plan = Some(
                        activity
                            .seal_unsent(FailureCause::Other)
                            .map_err(failed("unsent seal held"))?,
                    );
                }
                drop(vacant);
            }
            if plan.as_ref().is_some_and(|plan| plan.done_body().is_none()) {
                drop(Translations::take((key, execution)));
            }
        }
        settled &= match (activity.drain_all(port, delivery).await, plan) {
            (Ok(Progress::Complete), Some(plan)) => {
                finish_live_recorded(activity, &plan, port, delivery, projection).await?
            }
            (Ok(Progress::Complete), None) => false,
            (progress, _) => {
                tracing::warn!(channel, ?progress, "agy activity remains in custody");
                false
            }
        };
    }
    Ok(settled)
}

async fn seal_resumed(
    root: &Path,
    prompt: &RecordedPrompt,
    source: Option<&super::TranscriptSource>,
    activity: &mut LiveReplay<'_>,
    translations: &mut Translations,
    projection: &impl Projection,
) -> Result<Plan, StoreError> {
    let channel = prompt.ownership().0.destination.get();
    let (cards, thoughts) = resumed_cards(root, channel, prompt, &mut activity.changes());
    activity
        .record(cards)
        .map_err(failed("activity capture held"))?;
    translations.start(thoughts);
    let times = source
        .and_then(replay::transcript_start)
        .zip(Some(prompt.terminal_at.unwrap_or_else(chrono::Utc::now)))
        .filter(|(started, ended)| started <= ended);
    let quota = if times.is_some()
        && let Some(pool) = projection.usage_pool()
        && source.is_some_and(|source| source.default_usage_profile)
        && crate::services::discord::runtime_store::usage_footer::enabled(Some(pool), channel).await
    {
        use crate::services::turn_summary_line::quota;
        use adk_runtime::services::provider_auth_profile::DEFAULT_PROFILE_ID;
        let model = prompt.output.model.as_ref().map(|model| model.id.as_str());
        let dialect = prompt.output.dialect;
        let profile = (dialect.id(), DEFAULT_PROFILE_ID);
        match dialect.streams() {
            true => quota::for_profile(profile, channel, chrono::Utc::now()),
            false => quota::antigravity::for_recorded_prompt(pool, model).await,
        }
    } else {
        None
    };
    let steering = projection.steering(prompt).await;
    let steering = steering.map_err(StoreError::Rejected)?;
    activity
        .seal(prompt, times, steering, quota)
        .map_err(failed("source seal held"))
}

pub struct RecoveryScope<'a> {
    pub root: &'a Path,
    pub pool: &'a sqlx::PgPool,
    pub provider: &'a ProviderKind,
    pub token_hash: &'a str,
}

impl RecoveryScope<'_> {
    pub(super) fn owns(&self, record: &HostedExecution, channel: u64, node: Option<&str>) -> bool {
        let owner = &record.owner;
        owner.provider == self.provider.as_str()
            && owner.channel_id == channel.to_string()
            && owner.discord_token_hash == self.token_hash
            && Some(owner.owner_node.as_str()) == node
            && Path::new(&owner.runtime_root) == self.root
    }
}

pub(super) struct ScreenRecovery {
    pub record: HostedExecution,
    pub turn: Unfinished,
    pub selector: Option<String>,
    pub raw: Value,
}

pub(super) fn screen_record(record: &HostedExecution) -> bool {
    record.owner.provider == ProviderKind::Antigravity.as_str()
        && record.state == HostedState::Bound
        && !record.is_recorded()
        && record.external().is_none()
        && !record.direct
}

pub(super) async fn local_screens(
    scope: &RecoveryScope<'_>,
    node: Option<&str>,
    only: Option<u64>,
) -> Result<Vec<ScreenRecovery>, sqlx::Error> {
    if *scope.provider != ProviderKind::Antigravity {
        return Ok(Vec::new());
    }
    type Row = (String, Value, Option<String>, Option<String>);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT channel_id, hosted_execution, raw_provider_session_id, active_turn_nonce::text
         FROM sessions WHERE provider=$1 AND identity_kind='discord_channel'
           AND discord_token_hash=$2 AND channel_id IS NOT NULL AND instance_id=$3 AND ($4::text IS NULL OR channel_id=$4)
           AND hosted_execution->'state'=$5 AND hosted_execution->'source_ref'->>'initial_source' IS NULL",
    )
    .bind(scope.provider.as_str()).bind(scope.token_hash).bind(node)
    .bind(only.map(|id| id.to_string())).bind(sqlx::types::Json(HostedState::Bound))
    .fetch_all(scope.pool).await?;
    Ok(rows
        .into_iter()
        .filter_map(|(channel, raw, selector, active)| {
            let channel = channel.parse().ok()?;
            let HostedRecord::Known(record) = HostedRecord::decode(Some(&raw)) else {
                return None;
            };
            if !screen_record(&record) || !scope.owns(&record, channel, node) {
                return None;
            }
            let execution = uuid::Uuid::parse_str(&record.execution_nonce).ok()?;
            let open = unfinished(scope.root, channel)
                .inspect_err(|error| {
                    tracing::warn!(channel, ?error, "agy screen custody unavailable")
                })
                .ok()?;
            let mut matching = open
                .into_iter()
                .filter(|turn| !turn.sealed && turn.execution == execution);
            let turn = matching.next()?;
            if matching.next().is_some()
                || active.is_some_and(|nonce| nonce != turn.lease.key.nonce.to_string())
            {
                return None;
            }
            Some(ScreenRecovery {
                record: *record,
                turn,
                selector,
                raw,
            })
        })
        .collect())
}

pub(super) async fn recover_screen(
    scope: &RecoveryScope<'_>,
    (screen, host): (&ScreenRecovery, &Screen),
    (gate, epoch): (&OwnershipGate, u64),
    cancel: Option<&Arc<CancelToken>>,
    port: &impl LatePort,
    delivery: &impl DeliveryLease,
    projection: &impl Projection,
) -> Result<bool, StoreError> {
    use crate::services::agy_acp::{session_files::Folder, steering};
    use adk_engine::services::session_selector_validity::agy_profile;

    let (root, pool) = (scope.root, scope.pool);
    let (lease, execution) = (screen.turn.lease, screen.turn.execution);
    let key = lease.key;
    let channel = key.destination.get();
    let states = survey(root, channel)?;
    let live = states
        .iter()
        .find(|state| state.lease() == lease && !state.sealed() && !state.is_terminal())
        .and_then(|state| state.live.as_ref())
        .filter(|live| live.execution_nonce == execution);
    let Some(live) = live else { return Ok(false) };
    let open = LiveReplay::open_recorded(root, gate, epoch, lease, execution, live.origin.as_ref());
    let Some(mut activity) = try_custody(open, "screen activity held")? else {
        return Ok(false);
    };
    if activity.sealed() {
        return Ok(false);
    }
    let failed_read = |error: sqlx::Error| StoreError::Rejected(error.to_string());
    let source = live.transcript.as_ref();
    let start = source
        .filter(|s| !s.user_text.trim().is_empty())
        .and_then(|s| {
            Some((
                s.user_text.as_str(),
                replay::transcript_start(s)?.timestamp(),
            ))
        });
    let id = screen
        .selector
        .as_deref()
        .filter(|id| crate::services::agy_acp::dialect::Dialect::Agy.is_session_id(id));
    let folder = match id {
        Some(id) => crate::db::dispatched_sessions::conversation_folder_pg(pool, id)
            .await
            .map_err(failed_read)?,
        None => None,
    };
    let place = folder
        .as_deref()
        .and_then(Folder::named)
        .filter(|folder| *folder == Folder::Shared)
        .and_then(|folder| Some(agy_profile()?.join(folder.name())));
    let record = &screen.record;
    let translations = Translations::of((key, execution));
    let mut translations = translations.lock().await;
    let prompt = if let (Some(folder), Some(id), Some((user, start))) = (place, id, start) {
        let Some(location) = record.location.as_ref() else {
            return Ok(false);
        };
        let mut header = Header::new(channel, execution, location.endpoint_config_key.clone());
        header.owner_node = Some(record.owner.owner_node.clone());
        let inputs = steering::screen_inputs(pool, key, execution)
            .await
            .map_err(failed_read)?;
        let notices = activity.screen_notices();
        let (steps, observed) = tokio::sync::mpsc::unbounded_channel();
        let mut resumed = ResumedTurn {
            screen: Some(ResumedScreen {
                pool,
                screen,
                cards: &live.cards,
            }),
            root,
            channel,
            changes: activity.changes(),
            translations: &mut translations,
            steps,
        };
        let (recovered, delivered) = tokio::join!(
            async move {
                host.recover(
                    (&header, key),
                    (&folder, id, user, start),
                    inputs,
                    notices,
                    ((gate, epoch), cancel),
                    &mut resumed,
                )
                .await
            },
            deliver_resumed(&mut activity, observed, port, delivery),
        );
        delivered.map_err(failed("resumed screen activity held"))?;
        recovered.map_err(StoreError::Rejected)?
    } else {
        None
    };
    let plan = if let Some(prompt) = prompt {
        seal_resumed(
            root,
            &prompt,
            source,
            &mut activity,
            &mut translations,
            projection,
        )
        .await?
    } else if host.at_rest().await {
        activity
            .seal_interrupted(INTERRUPTED)
            .map_err(failed("interrupted screen held"))?
    } else {
        return Ok(false);
    };
    drop(translations);
    if plan.done_body().is_none() {
        drop(Translations::take((key, execution)));
    }
    finish_live_recorded(activity, &plan, port, delivery, projection).await
}

enum ResumedStep {
    Cards(Vec<VisibleCard>),
    Translated(ThoughtPiece),
}

struct ResumedScreen<'a> {
    pool: &'a sqlx::PgPool,
    screen: &'a ScreenRecovery,
    cards: &'a [crate::services::tui_o::store::agy_delivery::Card],
}

struct ResumedTurn<'a> {
    screen: Option<ResumedScreen<'a>>,
    root: &'a Path,
    channel: u64,
    changes: CardChanges,
    translations: &'a mut Translations,
    steps: tokio::sync::mpsc::UnboundedSender<ResumedStep>,
}

impl ResumedTurn<'_> {
    fn hand_over(&self, step: ResumedStep) -> Result<(), String> {
        self.steps
            .send(step)
            .map_err(|_| "agy resumed delivery stopped".into())
    }
}

impl RecordedObserver for ResumedTurn<'_> {
    #[cfg(unix)]
    fn screen_permission(&self) -> Option<String> {
        use crate::services::discord::turn_presence::activity::choice_window::trust_window_text;
        let record = &self.screen.as_ref()?.screen.record;
        Some(trust_window_text(&record.owner, record.location.as_ref()))
    }

    async fn heartbeat(&mut self) -> Result<(), String> {
        if let Some(resumed) = &self.screen {
            let screen = resumed.screen;
            let nonce = screen.turn.lease.key.nonce.to_string();
            let beat =
                screen
                    .record
                    .heartbeat_turn_pg(resumed.pool, screen.selector.as_deref(), &nonce);
            if !beat.await.map_err(|error| error.to_string())? {
                return Err("agy screen recovery owner changed".into());
            }
        }
        Ok(())
    }

    async fn discard(&mut self, _: &str) -> Result<(), String> {
        Err("agy resumed turn keeps its recorded selector".into())
    }

    async fn bind(&mut self, _: &str) -> Result<(), String> {
        Err("agy resumed turn keeps its recorded selector".into())
    }

    async fn background_ready(&mut self) {
        self.translations.ready().await;
    }

    async fn flush_background(&mut self) -> Result<(), String> {
        while let Some(thought) = self.translations.next_ready() {
            self.hand_over(ResumedStep::Translated(thought))?;
        }
        Ok(())
    }

    async fn observed(&mut self, prompt: &RecordedPrompt) -> Result<(), String> {
        if let Some(resumed) = &mut self.screen {
            self.changes
                .verify_screen(self.root, self.channel, prompt, resumed.cards)?;
            resumed.cards = &[];
            if prompt.terminal.is_some() {
                return Ok(());
            }
        }
        let (cards, thoughts) = resumed_cards(self.root, self.channel, prompt, &mut self.changes);
        if cards.is_empty() {
            return Ok(());
        }
        self.translations.start(thoughts);
        self.hand_over(ResumedStep::Cards(cards))
    }
}

pub(super) fn resumed_cards(
    root: &Path,
    channel: u64,
    prompt: &RecordedPrompt,
    changes: &mut CardChanges,
) -> (Vec<VisibleCard>, Vec<ThoughtPiece>) {
    let terminal = prompt.terminal.as_ref();
    let mut cards = visible_cards(root, channel, &prompt.output, terminal, changes);
    let mut thoughts = Vec::new();
    cards.retain_mut(|card| {
        let changed = changes.retain(card);
        if changed && card.thought && card.show {
            let activity = &card.activity;
            thoughts.push((activity.ordinal, activity.piece, activity.payload.clone()));
        }
        changed || terminal.is_some()
    });
    (cards, thoughts)
}

async fn deliver_resumed(
    live: &mut LiveReplay<'_>,
    mut steps: tokio::sync::mpsc::UnboundedReceiver<ResumedStep>,
    port: &impl LiveTransport,
    delivery: &impl DeliveryLease,
) -> Result<(), Error> {
    while let Some(first) = steps.recv().await {
        let mut next = Some(first);
        while let Some(step) = next {
            match step {
                ResumedStep::Cards(cards) => {
                    live.record(cards)?;
                }
                ResumedStep::Translated((ordinal, piece, text)) => {
                    live.apply_translation(ordinal, piece, text)?;
                }
            }
            next = steps.try_recv().ok();
        }
        match live.drain_all(port, delivery).await {
            Err(Error::Authority) => return Err(Error::Authority),
            Ok(Progress::Complete) => {}
            result => tracing::warn!(?result, "agy resumed activity remains in custody"),
        }
    }
    Ok(())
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
    pub(super) empty_reservation: bool,
}

pub fn unfinished(root: &Path, channel: u64) -> Result<Vec<Unfinished>, StoreError> {
    let mut turns = unfinished_all(root, channel)?;
    turns.retain(|turn| !turn.lease.key.is_autonomous(turn.execution));
    Ok(turns)
}

pub fn unfinished_all(root: &Path, channel: u64) -> Result<Vec<Unfinished>, StoreError> {
    Ok(survey(root, channel)?
        .into_iter()
        .filter(|state| !state.is_terminal())
        .filter_map(|state| {
            Some(Unfinished {
                lease: state.lease(),
                execution: state.live.as_ref()?.execution_nonce,
                sealed: state.sealed(),
                empty_reservation: state.empty_reservation().is_some(),
            })
        })
        .collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettledInput {
    Reported,
    Cleared,
}

pub fn settled_input(
    root: &Path,
    channel: u64,
    id: std::num::NonZeroU64,
) -> Result<Option<SettledInput>, StoreError> {
    Ok(survey(root, channel)?
        .iter()
        .find(|state| state.lease().key.id == id && state.is_terminal() && !state.unsent_failure())
        .map(|state| {
            if state.cleared() {
                SettledInput::Cleared
            } else {
                SettledInput::Reported
            }
        }))
}

pub fn has_clear_work(root: &Path, channel: u64) -> Result<bool, StoreError> {
    Ok(survey(root, channel)?
        .iter()
        .any(|state| state.live.is_some() && (!state.is_terminal() || state.cleared())))
}

pub(super) fn cleared_turns(
    root: &Path,
    channel: u64,
) -> Result<Vec<(TurnLease, Uuid)>, StoreError> {
    Ok(survey(root, channel)?
        .into_iter()
        .filter(|state| state.cleared())
        .filter_map(|state| Some((state.lease(), state.live.as_ref()?.execution_nonce)))
        .collect())
}

pub(super) fn close_turn(
    root: &Path,
    gate: &OwnershipGate,
    epoch: u64,
    turn: Unfinished,
    only_unsealed: bool,
) -> Result<bool, StoreError> {
    gate.admit(|current| {
        (current == epoch).then(|| {
            let closed = Journal::close_cleared(root, turn.lease, turn.execution, only_unsealed)?;
            if closed {
                drop(Translations::take((turn.lease.key, turn.execution)));
                crate::services::tui_o::alarm::AlarmRouter::for_process(None, None)
                    .clear_agy_post(turn.lease.key, None);
            }
            Ok(closed)
        })
    })
    .flatten()
    .ok_or_else(|| StoreError::Rejected("agy clear authority changed".into()))?
}

pub(super) struct LockRetry {
    release: tokio::sync::watch::Receiver<()>,
    deadline: tokio::time::Instant,
}

impl LockRetry {
    pub(super) fn new(deadline: tokio::time::Instant) -> Self {
        Self {
            release: crate::services::tui_o::store::agy_delivery::journal_release(),
            deadline,
        }
    }

    pub(super) async fn wait(&mut self) -> bool {
        if tokio::time::Instant::now() >= self.deadline {
            return false;
        }
        let _ = tokio::time::timeout_at(self.deadline, self.release.changed()).await;
        true
    }
}

pub async fn wait_for_channel_writers(
    root: PathBuf,
    channel: u64,
    deadline: tokio::time::Instant,
) -> Result<(), StoreError> {
    let mut retry = LockRetry::new(deadline);
    loop {
        let root = root.clone();
        let busy = tokio::task::spawn_blocking(move || {
            for state in survey(&root, channel)? {
                if state.live.is_some()
                    && crate::services::tui_o::store::agy_delivery::writer_busy(
                        &root,
                        state.lease().key,
                    )?
                {
                    return Ok::<_, StoreError>(true);
                }
            }
            Ok(false)
        })
        .await
        .map_err(|error| StoreError::Rejected(error.to_string()))??;
        if !busy {
            return Ok(());
        }
        if !retry.wait().await {
            return Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into());
        }
    }
}

pub async fn close_for_clear(
    root: &Path,
    gate: &OwnershipGate,
    epoch: u64,
    channel: u64,
    expected_exec: Uuid,
) -> Result<(), StoreError> {
    for turn in unfinished_all(root, channel)?
        .into_iter()
        .filter(|turn| turn.execution == expected_exec)
    {
        close_turn(root, gate, epoch, turn, false)?;
    }
    Ok(())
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
    let Some(live) = states
        .iter()
        .find(|state| state.lease() == lease)
        .and_then(|state| state.empty_reservation())
        .filter(|live| live.execution_nonce == execution)
    else {
        return Ok(());
    };
    LiveReplay::open_recorded(root, gate, epoch, lease, execution, live.origin.as_ref())
        .and_then(|mut activity| activity.seal_unsent(FailureCause::Other))
        .map_err(failed("unbound seal held"))?;
    drop(Translations::take((lease.key, execution)));
    Ok(())
}

const INTERRUPTED: &str = "화면 agy의 답을 끝까지 옮기지 못했어요. 답은 터미널 화면에 남아 있어요.";

pub(super) fn seal_interrupted(
    root: &Path,
    gate: &OwnershipGate,
    epoch: u64,
    turn: &Unfinished,
) -> Result<bool, StoreError> {
    let states = survey(root, turn.lease.key.destination.get())?;
    let state = states.iter().find(|state| state.lease() == turn.lease);
    let live = state.and_then(|state| state.live.as_ref());
    let origin = live.and_then(|live| live.origin.as_ref());
    LiveReplay::open_recorded(root, gate, epoch, turn.lease, turn.execution, origin)
        .and_then(|mut activity| activity.seal_interrupted(INTERRUPTED))
        .map_err(failed("interrupted seal held"))?;
    Ok(true)
}

pub(super) fn sealed_plans(root: &Path, channel: u64) -> Result<Vec<Plan>, StoreError> {
    survey(root, channel)?
        .into_iter()
        .filter(|state| state.live.is_some() && state.sealed() && (!state.is_terminal()))
        .map(|state| Plan::restore(&state))
        .collect()
}

pub async fn finish_recorded(
    root: &Path,
    gate: &OwnershipGate,
    epoch: u64,
    plan: &Plan,
    port: &impl LatePort,
    delivery: &impl DeliveryLease,
    projection: &impl Projection,
) -> Result<bool, StoreError> {
    let open = Replay::recover_recorded(root, gate, epoch, plan);
    let Some(replay) = try_custody(open, "replay custody held")? else {
        return Ok(false);
    };
    finish_replay(replay, port, delivery, projection).await
}

pub async fn finish_live_recorded(
    live: LiveReplay<'_>,
    plan: &Plan,
    port: &impl LatePort,
    delivery: &impl DeliveryLease,
    projection: &impl Projection,
) -> Result<bool, StoreError> {
    finish_replay(live.into_replay(plan)?, port, delivery, projection).await
}

async fn finish_replay(
    replay: Replay<'_>,
    port: &impl LatePort,
    delivery: &impl DeliveryLease,
    projection: &impl Projection,
) -> Result<bool, StoreError> {
    let plan = replay.plan;
    projection.recorded_prompt_ended(replay.lease);
    let (progress, mut replay) = LiveReplay::drain_sealed(replay, port, delivery)
        .await
        .map_err(failed("activity drain held"))?;
    if progress != Progress::Complete {
        return Ok(false);
    }
    let channel = plan.key.destination.get();
    for _ in 0..plan.body.len().saturating_mul(2).saturating_add(8) {
        match replay.advance(port, delivery, projection).await {
            Ok(Progress::More) => continue,
            Ok(Progress::Complete) => {
                finish_translations(&replay, port);
                replay::clear_post_alarm(port, plan.key, None);
                return Ok(true);
            }
            Ok(Progress::UnconfirmedPost(incident)) => {
                tracing::warn!(channel, ?incident, "agy terminal POST held");
            }
            Ok(Progress::Held(reason)) => {
                tracing::warn!(channel, %reason, "agy terminal delivery held");
            }
            Err(error) => return Err(failed("replay failed")(error)),
        }
        return Ok(false);
    }
    Ok(false)
}
