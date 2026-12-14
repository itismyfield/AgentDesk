//! Boot custody notice: one message_outbox row per TUI-direct custody episode, deduped for good
//! by what its marker records; what PostgreSQL does not take waits for the next boot.

use super::InflightTurnState;
use super::boot_custody::{revision_index, sha};
use crate::domain::bot_role::UtilityBotRole;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::outbound::DISCORD_SAFE_LIMIT_CHARS;
use crate::services::discord::{ProviderKind, runtime_store};
use crate::services::message_outbox::delivery_bot_for_target_session;
#[cfg(unix)]
use crate::services::tui_o::store::restart_notice::Intent;
use serde_json::Value;
use sqlx::PgPool;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

mod delivery;
mod input_evidence;
mod output_replay;
pub mod retention;
pub use delivery::fence_custody_notice;

#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Preservation {
    Boot,
    #[cfg(unix)]
    InProcess,
}

#[derive(Clone, Copy, Debug)]
enum NoticeKind {
    BootOutput,
    Output,
    InputNotSent { channel: u64, anchor: u64 },
}

impl NoticeKind {
    fn warning(self) -> &'static str {
        match self {
            Self::BootOutput => "⚠️ 재시작으로 이 턴 출력 일부가 전달되지 않았을 수 있음.",
            Self::Output => "⚠️ 이 턴 출력 일부가 전달되지 않았을 수 있음.",
            Self::InputNotSent { .. } => INPUT_NOT_SENT_WARNING,
        }
    }
}

#[derive(Debug)]
struct TurnDelivery {
    committed: bool,
    nonce: Option<String>,
}

const FAILED: &str =
    "보존 실패: 일부 사본을 남기지 못했습니다. 보존본의 manifest에 원본 위치와 오류가 있습니다.";
const INPUT_NOT_SENT_WARNING: &str = "⚠️ 이 턴의 입력이 전달되지 않았습니다.";

/// The outbox address and notice eligibility of one retained custody episode.
#[derive(Debug)]
pub struct Notice {
    pub target: String,
    pub session: String,
    pub bot: String,
    pub text: String,
    pub dir: PathBuf,
    #[cfg(unix)]
    channel: u64,
    kind: Option<NoticeKind>,
    input_namespaces: Vec<String>,
    input_session: Option<String>,
    input_executed: bool,
    output_identified: bool,
    delivery: Option<TurnDelivery>,
    replay: Option<output_replay::Slice>,
    row: Option<InflightTurnState>,
}

/// Starts the notice pass off the boot path over the provider's custody.
pub fn spawn_boot_custody_notice(
    provider: &ProviderKind,
    pool: Option<PgPool>,
) -> Option<tokio::task::JoinHandle<()>> {
    let root = runtime_store::runtime_root()?;
    let custody = root.join("discord_custody").join(provider.as_str());
    let provider = provider.clone();
    let task = crate::services::discord::task_supervisor::spawn_observed(
        "boot_custody_notice",
        async move {
            loop {
                match try_enqueue_custody_notices(&custody, &provider, pool.as_ref()).await {
                    Some(pass) if !pass.replay_pending => return,
                    Some(_) => {
                        tokio::time::sleep(output_replay::RECHECK).await;
                        continue;
                    }
                    None => {}
                }
                // The blocking worker releases the guard before returning to the async task.
                let path = custody.clone();
                let wait =
                    tokio::task::spawn_blocking(move || retention::lock(&path, true).map(drop));
                tracing::warn!(
                    name: "boot_custody_lock_contended",
                    provider = provider.as_str(),
                    "custody notices wait for custody lock"
                );
                if let Err(error) = wait.await.map_err(std::io::Error::other).flatten() {
                    tracing::warn!(provider = provider.as_str(), %error, "custody notices could not acquire custody lock");
                    return;
                }
                #[cfg(all(any(test, feature = "test-support"), unix))]
                pause_before_boot_custody_retry().await;
            }
        },
    );
    Some(task)
}

