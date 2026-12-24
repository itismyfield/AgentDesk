//! The greeting's permit takes the execution its own launch recorded before creating it as its
//! own, after a reboot too, and still refuses any other live execution.
use super::*;
use crate::services::discord::queue_io::input_owner::drive::claim_turn;
use crate::services::turn_orchestrator::{
    ChannelMailboxRegistry, PendingQueueItem, RESTART_SEED_SOURCE,
};
use serde_json::json;

/// The greeting's stored context as a new process reads it, after its claimed launch recorded
/// `nonce` through the record the owner's turn installs.
async fn rebooted_context(channel: u64, nonce: &str) -> serde_json::Value {
    let path = crate::config::runtime_root().unwrap();
    let path = path.join(format!("runtime/successor-{channel}.json"));
    let (registry, rebooted) = (
        ChannelMailboxRegistry::default(),
        ChannelMailboxRegistry::default(),
    );
    let mailbox = registry.handle(ChannelId::new(channel));
    mailbox
        .v2_adopt(path.clone(), "successor".into())
        .await
        .unwrap();
    let greeting: PendingQueueItem = serde_json::from_value(json!({"author_id":1,
        "author_is_bot":true,"message_id":9,"channel_id":channel,"source_message_ids":[9],
        "queued_generation":1,"text":seed::PROMPT}))
    .unwrap();
    let context = json!({"origin":"headless","source":RESTART_SEED_SOURCE,"request_owner":1,
        "metadata":{"restart_seed":{"operation":"restart-s","target_nonce":"old","dispatch":null}}});
    let admit = mailbox.v2_admit_ticket_with_context(greeting.clone(), "restart-s".into(), context);
    admit.await.unwrap();
    let front = mailbox.v2_request(|slot| {
        let owner = slot.as_mut().unwrap();
        let front = owner.front().unwrap();
        owner.grant_front(&front)?;
        Ok(front)
    });
    let claim = claim_turn(&mailbox, 9, &front.await.unwrap()).await;
    let record = seed::successor(&mailbox, &claim.unwrap().unwrap());
    let nonce = nonce.to_owned();
    let recorded = tokio::task::spawn_blocking(move || record(&nonce));
    recorded.await.unwrap().unwrap();
    let rebooted = rebooted.handle(ChannelId::new(channel));
    rebooted.v2_adopt(path, "successor".into()).await.unwrap();
    let read = rebooted.v2_admission_context(greeting, "restart-s".into());
    read.await.unwrap().expect("the greeting keeps its context")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seed_successor_recorded_before_install_survives_reboot_after_install() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let context = rebooted_context(8_399_201, "successor-nonce").await;
    assert!(other_execution_admits(&context, "successor-nonce", false));
    assert_eq!(
        seed::target(&context).nonce,
        Some("old"),
        "its target is unchanged"
    );
    assert!(!other_execution_admits(&context, "foreign-nonce", false));
    assert!(
        other_execution_admits(&context, "foreign-nonce", true),
        "a retired one is vacant"
    );
}

#[test]
fn hosted_resume_rejects_eight_day_id_and_skips_to_six_day_source() {
    use crate::services::claude_tui::transcript_tail::claude_transcript_path;
    use crate::services::tui_prompt_dedupe::binding_context::{
        BindingContext, PreparedIncarnation,
    };
    use crate::services::tui_prompt_dedupe::binding_events::{BINDING_EVENTS_DIR, SourceId};
    use hosted_execution::test_support::{owner, record};
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::time::{Duration, SystemTime};

    let host = crate::config::test_env::pin_runtime_host_for_test();
    let root = crate::config::runtime_root().unwrap();
    let cwd = host.root.path().canonicalize().unwrap();
    let home = host.claude_home.path().canonicalize().unwrap();
    let channel = 92992001_u64;
    let mut owner = owner(&channel.to_string());
    owner.runtime_root = root.display().to_string();
    let cursors = root
        .join("o_store")
        .join(channel.to_string())
        .join("cursor");
    fs::create_dir_all(&cursors).unwrap();
    let log = root.join(BINDING_EVENTS_DIR).join(format!("{channel}.log"));
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    let mut history = String::new();
    let mut bind = |seq: u64, days: u64| {
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let id = uuid::Uuid::new_v4().to_string();
        let path = claude_transcript_path(&cwd, &id, Some(&home)).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let bytes = format!(
            "{}\n",
            json!({"type":"user","sessionId":id,"cwd":cwd,"message":{"role":"user","content":"hello"}})
        );
        fs::write(&path, &bytes).unwrap();
        let file = fs::File::open(&path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(days * 86400))
            .unwrap();
        let meta = file.metadata().unwrap();
        let source = SourceId {
            session_id: id.clone(),
            path,
            dev: meta.dev(),
            ino: meta.ino(),
        };
        let cursor = crate::services::tui_o::store::spool::Cursor {
            source: source.clone(),
            captured_through: meta.len(),
            prefix_hash: hex::encode(Sha256::digest(bytes.as_bytes())),
            retired: false,
            transition_cleanup: None,
        };
        fs::write(
            cursors.join(format!("{id}.json")),
            serde_json::to_vec(&cursor).unwrap(),
        )
        .unwrap();
        PreparedIncarnation::create(BindingContext {
            schema: 1,
            provider: "claude".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: nonce.clone(),
            tmux_session: owner.logical_key.clone(),
            channel_id: Some(channel),
            owner_runtime_root: owner.runtime_root.clone(),
            host: Some(owner.owner_node.clone()),
            expected_native_session_id: Some(id.clone()),
            launch_mode: "fresh".into(),
            provider_root: Some(home.join("projects")),
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        })
        .unwrap();
        let event = json!({
            "seq":seq, "channel_id":channel, "provider":"claude", "tmux_session":owner.logical_key,
            "execution_nonce":nonce, "old":null, "new":{"source":source}, "cause":"continuation",
            "parent_hint":null, "evidence":{"hook_event":"session_start","received_at":chrono::Utc::now()},
            "committed_at":chrono::Utc::now(), "verified":true
        });
        history.push_str(&format!("{event}\n"));
        (id, nonce)
    };
    let (recent, _) = bind(1, 6);
    let (expired, _) = bind(2, 8);
    let (live, nonce) = bind(3, 0);
    fs::write(log, history).unwrap();
    let current = record(&owner, &nonce, HostedState::Bound);
    let select = |requested_id| {
        let request = HostedResumeRequest {
            row_id: 1,
            key: owner.logical_key.clone(),
            provider: ProviderKind::Claude,
            channel: ChannelId::new(channel),
            endpoint_key: "herdr.default".into(),
            execution_node: owner.owner_node.clone(),
            current_cwd: Some(cwd.display().to_string()),
            current_session: Some(live.clone()),
            requested_id,
            requested_cwd: Some(cwd.display().to_string()),
        };
        find_resume_target(request, current.clone(), (0, None), None)
            .map(|target| target.source.session_id)
    };
    assert_eq!(select(Some(recent.clone())).unwrap(), recent);
    let rejected = select(Some(expired));
    assert!(
        matches!(&rejected, Err(HostedResumeError::TargetTranscriptMissing(reason)) if reason.contains("만료")),
        "{rejected:?}"
    );
    assert_eq!(select(None).unwrap(), recent);
}
