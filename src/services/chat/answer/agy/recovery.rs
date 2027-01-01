use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedState};
use crate::domain::provider::ProviderKind;
use uuid::Uuid;

use super::live::{
    CardChanges, LatePort, LiveReplay, LiveTransport, VisibleCard, finish_translations,
    visible_cards,
};
use super::plan::Plan;
use super::replay::{self, Error, Progress, Projection, Replay, TurnLease};
use super::translate::{ThoughtPiece, Translations};
use crate::services::agy_acp::dialect::Dialect;
use crate::services::agy_acp::relay::{
    Header,
    launch::{RecordedObserver, Screen, recover_prompt},
    output::RecordedPrompt,
};
use crate::services::provider::CancelToken;
use crate::services::session_host::HostRecovery;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::store::StoreError;
use crate::services::tui_o::store::agy_delivery::{Card, Journal, TurnKey, survey, survey_for};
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

#[cfg(any(test, feature = "test-support"))]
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
    let Some(epoch) = gate.current().epoch() else {
        return Ok(false);
    };
    let (dir, header, host, cancel) = relay;
    let source = Recovery::Relay(dir, header, RelayAccess::Host(host), false);
    let at = (root, channel);
    let authority = (gate, epoch);
    let turn = (cancel, false);
    recover(at, source, authority, turn, port, delivery, projection).await
}

#[derive(Clone, Copy)]
pub(super) enum RelayAccess {
    Journal,
    Host(Option<HostRecovery>),
}

#[derive(Clone, Copy)]
pub(super) enum Recovery<'a> {
    Relay(&'a Path, &'a Header, RelayAccess, bool),
    Screen(ScreenRecovery<'a>),
}

