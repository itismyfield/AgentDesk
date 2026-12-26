use super::*;
use crate::services::discord::turn_presence::activity::unbound::live::fixture_tests::Rig;
use crate::services::discord::turn_presence::supervisor::tests::LiveSupervisor;
use crate::services::turn_orchestrator::test_support::admit_v2_fixture;
use crate::services::turn_orchestrator::{Intervention, InterventionMode};
use poise::serenity_prelude::{MessageId, UserId};

fn large_transcript(path: &Path) {
    let file = std::fs::File::create(path).unwrap();
    let mut file = std::io::BufWriter::new(file);
    let row = format!("{}\n", json!({"type":"summary","summary":"x".repeat(8192)}));
    let mut written = 0;
    while written <= MAX_TRANSCRIPT_BYTES {
        file.write_all(row.as_bytes()).unwrap();
        written += row.len() as u64;
    }
    writeln!(file, "{}", prompt("large-current")).unwrap();
    writeln!(file, "{}", end()).unwrap();
    file.flush().unwrap();
    assert!(std::fs::metadata(path).unwrap().len() > MAX_TRANSCRIPT_BYTES);
}

fn queued(id: u64) -> Intervention {
    Intervention {
        author_id: UserId::new(7),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: 1,
        source_message_ids: Vec::new(),
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: format!("eligible {id}"),
        mode: InterventionMode::Soft,
        created_at: Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

#[tokio::test(flavor = "current_thread")]
async fn s1_large_default_limits_reads_idle_and_wakes_exact_head() {
    for (index, large) in [false, true].into_iter().enumerate() {
        let rig = Rig::new(69_182_200 + index as u64, true, false)
            .await
            .with_owner_wake_probe();
        let shared = rig.shared.clone();
        let channel = rig.channel;
        let provider = ProviderKind::Claude;
        let path = rig.root.path().join(format!("{channel}.jsonl"));
        if large {
            large_transcript(&path);
        } else {
            write(&path, &[prompt("control"), end()]);
        }
        let _turn = rig.bind_transcript(&provider, &path).await;
        assert_eq!(
            settled_reason(&shared, &provider, channel.get()).await,
            "closed"
        );
        let first = channel.get() + 1_000_000;
        let context =
            crate::services::discord::queue_persistence_context(&shared, &provider, channel);
        let mailbox = shared.mailbox(channel);
        for id in [first, first + 1] {
            admit_v2_fixture(&mailbox, channel, queued(id), &context)
                .await
                .unwrap();
        }
        if large {
            assert_eq!(
                settled_reason(&shared, &provider, channel.get()).await,
                "closed"
            );
        }
        let supervisor = LiveSupervisor::new(shared.clone(), provider.clone(), channel.get());
        supervisor.tick().await;
        assert_eq!(supervisor.woken_head(), Some(first));
        let disk = crate::services::turn_orchestrator::read_channel_queue(
            &provider,
            &shared.token_hash,
            channel,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            disk.items.iter().map(|i| i.message_id).collect::<Vec<_>>(),
            vec![first, first + 1]
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn s1_unbound_restored_owner_without_core_is_not_idle() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let root = tempfile::tempdir().unwrap();
    let _binding = BindingRoot::enter(root.path());
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = ChannelId::new(69_181_002);
    let provider = ProviderKind::Claude;
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(channel.get());
    let path = root.path().join("s1-restored.jsonl");
    write(&path, &[prompt("prior"), end()]);
    crate::services::discord::turn_presence::activity::tests::log_turn_source(
        &provider,
        channel.get(),
        "s1-restored",
        "archived",
        &path,
    );
    assert!(!shared.core.lock().await.sessions.contains_key(&channel));
    let observed = activity_now(&shared, &provider, channel).await;
    assert_eq!(
        observed.activity,
        Activity::Unknown,
        "a watcher-less channel needs complete absence evidence"
    );
}
