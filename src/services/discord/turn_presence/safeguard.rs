use super::super::{Error, SharedData, recovery_engine::herdr_server_replaced::canonical_row};
use super::activity::{Activity, Reading, observed};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedRecord, HostedState,
};
use crate::services::claude_tui::dialog::{self, PauseChoice, PauseMenu};
use crate::services::provider::ProviderKind;
use crate::services::session_host::{HostMutation, HostSessionRef, InteractiveSessionHost};
use crate::services::session_host::{herdr_endpoints, try_with_tmux_source_authority};
use crate::services::tui_o::{
    shadow::{ShadowProvider, SourceId, capture::Fingerprint},
    turn_mode,
    writer::binding::{BindingEvents, BindingLog, BindingRecord, BindingTarget},
};
use crate::services::tui_prompt_dedupe::{
    binding_context::{SpawnNonceMarker, observe_spawn_nonce_marker},
    herdr_listing,
};
use poise::serenity_prelude as serenity;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serenity::ChannelId;

const PREFIX: &str = "clpause:";
const STALE: &str = "이미 처리됐거나 세션의 안전장치 선택 화면이 바뀌었습니다.";
const OWNER_ONLY: &str = "채널 소유자만 안전장치 선택지를 고를 수 있습니다.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Episode {
    id: String,
    menu: PauseMenu,
}

impl Episode {
    fn new(
        record: &HostedExecution,
        source: &SourceId,
        captured: u128,
        menu: PauseMenu,
    ) -> Option<Self> {
        let identity = serde_json::to_vec(&(
            &record.owner,
            &record.execution_nonce,
            &record.location,
            &record.expected,
            source,
            captured,
        ))
        .ok()?;
        let id = hex::encode(&Sha256::digest(identity)[..12]);
        Some(Self { id, menu })
    }

    fn labels(&self) -> [&str; 2] {
        [&self.menu.switch, &self.menu.edit]
    }

    fn message(&self) -> serenity::CreateMessage {
        use serenity::{ButtonStyle, CreateActionRow, CreateButton};
        let button = |key, label: String| {
            CreateButton::new(format!("{PREFIX}{}:{key}", self.id))
                .label(label.chars().take(80).collect::<String>())
                .style(ButtonStyle::Secondary)
        };
        serenity::CreateMessage::new()
            .content(
                "안전장치 확인 대기: Claude가 이 세션을 일시 중지했습니다. 아래에서 선택하세요.",
            )
            .components(vec![CreateActionRow::Buttons(vec![
                button("1", format!("1. {}", self.menu.switch)),
                button("2", format!("2. {}", self.menu.edit)),
                button("esc", "Esc 취소".into()),
            ])])
            .nonce(serenity::model::channel::Nonce::String(self.id.clone()))
            .enforce_nonce(true)
    }
}

async fn record(shared: &SharedData, channel: ChannelId) -> Option<HostedExecution> {
    let row = canonical_row(
        shared.pg_pool.as_ref()?,
        &shared.token_hash,
        &ProviderKind::Claude,
        channel,
    )
    .await?;
    if row.legacy_disconnected() {
        return None;
    }
    let HostedRecord::Known(record) = row.record else {
        return None;
    };
    let node = crate::config::session_hosts::local_node()?;
    let root = crate::config::runtime_root()?;
    let location = record.location.as_ref()?;
    (record.state == HostedState::Bound
        && record.owner.provider == ProviderKind::Claude.as_str()
        && record.owner.discord_token_hash == shared.token_hash
        && record.owner.channel_id == channel.to_string()
        && record.owner.owner_node == node
        && location.execution_node == node
        && Path::new(&record.owner.runtime_root) == root.as_path())
    .then_some(record)
}