#[cfg(all(any(test, feature = "test-support"), unix))]
thread_local! {
    pub static BEFORE_BOOT_CUSTODY_RETRY: std::cell::Cell<Option<BootCustodyRetryPause>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub struct BootCustodyRetryPause {
    pub reached: tokio::sync::oneshot::Sender<()>,
    pub resume: tokio::sync::oneshot::Receiver<()>,
}

#[cfg(all(any(test, feature = "test-support"), unix))]
async fn pause_before_boot_custody_retry() {
    if let Some(pause) = BEFORE_BOOT_CUSTODY_RETRY.take() {
        let _ = pause.reached.send(());
        let _ = pause.resume.await;
    }
}

/// Recovers undelivered notices and archives expired custody when its lock is free.
#[cfg(any(test, feature = "test-support"))]
pub async fn enqueue_custody_notices(
    custody: &Path,
    provider: &ProviderKind,
    pool: Option<&PgPool>,
) -> usize {
    try_enqueue_custody_notices(custody, provider, pool)
        .await
        .map(|pass| pass.enqueued)
        .unwrap_or_else(|| {
            tracing::warn!(
                provider = provider.as_str(),
                "custody notices wait for custody lock"
            );
            0
        })
}

#[derive(Default)]
struct Pass {
    enqueued: usize,
    replay_pending: bool,
}

/// Returns `None` when another caller holds the custody lock.
async fn try_enqueue_custody_notices(
    custody: &Path,
    provider: &ProviderKind,
    pool: Option<&PgPool>,
) -> Option<Pass> {
    let _lock = match retention::lock(custody, false) {
        Ok(lock) => lock,
        Err(error)
            if matches!(
                error.get_ref().and_then(|inner| inner.downcast_ref()),
                Some(fs::TryLockError::WouldBlock)
            ) =>
        {
            return None;
        }
        Err(error) => {
            tracing::warn!(provider = provider.as_str(), %error, "custody notices could not acquire custody lock");
            return Some(Pass::default());
        }
    };
    let mut pass = Pass::default();
    let now = SystemTime::now();
    let mut waiting_for_pg = 0;
    let (root, mut delivered) = (custody.parent().and_then(Path::parent), None);
    for (dir, marker) in episode_markers(custody, provider) {
        if retention::skip_expired(&dir, provider, &marker["episode"], now) {
            continue;
        }
        let Some(mut notice) = notice_or_warn(&dir, provider, &marker) else {
            continue;
        };
        if let Some(root) = root {
            input_evidence::drop_delivered_input(&mut notice, root, &mut delivered);
        }
        let Some(pool) = pool else {
            waiting_for_pg += 1;
            continue;
        };
        let (session, dir) = (notice.session.as_str(), notice.dir.display());
        match retention::terminal(pool, &notice).await {
            Ok(true) if notice.output_owner() != Some(true) => continue,
            Ok(true) => {}
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(%session, %error, "custody delivery state unknown");
            }
        }
        // The text names the episode only; its full path is logged here.
        let id = match delivery::reconcile(pool, &notice, None).await {
            Ok(delivery::Verdict::Ready(id)) => id,
            Ok(delivery::Verdict::ReplayPending) => {
                pass.replay_pending = true;
                continue;
            }
            Ok(delivery::Verdict::Ineligible | delivery::Verdict::Unresolved) => continue,
            Err(error) => {
                tracing::warn!(provider = provider.as_str(), %session, %dir, %error, "custody notice not reconciled");
                continue;
            }
        };
        pass.enqueued += 1;
        tracing::info!(provider = provider.as_str(), %session, %dir, "custody notice held by the outbox");
        if notice.bot != UtilityBotRole::Notify.alias() {
            readdress(pool, id, &notice.bot).await;
        }
    }
    if waiting_for_pg != 0 {
        tracing::warn!(
            provider = provider.as_str(),
            turns = waiting_for_pg,
            "custody notices wait for PostgreSQL"
        );
    }
    Some(pass)
}