pub(super) async fn recover(
    (root, channel): (&Path, u64),
    source: Recovery<'_>,
    (gate, epoch): (&OwnershipGate, u64),
    (cancel, waiting): (Option<&Arc<CancelToken>>, bool),
    port: &impl LatePort,
    delivery: &impl DeliveryLease,
    projection: &impl Projection,
) -> Result<bool, StoreError> {
    let execution = match source {
        Recovery::Relay(_, header, ..) => {
            if header.destination != channel
                || !idle_scan_complete(root)
                || gate.current().epoch() != Some(epoch)
            {
                return Ok(false);
            }
            header.execution_nonce
        }
        Recovery::Screen(screen) => screen.turn.execution,
    };
    let mut settled = true;
    let states = match port.channel_store() {
        Some((_, provider)) => survey_for(root, channel, provider)?,
        None => survey(root, channel)?
            .into_iter()
            .filter(|state| {
                state
                    .live
                    .as_ref()
                    .is_some_and(|live| live.execution_nonce == execution)
            })
            .collect(),
    };
    for state in states {
        if state.autonomous() || state.is_terminal() {
            continue;
        }
        if let Recovery::Screen(screen) = source
            && (state.lease() != screen.turn.lease || state.sealed())
        {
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
            let (mut prompt, unsent, attached) = match source {
                Recovery::Relay(dir, header, access, _) => {
                    let check_exit = matches!(
                        access,
                        RelayAccess::Journal | RelayAccess::Host(Some(HostRecovery::Gone))
                    );
                    let (prompt, unsent) = snapshot(dir, header, key, check_exit).await?;
                    let same = cancel.is_none_or(|token| {
                        token
                            .turn_nonce()
                            .and_then(|nonce| Uuid::parse_str(nonce).ok())
                            == Some(key.nonce)
                    });
                    let attached = (same
                        && matches!(
                            access,
                            RelayAccess::Journal
                                | RelayAccess::Host(Some(HostRecovery::SameExecution))
                        ))
                    .then_some((dir, header));
                    (prompt, unsent, attached)
                }
                Recovery::Screen(_) if activity.sealed() => return Ok(false),
                Recovery::Screen(_) => (None, false, None),
            };
            let translations = Translations::of((key, execution));
            let mut translations = translations.lock().await;
            let open = prompt.as_ref().filter(|prompt| prompt.terminal.is_none());
            let follow = attached.zip(open);
            let screen = match source {
                Recovery::Screen(screen) => Some(screen),
                _ => None,
            };
            if follow.is_some() || screen.is_some() {
                let (steps, observed) = tokio::sync::mpsc::unbounded_channel();
                let mut resumed = ResumedTurn {
                    pool: screen.map(|s| s.pool).or_else(|| projection.usage_pool()),
                    typing_bot: live
                        .transcript
                        .as_ref()
                        .and_then(|s| s.typing_bot.as_deref()),
                    follow: matches!(source, Recovery::Relay(.., true)),
                    inputs: &live.inputs,
                    screen: screen.map(|screen| (screen, live.cards.as_slice())),
                    root,
                    channel,
                    changes: activity.changes(),
                    translations: &mut translations,
                    steps,
                };
                let authority = (gate, epoch);
                let notices = screen.map(|screen| (screen, activity.screen_notices()));
                let read = async move {
                    if let Some((screen, notices)) = notices {
                        let transcript = live.transcript.as_ref();
                        screen
                            .read(transcript, notices, authority, cancel, &mut resumed)
                            .await
                    } else if let Some(((dir, header), open)) = follow {
                        let relay = (dir, header, key);
                        recover_prompt(relay, open, cancel, authority, &mut resumed).await
                    } else {
                        Ok(None)
                    }
                };
                let (recovered, delivered) = tokio::join!(
                    read,
                    deliver_resumed(&mut activity, observed, port, delivery)
                );
                delivered.map_err(failed("resumed activity held"))?;
                prompt = match (recovered, attached) {
                    (Ok(Some(terminal)), _) => Some(terminal),
                    (result, Some((dir, header))) => {
                        if let Err(error) = result {
                            tracing::warn!(channel, %error, "agy live recovery controller held");
                        }
                        let check_exit =
                            matches!(source, Recovery::Relay(.., RelayAccess::Journal, _));
                        snapshot(dir, header, key, check_exit).await?.0
                    }
                    (result, None) => result.map_err(StoreError::Rejected)?,
                };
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
                    if let Some((dir, header)) = attached {
                        prompt.recover_display(dir, header, (gate, epoch));
                    }
                    plan = Some(
                        seal_resumed(
                            port,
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
            } else if let Recovery::Screen(screen) = source {
                if !screen.host.at_rest().await {
                    return Ok(false);
                }
                plan = Some(
                    activity
                        .seal_interrupted(INTERRUPTED)
                        .map_err(failed("interrupted screen held"))?,
                );
            } else {
                let vacant = if let Some((dir, header)) = attached
                    && !unsent
                    && state.last_seq == 0
                    && activity.cards().is_empty()
                {
                    RecordedPrompt::hold_if_unadmitted(dir, header, key).await?
                } else {
                    None
                };
                if unsent || vacant.is_some() {
                    plan = Some(
                        activity
                            .seal_recovered(waiting)
                            .map_err(failed("unsent seal held"))?,
                    );
                }
                drop(vacant);
            }
            if plan.as_ref().is_some_and(|plan| plan.done_body().is_none()) {
                drop(Translations::take((key, execution)));
            }
        }
        let done = if let Some(plan) = plan {
            finish_live_recorded(activity, &plan, port, delivery, projection).await?
        } else {
            activity
                .drain_all(port, delivery)
                .await
                .map_err(failed("activity drain held"))?;
            false
        };
        if matches!(source, Recovery::Screen(_)) {
            return Ok(done);
        }
        settled &= done;
    }
    Ok(settled && matches!(source, Recovery::Relay(..)))
}

async fn seal_resumed(
    port: &impl LiveTransport,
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
    let quota = if times.is_some() {
        recorded_quota(prompt, source, projection).await
    } else {
        None
    };
    let steering = projection.steering(prompt).await;
    let steering = steering.map_err(StoreError::Rejected)?;
    activity
        .seal_answer(prompt, times, steering, quota, port)
        .await
        .map_err(failed("source seal held"))
}

pub(super) async fn recorded_quota(
    prompt: &RecordedPrompt,
    source: Option<&super::TranscriptSource>,
    projection: &impl Projection,
) -> Option<crate::services::turn_summary_line::quota::Quota> {
    let channel = prompt.ownership().0.destination.get();
    let dialect = prompt.output.dialect;
    let default_profile = source.is_some_and(|source| source.default_usage_profile);
    let profile = source.and_then(|source| {
        use adk_runtime::services::provider_auth_profile::DEFAULT_PROFILE_ID;
        source
            .usage_profile_id
            .as_deref()
            .or_else(|| default_profile.then_some(DEFAULT_PROFILE_ID))
    });
    if let Some(pool) = projection.usage_pool()
        && match dialect {
            Dialect::Agy => default_profile,
            Dialect::Claude => true,
            Dialect::Codex => profile.is_some(),
        }
        && crate::services::chat::runtime_store::usage_footer::enabled(Some(pool), channel).await
    {
        use crate::services::turn_summary_line::quota;

        match dialect.streams() {
            true => {
                prompt
                    .output
                    .stream_quota((dialect.id(), profile), channel, chrono::Utc::now())
            }
            false => {
                let model = prompt.output.model.as_ref().map(|model| model.id.as_str());
                quota::antigravity::for_recorded_prompt(pool, model).await
            }
        }
    } else {
        None
    }
}

pub struct RecoveryScope<'a> {
    pub root: &'a Path,
    pub pool: &'a sqlx::PgPool,
    pub provider: &'a ProviderKind,
    pub token_hash: &'a str,
}

impl RecoveryScope<'_> {
    pub(in crate::services::chat) async fn settle_interrupted_turns<F: Future<Output = bool>>(
        &self,
        running: impl Fn(crate::domain::ids::ChannelId) -> F,
    ) -> Result<(), sqlx::Error> {
        use crate::db::dispatched_sessions::{
            hosted_execution::HostedRecord, recorded_turn::BootTurn,
        };
        let Some(node) = crate::config::session_hosts::local_node() else {
            return Ok(());
        };
        if !idle_scan_complete(self.root) {
            return Ok(());
        }
        let rows = BootTurn::local_pg(self.pool, &node, self.provider, self.token_hash).await?;
        for row in rows {
            let Ok(channel) = row.channel_id.parse::<std::num::NonZeroU64>() else {
                continue;
            };
            match HostedRecord::decode(row.hosted_execution.as_ref()) {
                HostedRecord::Legacy => {}
                HostedRecord::Known(record)
                    if record.external().is_none()
                        && self.owns(&record, channel.get(), Some(&node)) => {}
                _ => continue,
            }
            if running(channel.into()).await {
                continue;
            }
            let root = self.root.to_owned();
            let turns = tokio::task::spawn_blocking(move || unfinished_all(&root, channel.get()));
            if matches!(turns.await, Ok(Ok(open)) if open.is_empty()) {
                row.settle_pg(self.pool).await?;
            }
        }
        Ok(())
    }

    pub(super) fn owns(&self, record: &HostedExecution, channel: u64, node: Option<&str>) -> bool {
        let owner = &record.owner;
        owner.provider == self.provider.as_str()
            && owner.channel_id == channel.to_string()
            && owner.discord_token_hash == self.token_hash
            && Some(owner.owner_node.as_str()) == node
            && Path::new(&owner.runtime_root) == self.root
    }
}

