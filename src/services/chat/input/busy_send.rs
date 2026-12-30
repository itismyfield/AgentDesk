use std::collections::HashSet;

use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::provider::ProviderKind;
use crate::services::chat::Data;
use crate::services::chat::SharedData;
use crate::services::chat::marks::{TurnViewIdentity, TurnViewTarget};
use crate::services::chat::runtime_store::dispatched;

const DISCORD_INJECT_ENV: &str = "ADK_BUSY_INJECT_DISCORD_CHANNELS";

pub(in crate::services::chat::input) const UNCONFIRMED_NOTICE: &str =
    "❓ 보낸 글이 전달됐는지 확인하지 못했습니다. 중복이면 무시하세요.";

pub use live::{BusyOffer, LiveText};
#[derive(Debug, PartialEq, Eq)]
enum Gate {
    Off,
    All,
    Channels(HashSet<u64>),
}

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

fn listed_target(channel: ChannelId, parent: Option<ChannelId>) -> bool {
    let is_listed = |channel: ChannelId| listed(channel.get(), !cfg!(windows));
    is_listed(channel) || parent.is_some_and(is_listed)
}

pub(in crate::services::chat) fn queued_head_covers(
    channel: ChannelId,
    parent: Option<ChannelId>,
) -> bool {
    listed_target(channel, parent)
}

#[cfg(unix)]
pub(in crate::services::chat::input) async fn handback_originals(
    shared: &SharedData,
    channel: ChannelId,
    front: &crate::services::chat::queue::input_owner::drive::Front,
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

pub fn thread_may_take(provider: &ProviderKind, parent: ChannelId, message: MessageId) -> bool {
    !already_taken(provider, parent, None, message)
}

pub fn already_taken(
    provider: &ProviderKind,
    channel: ChannelId,
    parent: Option<ChannelId>,
    message: MessageId,
) -> bool {
    queued_head_covers(channel, parent) && dispatched::joined(provider, message)
}

#[path = "busy_send/live"]
mod live {
    use crate::domain::ids::{ChannelId, MessageId, UserId};
    use crate::services::chat::SharedData;
    use std::sync::atomic::Ordering::Relaxed;
    pub enum BusyOffer {
        Joined,
        Held,
    }

    pub struct LiveText<'a> {
        pub channel_id: ChannelId,
        pub message_id: MessageId,
        pub author_id: UserId,
        pub author_is_bot: bool,
        pub author_name: &'a str,
        pub attachments: usize,
        pub verified_human_origin: bool,
        pub text: &'a str,
        pub reply_context: Option<&'a str>,
        pub has_reply_boundary: bool,
        pub uploads: &'a [crate::services::cluster::attachment_transfer::uploads::Upload],
        pub merge_consecutive: bool,
    }

    pub(super) fn offerable(live: &LiveText<'_>, shared: &SharedData) -> bool {
        let restart = &shared.restart;
        (!live.text.trim().is_empty() || !live.uploads.is_empty())
            && !crate::services::chat::actions::is_text_command(live.text)
            && !shared.channel_restart_recovery_pending(live.channel_id)
            && !restart.restart_pending.load(Relaxed)
            && !restart.shutting_down.load(Relaxed)
    }

    pub(super) fn readiness(live: &LiveText<'_>) -> Option<&'static str> {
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
        (completed != live.attachments as u64).then_some("uploads_not_ready")
    }

    pub(super) fn body(live: &LiveText<'_>, uploads: &[String]) -> String {
        let body = super::super::super::start::render_input_chunks(
            uploads,
            live.reply_context.map(str::to_string),
            live.text.to_string(),
        );
        super::super::super::input_payload::steering_frame(
            "discord",
            live.author_id.get(),
            live.author_name,
            &body,
        )
    }
}
pub async fn offered((receiver, data): (&Data, &Data), live: &LiveText<'_>) -> bool {
    let p = data.provider.as_str();
    if let Some(pool) = &data.shared.pg_pool
        && !crate::db::agents::channel_snapshot(pool, live.channel_id.get())
            .await
            .is_ok_and(|s| {
                crate::db::agents::allows_channel_input(&s, p)
                    && s["reset"][p] != true
                    && s["read"][p]["from"].is_null()
            })
    {
        return false;
    }
    if let Some(offer) = acp_steer::offer(data, live).await {
        settle((receiver, data), live, offer).await;
        return true;
    }
    false
}

pub async fn settle((receiver, data): (&Data, &Data), live: &LiveText<'_>, offer: BusyOffer) {
    let shared = &data.shared;
    let (channel, message) = (live.channel_id, live.message_id);
    match offer {
        BusyOffer::Held => {
            let _ = shared.say(channel, UNCONFIRMED_NOTICE, true).await;
        }
        BusyOffer::Joined => {
            shared
                .confirm_discord_injection(Some(receiver), channel, message)
                .await;
        }
    }
}

impl SharedData {
    pub(in crate::services::chat::input) async fn confirm_discord_injection(
        &self,
        receiver: Option<&Data>,
        channel: ChannelId,
        message: MessageId,
    ) {
        if let Some(receiver) = receiver {
            receiver.checkpoint(channel, message);
        } else {
            crate::services::chat::advance_last_message_checkpoint(
                self,
                &self.provider,
                channel,
                message,
            );
        }
        let target = TurnViewTarget::intake_user_message(channel, message);
        let identity = TurnViewIdentity::IntakeShared;
        self.turn_view_reconciler
            .note_confirmed_injection(self, &self.provider, target, identity)
            .await;
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "busy_send_test_support.rs"]
pub mod test_support;

#[cfg(test)]
#[path = "busy_send/tests"]
mod tests {
    use super::*;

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

#[path = "busy_send/acp_steer.rs"]
pub mod acp_steer;

#[cfg(all(any(test, feature = "test-support"), unix))]
#[path = "busy_send/payload_tests.rs"]
pub mod payload_tests;