fn output_owner(
    provider: &ProviderKind,
    channel: u64,
    kind: Option<RuntimeHandoffKind>,
) -> Option<bool> {
    use crate::services::tui_o::cutover::{self, intake_route};
    let expected = match provider {
        ProviderKind::Claude => RuntimeHandoffKind::ClaudeTui,
        ProviderKind::Codex => RuntimeHandoffKind::CodexTui,
        _ => return Some(false),
    };
    if kind.is_some_and(|recorded| recorded != expected) {
        return Some(false);
    }
    let selected = cutover::with_boot_channels(|boot| {
        boot.is_some_and(|boot| {
            boot.kind(channel) == Some(expected)
                && (boot.channels().contains(&channel) || boot.child(channel).is_some())
        })
    });
    let claimed =
        intake_route::route(provider.as_str(), channel) != intake_route::IntakeRoute::Unselected;
    Some(selected || claimed)
}

impl Notice {
    fn output_owner(&self) -> Option<bool> {
        if matches!(self.kind, Some(NoticeKind::InputNotSent { .. })) {
            return Some(false);
        }
        let channel = self.target.strip_prefix("channel:")?.parse().ok()?;
        let (provider, _) = self
            .session
            .strip_prefix("boot_custody/")?
            .split_once('/')?;
        output_owner(
            &ProviderKind::from_str(provider)?,
            channel,
            self.row.as_ref().and_then(|row| row.runtime_kind),
        )
    }
}

#[cfg(unix)]
fn intent_for(provider: &ProviderKind, row: &InflightTurnState) -> Option<Intent> {
    use crate::services::tui_o::shadow::ShadowProvider;
    let provider = match provider {
        ProviderKind::Claude => ShadowProvider::Claude,
        ProviderKind::Codex => ShadowProvider::Codex,
        _ => return None,
    };
    Intent::exact(
        row.channel_id,
        provider,
        row.turn_nonce.as_deref(),
        row.born_generation,
    )
}

#[cfg(unix)]
fn original_home(row: &InflightTurnState) -> Option<Option<String>> {
    use super::super::host_locator::PersistedHostLocator;
    use crate::services::tui_o::{channel_policy::Site, cutover};
    cutover::with_boot_channels(|boot| {
        let boot = boot?;
        let configured = boot.configured_id();
        let current = match boot.execution(row.channel_id) {
            Some(view) => view
                .permit
                .is_ok_and(|permit| Some(permit.executor.as_str()) == configured),
            None => matches!(boot.site(), Site::Home),
        };
        if !current {
            return None;
        }
        let Some(home) = configured else {
            return Some(None);
        };
        let Some(PersistedHostLocator::Known(location)) = row.host_locator.as_ref() else {
            return None;
        };
        (location.execution_node.as_deref() == Some(home)
            && row
                .hosted_execution_nonce
                .as_ref()
                .is_some_and(|value| !value.is_empty()))
        .then(|| Some(home.to_owned()))
    })
}

#[cfg(unix)]
pub(in crate::services::discord) async fn record_restart_cut(
    pool: &PgPool,
    provider: &ProviderKind,
    row: &InflightTurnState,
    intent: &Intent,
) -> Result<(), String> {
    let root = runtime_store::runtime_root().ok_or("runtime root unavailable")?;
    if intent_for(provider, row).as_ref() != Some(intent) {
        return Err("restart cut did not name its exact episode".into());
    }
    delivery::record_o_notice(pool, &root, provider, row, intent, false)
        .await
        .map_err(|error| error.to_string())
}