pub(super) fn screen_record(record: &HostedExecution) -> bool {
    record.owner.provider == ProviderKind::Antigravity.as_str()
        && record.state == HostedState::Bound
        && !record.is_recorded()
        && record.external().is_none()
        && !record.direct
}

pub(super) fn screen_turn(
    root: &Path,
    record: &HostedExecution,
    channel: u64,
    active: Option<String>,
) -> Option<Unfinished> {
    if !screen_record(record) {
        return None;
    }
    let execution = Uuid::parse_str(&record.execution_nonce).ok()?;
    let open = unfinished(root, channel)
        .inspect_err(|error| tracing::warn!(channel, ?error, "agy screen custody unavailable"))
        .ok()?;
    let mut matching = open
        .into_iter()
        .filter(|turn| !turn.sealed && turn.execution == execution);
    let turn = matching.next()?;
    (matching.next().is_none()
        && active.is_none_or(|nonce| nonce == turn.lease.key.nonce.to_string()))
    .then_some(turn)
}

#[derive(Clone, Copy)]
pub(super) struct ScreenRecovery<'a> {
    pub pool: &'a sqlx::PgPool,
    pub record: &'a HostedExecution,
    pub turn: Unfinished,
    pub selector: Option<&'a str>,
    pub host: &'a Screen,
}