fn bound(record: &HostedExecution, channel: ChannelId) -> Option<(u64, SourceId)> {
    let logical = &record.owner.logical_key;
    let nonce = &record.execution_nonce;
    let events = BindingLog.binding_history(channel.get()).ok()?;
    let seq = events.last()?.seq;
    let last = events
        .iter()
        .rev()
        .find(|event| !matches!(event.record, BindingRecord::Rejected { .. }))?;
    let source = match &last.record {
        BindingRecord::Bound {
            new: BindingTarget::Source(source),
            ..
        }
        | BindingRecord::Resolved { source, .. } => source,
        _ => return None,
    };
    if last.channel_id != channel.get()
        || last.provider != ShadowProvider::Claude
        || last.tmux_session != *logical
        || last.execution_nonce != *nonce
        || observe_spawn_nonce_marker(logical) != SpawnNonceMarker::Known(nonce.clone())
        || herdr_listing(logical).as_ref() != Some(&(nonce.clone(), true))
        || Fingerprint::path(source).is_err()
    {
        return None;
    }
    Some((seq, source.clone()))
}

fn screen(record: &HostedExecution, source: &SourceId) -> (bool, Option<Episode>) {
    let logical = &record.owner.logical_key;
    let Some((_, Ok(pane))) = herdr_endpoints().capture_execution(record, 0) else {
        return (false, None);
    };
    let (menu, capture) = dialog::observe_pause_capture(logical, &source.path, &pane);
    let paused = menu.is_some();
    let episode = menu
        .zip(capture)
        .and_then(|(menu, stamp)| Episode::new(record, source, stamp, menu));
    (paused, episode)
}

pub(super) async fn annotate(shared: &SharedData, channel: ChannelId, reading: &mut Reading) {
    let (Some(logical), Some(source), Some(seq)) =
        (reading.session(), reading.source(), reading.binding_seq())
    else {
        return;
    };
    if !herdr_listing(logical).is_some_and(|(_, admitted)| admitted) {
        return;
    }
    if reading.observed.activity != Activity::Busy
        && reading.observed.reason != "open_without_progress"
        && !dialog::has_pause_capture(logical, Path::new(source))
    {
        return;
    }
    let Some(record) = record(shared, channel).await else {
        return;
    };
    if record.owner.logical_key != logical {
        return;
    }
    let source = PathBuf::from(source);
    let result = tokio::task::spawn_blocking(move || {
        try_with_tmux_source_authority(&record.owner.logical_key, |_| {
            let (current, bound) = bound(&record, channel)?;
            (current == seq && bound.path == source).then(|| screen(&record, &bound))
        })
    })
    .await
    .ok()
    .flatten()
    .flatten();
    apply_capture(reading, result);
}

