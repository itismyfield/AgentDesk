//! A live arrival the input owner left Pending is recovered by the real catch-up sweep under the
//! same ticket and the same stored original, though catch-up renders the message differently.
use super::*;
use crate::services::cluster::intake_turn::IntakeRequest;
use crate::services::discord::TurnKind;
use crate::services::discord::queue_io::input_owner::ingress::{self, Intake};
use crate::services::discord::runtime_store::durable_probe::{Plan, Step, Watch};
#[path = "queue_notice_reuse_tests.rs"]
mod queue_notice_reuse_tests;

fn live_request(
    channel_id: ChannelId,
    message_id: MessageId,
    reply: Option<&str>,
) -> IntakeRequest {
    IntakeRequest {
        intake_outbox_id: None,
        channel_id,
        user_msg_id: message_id,
        source_message_ids: vec![],
        busy_followup_retry_user_msg_id: message_id,
        request_owner: serenity::UserId::new(HUMAN_ID),
        request_owner_name: "human".into(),
        user_text: format!("request {}", message_id.get()),
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        merge_consecutive: true,
        reply_context: reply.map(str::to_string),
        has_reply_boundary: reply.is_some(),
        dm_hint: None,
        turn_kind: TurnKind::Foreground,
        preserve_on_cancel: true,
    }
}

async fn snapshot(fx: &Fixture, channel_id: ChannelId) -> serde_json::Value {
    let handle = fx.shared.mailbox(channel_id);
    let read = handle.v2_request(|slot| slot.as_ref().ok_or("no owner")?.json());
    read.await.unwrap()
}