async fn needs_notice(pool: &PgPool, notice: &Notice) -> bool {
    let Some(kind) = notice.kind else {
        return false;
    };
    if let NoticeKind::InputNotSent { channel, anchor } = kind {
        if input_evidence::queue_owns_notice(notice, channel, anchor)
            || input_evidence::rebound_elsewhere(channel, notice.input_session.as_deref())
        {
            return false;
        }
        let turn_id = format!("discord:{channel}:{anchor}");
        match crate::db::turns::turn_completed(pool, &turn_id).await {
            Ok(true) => return false,
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(session = %notice.session, %error, "custody turn receipt unknown");
            }
        }
    }
    !turn_delivered(pool, notice).await
}

async fn turn_delivered(pool: &PgPool, notice: &Notice) -> bool {
    let Some(delivery) = &notice.delivery else {
        return false;
    };
    if delivery.committed {
        return true;
    }
    let Some(nonce) = &delivery.nonce else {
        return false;
    };
    // A sent headless row carries the terminal body and the nonce of its producer.
    use crate::services::discord::outbound::notification_policy::{
        HEADLESS_DELIVERY_REASON, SCHEDULED_ROUTINE_DELIVERY_REASON,
    };
    match sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM message_outbox
         WHERE target = $1 AND producer_turn_nonce = $2 AND status = 'sent'
           AND source = 'headless_turn' AND reason_code IN ($3, $4))",
    )
    .bind(&notice.target)
    .bind(nonce)
    .bind(HEADLESS_DELIVERY_REASON)
    .bind(SCHEDULED_ROUTINE_DELIVERY_REASON)
    .fetch_one(pool)
    .await
    {
        Ok(delivered) => delivered,
        Err(error) => {
            tracing::warn!(session = %notice.session, %error, "custody turn delivery unknown");
            false
        }
    }
}

/// Moves a row a copy-less pass staged for the notify bot to the provider bot while no worker has
/// claimed or retried it; a claimed row keeps its bot.
async fn readdress(pool: &PgPool, id: i64, bot: &str) {
    let updated = sqlx::query(
        "UPDATE message_outbox SET bot = $2
         WHERE id = $1 AND status = 'pending' AND retry_count = 0 AND bot = $3",
    );
    let notify = UtilityBotRole::Notify.alias();
    let updated = updated.bind(id).bind(bot).bind(notify).execute(pool).await;
    if let Err(error) = updated {
        tracing::warn!(id, %error, "custody notice bot not updated");
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn notices(custody: &Path, provider: &ProviderKind) -> Vec<Notice> {
    episode_markers(custody, provider)
        .into_iter()
        .filter_map(|(dir, marker)| notice_or_warn(&dir, provider, &marker))
        .collect()
}

fn episode_markers(custody: &Path, provider: &ProviderKind) -> Vec<(PathBuf, Value)> {
    let entries = match fs::read_dir(custody) {
        Ok(entries) => entries.flatten().map(|entry| entry.path()),
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(provider = provider.as_str(), %error, "custody not listed");
            }
            return Vec::new();
        }
    };
    let mut dirs: Vec<PathBuf> = entries.collect();
    dirs.sort();
    dirs.into_iter()
        .filter(|dir| fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()))
        .filter_map(|dir| match read_episode_marker(&dir) {
            Ok(marker) => Some((dir, marker)),
            Err((step, cause)) => {
                warn_skipped(&dir, provider, step, &cause);
                None
            }
        })
        .collect()
}

fn warn_skipped(dir: &Path, provider: &ProviderKind, step: &str, cause: &str) {
    let (provider, dir) = (provider.as_str(), dir.display());
    tracing::warn!(provider, %dir, step, %cause, "custody episode skipped");
}

fn read_episode_marker(dir: &Path) -> Result<Value, (&'static str, String)> {
    let marker = dir.join("episode.json");
    if !fs::symlink_metadata(&marker).is_ok_and(|meta| meta.is_file()) {
        return Err(("read episode.json", "not a regular file".to_string()));
    }
    let marker = fs::read(marker);
    let marker = marker.map_err(|error| ("read episode.json", error.to_string()))?;
    let marker = serde_json::from_slice::<Value>(&marker);
    marker.map_err(|error| ("parse episode.json", error.to_string()))
}

