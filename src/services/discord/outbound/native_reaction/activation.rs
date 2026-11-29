//! Drive native reaction work from the Claude sweeper and coalesced publication hints.

use super::{recover, settle, store};
use crate::services::{
    discord::{SharedData, outbound::o_writer_io::GatewayPort, runtime_store, serenity},
    provider::ProviderKind,
    tui_input::human_frame::history::v2::Registry,
};
use futures::{StreamExt, stream};
use std::{
    collections::BTreeSet,
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::Duration,
};
use tokio::{sync::Notify, time::Instant};

const PROOF_TIMEOUT: Duration = Duration::from_secs(10);
const POST_SETTLE_DELAY: Duration = Duration::from_millis(250);
const MAX_WAKE_CHANNELS: usize = 4096;
static WAKE_CHANNELS: LazyLock<Mutex<BTreeSet<u64>>> = LazyLock::new(Mutex::default);
static WAKE: Notify = Notify::const_new();

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

#[cfg(unix)]
pub(in crate::services::discord) async fn capture(
    shared: &Arc<SharedData>,
    evidence: &crate::services::tui_o::writer::input_facts::native::Evidence,
) {
    let (Some(root), Some(episode)) = (
        runtime_store::agentdesk_root(),
        evidence.ticket.owning_episode.as_ref(),
    ) else {
        return;
    };
    let (channel, primary) = (evidence.ticket.channel_id, episode.user_message_id);
    let Some(captured) = super::super::super::turn_view_reconciler::capture_intake_pending(
        shared,
        serenity::ChannelId::new(channel),
        serenity::MessageId::new(primary),
        "native_reaction_capture",
    )
    .await
    else {
        return;
    };
    let Some(work) = store::Work::from_evidence(evidence, now_ms(), Some(captured), false) else {
        return;
    };
    let result = tokio::task::spawn_blocking(move || store::create(&root, &work))
        .await
        .map_err(|error| error.to_string())
        .and_then(|result| result);
    if let Err(error) = result {
        tracing::warn!(channel_id = channel, user_msg_id = primary, %error, "native reaction fast capture failed");
    }
}

pub(in crate::services::discord) fn wake(channel: u64) {
    let mut channels = WAKE_CHANNELS.lock().unwrap_or_else(PoisonError::into_inner);
    if channels.len() < MAX_WAKE_CHANNELS && channels.insert(channel) {
        WAKE.notify_one();
    }
}

pub(in crate::services::discord) async fn wait_for_tick(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    interval: Duration,
) {
    if *provider != ProviderKind::Claude {
        tokio::time::sleep(interval).await;
        return;
    }
    let until = Instant::now() + interval;
    loop {
        tokio::select! {
            biased;
            () = tokio::time::sleep_until(until) => return,
            () = WAKE.notified() => {}
        }
        // The writer appends its Posted evidence after the transport returns.
        tokio::time::sleep_until(until.min(Instant::now() + POST_SETTLE_DELAY)).await;
        let channels =
            std::mem::take(&mut *WAKE_CHANNELS.lock().unwrap_or_else(PoisonError::into_inner));
        if !channels.is_empty() {
            run(http, shared, false, Some(channels)).await;
        }
    }
}

pub(in crate::services::discord) async fn tick(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    recover_due: bool,
) {
    if *provider == ProviderKind::Claude {
        run(http, shared, recover_due, None).await;
    }
}

async fn run(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    recover_due: bool,
    channels: Option<BTreeSet<u64>>,
) {
    let Some(root) = runtime_store::agentdesk_root() else {
        return;
    };
    let publication_hint = channels.is_some();
    let now = now_ms();
    let scan_root = root.clone();
    let paths = tokio::task::spawn_blocking(move || {
        if false
            && recover_due
            && let Err(error) =
                Registry::runtime().and_then(|registry| recover::scan(&scan_root, &registry, now))
        {
            tracing::warn!(%error, "native reaction recovery scan failed");
        }
        match channels {
            Some(channels) => store::live_in_channels(&scan_root, channels),
            None => store::maintain(&scan_root, now),
        }
    })
    .await;
    let paths = match paths {
        Ok(Ok(paths)) if paths.is_empty() => return,
        Ok(Ok(paths)) => paths,
        Ok(Err(error)) => {
            tracing::warn!(%error, "native reaction work listing failed");
            return;
        }
        Err(error) => {
            tracing::warn!(%error, "native reaction work listing task failed");
            return;
        }
    };
    let bot = match shared.http.cached_serenity_ctx.get() {
        Some(ctx) => ctx.cache.current_user().id.get(),
        None => match tokio::time::timeout(PROOF_TIMEOUT, http.get_current_user()).await {
            Ok(Ok(user)) => user.id.get(),
            _ => return,
        },
    };
    let port = GatewayPort::new(http.clone(), bot);
    let (root, port) = (&root, &port);
    stream::iter(paths).for_each_concurrent(8, |path| async move {
        let deadline = Instant::now() + PROOF_TIMEOUT;
        if let Err(error) =
            settle::advance(root, &path, shared, port, now, deadline, publication_hint).await
        {
            tracing::warn!(path = %path.display(), %error, "native reaction work advance failed");
        }
    }).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock::{
        self, BOT_ID, DiscordMockState,
    };
    use crate::services::tui_o::writer::{DiscordPort, PostOutcome};

    #[tokio::test]
    async fn gateway_publication_wakes_only_for_created_post() {
        const CHANNEL: u64 = 851_003_000_000_231;
        let discord = DiscordMockState::new();
        discord.allow_channel(CHANNEL);
        let (proxy, _, server) = discord_mock::start(discord.clone()).await;
        let http = serenity::HttpBuilder::new("fixture-token")
            .proxy(proxy)
            .ratelimiter_disabled(true)
            .build();
        let port = GatewayPort::new(Arc::new(http), BOT_ID);
        let take_wake = || WAKE_CHANNELS.lock().unwrap().remove(&CHANNEL);
        assert!(!take_wake(), "a fresh channel has no pending wake");

        discord.refuse_message_writes(true);
        let refused = port.post(CHANNEL, "body".into()).await;
        assert!(matches!(refused, PostOutcome::Refused(403)));
        assert!(!take_wake(), "a refused post must not enqueue a wake");

        discord.refuse_message_writes(false);
        let created = port.post(CHANNEL, "body".into()).await;
        server.abort();
        assert!(matches!(created, PostOutcome::Created(_)));
        assert!(
            take_wake(),
            "a successful GatewayPort post wakes its channel"
        );
    }
}