async fn adopted(fx: &Fixture, channel: ChannelId) -> bool {
    let handle = fx.shared.mailbox(channel);
    handle.v2_request(|slot| Ok(slot.is_some())).await.unwrap()
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn boot_live_pending_auto_reset_catch_up_commits_once_and_preserves_metadata() {
    use crate::services::discord::queue_io::input_owner::admission::{AdmissionState, status};
    let fx = Fixture::new().await;
    let channel = ChannelId::new(7_835_001);
    let generation = crate::services::discord::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "7").unwrap();
    let path = write_v2_queue(&fx, channel, id(1, 700));
    let mut seed: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    seed["items"] = serde_json::json!([]);
    seed["namespace"] = serde_json::json!(format!("claude/{}", fx.shared.token_hash));
    seed["terminal_identities"] = serde_json::json!([{
        "identity":{"primary":id(1, 700).get(),"queued_generation":7,
            "sources":[{"message_id":id(1, 700).get(),"queued_generation":7}]},
        "settled_at_ms":chrono::Utc::now().timestamp_millis() as u64}]);
    std::fs::write(&path, seed.to_string()).unwrap();
    let seeded = std::fs::read(&path).unwrap();
    let http = Arc::new(serenity::Http::new("unit-test-token"));
    let stale = crate::services::discord::runtime_bootstrap::restore_queued_and_inflight_for_tests(
        &http,
        &fx.shared,
        &fx.provider,
    )
    .await;
    assert!(stale.is_empty());
    // A terminal identity is delivered history: boot leaves the file to the next input's owner.
    assert!(!adopted(&fx, channel).await, "boot adopted settled history");
    assert_eq!(std::fs::read(&path).unwrap(), seeded);
    // The untouched file is adopted on demand, as ingress does for the channel's next input.
    let namespace = format!("claude/{}", fx.shared.token_hash);
    let handle = fx.shared.mailbox(channel);
    handle.v2_ensure(path.clone(), namespace).await.unwrap();
    let metadata = snapshot(&fx, channel).await["terminal_identities"].clone();
    assert_eq!(metadata, seed["terminal_identities"]);
    let (checkpoint, q) = (id(1, 600), id(2, 150));
    let request = live_request(channel, q, Some("original quoted line"));
    let watch = Watch::new(
        &path,
        Plan {
            fail: vec![Step::ParentSync],
            ..Default::default()
        },
    );
    let intake = ingress::intake(
        &fx.shared,
        &fx.provider,
        &request,
        vec!["original local upload".into()],
        ingress::IntakeSource::Live,
    )
    .await;
    let Some(Intake::Pending(pending)) = intake else {
        panic!("live intake must leave a stored original");
    };
    drop(watch);
    let before_reset = std::fs::read(&path).unwrap();
    let runtime_root = path.ancestors().nth(4).unwrap();
    let output = std::process::Command::new("python3")
        .current_dir(crate::runtime_layout::REPO_ROOT)
        .args([
            "-c",
            r#"
import sys
import types
from pathlib import Path
# Reset does not parse scenarios; keep this bridge independent of the optional YAML parser.
sys.modules['yaml'] = types.ModuleType('yaml')
sys.path.insert(0, 'scripts/e2e')
from tui_relay.test_channel_reset import ResetServer, driver
with ResetServer(sys.argv[2], herdr=True) as api:
    driver.reset_channel_state(base_url=api.base_url, channel_id=api.channel,
                               runtime_root=Path(sys.argv[1]), provider='claude')
"#,
        ])
        .arg(runtime_root)
        .arg(channel.get().to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "reset failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before_reset,
        "reset must preserve the owner's exact snapshot"
    );
    fx.seed_checkpoint(channel, checkpoint);
    let api = StrictApi::new(&fx.shared).with_history(
        channel,
        vec![own_reply(channel, checkpoint), human(channel, q)],
    );
    fx.sweep(&api).await;
    let state = snapshot(&fx, channel).await;
    assert_eq!(
        status(&fx.shared.mailbox(channel), &pending.0).await,
        Ok(AdmissionState::Committed)
    );
    assert_eq!(state["admission_sequence"], 1);
    let receipts = state["admission_receipts"].as_array().unwrap();
    assert_eq!(receipts.len(), 1);
    let items = state["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["message_id"], q.get());
    assert!(
        items[0]["reply_context"]
            .as_str()
            .unwrap()
            .contains("original quoted line")
    );
    assert_eq!(
        items[0]["pending_uploads"],
        serde_json::json!(["original local upload"])
    );
    assert_eq!(state["terminal_identities"], metadata);
    assert_eq!(api.enqueue_log(), vec![(q.get(), true, None)]);
    fx.sweep(&api).await;
    assert_eq!(
        snapshot(&fx, channel).await,
        state,
        "a repeated catch-up cannot duplicate the original or ticket"
    );
}

/// A V2 queue file as a forward binary leaves it, holding `held` queued for a V2-capable binary.
fn write_v2_queue(fx: &Fixture, channel_id: ChannelId, held: MessageId) -> std::path::PathBuf {
    write_v2_file(fx, channel_id, [held], [], [])
}

/// A V2 queue file with queued and retained (owed) inputs and a settled (delivered) history.
fn write_v2_file<const Q: usize, const R: usize, const S: usize>(
    fx: &Fixture,
    channel_id: ChannelId,
    queued: [MessageId; Q],
    retained: [MessageId; R],
    settled: [MessageId; S],
) -> std::path::PathBuf {
    use serde_json::json;
    let path = crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("claude")
        .join(&fx.shared.token_hash)
        .join(format!("{channel_id}.json"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let item = |held: &MessageId| {
        json!({"author_id":HUMAN_ID,"message_id":held.get(),"channel_id":channel_id.get(),
        "source_message_ids":[held.get()],"queued_generation":7,"text":format!("request {}", held.get())})
    };
    let identity = |held: &MessageId| {
        json!({"primary":held.get(),"queued_generation":7,
        "sources":[{"message_id":held.get(),"queued_generation":7}]})
    };
    let retained = retained.iter().map(|held| {
        json!({"input":{"identity":identity(held),
        "original":item(held),"phase":"unknown","attempt":null,"payload":null,
        "confirmation_deadline_ms":null},"reason":{"kind":"unconfirmed"},
        "notice":{"kind":"unconfirmed","enqueued":false}})
    });
    let settled = settled
        .iter()
        .map(|held| json!({"identity":identity(held),"settled_at_ms":1}));
    let snapshot = json!({"version":2,"items":queued.iter().map(item).collect::<Vec<_>>(),
        "head_injection":null,"retained_inputs":retained.collect::<Vec<_>>(),
        "terminal_identities":settled.collect::<Vec<_>>(),"namespace":fx.shared.token_hash});
    std::fs::write(&path, snapshot.to_string()).unwrap();
    path
}

/// A message a V2 queue holds is known to the real catch-up sweep: it is not taken again, and the
/// frontier stays before it, as for any queued input this binary did not run.
#[tokio::test(flavor = "current_thread")]
async fn catch_up_never_retakes_a_message_a_v2_queue_holds() {
    for held_visible_at in [0, 1] {
        let fx = Fixture::new().await;
        let channel_id = ChannelId::new(7_272_504);
        let (checkpoint, q) = (id(1, 600), id(2, 150));
        fx.seed_checkpoint(channel_id, checkpoint);
        let path = write_v2_queue(&fx, channel_id, q);
        let before = std::fs::read(&path).unwrap();
        let api = StrictApi::new(&fx.shared)
            .with_history(channel_id, vec![own_reply(channel_id, checkpoint)])
            .arriving_at(held_visible_at, human(channel_id, q));
        fx.sweep(&api).await;
        let fetches = api.fetch_log();
        assert_eq!(fetches[0].2.contains(&q.get()), held_visible_at == 0);
        assert!(fetches[1].1.cursor.is_none());
        assert!(fetches[1].2.contains(&q.get()));
        assert_eq!(
            api.enqueue_log(),
            Vec::<EnqueueRecord>::new(),
            "the V2 file keeps it"
        );
        assert_eq!(
            fx.surfaces(channel_id),
            (Some(checkpoint.get()), Some(checkpoint.get()))
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

fn write_v2_retained_unsent<const Q: usize>(
    fx: &Fixture,
    channel: ChannelId,
    held: MessageId,
    queued: [MessageId; Q],
    notice: (&str, bool),
) -> std::path::PathBuf {
    use serde_json::json;
    let path = write_v2_file(fx, channel, queued, [held], []);
    let mut state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let entry = &mut state["retained_inputs"][0];
    entry["input"]["phase"] = json!("reserved");
    entry["reason"] = json!({"kind":"rejected","reason":"start_rejected: fixture"});
    entry["disposition"] = json!("known_not_sent");
    entry["notice"] = json!({"kind":notice.0,"enqueued":notice.1});
    std::fs::write(&path, state.to_string()).unwrap();
    path
}

#[tokio::test(flavor = "current_thread")]
async fn catch_up_does_not_reinject_told_retained_input_at_300_seconds() {
    use crate::services::discord::catch_up::clock::CatchUpClock;
    use crate::services::discord::catch_up::scan_progress::{self, Origin};

    struct At(chrono::DateTime<chrono::Utc>, Instant);
    impl CatchUpClock for At {
        fn sample(&self) -> (chrono::DateTime<chrono::Utc>, Instant) {
            (self.0, self.1)
        }
    }

    let fx = Fixture::new().await;
    let channel = ChannelId::new(8_467_003);
    let (before, held) = (id(1, 600), id(2, 300));
    fx.seed_checkpoint(channel, before);
    scan_progress::advance(
        &fx.provider,
        channel,
        before.get(),
        Origin::ObservedFrontier,
    );
    let path = write_v2_retained_unsent(&fx, channel, held, [], ("retained_retry_required", true));
    let saved = std::fs::read(&path).unwrap();
    let clock = At(
        *held.created_at() + chrono::Duration::seconds(300),
        Instant::now(),
    );
    let api = StrictApi::new(&fx.shared).with_history(channel, vec![human(channel, held)]);
    run_catch_up_sweep(CatchUpDeps::new(&api, &fx.shared, &fx.provider).with_clock(&clock)).await;

    assert_phase1_read(&api, after(before), &[held]);
    assert!(
        api.enqueue_log().is_empty(),
        "no attempt to reinject the input"
    );
    assert_eq!(scan_progress::read(&fx.provider, channel), Some(held.get()));
    assert_eq!(std::fs::read(path).unwrap(), saved);
}

#[tokio::test(flavor = "current_thread")]
async fn outside_owner_commits_and_resets_refuse_stale_intake() {
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    use sha2::{Digest, Sha256};
    let fx = Fixture::new().await;
    let generation = crate::services::discord::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "7").unwrap();
    for reset in [false, true] {
        let logs = LogWriter::capture();
        let channel = ChannelId::new(if reset { 7_676_521 } else { 7_676_520 });
        let path = write_v2_queue(&fx, channel, id(1, 700));
        let a = fx.shared.mailbox(channel);
        a.v2_adopt(path.clone(), fx.shared.token_hash.clone())
            .await
            .unwrap();
        let expected = std::fs::read(&path).unwrap();
        if reset {
            std::fs::write(&path, "[]").unwrap();
        } else {
            let b = ChannelMailboxRegistry::default();
            let b = b.handle(channel);
            assert!(!a.same_actor(&b));
            b.v2_adopt(path.clone(), fx.shared.token_hash.clone())
                .await
                .unwrap();
            let original = ingress::original(
                &fx.provider,
                channel,
                None,
                &queued_intervention(id(2, 500), 0),
            )
            .unwrap();
            let admitted = original.admit(&b).await;
            assert!(
                matches!(
                    admitted,
                    crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(
                        _
                    )
                ),
                "{admitted:?}"
            );
        }
        let actual = std::fs::read(&path).unwrap();
        assert_ne!(actual, expected);
        let request = live_request(channel, id(3, 150), None);
        let refused = ingress::intake(
            &fx.shared,
            &fx.provider,
            &request,
            vec![],
            ingress::IntakeSource::Live,
        )
        .await;
        assert!(
            matches!(refused, Some(Intake::Rejected(ref error))
            if error.contains("snapshot changed outside owner")),
            "{refused:?}"
        );
        let (checkpoint, q) = (id(4, 300), id(5, 150));
        fx.seed_checkpoint(channel, checkpoint);
        let api = StrictApi::new(&fx.shared).with_history(
            channel,
            vec![own_reply(channel, checkpoint), human(channel, q)],
        );
        fx.sweep(&api).await;
        assert_eq!(api.enqueue_log(), vec![(q.get(), false, None); 2]);
        assert_eq!(
            fx.surfaces(channel),
            (Some(checkpoint.get()), Some(checkpoint.get()))
        );
        assert_eq!(std::fs::read(&path).unwrap(), actual);
        let captured = logs.finish();
        let diagnostics: Vec<_> = captured
            .lines()
            .filter(|line| line.contains("queued input owner snapshot observation"))
            .collect();
        let adoptions: Vec<_> = diagnostics
            .iter()
            .filter(|line| line.contains("observation=\"adopt\""))
            .map(|line| {
                line.split_whitespace()
                    .find_map(|field| field.strip_prefix("owner_incarnation="))
                    .unwrap()
            })
            .collect();
        assert_eq!(adoptions.len(), if reset { 1 } else { 2 });
        assert_eq!(
            adoptions.iter().collect::<HashSet<_>>().len(),
            adoptions.len()
        );
        let conflicts: Vec<_> = diagnostics
            .iter()
            .filter(|line| line.contains("observation=\"cas_mismatch\""))
            .collect();
        assert_eq!(
            conflicts.len(),
            3,
            "live and both catch-up phases refuse the stale owner"
        );
        for line in conflicts {
            let fields: HashMap<_, _> = line
                .split_whitespace()
                .filter_map(|field| field.split_once('='))
                .collect();
            assert_eq!(
                fields["namespace_sha256"],
                hex::encode(Sha256::digest(fx.shared.token_hash.as_bytes()))
            );
            assert_eq!(
                fields["path_sha256"],
                hex::encode(Sha256::digest(path.as_os_str().as_encoded_bytes()))
            );
            assert_eq!(fields["owner_pid"], std::process::id().to_string());
            assert_eq!(fields["owner_incarnation"], adoptions[0]);
            uuid::Uuid::parse_str(fields["owner_incarnation"]).unwrap();
            assert!(fields["last_success_sequence"].parse::<u64>().unwrap() > 0);
            assert_eq!(
                fields["expected_sha256"],
                hex::encode(Sha256::digest(&expected))
            );
            assert_eq!(
                fields["actual_sha256"],
                hex::encode(Sha256::digest(&actual))
            );
            assert_eq!(fields["candidate_sha256"].len(), 64);
            assert!(
                fields["candidate_sha256"]
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit())
            );
            assert_eq!(fields["expected_bytes"], expected.len().to_string());
            assert_eq!(fields["actual_bytes"], actual.len().to_string());
            assert!(fields["candidate_bytes"].parse::<usize>().unwrap() > 0);
            assert!(!line.contains(path.to_str().unwrap()));
            assert!(!line.contains(&fx.shared.token_hash));
            assert!(!line.contains("already queued") && !line.contains("request "));
        }
        for line in diagnostics {
            eprintln!("{line}");
        }
        eprintln!(
            "REPRO_{} expected_sha256={} actual_sha256={} writer={}",
            if reset { "C" } else { "B" },
            hex::encode(Sha256::digest(expected)),
            hex::encode(Sha256::digest(actual)),
            if reset {
                "test std::fs::write([])"
            } else {
                "registry B Owner::commit"
            }
        );
    }
}