fn notice_or_warn(dir: &Path, provider: &ProviderKind, marker: &Value) -> Option<Notice> {
    match episode_notice(dir, provider, marker) {
        Ok(notice) => notice,
        Err((step, cause)) => {
            warn_skipped(dir, provider, step, &cause);
            None
        }
    }
}

fn episode_notice(
    dir: &Path,
    provider: &ProviderKind,
    marker: &Value,
) -> Result<Option<Notice>, (&'static str, String)> {
    if marker["tui_direct"] != true {
        return Ok(None);
    }
    let episode = &marker["episode"];
    let channel = episode["channel_id"].as_u64().filter(|id| *id != 0);
    let channel = channel.ok_or(("find channel_id", "episode.json names none".to_string()))?;
    let nonce = match &episode["anchorless"] {
        Value::String(nonce) => Some(nonce.clone()).filter(|n| !n.is_empty()),
        // An earlier build's start-time key can be two turns' key; a copied nonce parts them, and
        // an episode whose copies cannot be read then may split from its row.
        Value::Array(_) => copied(dir, "turn_nonce"),
        _ => None,
    };
    let turn = nonce.unwrap_or_else(|| sha(episode.to_string().as_bytes()));
    let target = format!("channel:{channel}");
    let tmux = copied(dir, "tmux_session_name");
    let bot =
        delivery_bot_for_target_session(&target, UtilityBotRole::Notify.alias(), tmux.as_deref());
    let session = format!("boot_custody/{}/{turn}", provider.as_str());
    let (bot, dir) = (bot.into_owned(), dir.to_path_buf());
    let evidence = episode_evidence(&dir, episode, provider);
    let kind = if evidence.output {
        Some(if evidence.restart_only {
            NoticeKind::BootOutput
        } else {
            NoticeKind::Output
        })
    } else {
        evidence
            .input_not_sent
            .as_ref()
            .and_then(|_| episode["anchor_id"].as_u64())
            .map(|anchor| NoticeKind::InputNotSent { channel, anchor })
    };
    let text = kind
        .map(|kind| notice_text(provider.as_str(), &dir, kind))
        .unwrap_or_default();
    Ok(Some(Notice {
        target,
        session,
        bot,
        text,
        dir,
        #[cfg(unix)]
        channel,
        kind,
        input_namespaces: evidence.input_namespaces,
        input_session: evidence.input_session,
        input_executed: evidence.input_executed,
        output_identified: evidence.output_identified,
        replay: evidence.replay,
        row: evidence.row,
        delivery: if evidence.output {
            evidence.delivery
        } else {
            evidence.input_not_sent
        },
    }))
}

/// `field` of the episode's first row or pending-start copy that names it.
fn copied(dir: &Path, field: &str) -> Option<String> {
    let revisions = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|rev| rev.file_type().is_ok_and(|kind| kind.is_dir()));
    let copies = revisions.flat_map(|rev| fs::read_dir(rev.path()).into_iter().flatten().flatten());
    let mut copies: Vec<PathBuf> = copies.map(|copy| copy.path()).collect();
    let routed = |name: &str| name.ends_with("-row.json") || name.ends_with("-pending_start.json");
    copies.retain(|copy| {
        routed(&copy.to_string_lossy())
            && fs::symlink_metadata(copy).is_ok_and(|meta| meta.is_file())
    });
    copies.sort();
    copies.iter().find_map(|copy| {
        let copy: Value = serde_json::from_slice(&fs::read(copy).ok()?).ok()?;
        let value = copy[field].as_str()?;
        (!value.is_empty()).then(|| value.to_string())
    })
}

