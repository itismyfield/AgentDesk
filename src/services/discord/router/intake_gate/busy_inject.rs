//! Admitted Discord input, from a person or a bot, offered to a busy Claude TUI pane before intake
//! queues or starts it, behind its own channel gate, the message claimed until the injection ends.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId};

use crate::services::discord::health::{
    HumanInputRequest, InjectAttempt, InjectOrigin, SOURCE_OWNED, inject_human_input,
};
use crate::services::discord::inject_disposition;
use crate::services::discord::turn_view_reconciler::{TurnViewIdentity, TurnViewTarget};
use crate::services::discord::{Data, SharedData};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::HANDBACK_NOT_WRITTEN;

/// `ADK_BUSY_INJECT_DISCORD_CHANNELS` opens busy-turn injection of admitted Discord text, read
/// once per process: `*` or channel ids split by commas or spaces, threads of a listed channel too.
#[cfg(not(test))]
const DISCORD_INJECT_ENV: &str = "ADK_BUSY_INJECT_DISCORD_CHANNELS";

const INJECTED_REACTION: char = '➕';
const UNCONFIRMED_REACTION: char = '❓';
const UNCONFIRMED_NOTICE: &str = "❓ 터미널 입력을 확인하지 못했습니다. 중복이면 무시하세요.";
const QUEUE_UNKNOWN_NOTICE: &str = "⚠️ 메시지 큐 저장 중 오류가 감지되어 접수 표시를 생략했어.";
/// Prefixes intake handles as dispatches, never as typed input.
const NOT_TYPED: [&str; 1] = ["DISPATCH:"];

#[derive(Debug, PartialEq, Eq)]
enum Gate {
    Off,
    All,
    Channels(HashSet<u64>),
}

/// An unset, empty or unparsable value keeps the gate off.
fn parse(value: Option<&str>) -> Gate {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Gate::Off;
    };
    if value == "*" {
        return Gate::All;
    }
    let ids = value.split([',', ' ']).filter(|id| !id.is_empty());
    match ids
        .map(str::parse::<u64>)
        .collect::<Result<HashSet<_>, _>>()
    {
        Ok(ids) => Gate::Channels(ids),
        Err(_) => Gate::Off,
    }
}

/// Tests never read the process env; a channel is open only while a test opens it.
fn listed(channel: u64, platform_has_flock: bool) -> bool {
    #[cfg(test)]
    return test_support::gate_open(channel, platform_has_flock);
    #[cfg(not(test))]
    {
        if !platform_has_flock {
            return false;
        }
        static PROCESS: std::sync::OnceLock<Gate> = std::sync::OnceLock::new();
        let gate = PROCESS.get_or_init(|| parse(std::env::var(DISCORD_INJECT_ENV).ok().as_deref()));
        match gate {
            Gate::Off => false,
            Gate::All => true,
            Gate::Channels(ids) => ids.contains(&channel),
        }
    }
}

/// Whether the gate lists `channel`, or the parent of thread `channel`. Never on Windows, whose
/// provider file has no flock.
fn listed_target(channel: ChannelId, parent: Option<ChannelId>) -> bool {
    let is_listed = |channel: ChannelId| listed(channel.get(), !cfg!(windows));
    is_listed(channel) || parent.is_some_and(is_listed)
}

/// Whether the legacy live offer may take a message on `channel`: a listed target that no Herdr
/// host runs. A channel an input owner holds never reaches this check; see [`owner_takes`].
pub(in crate::services::discord) fn covers(channel: ChannelId, parent: Option<ChannelId>) -> bool {
    if !listed_target(channel, parent) {
        return false;
    }
    let herdr = crate::services::herdr_launch::herdr_configured_for_tui_launch;
    !herdr(Some(channel.get())) && !parent.is_some_and(|id| herdr(Some(id.get())))
}

/// Whether the queued head may be offered to the running pane, Herdr-hosted ones included.
pub(in crate::services::discord) fn queued_head_covers(
    channel: ChannelId,
    parent: Option<ChannelId>,
) -> bool {
    listed_target(channel, parent)
}