fn apply_capture(reading: &mut Reading, capture: Option<(bool, Option<Episode>)>) {
    if let Some((true, episode)) = capture {
        reading.observed = observed(Activity::Unknown, super::supervisor::SAFEGUARD_PAUSED);
        reading.safeguard = episode;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Delivery {
    Retry,
    Posting,
    Posted(u64),
    Used,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    id: String,
    menu: [String; 2],
    delivery: Delivery,
}

fn path(shared: &SharedData, channel: ChannelId) -> Result<PathBuf, String> {
    Ok(super::supervisor::notice_store::Scope {
        root: super::super::runtime_store::runtime_root(),
        provider: ProviderKind::Claude.as_str().into(),
        token_hash: shared.token_hash.clone(),
        channel: channel.get(),
    }
    .path()?
    .with_extension("paused.json"))
}

fn load(path: &Path) -> Result<Option<Receipt>, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| e.to_string()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}

fn save(path: &Path, receipt: &Receipt) -> Result<(), String> {
    use super::super::runtime_store::{AtomicWriteContext, critical_publish};
    let serialized = serde_json::to_string(receipt).map_err(|e| e.to_string())?;
    critical_publish(
        path,
        &serialized,
        AtomicWriteContext::new("claude_safeguard_notice"),
    )
}

fn begin_post(path: &Path, episode: &Episode) -> Result<bool, String> {
    let _lock = super::super::runtime_store::record_lock::lock_record_path(path)?;
    if load(path)?.is_some_and(|prior| prior.id == episode.id && prior.delivery != Delivery::Retry)
    {
        return Ok(false);
    }
    save(
        path,
        &Receipt {
            id: episode.id.clone(),
            menu: episode.labels().map(str::to_owned),
            delivery: Delivery::Posting,
        },
    )?;
    Ok(true)
}

fn end_post(path: &Path, id: &str, delivery: Delivery) -> Result<(), String> {
    let _lock = super::super::runtime_store::record_lock::lock_record_path(path)?;
    if let Some(mut receipt) = load(path)?
        && receipt.id == id
        && receipt.delivery == Delivery::Posting
    {
        receipt.delivery = delivery;
        save(path, &receipt)?;
    }
    Ok(())
}

pub(super) async fn post(
    shared: &SharedData,
    channel: ChannelId,
    episode: Episode,
) -> Result<(), String> {
    let path = path(shared, channel)?;
    let check = path.clone();
    let id = episode.id.clone();
    let known = tokio::task::spawn_blocking(move || {
        Ok::<_, String>(
            load(&check)?
                .is_some_and(|record| record.id == id && record.delivery != Delivery::Retry),
        )
    })
    .await
    .map_err(|e| e.to_string())??;
    if known {
        return Ok(());
    }
    let Some(record) = record(shared, channel).await else {
        return Ok(());
    };
    let expected = episode.clone();
    let current = tokio::task::spawn_blocking(move || {
        try_with_tmux_source_authority(&record.owner.logical_key, |_| {
            bound(&record, channel)
                .is_some_and(|(_, source)| screen(&record, &source).1.as_ref() == Some(&expected))
        })
        .unwrap_or(false)
    })
    .await
    .map_err(|e| e.to_string())?;
    if !current {
        return Ok(());
    }
    let http = shared
        .serenity_http_or_token_fallback()
        .ok_or("no Discord HTTP for the paused session")?;
    post_once(path, episode, |message| async move {
        super::super::http::dispatch_channel_message(&http, channel, message)
            .await
            .map(|m| m.id.get())
    })
    .await
}

pub(super) async fn post_once<F, Fut>(
    path: PathBuf,
    episode: Episode,
    send: F,
) -> Result<(), String>
where
    F: FnOnce(serenity::CreateMessage) -> Fut,
    Fut: std::future::Future<Output = Result<u64, serenity::Error>>,
{
    use super::super::outbound::raw_output::RequestError;
    let pending = path.clone();
    let current = episode.clone();
    if !tokio::task::spawn_blocking(move || begin_post(&pending, &current))
        .await
        .map_err(|e| e.to_string())??
    {
        return Ok(());
    }
    let delivery = match send(episode.message()).await {
        Ok(message) => Delivery::Posted(message),
        Err(error) if error.rejected() => Delivery::Retry,
        Err(error) => return Err(error.to_string()),
    };
    tokio::task::spawn_blocking(move || end_post(&path, &episode.id, delivery))
        .await
        .map_err(|e| e.to_string())?
}

fn parse(value: &str) -> Option<(&str, PauseChoice)> {
    let (id, key) = value.strip_prefix(PREFIX)?.split_once(':')?;
    if id.len() != 24 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let choice = match key {
        "1" => PauseChoice::Switch,
        "2" => PauseChoice::Edit,
        "esc" => PauseChoice::Cancel,
        _ => return None,
    };
    Some((id, choice))
}

fn allowed_owner(owner: Option<u64>, actor: u64) -> Result<(), &'static str> {
    (owner == Some(actor)).then_some(()).ok_or(OWNER_ONLY)
}

