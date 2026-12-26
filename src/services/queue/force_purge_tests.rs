use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use crate::services::discord::health::HealthRegistry;
use crate::services::provider::ProviderKind;
use crate::services::queue::force_purge_channel_mailbox;
use crate::services::turn_lifecycle::TurnLifecycleTarget;
use crate::services::turn_orchestrator::{
    ChannelMailboxRegistry, PendingQueueItem, QueuePersistenceContext, pending_queue_file_path,
};

struct EnvReset(Option<std::ffi::OsString>);

impl Drop for EnvReset {
    fn drop(&mut self) {
        match self.0.take() {
            Some(value) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", value) },
            None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
        }
    }
}

fn durable_item(channel: ChannelId, message_id: u64, text: &str) -> PendingQueueItem {
    serde_json::from_value(serde_json::json!({
        "author_id": 1, "channel_id": channel.get(), "message_id": message_id,
        "queued_generation": 5, "text": text
    }))
    .unwrap()
}

#[test]
fn force_purge_channel_mailbox_drains_queue_without_session_key() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    let temp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let provider = ProviderKind::Claude;
        for (id, token) in [(9270601, ""), (9270603, "force-purge-test")] {
            let channel_id = ChannelId::new(id);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let persistence = QueuePersistenceContext::new(&provider, token, None);
            handle
                .v2_ensure_channel(&persistence, channel_id)
                .await
                .unwrap();
            let item = durable_item(channel_id, 10, "stale queued prompt");
            handle.v2_admit_ticket(item, "first".into()).await.unwrap();
            let path = pending_queue_file_path(&provider, token, channel_id).unwrap();
            let before = std::fs::read(&path).unwrap();
            let target = TurnLifecycleTarget {
                provider: Some(provider.clone()),
                channel_id: Some(channel_id),
                tmux_name: String::new(),
            };
            let purged =
                force_purge_channel_mailbox(None::<&Arc<HealthRegistry>>, &target, None).await;
            if token.is_empty() && cfg!(unix) {
                assert_eq!(purged.map(|c| c.drained), Some(1));
                assert_eq!(handle.snapshot().await.queue_depth(), 0);
            } else {
                assert!(
                    purged.is_none()
                        || purged.is_some_and(|c| c.refused_reason.is_some() && c.drained == 0)
                );
                assert_eq!(std::fs::read(path).unwrap(), before);
                assert_eq!(handle.snapshot().await.queue_depth(), 1);
            }
        }
    });
}

#[test]
fn force_purge_reaches_queue_hydrated_by_dedup_replay() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    let temp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(9_270_602);
        let persistence = QueuePersistenceContext::new(&provider, "", None);
        let durable = durable_item(channel_id, 11, "hydrated stale prompt");
        let registry = ChannelMailboxRegistry::default();
        let old = registry.handle(channel_id);
        old.v2_ensure_channel(&persistence, channel_id).await.unwrap();
        old.v2_admit_ticket(durable.clone(), "durable".into()).await.unwrap();
        registry.remove_fixture_for_test(channel_id);
        let handle = registry.handle(channel_id);
        handle.v2_ensure_channel(&persistence, channel_id).await.unwrap();
        let replay = handle.v2_admit_ticket(durable, "durable".into()).await.unwrap();
        assert_eq!(replay, crate::services::turn_orchestrator::queued_head::v2::source_admission::Admitted::Duplicate);
        assert_eq!(handle.snapshot().await.queue_depth(), 1);
        assert!(ChannelMailboxRegistry::global_handle(channel_id).is_some());
        let target = TurnLifecycleTarget {
            provider: Some(provider),
            channel_id: Some(channel_id),
            tmux_name: String::new(),
        };
        let purged = force_purge_channel_mailbox(None::<&Arc<HealthRegistry>>, &target, None).await;
        if cfg!(unix) {
            assert_eq!(purged.map(|c| c.drained), Some(1));
            assert_eq!(handle.snapshot().await.queue_depth(), 0);
            assert!(handle.v2_request(|owner| Ok(owner.as_ref().unwrap().front().is_none())).await.unwrap());
        } else {
            assert!(purged.is_none());
            assert_eq!(handle.snapshot().await.queue_depth(), 1);
        }
    });
}

