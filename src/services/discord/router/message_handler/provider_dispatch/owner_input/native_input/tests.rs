use super::*;
use crate::services::discord::inflight::RelayOwnerKind;
use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
use crate::services::session_host;
use crate::services::tui_input::human_frame::history::v2::Registry;
use crate::test_support::wait::{WAIT_CAP, await_within};

#[cfg(unix)]
#[test]
fn first_claude_input_after_clear_reaches_the_new_tmux_execution() {
    use crate::services::claude::first_input::submit_owned_for_test;
    use crate::services::claude_tui::input::submission::tests::{frame_renderer, screen, wait};
    use crate::services::claude_tui::{hook_server::HookEventKind, readiness};
    use crate::services::session_host::{current_tmux_owner_marker, session_temp_path};
    use crate::services::tui_input::submission_tmux::guarded::transport_tests::Fixture;
    use crate::services::tui_prompt_dedupe::binding_context::{
        BindingContext, PreparedIncarnation,
    };
    use crate::services::tui_prompt_dedupe::{self as dedupe, TuiRuntimeBinding};
    use std::{fs, path::Path};

    let root = crate::config::TestRuntimeRootGuard::new();
    let _binding_root = native_prepare::BindingRoot::enter(Some(root.path()));
    let fixture = Fixture::after_shared_test_env_lock();
    let channel = ChannelId::new(8_614_012);
    let message = 8_000_000_000_008_614_012u64;
    let (name, prompt) = ("first-claude-input-after-clear", "first input after clear");
    let projects = root.path().join("projects");
    let project = projects.join("project");
    fs::create_dir_all(&project).unwrap();
    let old = project.join("old.jsonl");
    let transcript = project.join("current.jsonl");
    let old_contents = b"{\"sessionId\":\"old\"}\n";
    fs::write(&old, old_contents).unwrap();
    let marker = session_temp_path(name, "spawn_nonce");
    fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
    fs::write(&marker, uuid::Uuid::new_v4().simple().to_string()).unwrap();
    dedupe::register_tmux_channel(name, channel.get());
    dedupe::register_launched_tmux_runtime_binding(
        name,
        TuiRuntimeBinding {
            runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
            output_path: old.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: None,
            last_offset: old_contents.len() as u64,
            relay_last_offset: None,
        },
    );
    assert_eq!(
        dedupe::runtime_binding_for_tmux_session(name)
            .unwrap()
            .output_path,
        old.to_str().unwrap(),
    );

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    std::sync::Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 1;
    let mailbox = shared.mailbox(channel);
    let key = TurnKey::new(channel, message, shared.restart.current_generation);
    let original = serde_json::from_value(json!({"author_id":7,"message_id":message,
        "channel_id":channel.get(),"source_message_ids":[message],"queued_generation":1,
        "text":prompt}))
    .unwrap();
    let persistence = crate::services::turn_orchestrator::QueuePersistenceContext::new(
        &ProviderKind::Claude,
        &shared.token_hash,
        None,
    );
    let (queue, namespace) =
        crate::services::turn_orchestrator::v2_queue(&persistence, channel).unwrap();
    runtime.block_on(await_within(
        async {
            mailbox.v2_adopt(queue, namespace).await.unwrap();
            let admission = admit(&mailbox, &original, AdmissionTicket::new()).await;
            assert!(
                matches!(
                    admission,
                    crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(
                        _
                    )
                ),
                "{admission:?}"
            );
        },
        WAIT_CAP,
    ));

    let mut registration = Registration::read_as(
        mailbox.clone(),
        ("claude", InputOrigin::Discord, false),
        (&TurnHost::Tmux, name, None),
        &original,
        (None, Some(false)),
    )
    .unwrap();
    registration.native = Some(Producer::at(shared, key, None));
    let hook = created(
        registration,
        prompt.into(),
        (scope::Lineage::Created, Some(name.into())),
        (None, reply_once(None)),
    );
    frame_renderer(
        &fixture,
        name,
        prompt,
        &screen(""),
        &screen(prompt),
        &screen(""),
    );
    let launch = PreparedIncarnation::create(BindingContext {
        schema: 1,
        provider: "claude".into(),
        created_at: chrono::Utc::now(),
        execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
        tmux_session: name.into(),
        channel_id: Some(channel.get()),
        owner_runtime_root: current_tmux_owner_marker(),
        host: Some("fixture".into()),
        expected_native_session_id: Some("current".into()),
        launch_mode: "fresh".into(),
        provider_root: Some(projects),
        first_prompt_digest: None,
        source_policy: None,
        resume_start: None,
    })
    .unwrap();
    fs::write(marker, &launch.context.execution_nonce).unwrap();
    readiness::initialize();
    readiness::note_hook(
        "claude",
        &HookEventKind::SessionStart,
        name,
        &json!({"session_id":"current","transcript_path":transcript,"source":"startup"}),
        Some(&launch.context),
        Some(chrono::Utc::now()),
        false,
    );

    submit_owned_for_test(hook, transcript.to_str().unwrap(), 0, None, name, "current")
        .unwrap_or_else(|error| {
            panic!("the queued first input must reach the new pane: {error:?}")
        });
    let pane = fixture.root.path().join(name);
    wait("first input reached the pane", || {
        pane.join("enters").is_file()
    });
    assert_eq!(fs::read(pane.join("payloads")).unwrap().len(), 1);
    assert_eq!(fs::read(pane.join("enters")).unwrap().len(), 1);
    assert_eq!(fs::read_to_string(pane.join("frame")).unwrap(), prompt);
    assert_eq!(fs::read(old).unwrap(), old_contents);
    assert!(!transcript.exists(), "first input precedes the transcript");
}