impl ScreenRecovery<'_> {
    async fn read(
        self,
        source: Option<&super::TranscriptSource>,
        notices: Vec<(usize, usize, String)>,
        authority: (&OwnershipGate, u64),
        cancel: Option<&Arc<CancelToken>>,
        observer: &mut impl RecordedObserver,
    ) -> Result<Option<RecordedPrompt>, String> {
        use crate::services::agy_acp::{session_files::Folder, steering};
        use adk_engine::services::session_selector_validity::agy_profile;

        let (pool, record, turn) = (self.pool, self.record, self.turn);
        let (key, execution) = (turn.lease.key, turn.execution);
        let failed_read = |error: sqlx::Error| error.to_string();
        let start = source.and_then(replay::transcript_start);
        let user = source
            .map(|s| s.user_text.as_str())
            .filter(|s| !s.trim().is_empty());
        let id = self.selector.filter(|id| Dialect::Agy.is_session_id(id));
        let (Some(id), Some(user), Some(start)) = (id, user, start) else {
            return Ok(None);
        };
        let folder = crate::db::dispatched_sessions::conversation_folder_pg(pool, id)
            .await
            .map_err(failed_read)?;
        let Some(profile) =
            agy_profile().filter(|_| folder.as_deref() == Some(Folder::Shared.name()))
        else {
            return Ok(None);
        };
        let folder = profile.join(Folder::Shared.name());
        let location = record
            .location
            .as_ref()
            .ok_or("agy screen location missing")?;
        let mut header = Header::new(
            key.destination.get(),
            execution,
            location.endpoint_config_key.clone(),
        );
        header.owner_node = Some(record.owner.owner_node.clone());
        let inputs = steering::screen_inputs(pool, key, execution)
            .await
            .map_err(failed_read)?;
        self.host
            .recover(
                (&header, key),
                (&folder, id, user, start.timestamp()),
                inputs,
                notices,
                (authority, cancel),
                observer,
            )
            .await
    }
}

enum ResumedStep {
    Cards(Vec<VisibleCard>),
    Translated(ThoughtPiece),
}

