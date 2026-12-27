use super::*;
use crate::services::discord::turn_presence::activity::tests::{
    Probe, claude, codex, codex_probe, prompt, strict_reading, write,
};
use crate::services::discord::turn_view_reconciler::{
    TurnViewDelivery, TurnViewIdentity, TurnViewOwner, TurnViewReconciler, TurnViewTarget,
    note_intake_turn_completed,
};
use crate::services::tui_o::turn_mode::TestConfirmation;
use poise::serenity_prelude::MessageId;
use serde_json::{Value, json};

fn target(channel: u64, message: u64) -> TurnViewTarget {
    TurnViewTarget::intake_user_message(ChannelId::new(channel), MessageId::new(message))
}

async fn inject(shared: &Arc<SharedData>, channel: u64, message: u64) {
    shared
        .turn_view_reconciler
        .note_busy_injected(
            shared,
            target(channel, message),
            TurnViewIdentity::Test("inject"),
            true,
        )
        .await;
}

async fn settled(shared: &SharedData, message: u64) {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if shared
                .turn_view_reconciler
                .ops()
                .iter()
                .any(|op| op.target.message_id.get() == message && op.emoji == '✅' && op.add)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("idle must add a completion checkmark to each immediate injection");
    assert!(
        shared
            .turn_view_reconciler
            .ops()
            .iter()
            .all(|op| { op.target.message_id.get() != message || op.emoji != '➕' || op.add }),
        "idle must preserve the immediate injection receipt"
    );
}

fn supervisor(shared: &Arc<SharedData>, channels: &[u64]) -> (Arc<Fake>, Supervisor<Fake>) {
    let fake = Fake::new(channels, BUSY);
    *lock(&fake.live_mailbox) = Some(shared.clone());
    let mut supervisor = Supervisor::new(fake.clone());
    for &channel in channels {
        supervisor.presence(channel);
    }
    (fake, supervisor)
}

