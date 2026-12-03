use super::*;
use crate::services::discord::inflight::RelayOwnerKind;
use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
use crate::services::tui_input::human_frame::history::v2::Registry;
use crate::test_support::wait::{WAIT_CAP, await_within};

fn cold_attempt(
    root: &std::path::Path,
    channel: u64,
) -> (serde_json::Value, std::path::PathBuf, String) {
    use crate::services::tui_prompt_dedupe::{self as dedupe, binding_context};
    let session = uuid::Uuid::new_v4().to_string();
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let logical = format!("native-prekey-{channel}");
    let projects = root.join("projects");
    let path = projects.join("project").join(format!("{session}.jsonl"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "").unwrap();
    binding_context::PreparedIncarnation::create(binding_context::BindingContext {
        schema: 1,
        provider: "claude".into(),
        created_at: chrono::Utc::now(),
        execution_nonce: nonce.clone(),
        tmux_session: logical.clone(),
        channel_id: Some(channel),
        owner_runtime_root: "native-prekey".into(),
        host: None,
        expected_native_session_id: Some(session.clone()),
        launch_mode: "fresh".into(),
        provider_root: Some(projects),
        first_prompt_digest: None,
        source_policy: None,
        resume_start: None,
    })
    .unwrap();
    std::fs::write(
        crate::services::tmux_common::session_temp_path(&logical, "spawn_nonce"),
        &nonce,
    )
    .unwrap();
    dedupe::register_tmux_channel(&logical, channel);
    crate::services::tmux_common::with_tmux_source_authority(&logical, |authority| {
        assert!(
            dedupe::pane_registration::register_claude_pane_under_source_authority(
                authority,
                channel,
                dedupe::TuiRuntimeBinding {
                    runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
                    output_path: path.display().to_string(),
                    session_id: Some(session.clone()),
                    last_offset: 0,
                    relay_output_path: None,
                    input_fifo_path: None,
                    relay_last_offset: None,
                },
                dedupe::Record::Stat
            )
            .is_some_and(dedupe::Persisted::published)
        );
    });
    (
        json!({"nonce":format!("native-{channel}"),"provider":"claude","target":{"host":"herdr","owner":logical,"root":"/fixture","execution_nonce":nonce},
        "source":{"kind":"pre_source","expected_session_id":session,"expected_transcript":path,"binding_watermark":null}}),
        path,
        session,
    )
}

/// A busy no-key record still frees the channel; a restart before it lands settles at boot from the
/// owner's retained or refused proof and ACKs the source pin of a channel already told.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_no_key_turn_frees_the_channel_when_its_record_stays_busy() {
    for (channel, host, due) in [
        (8148965, "herdr", false),
        (8148966, "tmux", false),
        (8148967, "tmux", true),
    ] {
        let result = no_key_round(channel, host, Some(WAIT_CAP), due).await;
        assert!(
            matches!(&result, Completion::NotSent(r) if r.contains("busy")),
            "{result:?}"
        );
    }
}

