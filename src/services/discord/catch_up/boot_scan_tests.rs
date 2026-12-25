use super::*;
use crate::services::discord::catch_up::{boot_catch_up_with_api, scan_progress};
use crate::services::discord::runtime_bootstrap::register_candidates;

fn gateway(
    channels: &[(ChannelId, Option<MessageId>)],
    threads: &[(ChannelId, Option<MessageId>)],
) -> serenity::cache::Cache {
    let listed = |kind: u8, entries: &[(ChannelId, Option<MessageId>)]| {
        entries
            .iter()
            .map(|(channel, last)| {
                serde_json::json!({
                    "id": channel.to_string(), "guild_id": "42000", "type": kind,
                    "name": "listed", "position": 0, "permission_overwrites": [],
                    "last_message_id": last.map(|id| id.to_string()),
                })
            })
            .collect::<Vec<_>>()
    };
    let mut guild = serde_json::to_value(serenity::model::guild::Guild::default()).unwrap();
    guild["id"] = serde_json::json!("42000");
    guild["channels"] = listed(0, channels).into();
    guild["threads"] = listed(11, threads).into();
    let mut event: serenity::model::event::GuildCreateEvent =
        serde_json::from_value(guild).unwrap();
    let cache = serenity::cache::Cache::new();
    cache.update(&mut event);
    cache
}

async fn boot(fx: &Fixture, api: &StrictApi, gateway: &serenity::cache::Cache) {
    let http = Arc::new(serenity::Http::new("Bot test-token"));
    let restored = std::future::ready(());
    boot_catch_up_with_api(
        &http,
        gateway,
        &fx.shared,
        &fx.provider,
        register_candidates,
        api,
        restored,
    )
    .await;
}

fn fetched(api: &StrictApi) -> HashSet<ChannelId> {
    api.fetch_log().into_iter().map(|entry| entry.0).collect()
}

async fn settled_channels(
    provider: ProviderKind,
    channels: &[ChannelId],
) -> (Fixture, MessageId, MessageId) {
    let mut fx = Fixture::new().await;
    fx.provider = provider;
    fx.restart().await;
    let (first, last) = (id(1, 200), id(2, 100));
    let mut api = StrictApi::new(&fx.shared);
    for &channel in channels {
        fx.seed_checkpoint(channel, first);
        api = api.with_history(
            channel,
            vec![own_reply(channel, first), own_reply(channel, last)],
        );
    }
    boot(&fx, &api, &gateway(&[], &[])).await;
    assert_eq!(fetched(&api), channels.iter().copied().collect());
    fx.restart().await;
    (fx, first, last)
}

#[tokio::test(flavor = "current_thread")]
async fn restart_fetches_only_channels_whose_gateway_number_moved_or_is_missing() {
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let [idle, thread, changed, moved_thread, unnumbered] =
            [1, 2, 3, 4, 5].map(|n| ChannelId::new(10_968_000 + n));
        let all = [idle, thread, changed, moved_thread, unnumbered];
        let (fx, first, last) = settled_channels(provider, &all).await;
        let (missed, missed_in_thread) = (id(3, 40), id(4, 30));
        let mut api = StrictApi::new(&fx.shared);
        for channel in all {
            api = api.with_history(
                channel,
                vec![own_reply(channel, first), own_reply(channel, last)],
            );
        }
        api = api
            .with_history(changed, vec![human(changed, missed)])
            .with_history(moved_thread, vec![human(moved_thread, missed_in_thread)]);
        let gateway = gateway(
            &[
                (idle, Some(last)),
                (changed, Some(missed)),
                (unnumbered, None),
            ],
            &[(thread, Some(last)), (moved_thread, Some(missed_in_thread))],
        );

        boot(&fx, &api, &gateway).await;

        assert_eq!(
            fetched(&api),
            HashSet::from([changed, moved_thread, unnumbered])
        );
        let mut inputs = accepted(&api);
        inputs.sort_unstable();
        assert_eq!(inputs, [missed.get(), missed_in_thread.get()]);
        assert!(!fx.shared.channel_restart_recovery_pending(idle));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn restart_rescans_when_progress_is_damaged_a_retry_is_owed_or_the_last_boot_failed() {
    let [damaged, owed, limited] = [1, 2, 3].map(|n| ChannelId::new(10_968_100 + n));
    let (mut fx, first, last) =
        settled_channels(ProviderKind::Claude, &[damaged, owed, limited]).await;
    let missed = id(3, 40);
    let progress = checkpoint_path(fx.root.path(), &fx.provider, damaged)
        .with_file_name(format!("{damaged}.sweep.json"));
    assert_eq!(scan_progress::read(&fx.provider, damaged), Some(last.get()));
    std::fs::write(progress, "{").unwrap();
    let gateway = gateway(
        &[
            (damaged, Some(last)),
            (owed, Some(last)),
            (limited, Some(missed)),
        ],
        &[],
    );
    let mut refused = StrictApi::new(&fx.shared);
    refused.fetch_failure = Some((false, "429 Too Many Requests".into()));
    boot(&fx, &refused, &gateway).await;
    assert!(accepted(&refused).is_empty());

    fx.restart().await;
    fx.shared
        .catch_up_retry_pending
        .insert(owed, new_retry_state(first.get()));
    let mut api = StrictApi::new(&fx.shared);
    for channel in [damaged, owed, limited] {
        api = api.with_history(
            channel,
            vec![own_reply(channel, first), own_reply(channel, last)],
        );
    }
    let api = api.with_history(limited, vec![human(limited, missed)]);
    boot(&fx, &api, &gateway).await;

    assert_eq!(fetched(&api), HashSet::from([damaged, owed, limited]));
    assert_eq!(accepted(&api), [missed.get()]);
}