#[test]
fn queue_truth_purge_requires_a_complete_no_removal_witness() {
    use crate::services::turn_cancel_queue_guard::{
        CancelRemovalWitness, capture_queue_before_cancel, record_queue_loss_after_cancel,
    };
    use crate::services::turn_orchestrator::queued_head::root_test_support::{root, run};

    let _root = root();
    run(async {
        let provider = ProviderKind::Claude;
        let registry = ChannelMailboxRegistry::default();
        for (index, mode) in ["empty", "memory", "foreign", "unsupported"]
            .into_iter()
            .enumerate()
        {
            let channel = ChannelId::new(6_038_760 + index as u64);
            let handle = registry.handle(channel);
            let target = TurnLifecycleTarget {
                provider: Some(provider.clone()),
                channel_id: Some(channel),
                tmux_name: String::new(),
            };
            let capture = capture_queue_before_cancel(&target).await;
            if mode == "memory" {
                let persistence = QueuePersistenceContext::new(&provider, "", None);
                handle
                    .v2_ensure_channel(&persistence, channel)
                    .await
                    .unwrap();
                let late = durable_item(channel, 42, "late");
                handle.v2_admit_ticket(late, "late".into()).await.unwrap();
            } else if mode != "empty" {
                let path = pending_queue_file_path(&provider, "other", channel).unwrap();
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, b"[]").unwrap();
            }
            let purge =
                force_purge_channel_mailbox(None::<&Arc<HealthRegistry>>, &target, None).await;
            let witness = CancelRemovalWitness::Purge(purge);
            let loss = record_queue_loss_after_cancel(&target, &capture, witness).await;
            assert_eq!(
                loss.loss_recorded(),
                match mode {
                    "empty" => Some(true),
                    "memory" if cfg!(unix) => Some(false),
                    _ => None,
                },
                "{mode}"
            );
            if mode != "empty" && mode != "memory" {
                assert!(handle.v2_request(|slot| Ok(slot.is_none())).await.unwrap());
            }
            registry.remove_fixture_for_test(channel);
        }
    });
}

mod actorless_purge {
    use std::sync::{Arc, atomic::Ordering};

    use poise::serenity_prelude::{ChannelId, MessageId, UserId};

    use crate::services::discord::health::HealthRegistry;
    use crate::services::provider::{CancelToken, ProviderKind};
    use crate::services::queue::force_purge_channel_mailbox;
    use crate::services::turn_lifecycle::TurnLifecycleTarget;
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    use crate::services::turn_orchestrator::queued_head::{
        HeadPhase, QueueIdentity,
        root_test_support::{
            TOKEN, bytes, ctx, human, hydrate, path, plant_head, queue, root, run,
        },
    };

