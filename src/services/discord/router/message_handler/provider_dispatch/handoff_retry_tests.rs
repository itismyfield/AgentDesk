mod held_once_tests {
    //! A person's refused front owes its hold-notice candidate and handback marker once per
    //! hold, however often the owner drive re-judges it; A→B→A is a new hold each time.
    use super::super::super::super::owner_drive_for_test as owner_drive;
    use super::super::super::super::owner_input::held_effects::spy;
    use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
    use crate::services::discord::queue_io::input_owner::drive::{self, Front, Handoff};
    use crate::services::discord::queue_io::input_owner::refusal::{Cause, Failure, NoKey};
    use crate::services::provider::ProviderKind;
    use crate::services::turn_orchestrator::{PendingQueueItem, QueuePersistenceContext};
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use poise::serenity_prelude::{ChannelId, MessageId};
    use serde_json::json;
    use std::os::unix::fs::MetadataExt;
    use std::sync::{Arc, Mutex};
    use tokio::sync::Notify;

    type Requests = Arc<Mutex<Vec<String>>>;

    const PORT_DISCOVERY_AGENT: &str = "Go-http-client/1.1";

    /// A Discord REST client whose every request is recorded and whose every post fails.
    async fn failing_rest(
        on_first_post: impl FnOnce() + Send + 'static,
    ) -> (Requests, Arc<crate::services::discord::serenity::Http>) {
        use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
        let requests = Requests::default();
        let seen = requests.clone();
        let on_first_post = Arc::new(Mutex::new(Some(on_first_post)));
        let app =
            axum::Router::new().fallback(move |method: Method, uri: Uri, headers: HeaderMap| {
                let status = if method == Method::GET
                    && uri == "/"
                    && !headers.contains_key(header::AUTHORIZATION)
                    && headers
                        .get(header::USER_AGENT)
                        .is_some_and(|value| value == PORT_DISCOVERY_AGENT)
                {
                    StatusCode::NOT_FOUND
                } else {
                    seen.lock()
                        .unwrap()
                        .push(format!("{method} {}", uri.path()));
                    if method == Method::POST
                        && let Some(on_post) = on_first_post.lock().unwrap().take()
                    {
                        on_post();
                    }
                    StatusCode::INTERNAL_SERVER_ERROR
                };
                async move { status }
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = crate::services::discord::serenity::HttpBuilder::new("test-token")
            .proxy(proxy)
            .ratelimiter_disabled(true)
            .build();
        (requests, Arc::new(http))
    }

    #[tokio::test]
    async fn hold_effects_run_once_per_writer_generation_even_when_the_writer_changes_mid_notice() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let (channel, message) = (100_000_008_458_300, 100_000_008_458_301_u64);
        // The owner's notice and marker read the channel through the runtime's own mailbox.
        let shared = crate::services::discord::make_shared_data_for_tests();
        let readiness = crate::services::tui_o::writer::host::process_readiness();
        let writer = readiness.claim_for_test(channel);
        let old_host = readiness.hosted_by(channel).unwrap();
        let new_writer = Arc::new(Mutex::new(None));
        let replacement = new_writer.clone();
        let (requests, http) = failing_rest(move || {
            drop(writer);
            *replacement.lock().unwrap() = Some(readiness.claim_for_test(channel));
            assert_ne!(readiness.hosted_by(channel), Some(old_host));
        })
        .await;
        let proxy = http.proxy.clone().unwrap();
        let transport = reqwest::Client::builder()
            .no_proxy()
            .user_agent(PORT_DISCOVERY_AGENT)
            .build()
            .unwrap();
        let _rest = crate::services::discord::shared_state::test_rest::install(http.clone());
        shared.turn_view_reconciler.record_test_reactions(http);
        let mailbox = shared.mailbox(ChannelId::new(channel));
        let dir = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
        let path = dir.join(format!("codex/held-once/{channel}.json"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        mailbox
            .v2_adopt(path.clone(), "input-owner".into())
            .await
            .unwrap();
        let original: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
            "message_id":message,"channel_id":channel,"source_message_ids":[message],
            "queued_generation":1,"text":"held person input","queue_notice_claimed":false}))
        .unwrap();
        let admitted = admit(&mailbox, &original, AdmissionTicket::new()).await;
        assert!(matches!(
            admitted,
            crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
        ));

        // Five looks under one Modal hold whose detail changes, CopyMode, Modal and a repeat; a
        // ninth look's reach proves the eighth settled, and it waits until all is observed.
        const HOLDS: [(Cause, &str); 8] = [
            (Cause::Modal, "Modal: /tmp/pane-a 1"),
            (Cause::Modal, "Modal: /tmp/pane-b 2"),
            (Cause::Modal, "Modal: /tmp/pane-c 3"),
            (Cause::Modal, "Modal: /tmp/pane-d 4"),
            (Cause::Modal, "Modal: /tmp/pane-e 5"),
            (Cause::CopyMode, "CopyMode"),
            (Cause::Modal, "Modal"),
            (Cause::Modal, "Modal: /tmp/pane-f 6"),
        ];
        let (look, mut looks) = tokio::sync::mpsc::unbounded_channel();
        let observed = Arc::new(Notify::new());
        let (held, release) = (mailbox.clone(), observed.clone());
        let sequence = std::sync::atomic::AtomicUsize::new(0);
        let idle: Handoff = Arc::new(move |front: Front| {
            let index = sequence.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let (look, held) = (look.clone(), held.clone());
            let release = release.clone();
            Box::pin(async move {
                let _ = look.send(index);
                await_within(release.notified(), WAIT_CAP).await;
                let Some(&(cause, detail)) = HOLDS.get(index) else {
                    let ctx = QueuePersistenceContext::new(&ProviderKind::Codex, "held", None);
                    let id = MessageId::new(front.1.message_id);
                    held.cancel_queued_primary_message(id, ctx).await;
                    return Ok(());
                };
                let held = held.v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front));
                held.await.unwrap();
                Err(Failure::veto(NoKey::new(cause, detail)))
            })
        });
        let at = (ProviderKind::Codex, channel);
        let drive = owner_drive((mailbox.clone(), None), at, idle, Some(shared.clone()));
        // After each look settled: the queue file's inode and bytes, REST requests, reaction ops.
        let mut after = Vec::new();
        let mut discovery_status = None;
        for index in 0..=HOLDS.len() {
            drive::wake(drive.clone());
            assert_eq!(await_within(looks.recv(), WAIT_CAP).await, Some(index));
            if index == 3 {
                discovery_status = Some(
                    await_within(transport.get(proxy.as_str()).send(), WAIT_CAP)
                        .await
                        .unwrap()
                        .status(),
                );
            }
            let file = (
                std::fs::metadata(&path).unwrap().ino(),
                std::fs::read(&path).unwrap(),
            );
            let rest = requests.lock().unwrap().clone();
            let ops = shared.turn_view_reconciler.ops();
            let marks = ops.iter().filter(|op| op.add && op.emoji == '📬');
            let marks = marks
                .filter(|op| op.target.message_id.get() == message)
                .count();
            after.push((file, rest, (ops.len(), marks), spy::seen(channel)));
            observed.notify_one();
        }
        assert!(new_writer.lock().unwrap().is_some());
        assert_eq!(
            after[2].3,
            (2, 2),
            "the replacement writer reaches its first notice candidate and marker"
        );
        assert_eq!(
            after[8].3,
            (3, 4),
            "one marker per hold; a notice candidate only per hold waiting for a person"
        );
        let (file, rest, ops, _) = &after[1];
        // The first hold claimed its notice durably, tried its post once and added its marker.
        let stored: serde_json::Value = serde_json::from_slice(&file.1).unwrap();
        assert_eq!(stored["items"][0]["queue_notice_claimed"], true, "{stored}");
        let posts = |rest: &[String]| rest.iter().filter(|r| r.starts_with("POST ")).count();
        assert_eq!(posts(rest), 1, "one failed notice post: {rest:?}");
        assert_eq!(ops.1, 1, "the first hold's one 📬 marker");
        // Re-judging that hold published no queue write, sent nothing and touched no reaction.
        let (file, rest, ops, _) = &after[2];
        for (look, later) in after[3..=5].iter().enumerate() {
            assert_eq!(later.0.0, file.0, "look {}: no publish", look + 2);
            assert_eq!(later.0.1, file.1, "look {}: same bytes", look + 2);
            assert_eq!(later.1, *rest, "look {}: no request", look + 2);
            assert_eq!(
                later.2,
                *ops,
                "look {}: no reaction op of any kind",
                look + 2
            );
        }
        // The failed post is never retried by a later hold either: the claim stays spent.
        assert_eq!(posts(&after[8].1), 1, "{:?}", after[8].1);
        assert_eq!(discovery_status, Some(reqwest::StatusCode::NOT_FOUND));

        let before = requests.lock().unwrap().len();
        let authenticated = transport
            .get(proxy.as_str())
            .header(reqwest::header::AUTHORIZATION, "Bot test-token");
        let response = await_within(authenticated.send(), WAIT_CAP).await.unwrap();
        assert_eq!(
            response.status(),
            reqwest::StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(&requests.lock().unwrap()[before..], ["GET /"]);
    }

    #[tokio::test]
    async fn a_refusal_retried_within_the_grace_posts_nothing_and_one_past_it_posts_once() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let channel = 100_000_009_284_100;
        let (retried, held) = (100_000_009_284_101_u64, 100_000_009_284_102_u64);
        let shared = crate::services::discord::make_shared_data_for_tests();
        let _writer =
            crate::services::tui_o::writer::host::process_readiness().claim_for_test(channel);
        let (requests, http) = failing_rest(|| {}).await;
        let _rest = crate::services::discord::shared_state::test_rest::install(http.clone());
        shared.turn_view_reconciler.record_test_reactions(http);
        let mailbox = shared.mailbox(ChannelId::new(channel));
        let dir = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
        let path = dir.join(format!("codex/held-grace/{channel}.json"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        mailbox
            .v2_adopt(path.clone(), "input-owner".into())
            .await
            .unwrap();
        for message in [retried, held] {
            let original: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
                "message_id":message,"channel_id":channel,"source_message_ids":[message],
                "queued_generation":1,"text":"person input","queue_notice_claimed":false}))
            .unwrap();
            let admitted = admit(&mailbox, &original, AdmissionTicket::new()).await;
            assert!(matches!(
                admitted,
                crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
            ));
        }
        let refused = Arc::new(Mutex::new(Vec::new()));
        let (queue, seen) = (mailbox.clone(), refused.clone());
        let idle: Handoff = Arc::new(move |front: Front| {
            let (queue, seen) = (queue.clone(), seen.clone());
            Box::pin(async move {
                let message = front.1.message_id;
                let first = !seen.lock().unwrap().contains(&message);
                if message == retried && !first {
                    let ctx = QueuePersistenceContext::new(&ProviderKind::Codex, "held", None);
                    queue
                        .cancel_queued_primary_message(MessageId::new(message), ctx)
                        .await;
                    return Ok(());
                }
                seen.lock().unwrap().push(message);
                let hold = queue.v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front));
                hold.await.unwrap();
                if message == held && first {
                    Err(Failure::from(r#"NotSent("owner_start_failed")"#))
                } else {
                    Err(Failure::veto(NoKey::new(
                        Cause::WriterBusy,
                        "LockContended",
                    )))
                }
            })
        });
        let drive = owner_drive(
            (mailbox.clone(), None),
            (ProviderKind::Codex, channel),
            idle,
            Some(shared.clone()),
        );
        drive::wake(drive.clone());
        tokio::time::sleep(std::time::Duration::from_secs(14)).await;
        let posts: Vec<_> = (requests.lock().unwrap().iter())
            .filter(|r| r.starts_with("POST "))
            .cloned()
            .collect();
        assert_eq!(refused.lock().unwrap().first(), Some(&retried));
        assert_eq!(
            posts.len(),
            1,
            "only the front held past the grace: {posts:?}"
        );
        let stored: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(stored["items"].as_array().unwrap().len(), 1, "{stored}");
        assert_eq!(stored["items"][0]["message_id"], held, "{stored}");
        assert_eq!(stored["items"][0]["queue_notice_claimed"], true, "{stored}");
    }
    #[tokio::test(flavor = "current_thread")]
    async fn draft_and_dialog_post_once_before_their_front_is_delivered_once() {
        use crate::services::discord::queue_io::input_owner::drive::claim_turn;
        use crate::services::discord::queue_io::input_owner::ingress::Hold;
        use crate::services::discord::shared_state::test_rest::recording_mock;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let _root = crate::config::TestRuntimeRootGuard::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        for (offset, (cause, detail, hold)) in [
            (Cause::DraftUnproven, "DraftNotFullyVisible", Hold::Draft),
            (Cause::Dialog, "Waits(Modal)", Hold::Dialog),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                Hold::from_refusal(Failure::veto(NoKey::new(cause, detail)).proof()),
                Some(hold)
            );
            let channel = 100_000_009_284_320 + offset as u64;
            let message = channel + 10;
            let id = ChannelId::new(channel);
            let queue = shared.mailbox(id);
            let path = crate::services::discord::runtime_store::discord_pending_queue_root()
                .unwrap()
                .join(format!("person-hold-{channel}.json"));
            queue
                .v2_adopt(path, shared.token_hash.clone())
                .await
                .unwrap();
            let item: PendingQueueItem = serde_json::from_value(json!({
                "author_id": 7, "message_id": message, "channel_id": channel,
                "source_message_ids": [message], "queued_generation": 1,
                "text": "person input", "queue_notice_claimed": false
            }))
            .unwrap();
            assert!(matches!(
                admit(&queue, &item, AdmissionTicket::new()).await,
                crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
            ));
            let (log, _rest) = recording_mock(message + 10, channel).await;
            let release = Arc::new(AtomicBool::new(false));
            let delivered = Arc::new(AtomicUsize::new(0));
            let performed = Arc::new(Notify::new());
            let idle: Handoff = {
                let (queue, release, delivered, performed) = (
                    queue.clone(),
                    release.clone(),
                    delivered.clone(),
                    performed.clone(),
                );
                Arc::new(move |front: Front| {
                    let (queue, release, delivered, performed) = (
                        queue.clone(),
                        release.clone(),
                        delivered.clone(),
                        performed.clone(),
                    );
                    Box::pin(async move {
                        if !release.load(Ordering::SeqCst) {
                            queue
                                .v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front))
                                .await?;
                            return Err(Failure::veto(NoKey::new(cause, detail)));
                        }
                        let claim = claim_turn(&queue, message, &front).await?.unwrap();
                        queue
                            .v2_request(move |slot| {
                                let owner = slot.as_mut().unwrap();
                                Ok(owner.complete_claimed_locally(
                                    (claim.front(), claim.number()),
                                    claim.followers().len(),
                                ))
                            })
                            .await??;
                        delivered.fetch_add(1, Ordering::SeqCst);
                        performed.notify_one();
                        Ok(())
                    })
                })
            };
            let mut drive = owner_drive(
                (queue.clone(), None),
                (ProviderKind::Claude, channel),
                idle,
                Some(shared.clone()),
            );
            let pass_settled = Arc::new(Notify::new());
            let completed = pass_settled.clone();
            Arc::get_mut(&mut drive).unwrap().settled = Some(Arc::new(move || {
                let completed = completed.clone();
                Box::pin(async move {
                    completed.notify_one();
                })
            }));
            let posts = || {
                log.lock()
                    .unwrap()
                    .iter()
                    .filter(|(method, _)| method == "POST")
                    .count()
            };
            drive::wake(drive.clone());
            await_within(pass_settled.notified(), WAIT_CAP).await;
            assert_eq!(posts(), 1, "{hold:?}: first handoff posts without waiting");
            assert_eq!(delivered.load(Ordering::SeqCst), 0);
            release.store(true, Ordering::SeqCst);
            drive::wake(drive.clone());
            await_within(performed.notified(), WAIT_CAP).await;
            drive::wake(drive.clone());
            await_within(pass_settled.notified(), WAIT_CAP).await;
            assert_eq!(delivered.load(Ordering::SeqCst), 1);
            assert_eq!(posts(), 1);
            assert!(
                queue
                    .v2_request(|slot| Ok(slot.as_ref().unwrap().front().is_none()))
                    .await
                    .unwrap()
            );
        }
    }

    #[tokio::test]
    async fn typed_hold_requires_evidence_and_preserves_unsent_custody() {
        use crate::services::claude_tui::owner_input as scope;
        use crate::services::discord::queue_io::input_owner::{
            effect, ingress::Hold, pump, refusal::Refusal,
        };

        #[derive(Clone, Copy)]
        enum Evidence {
            None,
            NoKey,
            Rejected,
            KeyAttempted,
            Panicked,
        }
        use Evidence::{KeyAttempted, NoKey as Proven, Panicked, Rejected};

        let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let (_, http) = failing_rest(|| {}).await;
        let _rest = crate::services::discord::shared_state::test_rest::install(http.clone());
        shared.turn_view_reconciler.record_test_reactions(http);
        let dir = crate::services::discord::runtime_store::discord_pending_queue_root()
            .unwrap()
            .join("claude/typed-hold");
        std::fs::create_dir_all(&dir).unwrap();
        let blocked =
            std::io::Error::new(std::io::ErrorKind::WouldBlock, "fixture unavailable").to_string();

        for (offset, (evidence, cause, detail, hold)) in [
            (Evidence::None, Cause::Other, blocked.as_str(), None),
            (Proven, Cause::Other, blocked.as_str(), None),
            (
                Proven,
                Cause::TranscriptUnavailable,
                "cold source binding unavailable",
                Some(Hold::ScreenMissing),
            ),
            (
                Proven,
                Cause::IdleUnobserved,
                "idle_unobserved",
                Some(Hold::ScreenMissing),
            ),
            (Rejected, Cause::InvalidPrompt, "invalid_prompt", None),
            (
                KeyAttempted,
                Cause::Other,
                "capture unavailable after key",
                None,
            ),
            (Panicked, Cause::Other, "panicking effect", None),
        ]
        .into_iter()
        .enumerate()
        {
            let channel = 100_000_008_458_330 + 2 * offset as u64;
            let message = channel + 1;
            let _writer =
                crate::services::tui_o::writer::host::process_readiness().claim_for_test(channel);
            let mailbox = shared.mailbox(ChannelId::new(channel));
            mailbox
                .v2_adopt(dir.join(format!("{channel}.json")), "input-owner".into())
                .await
                .unwrap();
            let original: PendingQueueItem = serde_json::from_value(json!({
                "author_id":7,"message_id":message,"channel_id":channel,
                "source_message_ids":[message],"queued_generation":1,
                "text":"person input","queue_notice_claimed":false
            }))
            .unwrap();
            let ticket = AdmissionTicket::new();
            let admitted = admit(&mailbox, &original, ticket).await;
            assert!(matches!(
                admitted,
                crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
            ));

            let submitter = mailbox.clone();
            let details = detail.to_owned();
            let idle: Handoff = Arc::new(move |front| {
                let (submitter, details) = (submitter.clone(), details.clone());
                Box::pin(async move {
                    let claim = drive::claim_turn(&submitter, front.1.message_id, &front)
                        .await?
                        .ok_or("typed hold lost its grant")?;
                    let nonce = format!("typed-hold-{channel}");
                    let payload = effect::PreparedPayload {
                        frame: front.1.text.clone(),
                        sources: vec![],
                        attempt: json!({"nonce":nonce,"provider":"claude",
                            "target":{"host":"herdr","owner":nonce,"root":"/typed-hold",
                                "execution_nonce":nonce},
                            "source":{"kind":"pre_source","expected_session_id":null,
                                "expected_transcript":null,"binding_watermark":null}}),
                    };
                    let leaf: effect::Leaf = Box::new(move |_| {
                        let refusal = NoKey::new(cause, details);
                        if matches!(evidence, KeyAttempted) {
                            scope::keyed();
                            assert_eq!(scope::key_attempted(), Some(true));
                        }
                        if !matches!(evidence, Evidence::None) {
                            scope::vetoed(refusal.as_str());
                        }
                        match evidence {
                            Rejected => Ok(effect::Completion::Refused(refusal)),
                            KeyAttempted => {
                                Ok(effect::Completion::WriteUncertain(refusal.to_string()))
                            }
                            Panicked => panic!("fixture leaf panicked"),
                            Evidence::None | Proven => Ok(effect::Completion::Held(refusal)),
                        }
                    });
                    let clock = Arc::new(|| chrono::Utc::now().timestamp_millis() as u64);
                    pump::submit_front(&submitter, Some(claim), payload, clock, leaf)
                        .await?
                        .for_handoff()
                })
            });
            let owner = owner_drive(
                (mailbox.clone(), None),
                (ProviderKind::Claude, channel),
                idle,
                Some(shared.clone()),
            );
            let front = mailbox
                .v2_request(|slot| {
                    let owner = slot.as_mut().unwrap();
                    let front = owner.front().unwrap();
                    owner.grant_front(&front)?;
                    Ok(front)
                })
                .await
                .unwrap();
            let result = await_within((owner.handoff)(front), WAIT_CAP)
                .await
                .unwrap_err();
            let proof = if matches!(evidence, Proven | Rejected) {
                Refusal::BeforeKey(cause)
            } else {
                Refusal::Unknown
            };
            assert_eq!(result.proof(), proof, "{detail}");
            assert_eq!(Hold::from_refusal(result.proof()), hold, "{detail}");
            let markers = shared
                .turn_view_reconciler
                .ops()
                .into_iter()
                .filter(|op| op.add && op.emoji == '📬' && op.target.message_id.get() == message)
                .count();
            assert_eq!(markers, usize::from(matches!(evidence, Proven)), "{detail}");
            let state = mailbox
                .v2_request(|slot| slot.as_ref().unwrap().json())
                .await
                .unwrap();
            match evidence {
                Proven => {
                    assert_eq!(state["items"][0]["message_id"], message, "{detail}");
                    assert!(state["head_injection"].is_null(), "{state}");
                }
                Rejected => {
                    assert_eq!(state["items"], json!([]), "{state}");
                    assert_eq!(state["refused_inputs"].as_array().map(Vec::len), Some(1));
                }
                Evidence::None | KeyAttempted | Panicked => {
                    let head = &state["head_injection"];
                    assert_eq!(head["original"]["message_id"], message, "{state}");
                    let phase = if matches!(evidence, Panicked) {
                        "may_have_sent"
                    } else {
                        "unknown"
                    };
                    assert_eq!(head["phase"], phase, "{state}");
                }
            }
        }
    }
}