/// An owned Claude tmux input on an open gate displays its busy result once it is known.
pub(in crate::services::discord::router) fn defer_owned_busy_view(
    owned: bool,
    provider: &ProviderKind,
    channel: ChannelId,
    parent: Option<ChannelId>,
) -> bool {
    !crate::services::session_host::thread_host::next_is_herdr(channel.get())
        && owned_busy_result(owned, provider, channel, parent)
}

/// The owner shows a queued Claude input's busy result on either host, so no marker goes first.
fn owned_busy_result(
    owned: bool,
    provider: &ProviderKind,
    channel: ChannelId,
    parent: Option<ChannelId>,
) -> bool {
    owned && *provider == ProviderKind::Claude && queued_head_covers(channel, parent)
}

fn confirmed_owner_adoption(result: Result<bool, String>) -> bool {
    result == Ok(true)
}

async fn next_owned_input(shared: &SharedData, channel: ChannelId) -> bool {
    if !confirmed_owner_adoption(
        crate::services::discord::queue_io::input_ingress::adopt(shared, &shared.provider, channel)
            .await,
    ) {
        return false;
    }
    shared
        .mailbox(channel)
        .v2_request(|slot| {
            Ok(slot.as_ref().is_some_and(|owner| {
                owner.snapshot.items.is_empty() && owner.snapshot.head_injection.is_none()
            }))
        })
        .await
        .unwrap_or(false)
}

pub(super) async fn queue_commit_options(
    data: &Data,
    live: &LiveText<'_>,
) -> super::super::intake_queue_transaction::IntakeQueueCommitOptions {
    super::super::intake_queue_transaction::IntakeQueueCommitOptions {
        defer_pending_reaction: !live.message.author.bot
            && !live.author_is_allowed_automation
            && owned_busy_result(
                next_owned_input(&data.shared, live.channel_id).await,
                &data.provider,
                live.channel_id,
                live.parent,
            ),
        ..Default::default()
    }
}

/// Re-read the exact waiting front and its merged originals before publishing a handback.
#[cfg(unix)]
pub(in crate::services::discord::router) async fn handback_originals(
    shared: &SharedData,
    channel: ChannelId,
    front: &crate::services::discord::queue_io::input_owner::drive::Front,
) -> Vec<crate::services::turn_orchestrator::PendingQueueItem> {
    let (front, message) = (front.clone(), front.1.message_id);
    let read = shared
        .mailbox(channel)
        .v2_request(move |slot| {
            let Some(owner) = slot.as_ref() else {
                return Ok(Vec::new());
            };
            if !owner.front().is_some_and(|current| {
                current.0 == front.0
                    && current.1.message_id == front.1.message_id
                    && current.1.queued_generation == front.1.queued_generation
            }) {
                return Ok(Vec::new());
            }
            Ok(std::iter::once(front.1).chain(owner.followers()).collect())
        })
        .await;
    read.unwrap_or_else(|error| {
        tracing::warn!(
            channel_id = channel.get(),
            message_id = message,
            %error,
            "busy handback originals unreadable"
        );
        Vec::new()
    })
}

/// Whether a thread may take a message its gated parent passed on; a parent injection that owns
/// or ended it blocks the promotion, and an allowed one records the thread's intake.
pub(super) fn thread_may_take(
    provider: &ProviderKind,
    parent: ChannelId,
    message: MessageId,
) -> bool {
    if !covers(parent, None) {
        return true;
    }
    let allowed = inject_disposition::promote_thread(provider, message, Instant::now());
    #[cfg(test)]
    test_support::note_promotion(message.get(), allowed);
    allowed
}