    #[test]
    fn an_actorless_force_purge_keeps_held_or_unreadable_snapshots() {
        let _root = root();
        run(async {
            let channel = ChannelId::new(6_813_171);
            let item = r#"{"author_id":7,"message_id":71,"text":"h"}"#;
            let identity = r#"{"primary":71,"queued_generation":5,"sources":[{"message_id":71,"queued_generation":5}]}"#;
            let unknown = format!(
                r#"{{"version":2,"items":[{item}],"retained_inputs":[],"head_injection":{{"identity":{identity},"original":{item},"phase":"unknown","attempt":null,"payload":null,"confirmation_deadline_ms":null}}}}"#
            );
            let terminal = format!(
                r#"{{"version":2,"items":[],"head_injection":null,"retained_inputs":[],"terminal_identities":[{{"identity":{identity},"settled_at_ms":1}}]}}"#
            );
            let base =
                crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
            let file = |token: &str| {
                base.join("claude")
                    .join(token)
                    .join(format!("{}.json", channel.get()))
            };
            for (token, body) in [
                ("unknown", unknown.as_str()),
                ("terminal", terminal.as_str()),
                ("legacy", "[]"),
                ("torn", r#"{"version":1,"items":["#),
                ("broken", "[{"),
            ] {
                std::fs::create_dir_all(file(token).parent().unwrap()).unwrap();
                std::fs::write(file(token), body).unwrap();
            }
            let target = TurnLifecycleTarget {
                provider: Some(ProviderKind::Claude),
                channel_id: Some(channel),
                tmux_name: String::new(),
            };
            let purged =
                force_purge_channel_mailbox(None::<&Arc<HealthRegistry>>, &target, None).await;
            assert!(purged.is_none());
            let kept = ["unknown", "terminal", "legacy", "torn"].map(|token| file(token).exists());
            assert_eq!(kept, [true, true, true, true]);
            assert_eq!(std::fs::read(file("broken")).unwrap(), b"[{");
        });
    }

    #[test]
    fn s2a_force_purge_refusal_does_not_finalize_a_cancelled_holder() {
        let _root = root();
        run(async {
            let channel = ChannelId::new(6_813_281);
            let handle = ChannelMailboxRegistry::default().handle(channel);
            let token = Arc::new(CancelToken::new());
            handle
                .restore_active_turn(token.clone(), UserId::new(9), MessageId::new(901))
                .await;
            let head = human(281, 7, "H");
            let items = [head, human(282, 8, "B")];
            plant_head(&ctx(), channel, &items, HeadPhase::Unknown, &[]);
            hydrate(&handle, ctx(), channel).await;
            token.cancelled.store(true, Ordering::Relaxed);
            let before = bytes(channel);
            let target = TurnLifecycleTarget {
                provider: Some(ProviderKind::Claude),
                channel_id: Some(channel),
                tmux_name: String::new(),
            };
            let key = format!("claude/{TOKEN}/test:inactive-fixture");
            assert!(
                force_purge_channel_mailbox(None::<&Arc<HealthRegistry>>, &target, Some(&key))
                    .await
                    .is_none()
            );
            assert_eq!(bytes(channel), before);
            assert_eq!(queue(&handle).await, [(281, "H".into()), (282, "B".into())]);
            assert!(Arc::ptr_eq(
                handle.snapshot().await.cancel_token.as_ref().unwrap(),
                &token
            ));
        });
    }

    #[test]
    fn s2a_actorless_purge_preserves_valid_unknown_and_terminal_namespaces() {
        let _root = root();
        run(async {
            let channel = ChannelId::new(6_813_291);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel);
            let head = human(291, 7, "H");
            let items = std::slice::from_ref(&head);
            plant_head(&ctx(), channel, items, HeadPhase::Unknown, &[]);
            hydrate(&handle, ctx(), channel).await;
            let unknown = bytes(channel);
            let terminal = serde_json::to_vec(&serde_json::json!({
                "version": 2, "items": [], "head_injection": null, "retained_inputs": [],
                "terminal_identities": [{"identity": QueueIdentity::of(&head), "settled_at_ms": 1}],
            }))
            .unwrap();
            let base = path(channel).parent().unwrap().parent().unwrap().to_owned();
            let file = |token: &str| base.join(token).join(format!("{}.json", channel.get()));
            let fixtures: [(&str, &[u8]); 4] = [
                ("terminal", &terminal),
                ("broken", b"[{"),
                ("torn", b"{\"version\":1,\"items\":["),
                ("legacy", b"[]"),
            ];
            for (token, body) in fixtures {
                std::fs::create_dir_all(file(token).parent().unwrap()).unwrap();
                std::fs::write(file(token), body).unwrap();
            }
            registry.remove_fixture_for_test(channel);
            assert!(ChannelMailboxRegistry::global_handle(channel).is_none());
            let target = TurnLifecycleTarget {
                provider: Some(ProviderKind::Claude),
                channel_id: Some(channel),
                tmux_name: String::new(),
            };
            let purged =
                force_purge_channel_mailbox(None::<&Arc<HealthRegistry>>, &target, None).await;
            assert!(purged.is_none());
            assert_eq!(bytes(channel), unknown);
            for (token, body) in fixtures {
                assert_eq!(std::fs::read(file(token)).unwrap(), body);
            }
            assert!(file("legacy").exists());
        });
    }
}
