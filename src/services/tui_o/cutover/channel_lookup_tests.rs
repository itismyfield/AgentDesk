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

#[test]
fn nested_channel_and_lookup_overrides_restore_outer_scope() {
    let _outer_boot = test_override::force_channels(&[(41, ClaudeTui)]);
    let _outer_lookups = test_override::force_channel_lookups();
    install("claude", Ok(Some(discord(42, 41))));
    let outer = channel_lookup("claude").unwrap();
    {
        let _inner_boot = test_override::force_channels(&[(61, CodexTui)]);
        let _inner_lookups = test_override::force_channel_lookups();
        assert_eq!(boot_snapshot().unwrap().kind(61), Some(CodexTui));
        assert_eq!(boot_snapshot().unwrap().kind(41), None);
        assert!(channel_lookup("claude").is_none());
        install("codex", Ok(Some(discord(62, 61))));
        assert!(channel_lookup("codex").is_some());
    }
    assert_eq!(boot_snapshot().unwrap().kind(41), Some(ClaudeTui));
    assert_eq!(boot_snapshot().unwrap().kind(61), None);
    assert!(Arc::ptr_eq(&outer, &channel_lookup("claude").unwrap()));
    assert!(channel_lookup("codex").is_none());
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
    let route = for_input_placement("codex", 72).await;
    assert!(
        matches!(route, IntakeRoute::Hold(ref detail) if detail.contains("provider=codex")),
        "{route:?}"
    );
    assert!(boot.unresolved_child(72).is_some());
    assert_eq!(calls(&[other]), [0]);
}

#[tokio::test]
async fn checked_thread_relation_is_independent_of_writer_selection() {
    use crate::services::session_host::surface_policy::{Relation, relation};
    use crate::services::session_host::thread_host::{PolicyHost, parent_policy};
    use poise::serenity_prelude::ChannelType;

    let _hosts = crate::config::session_hosts::force_for_test(Some("node"), &[(80, "node")]);
    let _boot = test_override::force_channels(&[(81, ClaudeTui)]);
    let boot = boot_snapshot().unwrap();
    let _lookups = test_override::force_channel_lookups();
    install("claude", Err("Missing Access".into()));

    for (channel, parent, has_writer) in [(82, 80, false), (83, 81, true)] {
        assert_eq!(
            record_thread_child(&discord(channel, parent), false),
            has_writer
        );
        assert_eq!(relation(channel), Relation::Child { parent });
        assert_eq!(boot.hosts_output(channel), has_writer);
        assert_eq!(claude_thread::launch_policy(channel).is_some(), has_writer);
        let mut missing_parent = discord(channel, parent);
        missing_parent.parent_id = None;
        assert!(!record_thread_child(&missing_parent, false));
        assert_eq!(relation(channel), Relation::Child { parent });
        assert_eq!(boot.hosts_output(channel), has_writer);
    }
    assert!(matches!(
        parent_policy(82),
        PolicyHost::Hosted {
            via_parent: Some(80),
            ..
        }
    ));
    assert_eq!(parent_policy(83), PolicyHost::Unconfigured);

    boot.reserve_boot_children(&[(86, 81)]);
    let mut text = discord(85, 81);
    text.kind = ChannelType::Text;
    assert!(!record_thread_child(&text, false));
    assert!(record_thread_child_by_id(85, 81).await.is_err());
    assert!(record_thread_child_by_id(81, 81).await.is_err());
    for channel in [81, 85, 86] {
        assert_eq!(relation(channel), Relation::NotChild);
        assert_eq!(parent_policy(channel), PolicyHost::Unconfigured);
    }

    assert!(record_thread_child_by_id(84, 81).await.is_err());
    assert!(!record_thread_child(&discord(82, 81), false));
    for channel in [82, 84] {
        assert_eq!(relation(channel), Relation::Unresolved);
        assert!(matches!(parent_policy(channel), PolicyHost::Unknown(_)));
        assert!(!boot.hosts_output(channel));
    }
}

#[test]
fn every_writer_observation_refuses_only_lost_custody_and_intake_checks_agree() {
    use crate::services::cluster::intake_router_hook::TransientIntake::ExecutionRead;
    use crate::services::tui_o::{ownership::GatewayOwnership::*, writer::host::WriterState};
    use intake_route::{Claim, Observed};
    let owned = Owned { epoch: 1 };
    let executing = ExecutionOwned {
        epoch: 1,
        generation: 1,
    };
    let claims = [
        Claim::NoSnapshot,
        Claim::OtherKind,
        Claim::Foreign,
        Claim::Home,
        Claim::Prelaunch,
        Claim::Reading,
        Claim::Unverified,
        Claim::OtherIdentity,
    ]
    .into_iter()
    .chain([owned, executing, Unknown, Lost].map(Claim::Permitted));
    let mut wrong = Vec::new();
    for claim in claims {
        for gateway in [owned, Unknown, Lost] {
            for writer in [
                WriterState::Absent,
                WriterState::Starting,
                WriterState::Ready,
                WriterState::Down,
                WriterState::Failed,
            ] {
                let seen = Observed {
                    gateway,
                    writer,
                    claim,
                };
                let reading = matches!(claim, Claim::Reading | Claim::Permitted(Unknown));
                let local = matches!(
                    claim,
                    Claim::Home
                        | Claim::Prelaunch
                        | Claim::Permitted(Owned { .. } | ExecutionOwned { .. })
                );
                let entitled = gateway != Lost
                    && writer != WriterState::Failed
                    && (reading || (local && writer != WriterState::Down));
                let (wait, hold) = (seen.wait(), seen.hold());
                if hold.is_ok() != entitled
                    || wait.is_some() != entitled
                    || (reading && entitled && wait != Some(ExecutionRead))
                {
                    wrong.push(format!("{seen:?} wait={wait:?} hold={hold:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
}
