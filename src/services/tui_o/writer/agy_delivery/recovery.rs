use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use uuid::Uuid;

use super::live::{CardChanges, VisibleCard, visible_cards};
use super::translate::{ThoughtPiece, Translations};
use super::{
    Effect, Error, LiveReplay, LiveTransport, Plan, Progress, Projection, Replay, TurnLease,
};
use crate::services::agy_acp::relay::{
    Header,
    launch::{RecordedObserver, recover_prompt},
    output::RecordedPrompt,
};
use crate::services::provider::CancelToken;
use crate::services::session_host::HostRecovery;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::store::StoreError;
use crate::services::tui_o::store::agy_delivery::{Journal, Stage, TurnKey, survey};
use crate::services::tui_o::writer::DeliveryLease;

static CUSTODY_SCANNED: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);

type OpenTurn = (TurnKey, Uuid);
type TurnTranslations = Arc<tokio::sync::Mutex<Translations>>;

static TRANSLATIONS: Mutex<Vec<(OpenTurn, TurnTranslations)>> = Mutex::new(Vec::new());

pub(super) fn translations_of(turn: OpenTurn) -> TurnTranslations {
    let mut turns = TRANSLATIONS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, translations)) = turns.iter().find(|(open, _)| *open == turn) {
        return translations.clone();
    }
    let translations = TurnTranslations::new(Translations::new().into());
    turns.push((turn, translations.clone()));
    translations
}

fn end_translations(turn: OpenTurn) {
    TRANSLATIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|(open, _)| *open != turn);
}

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

type CachedTimers = (Uuid, u64, Vec<TurnKey>);

