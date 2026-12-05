use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn discord(channel: u64, parent: u64) -> poise::serenity_prelude::GuildChannel {
    serde_json::from_value(serde_json::json!({
        "id": channel.to_string(), "parent_id": parent.to_string(), "type": 11, "name": "fixture"
    }))
    .unwrap()
}

fn install(
    provider: &str,
    read: Result<Option<poise::serenity_prelude::GuildChannel>, String>,
) -> Arc<AtomicUsize> {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    install_channel_lookup(
        provider,
        Arc::new(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            let read = read.clone();
            Box::pin(async move { read })
        }),
    );
    calls
}

fn calls(counts: &[Arc<AtomicUsize>]) -> Vec<usize> {
    counts
        .iter()
        .map(|count| count.load(Ordering::SeqCst))
        .collect()
}

#[tokio::test]
async fn thread_lookup_uses_parent_boot_provider_regardless_of_install_order() {
    for (kind, provider) in [(ClaudeTui, "claude"), (CodexTui, "codex")] {
        for order in [
            ["antigravity", "codex", "claude"],
            ["claude", "codex", "antigravity"],
        ] {
            let _boot = test_override::force_channels(&[(41, kind)]);
            let _lookups = test_override::force_channel_lookups();
            let counts: Vec<_> = order
                .iter()
                .map(|name| {
                    install(
                        name,
                        if *name == provider {
                            Ok(Some(discord(42, 41)))
                        } else {
                            Err("Missing Access".into())
                        },
                    )
                })
                .collect();
            assert_eq!(record_thread_child_by_id(42, 41).await, Ok(true));
            assert_eq!(
                calls(&counts),
                order.map(|name| usize::from(name == provider))
            );
            assert_eq!(
                boot_snapshot().unwrap().child(42).unwrap().unwrap().kind,
                kind
            );
        }
    }
}

#[tokio::test]
async fn missing_parent_provider_never_uses_another_bot() {
    let _boot = test_override::force_channels(&[(61, ClaudeTui)]);
    let _lookups = test_override::force_channel_lookups();
    let other = install("codex", Ok(Some(discord(62, 61))));
    let error = record_thread_child_by_id(62, 61).await.unwrap_err();
    assert!(error.contains("provider=claude"), "{error}");
    assert!(boot_snapshot().unwrap().child(62).is_none());
    assert_eq!(calls(&[other]), [0]);
}

#[tokio::test]
async fn missing_placement_provider_keeps_reservation_and_never_uses_another_bot() {
    use super::intake_route::{IntakeRoute, for_input_placement};
    let _boot = test_override::force_channels(&[(71, ClaudeTui)]);
    let boot = boot_snapshot().unwrap();
    boot.reserve_boot_children(&[(72, 71)]);
    let _lookups = test_override::force_channel_lookups();
    let other = install("claude", Ok(Some(discord(72, 71))));
    // Placement's provider takes precedence even when a different parent provider is installed.
    let route = for_input_placement("codex", 72).await;
    assert!(
        matches!(route, IntakeRoute::Hold(ref detail) if detail.contains("provider=codex")),
        "{route:?}"
    );
    assert!(boot.unresolved_child(72).is_some());
    assert_eq!(calls(&[other]), [0]);
}

#[test]
fn checked_thread_relation_is_independent_of_writer_selection() {
    use crate::services::session_host::surface_policy::{Relation, relation};
    use crate::services::session_host::thread_host::{PolicyHost, parent_policy};
    use poise::serenity_prelude::{Channel, ChannelType};

    let _boot = test_override::force_channels(&[(81, ClaudeTui)]);
    let boot = boot_snapshot().unwrap();
    boot.reserve_boot_children(&[(86, 81)]);
    assert_eq!(relation(86), Relation::NotChild);
    assert_eq!(parent_policy(86), PolicyHost::Tmux);

    assert!(record_discord_channel_read(81, Err("Missing Access".into())).is_err());
    assert_eq!(parent_policy(81), PolicyHost::Tmux);

    let mut text = discord(85, 81);
    text.kind = ChannelType::Text;
    for (channel, read, expected, writer_policy) in [
        (
            82,
            Ok(Channel::Guild(discord(82, 80))),
            Relation::Child { parent: 80 },
            false,
        ),
        (
            83,
            Ok(Channel::Guild(discord(83, 81))),
            Relation::Child { parent: 81 },
            true,
        ),
        (
            84,
            Err("Missing Access".to_owned()),
            Relation::Unresolved,
            false,
        ),
        (85, Ok(Channel::Guild(text)), Relation::NotChild, false),
    ] {
        assert_eq!(
            record_discord_channel_read(channel, read.as_ref().map_err(Clone::clone)).is_err(),
            read.is_err()
        );
        assert_eq!(relation(channel), expected, "channel {channel}");
        assert_eq!(
            boot.hosts_output(channel),
            writer_policy,
            "channel {channel}"
        );
        assert_eq!(
            claude_thread::launch_policy(channel).is_some(),
            writer_policy
        );
    }

    for channel in [83, 85] {
        let before = relation(channel);
        assert!(record_discord_channel_read(channel, Err("Missing Access".into())).is_err());
        assert_eq!(relation(channel), before);
        assert_eq!(parent_policy(channel), PolicyHost::Tmux);
    }
    assert_eq!(
        record_discord_channel_read(82, Ok(&Channel::Guild(discord(82, 81)))),
        Ok(false)
    );
    assert_eq!(relation(82), Relation::Unresolved);
    assert!(!boot.hosts_output(82));
}