#[tokio::test(flavor = "current_thread")]
async fn idle_completes_only_its_injections_and_preserves_anchor_and_queue_lifecycles() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let (a, b) = (7_269_001, 7_269_002);
    let ids = [
        1515631448300000000,
        1515631448300000001,
        1515631448300000002,
    ];
    let anchor = target(a, 1515631448300000010);
    let queued = target(a, 1515631448300000011);
    let queued_running = target(a, 1515631448300000012);
    let synthetic = target(a, 1515631448300000013);
    let reconciler = &shared.turn_view_reconciler;
    let owner = TurnViewOwner::for_message(anchor.channel_id, anchor.message_id, 1);
    for item in [anchor, synthetic] {
        assert!(
            reconciler
                .note_turn_started(
                    &shared,
                    item,
                    owner.clone(),
                    TurnViewIdentity::Test("ordinary"),
                    "fixture",
                )
                .await
        );
    }
    for item in [queued, queued_running] {
        assert!(
            reconciler
                .note_queue_marker_added(
                    &shared,
                    item,
                    owner.clone(),
                    TurnViewIdentity::Test("ordinary"),
                    '📬',
                    "fixture",
                )
                .await
        );
    }
    assert!(
        reconciler
            .note_turn_started(
                &shared,
                queued_running,
                owner.clone(),
                TurnViewIdentity::Test("ordinary"),
                "fixture_dispatch",
            )
            .await
    );
    for (channel, message) in [(a, ids[0]), (a, ids[1]), (b, ids[2])] {
        inject(&shared, channel, message).await;
    }
    let start = reconciler.ops().len();
    let (fake, supervisor) = supervisor(&shared, &[a, b]);
    supervisor.tick(Instant::now()).await;
    fake.set(a, UNKNOWN);
    supervisor.tick(Instant::now()).await;
    assert_eq!(
        reconciler.ops().len(),
        start,
        "busy and unknown preserve injection marks"
    );
    fake.set(a, IDLE);
    supervisor.tick(Instant::now()).await;
    settled(&shared, ids[0]).await;
    settled(&shared, ids[1]).await;
    let mut changed: Vec<_> = reconciler.ops()[start..]
        .iter()
        .map(|op| {
            (
                op.target.channel_id.get(),
                op.target.message_id.get(),
                op.emoji,
                op.add,
            )
        })
        .collect();
    changed.sort_unstable();
    let mut expected: Vec<_> = ids[..2].iter().map(|&id| (a, id, '✅', true)).collect();
    expected.sort_unstable();
    assert_eq!(
        changed, expected,
        "idle must touch only this channel's listed message ids"
    );
    assert!(
        note_intake_turn_completed(
            &shared,
            &Arc::new(poise::serenity_prelude::Http::new("test-token")),
            anchor.channel_id,
            anchor.message_id,
            1,
            "fixture_complete",
        )
        .await
    );
    assert!(
        reconciler
            .ops()
            .iter()
            .any(|op| op.target == anchor && op.emoji == '✅' && op.add)
    );
    let before_b = reconciler.ops().len();
    fake.set(b, IDLE);
    supervisor.tick(Instant::now()).await;
    settled(&shared, ids[2]).await;
    assert_eq!(
        reconciler.ops().len(),
        before_b + 1,
        "the other channel retains its own list"
    );
    assert!(
        reconciler
            .ops()
            .iter()
            .filter(|op| op.target.message_id.get() == ids[2])
            .all(|op| op.target.channel_id.get() == b),
        "another channel's injection must complete in its own channel"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn an_injection_mark_added_after_idle_publication_finishes_on_the_next_existing_observation()
{
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = 7_269_003;
    let message = 1515631448300000020;
    let (fake, supervisor) = supervisor(&shared, &[channel]);
    fake.set(channel, IDLE);
    supervisor.tick(Instant::now()).await;
    inject(&shared, channel, message).await;
    assert_eq!(shared.turn_view_reconciler.ops().len(), 1);
    supervisor.tick(Instant::now()).await;
    settled(&shared, message).await;
    assert_eq!(shared.turn_view_reconciler.ops().len(), 2);
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn an_aborted_turn_discards_its_injection_without_a_completion_checkmark() {
    use crate::services::discord::turn_presence::activity::tests::{
        claude, end, prompt, strict_reading, write,
    };
    use serde_json::json;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let transcript = tempfile::tempdir().unwrap();
    let (probe, path) = claude(
        transcript.path(),
        &[
            prompt("A"),
            json!({"type":"queue-operation","operation":"enqueue","content":"B"}),
            json!({"type":"queue-operation","operation":"remove","reason":"absorbed_mid_turn","content":"B"}),
            json!({"type":"attachment","attachment":{"type":"queued_command","prompt":"B","commandMode":"prompt","origin":{"kind":"human"},"humanTurn":true}}),
        ],
    );
    strict_reading(&probe);
    assert_eq!(probe.run_jobs(), 1);
    assert_eq!(strict_reading(&probe).observed.activity, Activity::Busy);

    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = 7_269_008;
    let message = 1515631448300000040;
    let (fake, supervisor) = supervisor(&shared, &[channel]);
    inject(&shared, channel, message).await;
    write(
        &path,
        &[json!({"type":"user","message":{"content":"[Request interrupted by user]"}})],
    );
    let aborted = strict_reading(&probe);
    assert_eq!(aborted.observed.activity, Activity::Idle);
    assert!(aborted.closed_boundary().unwrap().aborted);
    *lock(&fake.reader) = Some(Arc::new(move |_| strict_reading(&probe)));

    let owners = Arc::strong_count(&shared);
    supervisor.tick(Instant::now()).await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while Arc::strong_count(&shared) != owners {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("idle reaction cleanup must finish");
    assert_eq!(
        shared
            .turn_view_reconciler
            .pending_injected_count(ChannelId::new(channel)),
        0
    );
    let initial_ops = shared.turn_view_reconciler.ops();
    assert_eq!(
        initial_ops
            .iter()
            .map(|op| (op.emoji, op.add))
            .collect::<Vec<_>>(),
        [('➕', true)]
    );

    let next_message = message + 1;
    write(&path, &[prompt("C")]);
    inject(&shared, channel, next_message).await;
    supervisor.tick(Instant::now()).await;
    write(&path, &[end()]);
    supervisor.tick(Instant::now()).await;
    settled(&shared, next_message).await;
    assert_eq!(
        shared
            .turn_view_reconciler
            .ops()
            .iter()
            .filter(|op| op.target == target(channel, message))
            .count(),
        1
    );
}

#[tokio::test(flavor = "current_thread")]
async fn idle_retries_each_failed_reaction_once_then_discards_the_list() {
    use TurnViewDelivery::{Delivered, Failed, FailedPermanent};

    for (channel, message, deliveries, completion_attempts) in [
        (
            7_269_004,
            1515631448300000030,
            vec![Failed, Failed, Delivered],
            2,
        ),
        (
            7_269_006,
            1515631448300000031,
            vec![Delivered, Failed, Failed],
            2,
        ),
        (
            7_269_007,
            1515631448300000032,
            vec![Delivered, FailedPermanent],
            1,
        ),
    ] {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().turn_view_reconciler =
            TurnViewReconciler::with_test_deliveries(deliveries);
        inject(&shared, channel, message).await;
        let (fake, supervisor) = supervisor(&shared, &[channel]);
        fake.set(channel, IDLE);
        let owners = Arc::strong_count(&shared);
        let cleanup = async || {
            supervisor.tick(Instant::now()).await;
            tokio::time::timeout(Duration::from_secs(2), async {
                while Arc::strong_count(&shared) != owners {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("idle reaction cleanup must finish");
        };

        cleanup().await;
        let reconciler = &shared.turn_view_reconciler;
        assert_eq!(
            reconciler.pending_injected_count(ChannelId::new(channel)),
            0
        );
        let ops = reconciler.ops();
        let expected: Vec<_> = std::iter::once(('➕', true))
            .chain(std::iter::repeat_n(('✅', true), completion_attempts))
            .collect();
        assert_eq!(
            ops.iter().map(|op| (op.emoji, op.add)).collect::<Vec<_>>(),
            expected,
            "failed completion must leave the injection receipt in place"
        );
        cleanup().await;
        assert_eq!(reconciler.ops(), ops, "no further retries after cleanup");
    }
}

fn fixture(text: &str) -> Vec<Value> {
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn finished() -> Vec<Value> {
    let rows =
        include_str!("../../../../tests/fixtures/claude_compact/local-command-2.1.322.jsonl");
    fixture(rows)
}

fn rejected(output: &str) -> Vec<Value> {
    let rows = include_str!("../../../../tests/fixtures/claude_compact/rejected-2.1.358.jsonl");
    fixture(&rows.replace("Not enough messages to compact.", output))
}

async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

async fn posted(
    channel: u64,
    (probe, path): (Probe, std::path::PathBuf),
    asked: bool,
    rows: &[Value],
) -> Vec<String> {
    let _confirmed = TestConfirmation::new(channel);
    probe.settle();
    let probe = Arc::new(probe);
    let fake = Fake::new(&[channel], BUSY);
    let read = probe.clone();
    *lock(&fake.reader) = Some(Arc::new(move |_| strict_reading(&read)));
    let mut supervisor = Supervisor::new(fake.clone());
    supervisor.presence(channel);
    supervisor.tick(Instant::now()).await;
    if asked {
        expect_compact_end(channel, true);
    }
    supervisor.tick(Instant::now()).await;
    settle().await;
    assert!(fake.notices().is_empty());
    write(&path, rows);
    for _ in 0..3 {
        supervisor.tick(Instant::now()).await;
        settle().await;
    }
    lock(&PRESENCE).remove(&channel);
    fake.notices().into_iter().map(|(_, text)| text).collect()
}

#[tokio::test]
async fn each_requested_compact_reports_its_recorded_end_once() {
    let (done, failed, cancelled) = (
        "압축을 마쳤어요.",
        "압축하지 못했어요.",
        "압축이 취소됐어요.",
    );
    let root = tempfile::tempdir().unwrap();
    let mut auto = finished();
    auto[0]["compactMetadata"]["trigger"] = json!("auto");
    let end = json!({"type":"system","subtype":"turn_duration"});
    for (index, asked, rows, expected) in [
        (0, true, finished(), vec![done]),
        (
            1,
            true,
            rejected("Not enough messages to compact."),
            vec![failed],
        ),
        (2, true, rejected("Compaction canceled."), vec![cancelled]),
        (3, false, finished(), vec![]),
        (4, true, auto[..2].to_vec(), vec![]),
    ] {
        let probe = claude(
            &root.path().join(index.to_string()),
            &[prompt("a"), end.clone()],
        );
        let told = posted(6_270_000 + index, probe, asked, &rows).await;
        assert_eq!(told, expected, "claude {index}");
    }
    let compacted = json!({"type":"compacted","payload":{"turn_id":"c"}});
    for (index, mut rows, expected) in [
        (0, vec![compacted, codex("task_complete", "c")], done),
        (1, vec![codex("task_complete", "c")], failed),
        (2, vec![codex("turn_aborted", "c")], cancelled),
    ] {
        let dir = root.path().join(format!("codex{index}"));
        std::fs::create_dir_all(&dir).unwrap();
        let before = [codex("task_started", "a"), codex("task_complete", "a")];
        let probe = codex_probe(&dir, &before);
        rows.insert(0, codex("task_started", "c"));
        let told = posted(6_270_010 + index, probe, true, &rows).await;
        assert_eq!(told, [expected], "codex {index}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_compact_end_is_posted_after_the_last_typing() {
    let channel = 6_270_020;
    let _confirmed = TestConfirmation::new(channel);
    let root = tempfile::tempdir().unwrap();
    let (probe, path) = claude(root.path(), &[prompt("a")]);
    write(&path, &[json!({"type":"system","subtype":"turn_duration"})]);
    probe.settle();
    let probe = Arc::new(probe);
    let fake = Fake::new(&[channel], BUSY);
    let read = probe.clone();
    *lock(&fake.reader) = Some(Arc::new(move |_| strict_reading(&read)));
    let run = supervise(&fake);
    wait(1).await;
    expect_compact_end(channel, true);
    let mut rows = finished();
    let output = rows.split_off(4);
    write(&path, &rows);
    wait(TYPING_EVERY.as_secs() * 2).await;
    assert!(fake.typed_secs(channel).len() > 1);
    assert!(fake.notices().is_empty());
    write(&path, &output);
    wait(60).await;
    run.abort();
    let notices = fake.notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].1, "압축을 마쳤어요.");
    assert!(
        fake.typed_secs(channel)
            .iter()
            .all(|typed| *typed <= notices[0].0)
    );
    lock(&PRESENCE).remove(&channel);
}