pub(crate) fn pending_timer(
    root: &Path,
    dir: &Path,
    header: &Header,
) -> Result<Option<TurnLease>, String> {
    use crate::services::agy_acp::relay::{Prefix, output::timer_segments};
    use std::collections::HashMap;
    static CACHE: LazyLock<Mutex<HashMap<u64, CachedTimers>>> = LazyLock::new(Default::default);
    let end = Prefix::open(dir, header)
        .and_then(|mut p| p.durable_end())
        .map_err(|e| e.to_string())?;
    let cache = || CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let cached = cache()
        .get(&header.destination)
        .filter(|(log, size, _)| (*log, *size) == (header.log_id, end))
        .cloned();
    let keys = match cached {
        Some((_, _, keys)) => keys,
        None => {
            let keys = timer_segments(dir, header).map_err(|e| e.to_string())?;
            cache().insert(header.destination, (header.log_id, end, keys.clone()));
            keys
        }
    };
    if keys.is_empty() {
        return Ok(None);
    }
    let states = survey(root, header.destination).map_err(|e| format!("{e:?}"))?;
    Ok(keys
        .into_iter()
        .find(|key| {
            !states.iter().any(|state| {
                state.is_terminal()
                    && (state.lease().key == *key
                        || state.cleared() && state.lease().key.nonce == key.nonce)
            })
        })
        .map(|key| TurnLease {
            key,
            revision: std::num::NonZeroU64::MIN,
        }))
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
    for state in states {
        if !state.is_terminal()
            || (state.ended == Some(Stage::Complete) && state.restore_plan().is_err())
        {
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
            settled &= state.is_terminal();
            continue;
        };
        if state.is_terminal() {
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
            let translations = translations_of((key, execution));
            let mut translations = translations.lock().await;
            if same_turn
                && host == Some(HostRecovery::SameExecution)
                && let Some(open) = prompt.as_ref().filter(|prompt| prompt.terminal.is_none())
            {
                let relay = (dir, header, key);
                let (steps, observed) = tokio::sync::mpsc::unbounded_channel();
                let mut resumed = ResumedTurn {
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
                delivered.map_err(|error| {
                    StoreError::Rejected(format!("agy resumed activity held: {error:?}"))
                })?;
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
                activity
                    .capture(root, &prompt.output, prompt.terminal.as_ref())
                    .map_err(|error| {
                        StoreError::Rejected(format!("agy activity capture held: {error:?}"))
                    })?;
                activity
                    .apply_translations(&mut translations)
                    .map_err(|error| {
                        StoreError::Rejected(format!("agy thinking edit held: {error:?}"))
                    })?;
                if prompt.terminal.is_some() {
                    let members = projection
                        .steering_members(key, execution)
                        .await
                        .map_err(StoreError::Rejected)?;
                    plan = Some(
                        activity
                            .seal(&prompt, None, &members, None)
                            .map_err(|error| {
                                StoreError::Rejected(format!("agy source seal held: {error:?}"))
                            })?,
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
                    plan = Some(activity.seal_unsent().map_err(|error| {
                        StoreError::Rejected(format!("agy unsent seal held: {error:?}"))
                    })?);
                }
                drop(vacant);
            }
            if plan.is_some() {
                end_translations((key, execution));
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

enum ResumedStep {
    Cards(Vec<VisibleCard>),
    Translated(ThoughtPiece),
}

struct ResumedTurn<'a> {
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
        let terminal = prompt.terminal.as_ref();
        let mut cards = visible_cards(self.root, self.channel, &prompt.output, terminal);
        cards.retain_mut(|card| self.changes.retain(card));
        if cards.is_empty() {
            return Ok(());
        }
        let thoughts = cards
            .iter()
            .filter(|card| card.thought && card.show)
            .map(|card| &card.activity)
            .map(|card| (card.ordinal, card.piece, card.payload.clone()))
            .collect();
        self.translations.start(thoughts);
        self.hand_over(ResumedStep::Cards(cards))
    }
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
                end_translations((turn.lease.key, turn.execution));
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
    pub(super) fn new() -> Self {
        Self {
            release: crate::services::tui_o::store::agy_delivery::journal_release(),
            deadline: tokio::time::Instant::now() + std::time::Duration::from_millis(200),
        }
    }

    pub(super) async fn wait(&mut self, error: &StoreError) -> bool {
        if !matches!(error, StoreError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock)
            || tokio::time::Instant::now() >= self.deadline
        {
            return false;
        }
        let _ = tokio::time::timeout_at(self.deadline, self.release.changed()).await;
        true
    }
}

pub async fn close_for_clear(
    root: &Path,
    gate: &OwnershipGate,
    epoch: u64,
    channel: u64,
    expected_exec: Uuid,
) -> Result<(), StoreError> {
    for turn in unfinished(root, channel)?
        .into_iter()
        .filter(|turn| turn.execution == expected_exec)
    {
        let mut retry = LockRetry::new();
        while let Err(error) = close_turn(root, gate, epoch, turn, false) {
            if !retry.wait(&error).await {
                return Err(error);
            }
        }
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
        .and_then(|mut activity| activity.seal_unsent())
        .map_err(|error| StoreError::Rejected(format!("agy unbound seal held: {error:?}")))?;
    end_translations((lease.key, execution));
    Ok(())
}

pub(super) fn sealed_plans(root: &Path, channel: u64) -> Result<Vec<Plan>, StoreError> {
    survey(root, channel)?
        .into_iter()
        .filter(|state| state.live.is_some() && state.sealed() && (!state.is_terminal()))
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
        projection.recorded_prompt_ended(lease);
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
    projection.recorded_prompt_ended(replay.lease);
    let (progress, mut replay) = LiveReplay::drain_sealed(replay, port, delivery)
        .await
        .map_err(|error| StoreError::Rejected(format!("agy activity drain held: {error:?}")))?;
    if progress != Progress::Complete {
        return Ok(false);
    }
    for _ in 0..plan.body.len().saturating_mul(2).saturating_add(8) {
        match replay.advance(port, delivery, projection).await {
            Ok(Progress::More) => {}
            Ok(Progress::Complete) => {
                super::clear_post_alarm(port, plan.key, None);
                return Ok(true);
            }
            Ok(Progress::UnconfirmedPost(incident)) => {
                tracing::warn!(
                    channel = plan.key.destination.get(),
                    ?incident,
                    "agy terminal POST held"
                );
                return Ok(false);
            }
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