struct ResumedTurn<'a> {
    pool: Option<&'a sqlx::PgPool>,
    typing_bot: Option<&'a str>,
    follow: bool,
    inputs: &'a [String],
    screen: Option<(ScreenRecovery<'a>, &'a [Card])>,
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
    fn follow_until_terminal(&self) -> bool {
        self.follow
    }

    #[cfg(unix)]
    fn screen_permission(&self) -> Option<String> {
        use crate::services::chat::watch::activity::choice_window::trust_window_text;
        let (screen, _) = self.screen?;
        trust_window_text(screen.record)
    }

    async fn heartbeat(&mut self) -> Result<(), String> {
        if let Some((screen, _)) = self.screen {
            let nonce = screen.turn.lease.key.nonce.to_string();
            let beat = screen
                .record
                .heartbeat_turn_pg(screen.pool, screen.selector, &nonce);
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

    fn typing_bot(&self) -> Option<&str> {
        self.typing_bot
    }

    fn waits_for_commands(&self) -> bool {
        crate::services::agents::delegation::delegations_of(self.inputs)
            .next()
            .is_some()
    }

    async fn observed(&mut self, prompt: &RecordedPrompt) -> Result<(), String> {
        if let Some(pool) = self.pool {
            super::live::delegation_progress(pool, self.inputs, prompt).await;
        }
        if let Some((_, cards)) = &mut self.screen {
            self.changes
                .verify_screen(self.root, self.channel, prompt, cards)?;
            *cards = &[];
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
        live.drain_all(port, delivery).await?;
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
    unfinished_from(survey(root, channel)?)
}
pub fn pending_for(
    root: &Path,
    channel: u64,
    provider: &str,
    all: bool,
) -> Result<Vec<Unfinished>, StoreError> {
    let mut turns = unfinished_from(survey_for(root, channel, provider)?)?;
    if !all {
        turns.retain(|t| !t.lease.key.is_autonomous(t.execution))
    }
    Ok(turns)
}
fn unfinished_from(
    states: Vec<crate::services::tui_o::store::agy_delivery::State>,
) -> Result<Vec<Unfinished>, StoreError> {
    Ok(states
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

pub fn has_clear_work(root: &Path, channel: u64, provider: &str) -> Result<bool, StoreError> {
    Ok(survey_for(root, channel, provider)?
        .iter()
        .any(|state| state.live.is_some() && (!state.is_terminal() || state.cleared())))
}

pub(super) fn cleared_turns(
    root: &Path,
    channel: u64,
    provider: &str,
) -> Result<Vec<(TurnLease, Uuid)>, StoreError> {
    Ok(survey_for(root, channel, provider)?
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
    provider: &str,
    channel: u64,
    deadline: tokio::time::Instant,
) -> Result<(), StoreError> {
    let mut retry = LockRetry::new(deadline);
    loop {
        let root = root.clone();
        let provider = provider.to_string();
        let busy = tokio::task::spawn_blocking(move || {
            for state in survey_for(&root, channel, &provider)? {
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

pub fn custody_for(channel: u64, provider: &str) -> bool {
    crate::config::runtime_root().is_some_and(|root| {
        !pending_for(&root, channel, provider, false).is_ok_and(|turns| turns.is_empty())
    })
}
pub fn custody_open(channel: u64) -> bool {
    crate::config::runtime_root()
        .is_some_and(|root| !unfinished(&root, channel).is_ok_and(|turns| turns.is_empty()))
}

pub(super) fn seal_unbound(
    root: &Path,
    gate: &OwnershipGate,
    epoch: u64,
    (lease, execution): (TurnLease, Uuid),
    waiting: bool,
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
        .and_then(|mut activity| activity.seal_recovered(waiting))
        .map_err(failed("unbound seal held"))?;
    drop(Translations::take((lease.key, execution)));
    Ok(())
}

const INTERRUPTED: &str = "답을 끝까지 옮기지 못했어요. 작업 창에서 남은 답을 확인해 주세요.";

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

pub(super) fn sealed_plans(
    root: &Path,
    channel: u64,
    provider: &str,
) -> Result<Vec<Plan>, StoreError> {
    survey_for(root, channel, provider)?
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
    finish_live_recorded(
        LiveReplay::from_replay(replay)?,
        plan,
        port,
        delivery,
        projection,
    )
    .await
}

pub async fn finish_live_recorded(
    mut live: LiveReplay<'_>,
    plan: &Plan,
    port: &impl LatePort,
    delivery: &impl DeliveryLease,
    projection: &impl Projection,
) -> Result<bool, StoreError> {
    live.validate_plan(plan)?;
    let progress = live
        .drain_all(port, delivery)
        .await
        .map_err(failed("activity drain held"))?;
    if progress != Progress::Complete {
        return Ok(false);
    }
    let mut replay = live.into_replay(plan);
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