/// One unkeyed native turn on `host`, the registry lock held for `hold` (`WAIT_CAP`: until released
/// here); `due_passed` gives the original a readiness due the leaf outlives, so the owner refuses it.
async fn no_key_round(
    channel: u64,
    host: &str,
    hold: Option<std::time::Duration>,
    due_passed: bool,
) -> Completion {
    let guard = crate::config::TestRuntimeRootGuard::new();
    let _binding_root = native_prepare::BindingRoot::enter(Some(guard.path()));
    let root = guard.path().join("runtime");
    std::fs::create_dir_all(&root).unwrap();
    let id = 8_000_000_000_000_000_000 + channel;
    let channel = ChannelId::new(channel);
    let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    std::sync::Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 1;
    let token = std::sync::Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        "no-key".into(),
    )));
    shared
        .restart
        .global_active
        .store(1, std::sync::atomic::Ordering::SeqCst);
    let mailbox = shared.mailbox(channel);
    mailbox
        .restore_active_turn(
            token.clone(),
            poise::serenity_prelude::UserId::new(7),
            poise::serenity_prelude::MessageId::new(id),
        )
        .await;
    let key = TurnKey::new(channel, id, 1).with_episode_nonce(token.turn_nonce());
    shared.turn_finalizer.register_start(
        key,
        ProviderKind::Claude,
        RelayOwnerKind::Watcher,
        &shared,
    );
    let persistence = crate::services::turn_orchestrator::QueuePersistenceContext::new(
        &ProviderKind::Claude,
        &shared.token_hash,
        None,
    );
    let (queue, namespace) =
        crate::services::turn_orchestrator::v2_queue(&persistence, channel).unwrap();
    mailbox.v2_adopt(queue.clone(), namespace).await.unwrap();
    let item=serde_json::from_value(json!({"author_id":7,"message_id":id,"channel_id":channel.get(),"source_message_ids":[id],"queued_generation":1,"text":"our input"})).unwrap();
    let _ = admit(&mailbox, &item, AdmissionTicket::new()).await;
    if due_passed {
        let due = mailbox.v2_request(|s| {
            let owner = s.as_mut().ok_or("no owner")?;
            let front = owner.front().ok_or("no front")?;
            owner.hold_readiness(&front, "fixture", 0).map(drop)
        });
        due.await.unwrap();
    }
    let producer = Producer::at(shared.clone(), key, Some(token.clone()));
    let intent = producer.intent.clone();
    let mut prepared = PreparedPayload {
        frame: "our input".into(),
        sources: vec![id.to_string()],
        attempt: cold_attempt(&root, channel.get()).0,
    };
    prepared.attempt["target"]["host"] = json!(host);
    let (lock, (released, done)) = (
        root.join("injected_frames.lock"),
        std::sync::mpsc::channel(),
    );
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let leaf: effect::Leaf = Box::new(move |_| {
        assert_eq!(scope::key_attempted(), Some(false));
        if let Some(hold) = hold {
            let mut file = std::fs::File::options();
            let file = file.create(true).truncate(false).write(true);
            let file = file.open(&lock).unwrap();
            file.lock().unwrap();
            std::thread::spawn(move || {
                let _ = release_rx.recv_timeout(hold);
                drop(file);
                released.send(()).unwrap();
            });
        }
        scope::vetoed("fixture refusal");
        Ok(Completion::Held("fixture refusal".into()))
    });
    let result = await_within(
        pump::submit_native_front(
            &mailbox,
            None,
            prepared,
            intent,
            std::sync::Arc::new(|| 10_000),
            producer.wrap(leaf),
        ),
        WAIT_CAP,
    )
    .await
    .unwrap();
    assert!(mailbox.snapshot().await.cancel_token.is_none());
    assert_eq!(
        shared
            .restart
            .global_active
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert!(token.is_completion_cleanup());
    assert_eq!(
        shared.turn_finalizer.native_scope(key, &token).await,
        Ok(false)
    );
    let snapshot = mailbox
        .v2_request(|s| s.as_ref().unwrap().json())
        .await
        .unwrap();
    assert_eq!(snapshot.to_string().contains("our input"), !due_passed);
    let refused = snapshot["refused_inputs"].as_array().map_or(0, Vec::len);
    assert_eq!(refused, usize::from(due_passed));
    let next = std::sync::Arc::new(CancelToken::new());
    let user = poise::serenity_prelude::UserId::new(7);
    assert!(mailbox.try_start_turn(next, user, (id + 1).into()).await);
    let frames = root.join("injected_frames.json");
    if hold == Some(WAIT_CAP) {
        // The drive's notice drain has told the person, so no input is owed any more.
        let entry = &snapshot[if due_passed {
            "refused_inputs"
        } else {
            "retained_inputs"
        }][0];
        let key =
            json!({"identity": entry["input"]["identity"], "attempt": entry["input"]["attempt"]});
        let told = mailbox.v2_request(move |s| {
            let key = serde_json::from_value(key).map_err(|e| e.to_string())?;
            s.as_mut().ok_or("no owner")?.notice_enqueued(&key)
        });
        told.await.unwrap();
    }
    let crashed = (hold == Some(WAIT_CAP)).then(|| {
        (
            std::fs::read(&frames).unwrap(),
            std::fs::read(&queue).unwrap(),
        )
    });
    release.send(()).ok();
    let history = Registry::runtime().unwrap().json().unwrap();
    let settlements: Vec<_> = ["planned", "live", "passive"]
        .into_iter()
        .flat_map(|section| history[section].as_array().into_iter().flatten())
        .map(|record| {
            if record["registration"].is_object() {
                &record["registration"]
            } else {
                record
            }
        })
        .map(|registration| &registration["native_settlement"])
        .filter(|settlement| settlement["ticket"]["channel_id"] == channel.get())
        .collect();
    assert_eq!(settlements.len(), 1);
    for settlement in settlements {
        assert!(settlement["outcome"].is_null());
        assert_ne!(settlement["any_key"], true);
    }
    if hold.is_some() {
        done.recv_timeout(WAIT_CAP).unwrap();
    }
    if let Some((frames_at_crash, queue_at_crash)) = crashed {
        // In process the deferred record and source ACK land once the lock frees.
        await_within(
            async {
                while !(Registry::runtime()
                    .unwrap()
                    .json()
                    .unwrap()
                    .to_string()
                    .contains("\"not_sent\":true")
                    && !mailbox
                        .v2_request(|s| s.as_ref().unwrap().json())
                        .await
                        .unwrap()
                        .to_string()
                        .contains("\"pin\""))
                {
                    tokio::task::yield_now().await;
                }
            },
            WAIT_CAP,
        )
        .await;
        // A process that died before that leaves these bytes; the next generation boots on them.
        std::fs::write(&frames, frames_at_crash).unwrap();
        std::fs::write(&queue, &queue_at_crash).unwrap();
        let mut next = crate::services::discord::make_shared_data_for_tests_with_storage(None);
        std::sync::Arc::get_mut(&mut next)
            .unwrap()
            .restart
            .current_generation = 2;
        let plan = native_prepare::BootInputs::prepare(&root, 2).unwrap();
        plan.restore(&next).await.unwrap();
        assert!(native_prepare::boot_ready(&next, channel).await);
        assert_eq!(
            std::fs::read(&queue).unwrap(),
            queue_at_crash,
            "the retained original and its notice stay"
        );
        let census = crate::services::turn_orchestrator::v2_channels(
            &ProviderKind::Claude,
            &next.token_hash,
        );
        assert!(
            census.contains(&channel),
            "a told channel still owes its source ACK"
        );
        super::recover(&next, channel).await;
        let recovered = std::fs::read_to_string(&queue).unwrap();
        let recovered: serde_json::Value = serde_json::from_str(&recovered).unwrap();
        let pins = recovered["source_bindings"].as_array().map_or(0, Vec::len);
        assert_eq!(pins, 0, "the settled attempt's pin is ACKed: {recovered}");
        let kept = if due_passed {
            "refused_inputs"
        } else {
            "retained_inputs"
        };
        assert_eq!(
            recovered[kept][0]["notice"]["enqueued"], true,
            "{recovered}"
        );
    }
    result
}

/// A Herdr start whose producer unwound it before its first key, and the attempt's own row.
mod pre_key_row {
    use super::*;
    use crate::services::discord::inflight::{self, InflightTurnState, row_removed};
    use crate::services::discord::queue_io::input_owner::drive::claim_turn;
    use crate::services::discord::router::message_handler::foreign_row;
    use crate::services::provider::cancel_token_claude_interrupt::HerdrSubmission;

    fn row(channel: ChannelId, id: u64, token: &CancelToken) -> InflightTurnState {
        let mut row = InflightTurnState::new(
            ProviderKind::Claude,
            channel.get(),
            None,
            7,
            id,
            0,
            "our input".into(),
            None,
            None,
            None,
            None,
            0,
        );
        row.turn_nonce = token.turn_nonce().map(str::to_string);
        row
    }

}