fn cold_attempt(
    root: &std::path::Path,
    channel: u64,
    host: &str,
) -> (serde_json::Value, std::path::PathBuf, String) {
    use crate::services::tui_prompt_dedupe::{self as dedupe, binding_context};
    let session = uuid::Uuid::new_v4().to_string();
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let logical = format!("native-prekey-{channel}");
    let runtime_root = session_host::current_tmux_owner_marker();
    let tmux = host == "tmux";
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
        owner_runtime_root: if tmux {
            runtime_root.clone()
        } else {
            "native-prekey".into()
        },
        host: tmux.then(binding_context::stable_host_identity).flatten(),
        expected_native_session_id: Some(session.clone()),
        launch_mode: "fresh".into(),
        provider_root: Some(projects),
        first_prompt_digest: None,
        source_policy: None,
        resume_start: None,
    })
    .unwrap();
    std::fs::write(
        session_host::session_temp_path(&logical, "spawn_nonce"),
        &nonce,
    )
    .unwrap();
    dedupe::register_tmux_channel(&logical, channel);
    session_host::with_tmux_source_authority(&logical, |authority| {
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
    let target_root = if tmux {
        runtime_root.as_str()
    } else {
        "/fixture"
    };
    (
        json!({"nonce":format!("native-{channel}"),"provider":"claude","target":{"host":host,"owner":logical,"root":target_root,"execution_nonce":nonce},
        "source":{"kind":"pre_source","expected_session_id":session,"expected_transcript":path,"binding_watermark":null}}),
        path,
        session,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_8148_b2b2_created_primary_and_follower_ack_before_key() {
    let guard = crate::config::TestRuntimeRootGuard::new();
    let _binding_root = native_prepare::BindingRoot::enter(Some(guard.path()));
    let root = guard.path().join("runtime");
    std::fs::create_dir_all(&root).unwrap();
    for (primary, stale, foreign) in [
        (true, false, 0),
        (false, false, 0),
        (true, true, 0),
        (true, false, 1),
        (true, false, 2),
        (true, false, 3),
        (true, false, 4),
    ] {
        let channel = ChannelId::new(if foreign >= 3 {
            81489954 + foreign
        } else if foreign == 2 {
            81489954
        } else if foreign == 1 {
            81489950
        } else if stale {
            8148966
        } else if primary {
            8148961
        } else {
            8148962
        });
        let id = 8_000_000_000_000_000_000 + channel.get();
        let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
        std::sync::Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = if stale { 2 } else { 1 };
        let token = std::sync::Arc::new(CancelToken::from_persisted_turn_nonce(Some(
            "captured-native".into(),
        )));
        shared
            .restart
            .global_active
            .store(1, std::sync::atomic::Ordering::SeqCst);
        let mailbox = shared.mailbox(channel);
        let active_token = if foreign == 2 {
            std::sync::Arc::new(CancelToken::from_persisted_turn_nonce(
                token.turn_nonce().map(str::to_owned),
            ))
        } else {
            token.clone()
        };
        mailbox
            .restore_active_turn(
                active_token.clone(),
                poise::serenity_prelude::UserId::new(7),
                poise::serenity_prelude::MessageId::new(if primary && foreign != 1 {
                    id
                } else {
                    id + 100
                }),
            )
            .await;
        let key = TurnKey::new(channel, id, 1);
        let key = if primary {
            key.with_episode_nonce(token.turn_nonce())
        } else {
            key
        };
        shared.turn_finalizer.register_start(
            key,
            ProviderKind::Claude,
            RelayOwnerKind::Watcher,
            &shared,
        );
        mailbox
            .v2_adopt(
                root.as_path().join(format!("owner-{}.json", channel.get())),
                format!("claude/{}", shared.token_hash),
            )
            .await
            .unwrap();
        let item = serde_json::from_value(json!({"author_id":7,"message_id":id,"channel_id":channel.get(),"source_message_ids":[id],"queued_generation":1,"text":"our input"})).unwrap();
        let _ = admit(&mailbox, &item, AdmissionTicket::new()).await;
        let (attempt, transcript, session_id) = cold_attempt(&root, channel.get(), "herdr");
        let meta = std::fs::metadata(&transcript).unwrap();
        let file = crate::services::tui_o::shadow::capture::file_identity(&meta);
        if foreign == 3 {
            std::fs::write(&transcript, "partial record").unwrap();
        }
        if foreign == 4 {
            std::fs::remove_file(&transcript).unwrap();
            std::fs::create_dir(&transcript).unwrap();
        }
        let shared_leaf = shared.clone();
        let mailbox_leaf = mailbox.clone();
        let token_leaf = token.clone();
        let leaf: effect::Leaf = Box::new(move |_| {
            assert!(
                !stale && foreign == 0,
                "failed registration acknowledgement must prevent the first key"
            );
            let handle = tokio::runtime::Handle::current();
            assert_eq!(
                handle.block_on(shared_leaf.turn_finalizer.native_scope(key, &token_leaf)),
                Ok(primary),
                "registration ack precedes the first key"
            );
            assert_eq!(scope::key_attempted(), Some(false));
            handle
                .block_on(mailbox_leaf.v2_request(move |slot| {
                    let owner = slot.as_mut().unwrap();
                    let key = owner.active_attempt()?;
                    let history = Registry::runtime()?;
                    let source = crate::services::tui_input::human_frame::history::v2::Source {
                        target: serde_json::to_value(&key).unwrap()["attempt"]["target"].clone(),
                        provider: "claude".into(),
                        session_id,
                        transcript,
                        file: [file.0, file.1],
                        offset: 0,
                        binding_watermark: None,
                    };
                    owner.bind_source(&key, &source, &history)
                }))
                .unwrap();
            scope::keyed();
            assert_eq!(scope::key_attempted(), Some(true));
            Ok(Completion::WriteUncertain("after key".into()))
        });
        let producer = Producer::at(shared.clone(), key, primary.then(|| token.clone()));
        let intent = producer.intent.clone();
        let prepared = PreparedPayload {
            frame: "our input".into(),
            sources: vec![id.to_string()],
            attempt,
        };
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
        .await;
        if foreign >= 3 {
            assert!(matches!(result, Ok(Completion::NotSent(_))), "{result:?}");
            assert!(mailbox.snapshot().await.cancel_token.is_none());
            assert!(token.is_completion_cleanup());
            continue;
        }
        if stale || foreign != 0 {
            assert!(matches!(result, Ok(Completion::NotSent(_))), "{result:?}");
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
                .map(|record| &record["native_settlement"])
                .filter(|settlement| settlement["ticket"]["channel_id"] == channel.get())
                .collect();
            assert_eq!(settlements.len(), 1);
            assert!(
                settlements
                    .iter()
                    .all(|s| s["any_key"] != true && s["outcome"].is_null())
            );
            assert!(std::sync::Arc::ptr_eq(
                mailbox.snapshot().await.cancel_token.as_ref().unwrap(),
                &active_token
            ));
            assert_eq!(
                shared
                    .restart
                    .global_active
                    .load(std::sync::atomic::Ordering::SeqCst),
                1
            );
            continue;
        }
        assert_eq!(result, Ok(Completion::WriteUncertain("after key".into())));
        let history = Registry::runtime().unwrap().json().unwrap();
        let records: Vec<_> = history["live"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| {
                r["registration"]["native_settlement"]["ticket"]["channel_id"] == channel.get()
            })
            .collect();
        assert_eq!(records.len(), 1);
        let settlement = &records[0]["registration"]["native_settlement"];
        assert_eq!(settlement["any_key"], true);
        assert!(settlement["outcome"].is_null());
        assert_eq!(settlement["cleanup_complete"], false);
        assert_eq!(settlement["ticket"]["owning_episode"].is_null(), !primary);
        assert_eq!(
            shared
                .restart
                .global_active
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        let snap = mailbox.snapshot().await;
        assert!(std::sync::Arc::ptr_eq(
            snap.cancel_token.as_ref().unwrap(),
            &token
        ));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_8148_b2b2_no_key_keeps_original_and_disarms_native_custody() {
    let result = no_key_round(8148963, "herdr", None, false).await;
    assert_eq!(result, Completion::NotSent("fixture refusal".into()));
}

/// A no-key record that meets a brief registry contention still lands, so the input stays held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_no_key_record_outlasts_a_brief_registry_contention() {
    let hold = std::time::Duration::from_millis(200);
    let result = no_key_round(8148964, "herdr", Some(hold), false).await;
    assert_eq!(result, Completion::NotSent("fixture refusal".into()));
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
    use crate::services::discord::inflight::{self, InflightTurnState};
    let (mut attempt, transcript, session) = cold_attempt(&root, channel.get(), host);
    let tmux = host == "tmux";
    if tmux {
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
        row.turn_nonce = token.turn_nonce().map(str::to_owned);
        row.born_generation = key.generation;
        inflight::save_inflight_state_create_new(&row).unwrap();
        if !due_passed {
            attempt["source"]["expected_session_id"] = serde_json::Value::Null;
            attempt["source"]["expected_transcript"] = serde_json::Value::Null;
        }
    }
    let target = attempt["target"].clone();
    let prepared = PreparedPayload {
        frame: "our input".into(),
        sources: vec![id.to_string()],
        attempt,
    };
    let (lock, (released, done)) = (
        root.join("injected_frames.lock"),
        std::sync::mpsc::channel(),
    );
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let leaf: effect::Leaf = Box::new(move |_| {
        assert_eq!(scope::key_attempted(), Some(false));
        if tmux {
            let row = inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get())
                .unwrap();
            assert!(row.hosted_execution_nonce.is_none());
            assert!(row.native_stop_user_pin.is_none());
            assert_eq!(
                row.tmux_execution_nonce.as_deref(),
                target["execution_nonce"].as_str()
            );
            assert_eq!(row.tmux_session_name.as_deref(), target["owner"].as_str());
            assert_eq!(row.session_id.as_deref(), Some(session.as_str()));
            assert_eq!(row.output_path.as_deref(), transcript.to_str());
        }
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

#[cfg(target_os = "macos")]
#[path = "tests/activation_e2e_tests.rs"]
mod activation_e2e;

/// A Herdr start whose producer unwound it before its first key, and the attempt's own row.
mod pre_key_row {
    use super::*;
    use crate::services::discord::inflight::{self, InflightTurnState, row_removed};
    use crate::services::discord::queue_io::input_owner::drive::claim_turn;
    use crate::services::discord::router::message_handler::foreign_row;
    use crate::services::provider::cancel_token_claude_interrupt::HerdrSubmission;

    const HELD: &str = "NotSent(\"held: PreparationHold { phase: BeforePayload }\")";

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

    /// The producer's own pre-key unwind cancels the attempt's token as cleanup; only a stop the
    /// person took keeps the row. Without the rewind the same front's next start is refused.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_producer_unwound_pre_key_start_still_rewinds_its_own_row() {
        for (channel, stop) in [(8_441_501, false), (8_441_502, true)] {
            let guard = crate::config::TestRuntimeRootGuard::new();
            let _binding_root = native_prepare::BindingRoot::enter(Some(guard.path()));
            let root = guard.path().join("runtime");
            std::fs::create_dir_all(&root).unwrap();
            let id = 8_000_000_000_000_000_000 + channel;
            let channel = ChannelId::new(channel);
            let mut shared =
                crate::services::discord::make_shared_data_for_tests_with_storage(None);
            let restart = &mut std::sync::Arc::get_mut(&mut shared).unwrap().restart;
            // The row is born in this process's generation, which the native producer's key names.
            let path = crate::services::discord::runtime_store::generation_path().unwrap();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "3").unwrap();
            let generation = crate::services::discord::runtime_store::process_generation();
            restart.current_generation = generation;
            restart
                .global_active
                .store(1, std::sync::atomic::Ordering::SeqCst);
            let token = std::sync::Arc::new(CancelToken::new());
            let owner = crate::db::dispatched_sessions::hosted_execution::HostedOwner {
                provider: "claude".into(),
                discord_token_hash: shared.token_hash.clone(),
                channel_id: channel.to_string(),
                logical_key: format!("native-prekey-{channel}"),
                owner_node: "test-node".into(),
                runtime_root: "test-root".into(),
            };
            let state = token.prepare_herdr_interrupt(ProviderKind::Claude, &owner);
            let mailbox = shared.mailbox(channel);
            let user = poise::serenity_prelude::UserId::new(7);
            mailbox
                .restore_active_turn(token.clone(), user, id.into())
                .await;
            let key = TurnKey::new(channel, id, generation).with_episode_nonce(token.turn_nonce());
            let relay = RelayOwnerKind::Watcher;
            (shared.turn_finalizer).register_start(key, ProviderKind::Claude, relay, &shared);
            let persistence = crate::services::turn_orchestrator::QueuePersistenceContext::new(
                &ProviderKind::Claude,
                &shared.token_hash,
                None,
            );
            let (queue, namespace) =
                crate::services::turn_orchestrator::v2_queue(&persistence, channel).unwrap();
            mailbox.v2_adopt(queue, namespace).await.unwrap();
            let item=serde_json::from_value(json!({"author_id":7,"message_id":id,"channel_id":channel.get(),"source_message_ids":[id],"queued_generation":1,"text":"our input"})).unwrap();
            let _ = admit(&mailbox, &item, AdmissionTicket::new()).await;
            let attempt = cold_attempt(&root, channel.get(), "herdr").0;
            // A Herdr turn's row names the execution its first input goes to.
            let mut first = row(channel, id, &token);
            first.hosted_execution_nonce = attempt["target"]["execution_nonce"]
                .as_str()
                .map(Into::into);
            inflight::save_inflight_state_create_new(&first).unwrap();
            let producer = Producer::at(shared.clone(), key, Some(token.clone()));
            let intent = producer.intent.clone();
            let prepared = PreparedPayload {
                frame: "our input".into(),
                sources: vec![id.to_string()],
                attempt,
            };
            // The first input's own record of a composer it found Running: no key reached the pane.
            let leaf: effect::Leaf = Box::new(move |_| {
                let mut input = state.submission.lock().unwrap();
                assert!(state.prepare_input(&mut input));
                state.finish_input(&mut input, HerdrSubmission::Unsubmitted, true);
                scope::vetoed("composer running");
                Ok(Completion::Held("composer running".into()))
            });
            // The owner's claim goes to the pump as the launch hook hands it on.
            let granted = mailbox.v2_request(|slot| {
                let owner = slot.as_mut().ok_or("owner")?;
                let front = owner.front().ok_or("front")?;
                owner.grant_front(&front).map(|_| front)
            });
            let front = granted.await.unwrap();
            let claim = claim_turn(&mailbox, id, &front).await.unwrap().unwrap();
            let failure =
                super::super::super::super::start_failure::Failure::claimed(&mailbox, &claim);
            let clock = std::sync::Arc::new(|| 10_000);
            let wrapped = producer.wrap(leaf);
            let claim = Some(claim);
            let submitted =
                pump::submit_native_front(&mailbox, claim, prepared, intent, clock, wrapped);
            let submitted = await_within(submitted, WAIT_CAP).await.unwrap();
            assert_eq!(submitted, Completion::NotSent("composer running".into()));
            assert!(
                token.is_completion_cleanup()
                    && token.cancelled.load(std::sync::atomic::Ordering::Acquire)
            );
            if stop {
                token.publish_cancel("explicit_stop");
            }
            let watch = row_removed::watch(&ProviderKind::Claude, channel.get());
            let host = TurnHost::Tmux;
            let turn = StreamingTurn {
                pool: None,
                registration_origin: None,
                agy_foreground: None,
                shared: Some(&shared),
                provider: &ProviderKind::Claude,
                prompt: "our input",
                session_id: None,
                working_dir: "/tmp",
                system_prompt: None,
                allowed_tools: &[],
                cancel: token.clone(),
                codex_observation: None,
                tmux_session_name: None,
                teardown: None,
                host: &host,
                channel_id: channel.get(),
                model: None,
                native_fast_mode: None,
                effort: None,
                codex_goals: None,
                compact_percent: None,
                compact_lower_bound_tokens: 0,
                compact_token_limit: None,
                dispatch_type: None,
                force_fresh: false,
                submission: None,
            };
            assert_eq!(
                failure.finish(&turn, watch, Err(HELD.into())),
                Err(HELD.into())
            );

            let retry = std::sync::Arc::new(CancelToken::new());
            let mut next = row(channel, id, &retry);
            next.set_followup_requeue_context(None, false, false, Vec::new(), true);
            let create =
                |state: &mut InflightTurnState| inflight::save_inflight_state_create_new(state);
            let verdict =
                foreign_row::admit(&shared, &ProviderKind::Claude, &mut next, &retry, create);
            let admitted = verdict.await == Ok(true);
            let durable =
                inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get());
            let nonce = durable.and_then(|row| row.turn_nonce);
            let kept = if stop { &token } else { &retry };
            let expected = (!stop, kept.turn_nonce().map(str::to_string));
            assert_eq!((admitted, nonce), expected, "stop={stop}");
        }
    }
}

#[cfg(target_os = "macos")]
async fn activation_units(
    store: &crate::services::tui_o::store::OStore,
    posts: &crate::services::tui_o::writer::host::test_io::Posts,
    channel: u64,
    bodies: &[String],
    turns: &[String],
) {
    use crate::services::tui_o::{
        shadow::{UnitKey, UnitKind},
        store::ledger::PieceOutcome,
        writer::DiscordPort,
    };
    let era = store.read_era().unwrap().unwrap();
    let body_key = |unit: &String| UnitKey {
        channel_id: channel,
        provider: crate::services::tui_o::shadow::ShadowProvider::Claude,
        native_key: format!("{unit}:0"),
        kind: UnitKind::Body,
    };
    let footer_key = |unit: &String| UnitKey {
        channel_id: channel,
        provider: crate::services::tui_o::shadow::ShadowProvider::Claude,
        native_key: format!("{unit}:0#turn_end"),
        kind: UnitKind::Tool,
    };
    let keys: Vec<_> = bodies
        .iter()
        .map(body_key)
        .chain(turns.iter().map(footer_key))
        .collect();
    await_within(async {loop {
        let c=store.open_channel(&era,channel).unwrap().unwrap();
        let complete=keys.iter().all(|key|matches!(c.ledger().latest_piece(key,0),Some((_,p)) if matches!(p.outcome,Some(PieceOutcome::Posted(_)))));
        drop(c);
        if complete {break;}
        tokio::task::yield_now().await;
    }},WAIT_CAP).await;
    let c = store.open_channel(&era, channel).unwrap().unwrap();
    let ledger = c.ledger();
    assert_eq!(
        ledger.next_serial() as usize,
        keys.len(),
        "no extra body or footer"
    );
    let seen = posts.history_after(channel, 0).await.unwrap();
    assert_eq!(seen.len(), keys.len(), "no duplicate or unowned post");
    for key in keys {
        let pieces: Vec<_> = (0..ledger.next_serial())
            .filter_map(|i| ledger.piece(i))
            .filter(|p| p.unit_key == key)
            .collect();
        assert_eq!(pieces.len(), 1, "canonical unit {key:?}");
        let Some(PieceOutcome::Posted(id)) = pieces[0].outcome else {
            panic!("unit not posted");
        };
        assert_eq!(
            seen.iter().filter(|m| m.id == id).count(),
            1,
            "unit delivery {key:?}"
        );
    }
    for body in bodies.iter().filter(|body| !turns.contains(body)) {
        assert!(
            ledger.latest_piece(&footer_key(body), 0).is_none(),
            "a mid-turn assistant must not acquire a separate footer"
        );
    }
    println!(
        "ISOLATED_UNITS bodies={} turns={} delivery=1 each",
        bodies.len(),
        turns.len()
    );
}