struct Evidence {
    output: bool,
    output_identified: bool,
    restart_only: bool,
    input_not_sent: Option<TurnDelivery>,
    input_namespaces: Vec<String>,
    input_session: Option<String>,
    input_executed: bool,
    delivery: Option<TurnDelivery>,
    replay: Option<output_replay::Slice>,
    row: Option<InflightTurnState>,
}

impl Evidence {
    fn unknown(&mut self) {
        self.output = true;
        self.restart_only = false;
        self.delivery = None;
    }
}

fn episode_evidence(dir: &Path, episode: &Value, provider: &ProviderKind) -> Evidence {
    let mut evidence = Evidence {
        output: false,
        output_identified: false,
        restart_only: true,
        input_not_sent: None,
        input_namespaces: Vec::new(),
        input_session: None,
        input_executed: false,
        delivery: None,
        replay: None,
        row: None,
    };
    let Ok(revisions) = fs::read_dir(dir).and_then(Iterator::collect::<Result<Vec<_>, _>>) else {
        evidence.unknown();
        return evidence;
    };
    let mut revisions: Vec<_> = revisions
        .into_iter()
        .filter_map(|entry| Some((revision_index(&entry.file_name())?, entry)))
        .collect();
    revisions.sort_by_key(|(index, entry)| (*index, entry.file_name()));
    if revisions.is_empty() {
        evidence.unknown();
    }
    for (_, revision) in revisions {
        if !revision.file_type().is_ok_and(|kind| kind.is_dir()) {
            evidence.unknown();
            continue;
        }
        let path = revision.path();
        let Some(manifest) = read_json(&path.join("manifest.json")) else {
            evidence.unknown();
            continue;
        };
        let Some(entries) = manifest["entries"]
            .as_array()
            .filter(|items| !items.is_empty())
        else {
            evidence.unknown();
            continue;
        };
        // The original writer only published row, pending-start and transcript copies at boot.
        let at_boot = manifest["preservation"].is_null() || manifest["preservation"] == "boot";
        let mut has_identity_copy = false;
        let mut delivery = None;
        let mut replay_row = None;
        let mut replay = None;
        for item in entries {
            match item["kind"].as_str() {
                Some("native_input") => {
                    if let Some(copy) = custody_copy(&path, item, "-native_input.json")
                        .filter(|copy| owns_native_input(copy, episode, provider))
                    {
                        let settlement = &copy["settlement"];
                        if settlement["not_sent"] == true {
                            if let Some(namespace) = copy["namespace"].as_str()
                                && !evidence.input_namespaces.iter().any(|old| old == namespace)
                            {
                                evidence.input_namespaces.push(namespace.to_owned());
                            }
                            evidence.input_session = settlement["ticket"]["source"]["session_id"]
                                .as_str()
                                .map(str::to_owned);
                            evidence.input_not_sent = Some(TurnDelivery {
                                committed: false,
                                nonce: copied_nonce(&settlement["ticket"]["owning_episode"]),
                            });
                        } else if settlement["outcome"]["disposition"] == "executed" {
                            evidence.input_executed = true;
                        }
                    }
                }
                Some(kind @ ("row" | "pending_start" | "transcript")) => {
                    evidence.output = true;
                    evidence.output_identified = true;
                    evidence.restart_only &= at_boot;
                    has_identity_copy |= kind != "transcript";
                    if kind == "row" {
                        if let Some(copy) = custody_copy(&path, item, "-row.json") {
                            delivery = row_delivery(&copy, episode, provider);
                            replay_row = delivery.as_ref().map(|_| copy);
                        }
                    } else if kind == "transcript" {
                        replay = output_replay::Slice::from_entry(item, episode, provider);
                    }
                }
                _ => evidence.unknown(),
            }
        }
        if has_identity_copy {
            evidence.delivery = delivery;
            evidence.row = replay_row
                .as_ref()
                .and_then(|row| serde_json::from_value(row.clone()).ok());
            evidence.replay = replay_row.as_ref().and_then(|row| {
                replay
                    .or_else(|| output_replay::Slice::from_row(row, episode, provider))
                    .or(evidence.replay.take())
                    .filter(|slice| slice.matches_row(row))
            });
        }
    }
    if evidence.input_executed {
        evidence.input_not_sent = None;
    }
    evidence
}