fn decide(
    path: &Path,
    owner_actor: (Option<u64>, u64),
    choice: PauseChoice,
    (id, message): (&str, u64),
    observe: impl FnOnce() -> Option<Episode>,
    send: impl FnOnce(
        &PauseMenu,
        PauseChoice,
    ) -> Result<HostMutation, crate::services::session_host::HostError>,
) -> Result<&'static str, String> {
    allowed_owner(owner_actor.0, owner_actor.1)?;
    let _lock = super::super::runtime_store::record_lock::lock_record_path(path)?;
    let mut receipt = load(path)?
        .filter(|stored| {
            stored.id == id
                && (stored.delivery == Delivery::Posting
                    || stored.delivery == Delivery::Posted(message))
        })
        .ok_or(STALE)?;
    let episode = observe()
        .filter(|episode| {
            episode.id == id && episode.labels() == receipt.menu.each_ref().map(String::as_str)
        })
        .ok_or(STALE)?;
    receipt.delivery = Delivery::Used;
    save(path, &receipt)?;
    match send(&episode.menu, choice) {
        Ok(HostMutation::Confirmed) => Ok("선택 키를 전달했습니다."),
        Ok(HostMutation::Refused(_)) => {
            receipt.delivery = Delivery::Posted(message);
            save(path, &receipt)?;
            Err("안전장치 선택 키를 보내지 않았습니다. 세션을 확인해 주세요.".into())
        }
        Ok(HostMutation::Indeterminate(_)) | Err(_) => Err(
            "선택 키 전달을 확인하지 못했습니다. 중복 입력을 막기 위해 이 버튼은 다시 실행되지 않습니다.".into(),
        ),
    }
}