/// Whether a live arrival on a gated channel was already taken by an injection, so intake ends
/// it without a reaction, checkpoint or notice.
pub(super) fn already_taken(
    provider: &ProviderKind,
    channel: ChannelId,
    parent: Option<ChannelId>,
    message: MessageId,
) -> bool {
    if !covers(channel, parent) {
        return false;
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    inject_disposition::taken(provider, message, now_ms, Instant::now())
}

/// One live message as intake read it.
pub(super) struct LiveText<'a> {
    pub(super) channel_id: ChannelId,
    pub(super) parent: Option<ChannelId>,
    /// The message; a handback's queue entry carries its id and author, and the paste names the
    /// author as Discord shows them.
    pub(super) message: &'a serenity::Message,
    pub(super) author_is_allowed_automation: bool,
    pub(super) text: &'a str,
    pub(super) reply_context: Option<&'a str>,
    pub(super) has_reply_boundary: bool,
    pub(super) uploads: &'a [crate::services::cluster::attachment_transfer::uploads::Upload],
    pub(super) merge_consecutive: bool,
}

/// Admitted text and completed uploads outside recovery and restart drain may be offered.
fn offerable(live: &LiveText<'_>, shared: &SharedData) -> bool {
    let restart = &shared.restart;
    (!live.text.trim().is_empty() || !live.uploads.is_empty())
        && !crate::services::discord::catch_up::handled_command::is_text_command(live.text)
        && !NOT_TYPED.iter().any(|prefix| live.text.starts_with(prefix))
        && restart.reconcile_done.load(Relaxed)
        && !restart.restart_pending.load(Relaxed)
        && !restart.shutting_down.load(Relaxed)
}

