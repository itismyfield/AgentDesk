use super::*;
use crate::services::discord::queue_io::input_owner::admission::{
    AdmissionTicket, admit, admit_with_context,
};
use crate::services::discord::queue_io::input_owner::effect::Completion;
use crate::services::discord::queue_io::input_owner::refusal::{Cause, NoKey};
use crate::services::session_host;
use crate::services::turn_orchestrator::native_settlement::AttemptPhase;
use crate::test_support::synthetic_channel_id;
use crate::test_support::wait::{WAIT_CAP, await_within, recv_within};

fn activate(shared: &Shared, root: &std::path::Path) {
    let root = root.canonicalize().unwrap();
    let singleton = crate::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    activate_owned(shared, &root, &singleton);
}

fn activate_owned(
    shared: &Shared,
    root: &std::path::Path,
    singleton: &crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot,
) {
    use crate::services::discord::shared_state::ChannelOwners;
    use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
    let namespace = format!("claude/{}", shared.token_hash);
    let active = ActivationRoot::activate(singleton, root, &namespace, || Ok(())).unwrap();
    assert!(
        shared
            .restart
            .native_channel_owners
            .set(ChannelOwners::new(active).unwrap())
            .is_ok()
    );
}

pub(in crate::services::discord) fn owned_for_test(
    shared: &Shared,
    claim: &FrontClaim,
) -> Producer {
    if shared.restart.native_channel_owners.get().is_none() {
        activate(shared, &crate::config::runtime_root().unwrap());
    }
    let original = &claim.front().1;
    let key = TurnKey::new(
        ChannelId::new(original.channel_id.unwrap()),
        original.message_id,
        shared.restart.current_generation,
    );
    Producer::at(shared.clone(), key, None)
}

async fn native_owner(
    shared: &Shared,
    channel: ChannelId,
) -> Arc<adk_discord::services::discord::native_owners::ChannelOwner> {
    shared
        .restart
        .native_channel_owners
        .get()
        .unwrap()
        .channel(channel.get())
        .await
        .unwrap()
}