fn read_json(path: &Path) -> Option<Value> {
    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn custody_copy(revision: &Path, entry: &Value, suffix: &str) -> Option<Value> {
    let name = entry["copy"].as_str()?;
    let index = name.strip_suffix(suffix)?;
    if index.is_empty() || !index.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let path = revision.join(name);
    if !fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    if !entry["error"].is_null() || entry["sha256"].as_str()? != sha(&bytes) {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn owns_native_input(copy: &Value, episode: &Value, provider: &ProviderKind) -> bool {
    let ticket = &copy["settlement"]["ticket"];
    let owner = &ticket["owning_episode"];
    let anchor = owner["user_message_id"]
        .as_u64()
        .or_else(|| ticket["key"]["identity"]["primary"].as_u64());
    ticket["channel_id"] == episode["channel_id"]
        && ticket["key"]["attempt"]["provider"] == provider.as_str()
        && anchor.is_some_and(|anchor| anchor != 0 && episode["anchor_id"] == anchor)
}

fn copied_nonce(value: &Value) -> Option<String> {
    value["turn_nonce"]
        .as_str()
        .filter(|nonce| !nonce.is_empty())
        .map(str::to_owned)
}

fn row_delivery(row: &Value, episode: &Value, provider: &ProviderKind) -> Option<TurnDelivery> {
    let anchor = episode["anchor_id"].as_u64()?;
    let nonce = copied_nonce(row);
    if row["provider"] != provider.as_str()
        || row["channel_id"] != episode["channel_id"]
        || row["user_msg_id"] != anchor
        || (anchor == 0 && nonce.as_deref() != Some(episode["anchorless"].as_str()?))
    {
        return None;
    }
    Some(TurnDelivery {
        committed: row["terminal_delivery_committed"] == true
            || row["session_bound_delivered"] == true
            || row["anchor_reposted"] == true,
        nonce,
    })
}

/// The warning, episode and failed-copy detail, capped to one Discord message.
fn notice_text(provider: &str, dir: &Path, kind: NoticeKind) -> String {
    let episode = dir.file_name().unwrap_or_default().to_string_lossy();
    let mut lines = vec![
        kind.warning().to_string(),
        format!("보존본: `discord_custody/{provider}/{episode}`"),
    ];
    if !preserved_completely(dir) {
        lines.push(FAILED.to_string());
    }
    let text = lines.join("\n");
    text.chars().take(DISCORD_SAFE_LIMIT_CHARS).collect()
}

/// Whether the newest published custody revision copied everything it attempted.
fn preserved_completely(dir: &Path) -> bool {
    let revisions = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|rev| rev.file_type().is_ok_and(|kind| kind.is_dir()));
    let mut manifests: Vec<PathBuf> = revisions.map(|r| r.path().join("manifest.json")).collect();
    manifests.retain(|manifest| fs::symlink_metadata(manifest).is_ok_and(|meta| meta.is_file()));
    manifests.sort();
    let newest = manifests.last().and_then(|m| fs::read(m).ok());
    let newest = newest.and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    newest.is_some_and(|manifest| manifest["complete"] == true)
}

/// The notice text for one episode directory.
#[cfg(any(test, feature = "test-support"))]
pub fn custody_notice_text(dir: &Path, provider: &str) -> String {
    ProviderKind::from_str(provider)
        .and_then(|provider| {
            let marker = read_episode_marker(dir).ok()?;
            episode_notice(dir, &provider, &marker).ok().flatten()
        })
        .map_or_else(
            || notice_text(provider, dir, NoticeKind::BootOutput),
            |notice| notice.text,
        )
}