fn readiness(live: &LiveText<'_>) -> Option<&'static str> {
    use crate::services::cluster::attachment_transfer::uploads::Upload;
    let completed: u64 = live
        .uploads
        .iter()
        .map(|upload| match upload {
            Upload::Local(_) => 1,
            Upload::Bundle(reference) => u64::from(reference.source_count),
        })
        .sum();
    (completed != live.message.attachments.len() as u64).then_some("uploads_not_ready")
}

fn body(live: &LiveText<'_>, uploads: &[String]) -> String {
    super::super::message_handler::render_input_chunks(
        uploads,
        live.reply_context.map(str::to_string),
        live.text.to_string(),
    )
}

fn handback(live: &LiveText<'_>) -> (crate::services::turn_orchestrator::Intervention, String) {
    let spec = super::busy_queue::spec(live);
    let turn = format!("discord:{}:{}", live.channel_id, live.message.id);
    (spec.into_intervention(), turn)
}

fn declined(live: &LiveText<'_>, veto: &'static str) {
    tracing::info!(
        channel_id = live.channel_id.get(),
        message_id = live.message.id.get(),
        veto,
        "discord input injection declined"
    );
}

/// True when the message reached the pane, its handback, or another owner.
pub(super) async fn offered(ctx: &serenity::Context, data: &Data, live: &LiveText<'_>) -> bool {
    if owner_takes(&data.shared, live.channel_id).await {
        return false;
    }
    if !covers(live.channel_id, live.parent) {
        return false;
    }
    #[cfg(test)]
    test_support::note_offer(live.message.id.get()).await;
    let Some(attempt) = attempt(&data.shared, &data.provider, live).await else {
        return false;
    };
    #[cfg(test)]
    test_support::note_outcome(live.message.id.get(), &attempt);
    settle(ctx, data, live, attempt).await
}

/// An input owner takes every arrival on its channel, Herdr-hosted ones included, through intake,
/// so the legacy offer never registers the same original beside it.
pub(in crate::services::discord) async fn owner_takes(
    shared: &SharedData,
    channel: ChannelId,
) -> bool {
    crate::services::discord::queue_io::input_ingress::adopt(shared, &shared.provider, channel)
        .await
        != Ok(false)
}

async fn attempt(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    live: &LiveText<'_>,
) -> Option<InjectAttempt> {
    if !offerable(live, shared) {
        return None;
    }
    if let Some(veto) = readiness(live) {
        declined(live, veto);
        return None;
    }
    let message = live.message.id;
    let guard = inject_disposition::claim_source(provider, message, Instant::now())?;
    if !shared.has_inject_turn(provider, live.channel_id).await {
        return None;
    }
    let prepare = super::super::input_payload::prepare_busy_uploads;
    let uploads = match prepare(live.channel_id, live.uploads, shared.pg_pool.as_ref()).await {
        Ok(records) => records,
        Err(error) => {
            tracing::warn!(%error, channel_id = live.channel_id.get(), "busy upload preparation failed");
            declined(live, "upload_materialization_failed");
            return None;
        }
    };
    if !offerable(live, shared) {
        return None;
    }
    let request = HumanInputRequest {
        channel_id: live.channel_id,
        provider: provider.clone(),
        text: body(live, &uploads),
        author_id: live.message.author.id.get(),
        source: format!("discord:{}:{}", live.channel_id, live.message.id),
        metadata: None,
        channel_name_hint: None,
    };
    let handback = Box::new(handback(live));
    let origin = InjectOrigin::Discord {
        message,
        handback,
        guard,
        name: shown_name(live.message).to_string(),
    };
    Some(inject_human_input(shared, &request, origin).await)
}

/// The sender's name as this message shows it in Discord.
fn shown_name(message: &serenity::Message) -> &str {
    let nick = message
        .member
        .as_ref()
        .and_then(|member| member.nick.as_deref());
    let author = &message.author;
    crate::services::tui_input::human_frame::display_name(
        nick,
        author.global_name.as_deref(),
        &author.name,
    )
}

async fn settle(
    ctx: &serenity::Context,
    data: &Data,
    live: &LiveText<'_>,
    attempt: InjectAttempt,
) -> bool {
    let shared = &data.shared;
    let (channel, message) = (live.channel_id, live.message.id);
    let reaction = match attempt {
        InjectAttempt::NotSent(veto) => {
            tracing::info!(
                channel_id = channel.get(),
                message_id = message.get(),
                veto,
                "discord input injection declined"
            );
            return veto == SOURCE_OWNED;
        }
        InjectAttempt::Injected { .. } => INJECTED_REACTION,
        InjectAttempt::Unconfirmed { .. } => UNCONFIRMED_REACTION,
        // The message waits at the queue front, marked as queued input is, and the checkpoint moves
        // past it as a queue commit's does, so catch-up never replays it once the queue ran it.
        InjectAttempt::HandedBack { .. } => {
            let queued =
                crate::services::discord::queue_reactions::QUEUE_STANDALONE_PENDING_REACTION;
            let mark = super::queue_effects::add_queue_pending_reaction_self_healing;
            mark(ctx, data, channel, message, queued).await;
            let advance = crate::services::discord::advance_last_message_checkpoint;
            advance(shared, &data.provider, channel, message);
            if super::super::queue_status_presentation::queue_status_card_enabled() {
                let ack = super::queue_effects::render_visible_queued_ack;
                ack(ctx, data, channel, message, live.text, false).await;
            }
            return true;
        }
        // The owner already answered a failed write; an unknown one may have landed.
        InjectAttempt::HandbackFailed(reason) => {
            if reason != HANDBACK_NOT_WRITTEN {
                say(ctx, shared, channel, QUEUE_UNKNOWN_NOTICE).await;
            }
            return true;
        }
        // Nothing was recorded; the checkpoint stays so catch-up can judge the message.
        InjectAttempt::OwnerFailed { .. } => {
            say(ctx, shared, channel, UNCONFIRMED_NOTICE).await;
            return true;
        }
    };
    // The live checkpoint moves past the message as for any handled one.
    let advance = crate::services::discord::advance_last_message_checkpoint;
    advance(shared, &data.provider, channel, message);
    let target = TurnViewTarget::intake_user_message(channel, message);
    let identity = TurnViewIdentity::IntakeHttp(ctx.http.clone());
    let reconciler = &shared.turn_view_reconciler;
    let source = "busy_inject_reaction";
    if reaction == INJECTED_REACTION {
        reconciler
            .note_confirmed_injection(shared, &data.provider, target, identity)
            .await;
    } else {
        reconciler
            .note_untracked_reaction_added(shared, target, identity, reaction, source)
            .await;
    }
    if reaction == UNCONFIRMED_REACTION {
        say(ctx, shared, channel, UNCONFIRMED_NOTICE).await;
    }
    true
}

async fn say(
    ctx: &serenity::Context,
    shared: &std::sync::Arc<SharedData>,
    channel: ChannelId,
    text: &str,
) {
    crate::services::discord::discord_io::rate_limit_wait(shared, channel).await;
    let _ = channel.say(&ctx.http, text).await;
}

#[cfg(test)]
#[path = "busy_inject_test_support.rs"]
pub(crate) mod test_support;

#[cfg(test)]
#[path = "busy_inject/thread_host_tests.rs"]
mod thread_host_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_confirmed_adoption_may_defer_pending_view() {
        assert!(confirmed_owner_adoption(Ok(true)));
        assert!(!confirmed_owner_adoption(Ok(false)));
        assert!(!confirmed_owner_adoption(Err("queue unreadable".into())));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn adopt_error_keeps_busy_commit_mailbox() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let channel = ChannelId::new(8_113_114);
        let _gate = test_support::open_gate(channel.get());
        shared
            .mailbox(channel)
            .v2_adopt(
                crate::services::discord::runtime_store::discord_pending_queue_root()
                    .unwrap()
                    .join("foreign-queue.json"),
                "foreign".into(),
            )
            .await
            .unwrap();
        let data = Data {
            shared,
            provider: ProviderKind::Claude,
            token: "test-token".into(),
        };
        let mut message = serenity::Message::default();
        message.id = MessageId::new(8_113_114_001);
        message.channel_id = channel;
        message.content = "accepted seam fixture".into();
        let live = LiveText {
            channel_id: channel,
            parent: None,
            message: &message,
            author_is_allowed_automation: false,
            text: &message.content,
            reply_context: None,
            has_reply_boundary: false,
            uploads: &[],
            merge_consecutive: false,
        };
        use crate::services::discord::queue_io::input_ingress::{ADOPTS, adopt};
        let result = ADOPTS
            .scope(true, adopt(&data.shared, &data.provider, channel))
            .await;
        assert!(result.is_err(), "{result:?}");
        let options = ADOPTS.scope(true, queue_commit_options(&data, &live)).await;
        let ops =
            super::super::super::intake_queue_transaction::tests::committed_pending_ops(options)
                .await;
        assert_eq!(ops, [('📬', true)]);
    }

    /// A handback whose owner cannot be read has no originals to show, and says why.
    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn handback_originals_warns_when_the_owner_is_unreachable() {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let channel = ChannelId::new(8_516_101);
        shared.mailboxes.insert_reply_dropping_for_test(channel);
        let item =
            serde_json::json!({"author_id": 7, "message_id": 8_516_101_001u64, "text": "held"});
        let front = (None, serde_json::from_value(item).unwrap());
        let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let originals = {
            let _capture = warn_capture(&logs);
            handback_originals(&shared, channel, &front).await
        };
        shared.mailboxes.remove_fixture_for_test(channel);
        assert!(originals.is_empty());
        let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
        assert_eq!(
            logs.matches("busy handback originals unreadable").count(),
            1,
            "{logs}"
        );
    }

    /// WARN lines written on this thread into `logs` while the guard lives.
    #[cfg(unix)]
    fn warn_capture(
        logs: &std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    ) -> tracing::subscriber::DefaultGuard {
        crate::logging::test_capture::pin_callsite_interest();
        let logs = logs.clone();
        let fmt = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN);
        let sink = move || Sink(logs.clone());
        tracing::subscriber::set_default(fmt.with_writer(sink).finish())
    }

    #[cfg(unix)]
    struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    #[cfg(unix)]
    impl std::io::Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Only `*` or a list of channel ids opens the gate; anything unreadable keeps it shut.
    #[test]
    fn the_gate_opens_only_on_all_or_a_readable_channel_list() {
        let parsed = [
            None,
            Some(""),
            Some(" * "),
            Some("7, 8 9"),
            Some("7,x"),
            Some("all"),
        ]
        .map(parse);
        let listed = Gate::Channels([7, 8, 9].into_iter().collect());
        let expected = [
            Gate::Off,
            Gate::Off,
            Gate::All,
            listed,
            Gate::Off,
            Gate::Off,
        ];
        assert_eq!(parsed, expected);
    }
}

#[cfg(all(test, unix))]
mod payload_tests;
