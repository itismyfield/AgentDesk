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

    /// A Discord REST client whose every request is recorded and whose every post fails.
    async fn failing_rest(
        on_first_post: impl FnOnce() + Send + 'static,
    ) -> (Requests, Arc<crate::services::discord::serenity::Http>) {
        use axum::http::{Method, StatusCode, Uri};
        let requests = Requests::default();
        let seen = requests.clone();
        let on_first_post = Arc::new(Mutex::new(Some(on_first_post)));
        let app = axum::Router::new().fallback(move |method: Method, uri: Uri| {
            seen.lock()
                .unwrap()
                .push(format!("{method} {}", uri.path()));
            if method == Method::POST
                && let Some(on_post) = on_first_post.lock().unwrap().take()
            {
                on_post();
            }
            async { StatusCode::INTERNAL_SERVER_ERROR }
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
        for index in 0..=HOLDS.len() {
            drive::wake(drive.clone());
            assert_eq!(await_within(looks.recv(), WAIT_CAP).await, Some(index));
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
            (4, 4),
            "one notice candidate and marker per hold"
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
    }
}