#[cfg(unix)]
pub(in crate::services::discord) fn cold_attempt(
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
    std::fs::write(&path, format!("{}\n", json!({"sessionId": session}))).unwrap();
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
    (
        json!({"nonce":format!("native-{channel}"),"provider":"claude","target":{"host":"herdr","owner":logical,"root":"/fixture","execution_nonce":nonce},
        "source":{"kind":"pre_source","expected_session_id":session,"expected_transcript":path,"binding_watermark":null}}),
        path,
        session,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn input_9054_without_its_channel_owner_sends_no_key_and_ignores_the_shared_ledger() {
    use crate::services::discord::queue_io::input_owner::recovery::recover_owner;
    use std::sync::atomic::{AtomicBool, Ordering};
    let guard = crate::config::TestRuntimeRootGuard::new();
    let root = guard.path().canonicalize().unwrap();
    let ledger = root.join("runtime/injected_frames.json");
    std::fs::create_dir_all(ledger.parent().unwrap()).unwrap();
    let broken = "{\"version\":3,\"live\":[";
    std::fs::write(&ledger, broken).unwrap();
    for (provider, channel) in [("claude", 90_540_901_u64), ("codex", 90_540_902)] {
        let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
        let mailbox = shared.mailbox(ChannelId::new(channel));
        let id = 8_000_000_000_000_000_000 + channel;
        let queue = (
            root.join(format!("runtime/owner-{channel}.json")),
            format!("{provider}/{}", shared.token_hash),
        );
        mailbox
            .v2_adopt(queue.0.clone(), queue.1.clone())
            .await
            .unwrap();
        let item =
            serde_json::from_value(json!({"author_id":7,"message_id":id,"channel_id":channel,
            "source_message_ids":[id],"queued_generation":1,"text":"our input"}))
            .unwrap();
        let _ = admit(&mailbox, &item, AdmissionTicket::new()).await;
        let transcript = root.join(format!("{channel}.jsonl"));
        std::fs::write(&transcript, "").unwrap();
        let file = crate::services::tui_o::shadow::capture::file_identity(
            &std::fs::metadata(&transcript).unwrap(),
        );
        let prepared = PreparedPayload {
            frame: "our input".into(),
            sources: vec![id.to_string()],
            attempt: json!({"nonce":format!("unowned-{channel}"),"provider":provider,
                "target":{"host":"herdr","owner":"unowned","root":"/fixture","execution_nonce":"unowned"},
                "source":{"kind":"existing","session_id":"native","transcript":transcript,
                    "file":[file.0,file.1],"offset":0}}),
        };
        let reached = Arc::new(AtomicBool::new(false));
        let seen = reached.clone();
        let leaf: effect::Leaf = Box::new(move |_| {
            seen.store(true, Ordering::SeqCst);
            Ok(Completion::Submitted)
        });
        let sender = mailbox.clone();
        let refused = tokio::task::spawn_blocking(move || {
            submit((&sender, Arc::new(|| 10_000)), None, prepared, leaf, None)
        })
        .await
        .unwrap()
        .err()
        .expect("an input without its channel owner is refused");
        assert!(refused.proof().no_key(), "{provider}: {refused:?}");
        assert!(
            !reached.load(Ordering::SeqCst),
            "{provider}: a key was sent"
        );
        let recovered = recover_owner(&mailbox, queue, None, (provider, channel, 20_000)).await;
        assert_eq!(
            recovered,
            Ok(0),
            "{provider}: recovery read the shared ledger"
        );
        let kept = mailbox
            .v2_request(|slot| slot.as_ref().ok_or("no owner")?.json())
            .await
            .unwrap();
        assert!(kept["head_injection"].is_null(), "{provider}: {kept}");
        assert_eq!(kept["items"][0]["message_id"], id, "{provider}: {kept}");
        assert_eq!(
            std::fs::read_to_string(&ledger).unwrap(),
            broken,
            "{provider}"
        );
    }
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
        activate(&shared, guard.path());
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
        mailbox
            .v2_adopt(
                root.as_path().join(format!("owner-{}.json", channel.get())),
                format!("claude/{}", shared.token_hash),
            )
            .await
            .unwrap();
        let item = serde_json::from_value(json!({"author_id":7,"message_id":id,"channel_id":channel.get(),"source_message_ids":[id],"queued_generation":1,"text":"our input"})).unwrap();
        let _ = admit(&mailbox, &item, AdmissionTicket::new()).await;
        let (mut attempt, transcript, session_id) = cold_attempt(&root, channel.get());
        let meta = crate::services::tui_o::shadow::capture::stat::path(&transcript).unwrap();
        let file = crate::services::tui_o::shadow::capture::file_identity(&meta);
        attempt["source"] = json!({
            "kind": "existing", "session_id": session_id, "transcript": transcript,
            "file": [file.0, file.1], "offset": meta.len(),
        });
        if foreign == 3 {
            std::fs::write(&transcript, "partial record").unwrap();
        }
        if foreign == 4 {
            std::fs::remove_file(&transcript).unwrap();
            std::fs::create_dir(&transcript).unwrap();
        }
        let native = native_owner(&shared, channel).await;
        let capture_owner = native.clone();
        let leaf: effect::Leaf = Box::new(move |_| {
            assert!(
                !stale && foreign == 0,
                "an unacknowledged reservation must never send"
            );
            let (namespace, ticket) =
                crate::services::tui_input::human_frame::history::v2::scoped_channel_ticket()?;
            let attempt = serde_json::from_value::<
                crate::services::turn_orchestrator::queued_head::v2_types::AttemptRef,
            >(ticket.key.to_value())
            .map_err(|error| error.to_string())?;
            let id = crate::services::turn_orchestrator::native_settlement::AttemptId {
                namespace,
                key: attempt.attempt.nonce,
            };
            tokio::runtime::Handle::current().block_on(async {
                let state = capture_owner.lock().await;
                let attempt = state.settlement().attempt(&id).unwrap();
                assert!(matches!(attempt.phase, AttemptPhase::Bound { .. }));
                assert_eq!(
                    state.native_ticket(&id).unwrap().owning_episode.is_some(),
                    primary
                );
            });
            assert_eq!(scope::key_attempted(), Some(false));
            scope::ready_payload().map_err(|error| format!("{error:?}"))?;
            tokio::runtime::Handle::current().block_on(async {
                let state = capture_owner.lock().await;
                assert!(
                    state
                        .settlement()
                        .attempt(&id)
                        .unwrap()
                        .phase
                        .may_have_sent()
                );
            });
            scope::start_payload()?;
            scope::keyed();
            assert_eq!(scope::key_attempted(), Some(true));
            Ok(Completion::WriteUncertain("after key".into()))
        });
        let producer = Producer::at(shared.clone(), key, primary.then(|| token.clone()));
        let prepared = PreparedPayload {
            frame: "our input".into(),
            sources: vec![id.to_string()],
            attempt,
        };
        let result = await_within(
            producer.submit_front(&mailbox, None, prepared, Arc::new(|| 10_000), leaf),
            WAIT_CAP,
        )
        .await;
        let state = native.lock().await;
        let attempts: Vec<_> = state.settlement().attempts().collect();
        assert_eq!(attempts.len(), 1);
        let (_, attempt) = attempts[0];
        if stale || foreign != 0 {
            assert!(matches!(result, Ok(Completion::NotSent(_))), "{result:?}");
            assert!(matches!(attempt.phase, AttemptPhase::NotSent { .. }));
            let current = mailbox.snapshot().await.cancel_token;
            if foreign >= 3 {
                assert!(current.is_none());
                assert!(token.is_completion_cleanup());
            } else {
                assert!(Arc::ptr_eq(current.as_ref().unwrap(), &active_token));
                assert_eq!(
                    shared
                        .restart
                        .global_active
                        .load(std::sync::atomic::Ordering::SeqCst),
                    1
                );
            }
            continue;
        }
        assert_eq!(result, Ok(Completion::WriteUncertain("after key".into())));
        assert!(attempt.phase.may_have_sent());
        assert!(attempt.phase.outcome().is_none());
        drop(state);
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
    let result = no_key_round(8148963, 0).await;
    assert_eq!(
        result,
        Ok(Completion::NotSent(NoKey::new(
            Cause::Other,
            "fixture refusal"
        )))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_native_intent_reserves_nothing_and_ends_its_turn() {
    let result = no_key_round(8148964, 1).await;
    assert!(matches!(&result, Err(error) if error.proof().no_key()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shutdown_before_the_first_key_keeps_the_input_queued() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Closed {
        BeforeEffect,
        BeforeApproval,
        DuringApproval,
        BeforePayload,
    }
    for closed in [
        Closed::BeforeEffect,
        Closed::BeforeApproval,
        Closed::DuringApproval,
        Closed::BeforePayload,
    ] {
        let channel = synthetic_channel_id();
        let [effects, approvals, keys] = [(); 3].map(|()| Arc::new(AtomicUsize::new(0)));
        let (ran, approved, sent) = (effects.clone(), approvals.clone(), keys.clone());
        let result = no_key_round_with(channel, 0, move |shared| {
            let shared = shared.clone();
            if closed == Closed::BeforeEffect {
                shared.restart.legacy_sigterm();
            }
            Box::new(move |_| {
                ran.fetch_add(1, Ordering::SeqCst);
                if closed == Closed::BeforeApproval {
                    shared.restart.legacy_sigterm();
                }
                if closed == Closed::DuringApproval {
                    let (locked, wait) = std::sync::mpsc::channel();
                    let shared = shared.clone();
                    tokio::spawn(async move {
                        let owner = native_owner(&shared, ChannelId::new(channel)).await;
                        let _store = owner.lock().await;
                        locked.send(()).unwrap();
                        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                        shared.restart.legacy_sigterm();
                    });
                    recv_within(&wait, WAIT_CAP);
                }
                let mut refused = scope::ready_payload().is_err();
                approved.fetch_add(usize::from(!refused), Ordering::SeqCst);
                if closed == Closed::BeforePayload {
                    shared.restart.legacy_sigterm();
                }
                refused = refused || scope::start_payload().is_err();
                if refused {
                    return Ok(Completion::NotSent(NoKey::new(
                        Cause::OwnerRefused,
                        "owner_refused",
                    )));
                }
                scope::keyed();
                sent.fetch_add(1, Ordering::SeqCst);
                Ok(Completion::WriteUncertain("stopped after key".into()))
            })
        })
        .await;
        assert!(matches!(result, Ok(Completion::NotSent(_))), "{result:?}");
        assert_eq!(keys.load(Ordering::SeqCst), 0);
        assert_eq!(
            effects.load(Ordering::SeqCst),
            usize::from(closed != Closed::BeforeEffect)
        );
        assert_eq!(
            approvals.load(Ordering::SeqCst),
            usize::from(closed == Closed::BeforePayload),
            "{closed:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_before_the_queue_settles_an_unsent_input_keeps_it_queued() {
    use crate::services::turn_orchestrator::queued_head::v2::Fault;
    let mut settled = Vec::new();
    for shutdown in [true, false] {
        let guard = crate::config::TestRuntimeRootGuard::new();
        let _binding_root = native_prepare::BindingRoot::enter(Some(guard.path()));
        let root = guard.path().canonicalize().unwrap();
        let singleton = crate::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let channel = ChannelId::new(synthetic_channel_id());
        let round = no_key_front(&root, &singleton, channel, 0, None).await;
        let (runtime, mailbox) = (round.shared.clone(), round.mailbox.clone());
        let leaf: effect::Leaf = Box::new(move |_| {
            let queue = mailbox.v2_request(|slot| {
                slot.as_mut().ok_or("no owner")?.fault = Fault::Before;
                Ok(())
            });
            if !shutdown {
                scope::vetoed("fixture refusal");
                tokio::runtime::Handle::current().block_on(queue)?;
                return Ok(Completion::Held(NoKey::new(
                    Cause::Other,
                    "fixture refusal",
                )));
            }
            runtime.restart.legacy_sigterm();
            assert!(scope::ready_payload().is_err());
            tokio::runtime::Handle::current().block_on(queue)?;
            Ok(Completion::NotSent(NoKey::new(
                Cause::OwnerRefused,
                "owner_refused",
            )))
        });
        let crashed = round.submit(leaf).await;
        assert!(crashed.is_err(), "{crashed:?}");

        let successor = no_key_runtime(&root, &singleton, 2);
        successor.restart.legacy_sigterm();
        assert!(super::recover(&successor, channel).await);
        let mailbox = successor.mailbox(channel);
        let queue = queue_json(&mailbox).await;
        settled.push((
            shutdown,
            queue["items"][0]["text"].clone(),
            queue["head_injection"].clone(),
            queue["retained_inputs"].as_array().map_or(0, Vec::len),
        ));
    }
    let queued = |shutdown| (shutdown, json!("our input"), serde_json::Value::Null, 0);
    assert_eq!(settled, [queued(true), queued(false)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_keeps_front_when_existing_transcript_shrank() {
    let guard = crate::config::TestRuntimeRootGuard::new();
    let _binding_root = native_prepare::BindingRoot::enter(Some(guard.path()));
    let root = guard.path().canonicalize().unwrap();
    let singleton = crate::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let channel = ChannelId::new(synthetic_channel_id());
    let mut round = no_key_front(&root, &singleton, channel, 0, None).await;
    let source = &mut round.prepared.attempt["source"];
    let transcript = source["expected_transcript"].as_str().unwrap().to_owned();
    let meta = std::fs::metadata(&transcript).unwrap();
    let file = crate::services::tui_o::shadow::capture::file_identity(&meta);
    *source = json!({
        "kind": "existing", "session_id": source["expected_session_id"],
        "transcript": transcript, "file": [file.0, file.1], "offset": meta.len(),
    });
    std::fs::write(&transcript, "{}\n").unwrap();
    round.shared.restart.legacy_sigterm();
    let (mailbox, id) = (round.mailbox.clone(), round.id);
    let leaf: effect::Leaf = Box::new(|_| panic!("a refused source reached the effect"));
    let result = round.submit(leaf).await;
    assert!(matches!(result, Ok(Completion::NotSent(_))), "{result:?}");
    let queue = queue_json(&mailbox).await;
    assert_eq!(queue["items"][0]["message_id"], json!(id), "{queue}");
    assert!(empty(&queue["retained_inputs"]), "{queue}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_before_routine_approval_allows_definite_withdrawal() {
    let guard = crate::config::TestRuntimeRootGuard::new();
    let _binding_root = native_prepare::BindingRoot::enter(Some(guard.path()));
    let root = guard.path().canonicalize().unwrap();
    let singleton = crate::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let channel = ChannelId::new(synthetic_channel_id());
    let round = no_key_front(&root, &singleton, channel, 0, Some(routine_context())).await;
    let (runtime, mailbox) = (round.shared.clone(), round.mailbox.clone());
    let original = round.original.clone();
    let (report, settled) = std::sync::mpsc::channel();
    let leaf: effect::Leaf = Box::new(move |_| {
        runtime.restart.legacy_sigterm();
        assert!(scope::ready_payload().is_err());
        let settle = settle_routine(&mailbox, original);
        let settle = tokio::runtime::Handle::current().block_on(settle);
        report.send(settle).unwrap();
        Ok(Completion::NotSent(NoKey::new(
            Cause::OwnerRefused,
            "owner_refused",
        )))
    });
    let _ = round.submit(leaf).await;
    assert_eq!(recv_within(&settled, WAIT_CAP), "Withdrawn");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn boot_does_not_requeue_a_closed_routine_before_ack() {
    use crate::services::turn_orchestrator::queued_head::v2::Fault;
    let guard = crate::config::TestRuntimeRootGuard::new();
    let _binding_root = native_prepare::BindingRoot::enter(Some(guard.path()));
    let root = guard.path().canonicalize().unwrap();
    let singleton = crate::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let channel = ChannelId::new(synthetic_channel_id());
    let round = no_key_front(&root, &singleton, channel, 0, Some(routine_context())).await;
    let (runtime, mailbox) = (round.shared.clone(), round.mailbox.clone());
    let original = round.original.clone();
    let (report, settled) = std::sync::mpsc::channel();
    let leaf: effect::Leaf = Box::new(move |_| {
        scope::ready_payload().map_err(|error| format!("{error:?}"))?;
        let handle = tokio::runtime::Handle::current();
        let settle = handle.block_on(settle_routine(&mailbox, original));
        report.send(settle).unwrap();
        runtime.restart.legacy_sigterm();
        assert!(scope::start_payload().is_err());
        handle.block_on(mailbox.v2_request(|slot| {
            slot.as_mut().ok_or("no owner")?.fault = Fault::Before;
            Ok(())
        }))?;
        Ok(Completion::NotSent(NoKey::new(
            Cause::OwnerRefused,
            "owner_refused",
        )))
    });
    let crashed = round.submit(leaf).await;
    assert!(crashed.is_err(), "{crashed:?}");
    assert_eq!(recv_within(&settled, WAIT_CAP), "Unconfirmed");

    let successor = no_key_runtime(&root, &singleton, 2);
    successor.restart.legacy_sigterm();
    assert!(super::recover(&successor, channel).await);
    let queue = queue_json(&successor.mailbox(channel)).await;
    assert!(empty(&queue["items"]), "{queue}");
    assert!(empty(&queue["retained_inputs"]), "{queue}");
    assert!(queue["head_injection"].is_null(), "{queue}");
}

async fn no_key_round(channel: u64, front_offset: u64) -> Result<Completion, Failure> {
    no_key_round_with(channel, front_offset, |_| {
        Box::new(move |_| {
            assert_eq!(scope::key_attempted(), Some(false));
            scope::vetoed("fixture refusal");
            Ok(Completion::Held(NoKey::new(
                Cause::Other,
                "fixture refusal",
            )))
        })
    })
    .await
}

struct NoKeyFront {
    shared: Shared,
    mailbox: ChannelMailboxHandle,
    token: Arc<CancelToken>,
    producer: Producer,
    prepared: PreparedPayload,
    original: PendingQueueItem,
    id: u64,
}

const NO_KEY_TICKET: &str = "no-key-front";

fn routine_context() -> serde_json::Value {
    json!({"origin": "routine", "run_id": "no-key-run", "routine_delivery_deadline_ms": u64::MAX})
}

async fn settle_routine(mailbox: &ChannelMailboxHandle, original: PendingQueueItem) -> String {
    let namespace =
        mailbox.v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.namespace.clone()));
    let address = (namespace.await.unwrap().unwrap(), NO_KEY_TICKET.into());
    let settled = mailbox.settle_routine_input(address, original, routine_context(), true);
    format!("{:?}", settled.await.unwrap())
}

async fn queue_json(mailbox: &ChannelMailboxHandle) -> serde_json::Value {
    let queue = mailbox.v2_request(|slot| slot.as_ref().unwrap().json());
    queue.await.unwrap()
}

fn empty(list: &serde_json::Value) -> bool {
    list.as_array().is_none_or(Vec::is_empty)
}

impl NoKeyFront {
    async fn submit(self, leaf: effect::Leaf) -> Result<Completion, Failure> {
        let clock = Arc::new(|| 10_000);
        let submitted =
            (self.producer).submit_front(&self.mailbox, None, self.prepared, clock, leaf);
        await_within(submitted, WAIT_CAP).await
    }
}

fn no_key_runtime(
    root: &std::path::Path,
    singleton: &crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot,
    generation: u64,
) -> Shared {
    let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    std::sync::Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = generation;
    activate_owned(&shared, root, singleton);
    shared
}

async fn no_key_front(
    base: &std::path::Path,
    singleton: &crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot,
    channel: ChannelId,
    front_offset: u64,
    context: Option<serde_json::Value>,
) -> NoKeyFront {
    let root = base.join("runtime");
    std::fs::create_dir_all(&root).unwrap();
    let id = 8_000_000_000_000_000_000 + channel.get();
    let shared = no_key_runtime(base, singleton, 1);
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
    let persistence = crate::services::turn_orchestrator::QueuePersistenceContext::new(
        &ProviderKind::Claude,
        &shared.token_hash,
        None,
    );
    mailbox
        .v2_ensure_channel(&persistence, channel)
        .await
        .unwrap();
    let front = id + front_offset;
    let item: PendingQueueItem = serde_json::from_value(json!({"author_id":7,"message_id":front,"channel_id":channel.get(),"source_message_ids":[front],"queued_generation":1,"text":"our input"})).unwrap();
    let ticket = AdmissionTicket::stored(NO_KEY_TICKET);
    let _ = match context {
        Some(context) => admit_with_context(&mailbox, &item, ticket, context).await,
        None => admit(&mailbox, &item, ticket).await,
    };
    let attempt = cold_attempt(&root, channel.get()).0;
    let producer = Producer::at(shared.clone(), key, Some(token.clone()));
    let prepared = PreparedPayload {
        frame: "our input".into(),
        sources: vec![front.to_string()],
        attempt,
    };
    NoKeyFront {
        shared,
        mailbox,
        token,
        producer,
        prepared,
        original: item,
        id,
    }
}

async fn no_key_round_with(
    channel: u64,
    front_offset: u64,
    leaf: impl FnOnce(&Shared) -> effect::Leaf,
) -> Result<Completion, Failure> {
    let guard = crate::config::TestRuntimeRootGuard::new();
    let _binding_root = native_prepare::BindingRoot::enter(Some(guard.path()));
    let base = guard.path().canonicalize().unwrap();
    let singleton = crate::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
    let channel = ChannelId::new(channel);
    let round = no_key_front(&base, &singleton, channel, front_offset, None).await;
    let (shared, mailbox) = (round.shared.clone(), round.mailbox.clone());
    let (token, id) = (round.token.clone(), round.id);
    let leaf = leaf(&shared);
    let result = round.submit(leaf).await;
    assert!(
        !matches!(result, Ok(Completion::WriteUncertain(_))),
        "{result:?}"
    );
    assert!(mailbox.snapshot().await.cancel_token.is_none());
    assert_eq!(
        shared
            .restart
            .global_active
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert!(token.is_completion_cleanup());
    let owner = native_owner(&shared, channel).await;
    let state = owner.lock().await;
    if front_offset != 0 {
        assert_eq!(state.settlement().attempts().count(), 0);
        let reserved =
            mailbox.v2_request(|slot| Ok(slot.as_ref().unwrap().active_attempt().is_ok()));
        assert!(!reserved.await.unwrap());
        return result;
    }
    let (_, attempt) = state.settlement().attempts().next().unwrap();
    assert!(matches!(attempt.phase, AttemptPhase::NotSent { .. }));
    assert!(attempt.phase.outcome().is_none());
    let snapshot = mailbox
        .v2_request(|s| s.as_ref().unwrap().json())
        .await
        .unwrap();
    assert_eq!(snapshot["items"][0]["text"], "our input", "{snapshot}");
    assert!(snapshot["head_injection"].is_null(), "{snapshot}");
    assert!(
        snapshot["retained_inputs"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "{snapshot}"
    );
    drop(state);
    let next = std::sync::Arc::new(CancelToken::new());
    let user = poise::serenity_prelude::UserId::new(7);
    assert!(mailbox.try_start_turn(next, user, (id + 1).into()).await);
    result
}

#[cfg(target_os = "macos")]
#[path = "tests/activation_e2e_tests.rs"]
mod activation_e2e;

mod pre_key {
    use super::*;
    use crate::services::discord::queue_io::input_owner::drive::claim_turn;
    use crate::services::provider::cancel_token_claude_interrupt::HerdrSubmission;

    const HELD: &str = "NotSent(\"held: PreparationHold { phase: BeforePayload }\")";

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_producer_unwound_pre_key_start_keeps_its_input() {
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
            let path = crate::services::discord::runtime_store::generation_path().unwrap();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "3").unwrap();
            let generation = crate::services::discord::runtime_store::process_generation();
            restart.current_generation = generation;
            restart
                .global_active
                .store(1, std::sync::atomic::Ordering::SeqCst);
            activate(&shared, guard.path());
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
            let attempt = cold_attempt(&root, channel.get()).0;
            let producer = Producer::at(shared.clone(), key, Some(token.clone()));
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
                Ok(Completion::Held(NoKey::new(
                    Cause::Other,
                    "composer running",
                )))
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
            let submitted = producer.submit_front(&mailbox, Some(claim), prepared, clock, leaf);
            let submitted = await_within(submitted, WAIT_CAP).await.unwrap();
            assert_eq!(
                submitted,
                Completion::NotSent(NoKey::new(Cause::Other, "composer running"))
            );
            assert!(
                token.is_completion_cleanup()
                    && token.cancelled.load(std::sync::atomic::Ordering::Acquire)
            );
            if stop {
                token.publish_cancel("explicit_stop");
            }
            let host = TurnHost::NonTerminal;
            let turn = StreamingTurn {
                shared: Some(&shared),
                cancel: token.clone(),
                ..StreamingTurn::test_fixture(
                    None,
                    &ProviderKind::Claude,
                    &host,
                    channel.get(),
                    None,
                    "our input",
                )
            };
            let failure = failure
                .finish_attempt(&turn, Err(Failure::before_key(HELD)), None)
                .unwrap_err();
            assert!(failure.proof().surely_unsent());
            assert_eq!(failure.as_str(), HELD);

            let queue = mailbox
                .v2_request(|slot| slot.as_ref().unwrap().json())
                .await
                .unwrap();
            let originals = queue["items"].as_array().unwrap();
            assert_eq!(originals.len(), 1);
            assert_eq!(originals[0]["message_id"], id);
            assert!(queue["head_injection"].is_null());
            assert_eq!(token.cancel_source().is_some(), stop);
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
