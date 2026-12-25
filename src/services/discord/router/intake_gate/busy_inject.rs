use std::collections::HashSet;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId};

use crate::services::discord::inject_disposition;
use crate::services::discord::turn_view_reconciler::{TurnViewIdentity, TurnViewTarget};
use crate::services::discord::{Data, SharedData};
use crate::services::provider::ProviderKind;

/// `ADK_BUSY_INJECT_DISCORD_CHANNELS` opens busy-turn injection of admitted Discord text, read
/// once per process: `*` or channel ids split by commas or spaces, threads of a listed channel too.
const DISCORD_INJECT_ENV: &str = "ADK_BUSY_INJECT_DISCORD_CHANNELS";

const UNCONFIRMED_NOTICE: &str =
    "❓ 보낸 글이 전달됐는지 확인하지 못했습니다. 중복이면 무시하세요.";

enum BusyOffer {
    Joined,
    Held,
}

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

fn allows<G: std::borrow::Borrow<Gate>>(
    channel: u64,
    platform_has_flock: bool,
    source: impl FnOnce() -> G,
) -> bool {
    platform_has_flock
        && match source().borrow() {
            Gate::Off => false,
            Gate::All => true,
            Gate::Channels(ids) => ids.contains(&channel),
        }
}

fn listed(channel: u64, platform_has_flock: bool) -> bool {
    let source = || {
        static PROCESS: std::sync::OnceLock<Gate> = std::sync::OnceLock::new();
        PROCESS.get_or_init(|| parse(std::env::var(DISCORD_INJECT_ENV).ok().as_deref()))
    };
    #[cfg(any(test, feature = "test-support"))]
    let source = test_support::gate_source(source);
    allows(channel, platform_has_flock, source)
}

/// Whether the gate lists `channel`, or the parent of thread `channel`. Never on Windows, whose
/// provider file has no flock.
fn listed_target(channel: ChannelId, parent: Option<ChannelId>) -> bool {
    let is_listed = |channel: ChannelId| listed(channel.get(), !cfg!(windows));
    is_listed(channel) || parent.is_some_and(is_listed)
}

/// Whether the queued head may be offered to the running pane, Herdr-hosted ones included.
pub(in crate::services::discord) fn queued_head_covers(
    channel: ChannelId,
    parent: Option<ChannelId>,
) -> bool {
    listed_target(channel, parent)
}

/// Re-read the exact waiting front and its merged originals before publishing a handback.
#[cfg(unix)]
pub(in crate::services::discord::router) async fn handback_originals(
    shared: &SharedData,
    channel: ChannelId,
    front: &crate::services::discord::queue_io::input_owner::drive::Front,
) -> Vec<crate::services::turn_orchestrator::PendingQueueItem> {
    let front = front.clone();
    shared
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
        .await
        .unwrap_or_default()
}

/// Whether a thread may take a message its gated parent passed on; a parent injection that owns
/// or ended it blocks the promotion, and an allowed one records the thread's intake.
pub(super) fn thread_may_take(
    provider: &ProviderKind,
    parent: ChannelId,
    message: MessageId,
) -> bool {
    if !queued_head_covers(parent, None) {
        return true;
    }
    inject_disposition::promote_thread(provider, message, Instant::now())
}

/// Whether a live arrival on a gated channel was already taken by an injection, so intake ends
/// it without a reaction, checkpoint or notice.
pub(super) fn already_taken(
    provider: &ProviderKind,
    channel: ChannelId,
    parent: Option<ChannelId>,
    message: MessageId,
) -> bool {
    if !queued_head_covers(channel, parent) {
        return false;
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    inject_disposition::taken(provider, message, now_ms, Instant::now())
}

/// One live message as intake read it.
pub(super) struct LiveText<'a> {
    pub(super) channel_id: ChannelId,
    /// The message; a handback's queue entry carries its id and author, and the paste names the
    /// author as Discord shows them.
    pub(super) message: &'a serenity::Message,
    pub(super) verified_human_origin: bool,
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
        && !shared.channel_restart_recovery_pending(live.channel_id)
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
            Upload::Staged(reference) => u64::from(reference.source_count),
        })
        .sum();
    (completed != live.message.attachments.len() as u64).then_some("uploads_not_ready")
}

fn body(live: &LiveText<'_>, uploads: &[String]) -> String {
    let message = live.message;
    let nick = message.member.as_ref().and_then(|m| m.nick.as_deref());
    let name = crate::services::tui_input::human_frame::display_name(
        nick,
        message.author.global_name.as_deref(),
        &message.author.name,
    );
    let body = super::super::message_handler::render_input_chunks(
        uploads,
        live.reply_context.map(str::to_string),
        live.text.to_string(),
    );
    super::super::input_payload::steering_frame("discord", message.author.id.get(), name, &body)
}

pub(super) async fn offered(ctx: &serenity::Context, data: &Data, live: &LiveText<'_>) -> bool {
    #[cfg(unix)]
    if let Some(offer) = acp_steer::offer(data, live).await {
        settle(ctx, data, live, offer).await;
        return true;
    }
    false
}

async fn settle(ctx: &serenity::Context, data: &Data, live: &LiveText<'_>, offer: BusyOffer) {
    let shared = &data.shared;
    let (channel, message) = (live.channel_id, live.message.id);
    match offer {
        BusyOffer::Held => say(ctx, shared, channel, UNCONFIRMED_NOTICE).await,
        BusyOffer::Joined => {
            inject_disposition::record_observed(&data.provider, channel, message).await;
            let advance = crate::services::discord::advance_last_message_checkpoint;
            advance(shared, &data.provider, channel, message);
            let target = TurnViewTarget::intake_user_message(channel, message);
            let identity = TurnViewIdentity::IntakeHttp(ctx.http.clone());
            shared
                .turn_view_reconciler
                .note_confirmed_injection(shared, &data.provider, target, identity)
                .await;
        }
    }
}

async fn say(
    ctx: &serenity::Context,
    shared: &std::sync::Arc<SharedData>,
    channel: ChannelId,
    text: &str,
) {
    crate::services::discord::discord_io::rate_limit_wait(shared, channel).await;
    let _ = crate::services::discord::http::send_channel_message(&ctx.http, channel, text).await;
}

#[cfg(any(test, feature = "test-support"))]
#[path = "busy_inject_test_support.rs"]
pub(crate) mod test_support;

#[cfg(test)]
mod tests {
    use super::*;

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
        let channels = Gate::Channels([7, 8, 9].into_iter().collect());
        let expected = [
            Gate::Off,
            Gate::Off,
            Gate::All,
            channels,
            Gate::Off,
            Gate::Off,
        ];
        assert_eq!(parsed, expected);
        for gate in &parsed {
            assert!(!allows(7, false, || gate));
        }
        assert!(allows(7, true, || &parsed[2]));
        assert!(allows(7, true, || &parsed[3]));
        assert!(!allows(7, true, || &parsed[4]));

        let (a, b) = (9_106_018_201, 9_106_018_202);
        let outer = test_support::open_gate(a);
        let other = test_support::open_gate(b);
        let inner = test_support::open_gate(a);
        assert!(listed(a, true));
        assert!(!listed(a, false));
        drop(inner);
        assert!(listed(a, true));
        drop(outer);
        assert!(!listed(a, true));
        assert!(listed(b, true));
        drop(other);
        assert!(!listed(b, true));
    }
}

#[cfg(all(test, unix))]
pub(in crate::services::discord::router) mod payload_tests;

#[cfg(unix)]
pub(in crate::services::discord::router) mod acp_steer;