pub async fn component(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) -> Result<bool, Error> {
    if !component.data.custom_id.starts_with(PREFIX) {
        return Ok(false);
    }
    component
        .create_response(ctx, serenity::CreateInteractionResponse::Acknowledge)
        .await?;
    let result = async {
        let actor = component.user.id.get();
        let settings = shared.settings.read().await.clone();
        allowed_owner(settings.owner_user_id, actor)?;
        let channel = component.channel_id;
        if *provider != ProviderKind::Claude
            || component.message.author.id != ctx.cache.current_user().id
            || component.message.channel_id != channel
            || !turn_mode::transcript_turns(channel.get())
            || super::super::validate_live_channel_routing(ctx, provider, &settings, channel)
                .await
                .is_err()
        {
            return Err(STALE.into());
        }
        let (id, choice) = parse(&component.data.custom_id).ok_or(STALE)?;
        let (id, message) = (id.to_string(), component.message.id.get());
        let settings = shared.settings.read().await;
        let owner = settings.owner_user_id;
        drop(settings);
        allowed_owner(owner, actor)?;
        let transition = shared
            .session_transition_locks
            .lock(channel)
            .try_lock_owned()
            .map_err(|_| "세션이 전환 중입니다. 잠시 뒤 다시 선택해 주세요.")?;
        let record = record(shared, channel).await.ok_or(STALE)?;
        let path = path(shared, channel)?;
        tokio::task::spawn_blocking(move || {
            let _transition = transition;
            try_with_tmux_source_authority(&record.owner.logical_key, |_| {
                let (_, source) = bound(&record, channel).ok_or(STALE)?;
                let target = herdr_endpoints().target(&record).ok_or(STALE)?;
                decide(
                    &path,
                    (owner, actor),
                    choice,
                    (&id, message),
                    || screen(&record, &source).1,
                    |menu, choice| {
                        target.pinned_key_host().choose_claude_pause(
                            HostSessionRef::herdr_pane(target.pane_id()),
                            menu,
                            choice,
                        )
                    },
                )
            })
            .ok_or_else(|| "세션 소스가 전환 중입니다. 잠시 뒤 다시 선택해 주세요.".to_string())?
        })
        .await
        .map_err(|e| e.to_string())?
    }
    .await;
    let text = result
        .map(str::to_owned)
        .unwrap_or_else(|error: String| error);
    component
        .create_followup(
            ctx,
            serenity::CreateInteractionResponseFollowup::new()
                .content(text)
                .ephemeral(true),
        )
        .await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::turn_presence::supervisor::{
        SAFEGUARD_PAUSED, Supervisor, lock, status,
        tests::{Fake, tick_settled},
    };
    use std::cell::Cell;
    use std::sync::Mutex;

    const PAUSED: &str = "Session paused\n\nSonnet 5.5's safeguards flagged this session.\n\n❯ 1. Switch to Sonnet 4.6\n  2. Edit prompt and retry with Sonnet 5.5\n\nEsc to cancel";
    const PERMISSION: &str =
        "Bash command\nDo you want to proceed?\n❯ 1. Yes\n  2. No\n\nEsc to cancel";

    #[tokio::test(start_paused = true)]
    async fn real_pause_posts_choices_once_without_the_open_without_progress_notice() {
        let channel = 8_888_970;
        let _confirmed = turn_mode::TestConfirmation::new(channel);
        let root = crate::config::TestRuntimeRootGuard::new();
        let source = root.path().join("native.jsonl");
        let pane = Arc::new(Mutex::new("✻ Baked for 2s"));
        let fake = Fake::new(
            &[channel],
            observed(Activity::Unknown, "open_without_progress"),
        );
        *lock(&fake.head) = Some(1);
        let read_pane = pane.clone();
        let transcript = source.clone();
        fake.set_reader(move |_| {
            let mut reading = Reading::unwatched_for_tests(
                observed(Activity::Unknown, "open_without_progress"),
                None,
                None,
            );
            let (menu, capture) =
                dialog::observe_pause_capture("fixture", &transcript, *lock(&read_pane));
            let found = menu.is_some();
            let episode = menu.zip(capture).map(|(menu, capture)| Episode {
                id: hex::encode(&Sha256::digest(capture.to_le_bytes())[..12]),
                menu,
            });
            apply_capture(&mut reading, Some((found, episode)));
            reading
        });
        let mut supervisor = Supervisor::new(fake.clone());
        supervisor.presence(channel);
        tick_settled(&supervisor, channel).await;
        assert!(lock(&fake.safeguard_posts).is_empty());
        *lock(&pane) = PAUSED;
        tick_settled(&supervisor, channel).await;
        tokio::time::advance(std::time::Duration::from_secs(68)).await;
        tick_settled(&supervisor, channel).await;
        assert_eq!(status(channel).unwrap()["reason"], SAFEGUARD_PAUSED);
        assert!(
            fake.notices().is_empty(),
            "the generic stale-turn notice must not post while paused"
        );
        let (first_id, first_capture) = {
            let messages = lock(&fake.safeguard_posts);
            assert_eq!(messages.len(), 1);
            assert!(
                messages[0]["content"]
                    .as_str()
                    .unwrap()
                    .contains("안전장치 확인 대기")
            );
            let buttons = &messages[0]["components"][0]["components"];
            assert_eq!(buttons[0]["label"], "1. Switch to Sonnet 4.6");
            assert_eq!(
                buttons[1]["label"],
                "2. Edit prompt and retry with Sonnet 5.5"
            );
            assert_eq!(buttons[2]["label"], "Esc 취소");
            let capture = dialog::observe_pause_capture("fixture", &source, PAUSED);
            (buttons[0]["custom_id"].clone(), capture.1.unwrap())
        };
        *lock(&pane) = PERMISSION;
        tick_settled(&supervisor, channel).await;
        assert_eq!(status(channel).unwrap()["reason"], "open_without_progress");
        assert!(!dialog::has_pause_capture("fixture", &source));
        assert_eq!(lock(&fake.safeguard_posts).len(), 1);
        *lock(&pane) = PAUSED;
        tick_settled(&supervisor, channel).await;
        tick_settled(&supervisor, channel).await;
        assert_eq!(status(channel).unwrap()["reason"], SAFEGUARD_PAUSED);
        assert!(fake.notices().is_empty());
        let messages = lock(&fake.safeguard_posts);
        assert_eq!(messages.len(), 2);
        assert_ne!(
            messages[1]["components"][0]["components"][0]["custom_id"],
            first_id
        );
        assert_ne!(
            dialog::observe_pause_capture("fixture", &source, PAUSED).1,
            Some(first_capture)
        );
    }

    #[tokio::test]
    async fn kept_capture_cannot_replace_idle_or_dead_host_in_annotate() {
        let root = crate::config::TestRuntimeRootGuard::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let source = root.path().join("ended.jsonl");
        let logical = format!("i8888-ended-{}", uuid::Uuid::new_v4().simple());
        assert!(
            dialog::observe_pause_capture(&logical, &source, PAUSED)
                .1
                .is_some()
        );
        assert!(dialog::has_pause_capture(&logical, &source));
        let channel = ChannelId::new(8_888_971);

        for expected in [
            observed(Activity::Idle, "closed"),
            observed(Activity::Unknown, "host_dead"),
        ] {
            let mut reading =
                Reading::unwatched_for_tests(expected, Some(&logical), source.to_str());
            annotate(&shared, channel, &mut reading).await;
            assert_eq!(reading.observed, expected);
            assert!(reading.safeguard.is_none());
        }
    }

    #[test]
    fn before_send_capture_failure_restores_the_same_card_but_uncertain_send_spends_it() {
        use crate::services::session_host::HostRefusal;

        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("card.json");
        let episode = Episode {
            id: "1".repeat(24),
            menu: dialog::pause_menu(PAUSED).unwrap(),
        };
        let message = 112;
        assert!(begin_post(&path, &episode).unwrap());
        end_post(&path, &episode.id, Delivery::Posted(message)).unwrap();
        let choose = |outcome| {
            decide(
                &path,
                (Some(1), 1),
                PauseChoice::Edit,
                (&episode.id, message),
                || Some(episode.clone()),
                |_, _| Ok(outcome),
            )
        };
        assert!(
            choose(HostMutation::Refused(HostRefusal::Precondition(
                "claude_pause_capture_failed".into()
            )))
            .is_err()
        );
        assert_eq!(
            load(&path).unwrap().unwrap().delivery,
            Delivery::Posted(message)
        );
        assert!(choose(HostMutation::Indeterminate("reply lost".into())).is_err());
        assert_eq!(load(&path).unwrap().unwrap().delivery, Delivery::Used);
        assert_eq!(choose(HostMutation::Confirmed), Err(STALE.into()));
    }

    #[test]
    fn only_the_owner_can_spend_the_current_card_and_a_spent_click_cannot_send_again() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("card.json");
        let episode = Episode {
            id: "1".repeat(24),
            menu: dialog::pause_menu(PAUSED).unwrap(),
        };
        assert!(begin_post(&path, &episode).unwrap());
        end_post(&path, &episode.id, Delivery::Posted(112)).unwrap();
        let current = Cell::new(true);
        let writes = Cell::new(0);
        let select = |owner, actor, id, message, choice| {
            decide(
                &path,
                (owner, actor),
                choice,
                (id, message),
                || current.get().then(|| episode.clone()),
                |menu, picked| {
                    assert_eq!(menu, &episode.menu);
                    assert_eq!(picked, PauseChoice::Edit);
                    writes.set(writes.get() + 1);
                    current.set(false);
                    Ok(HostMutation::Confirmed)
                },
            )
        };
        assert_eq!(
            select(Some(1), 2, &episode.id, 112, PauseChoice::Edit),
            Err(OWNER_ONLY.into())
        );
        assert_eq!(
            select(Some(1), 1, &episode.id, 113, PauseChoice::Edit),
            Err(STALE.into())
        );
        current.set(false);
        assert_eq!(
            select(Some(1), 1, &episode.id, 112, PauseChoice::Edit),
            Err(STALE.into())
        );
        current.set(true);
        assert_eq!(writes.get(), 0);
        assert!(select(Some(1), 1, &episode.id, 112, PauseChoice::Edit).is_ok());
        current.set(true);
        assert_eq!(
            select(Some(1), 1, &episode.id, 112, PauseChoice::Edit),
            Err(STALE.into())
        );
        assert_eq!(writes.get(), 1);
        assert!(parse("clpause:111111111111111111111111:3").is_none());
    }
}
