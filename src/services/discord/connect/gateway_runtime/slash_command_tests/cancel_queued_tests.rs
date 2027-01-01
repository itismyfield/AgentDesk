use super::*;
use crate::domain::ids::ChannelId;
use crate::domain::ids::{MessageId, UserId};
use crate::services::chat::{
    queue::input_owner, queue_dispatch::persistence_context as queue_persistence_context,
};
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, PendingQueueItem, pending_queue_item_to_intervention,
};
use std::path::PathBuf;
use std::time::SystemTime;

const A: u64 = 1_490_000_000_000_000_100;
const B: u64 = 1_490_000_000_000_000_200;
const C: u64 = 1_490_000_000_000_000_300;
const D: u64 = 1_490_000_000_000_000_400;
const E: u64 = 1_490_000_000_000_000_500;
const S: u64 = 8_000_000_000_000_000_600;
fn channel() -> ChannelId {
    ChannelId::new(discord_mock::CHANNEL_ID)
}
fn item(id: u64) -> PendingQueueItem {
    serde_json::from_value(json!({"author_id":if id == S {1} else {7},
        "message_id":id,"channel_id":channel().get(),"source_message_ids":[id],
        "queued_generation":5,"created_at_wall_time_ms":1793923200000_u64,
        "merge_consecutive":true,"text":format!("앞부분 {id}\n{}","한글".repeat(70))}))
    .unwrap()
}
fn attempt(id: u64) -> Value {
    json!({"nonce":format!("cancel-{id}"),"provider":"claude",
        "target":{"host":"herdr_core","owner":"cancel-fixture","root":"/fixture","execution_nonce":"fixture"},
        "source":{"kind":"existing","session_id":"fixture","transcript":"/fixture/log","file":[1,2],"offset":0}})
}
fn payload(followers: Vec<PendingQueueItem>) -> Value {
    json!({"frame":"frame","digest":"digest","attribution":{},"followers":followers})
}
async fn empty_owner(data: &Data) -> (ChannelMailboxHandle, PathBuf) {
    let p = queue_persistence_context(&data.shared, &data.provider, channel());
    let (path, _) = crate::services::turn_orchestrator::v2_queue(&p, channel()).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let handle = data.shared.mailbox(channel());
    handle
        .v2_adopt(path.clone(), data.shared.token_hash.clone())
        .await
        .unwrap();
    (handle, path)
}
async fn snapshot(handle: &ChannelMailboxHandle) -> Value {
    handle
        .v2_request(|s| s.as_ref().ok_or("no owner")?.json())
        .await
        .unwrap()
}
async fn enqueue(handle: &ChannelMailboxHandle, ids: &[u64]) {
    enqueue_source(handle, ids, None).await;
}
async fn enqueue_source(handle: &ChannelMailboxHandle, ids: &[u64], source: Option<&str>) {
    for &id in ids {
        handle
            .v2_admit_ticket_with_context(
                item(id),
                format!("ticket-{id}"),
                json!({"origin":"headless","source":source,
            "metadata":{"human_input":{"source":source,"origin_id":format!("origin-{id}")}}}),
            )
            .await
            .unwrap();
    }
}
async fn ambiguous(data: &Data) {
    let (handle, _) = empty_owner(data).await;
    for text in ["alpha", "beta"] {
        let mut original = item(S);
        original.text = text.into();
        handle
            .v2_admit_ticket_with_context(
                original,
                format!("ticket-{text}"),
                json!({"origin":"headless","metadata":{"human_input":{"origin_id":text}}}),
            )
            .await
            .unwrap();
    }
    enqueue(&handle, &[C]).await;
}
async fn queued_choices(rig: &Rig, data: &Data, typed: &str) -> Value {
    rig.invoke(data, "cancel-queued", Some(("message_id", typed)))
        .await
}

async fn ambiguous_cancel() {
    use crate::services::chat::status::queue_texts;

    let rig = Rig::new().await;
    let data = authorized().await;
    ambiguous(&data).await;
    let originals = ["alpha".to_owned(), "beta".to_owned(), item(C).text];
    assert_eq!(queue_texts(&data.shared, channel().get()).await, originals);
    let assert_refused = async |reserved: bool| {
        let reply = content(&rig.invoke_cancel(&data, Some(&S.to_string())).await);
        assert_eq!(
            queue_texts(&data.shared, channel().get()).await,
            originals,
            "reserved={reserved}"
        );
        assert_eq!(
            reply.trim(),
            "같은 ID로 취소할 수 있는 원본이 여러 개라 하나만 취소할 수 없어요.",
            "reserved={reserved}"
        );
    };
    assert_refused(false).await;
    let handle = data.shared.mailbox(channel());
    let key = handle
        .v2_request(|slot| {
            slot.as_mut().ok_or("no owner")?.reserve(
                serde_json::from_value(attempt(S)).unwrap(),
                serde_json::from_value(payload(vec![])).unwrap(),
            )
        })
        .await
        .unwrap();
    assert_refused(true).await;
    handle
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            drop(owner.arm(&key, 0)?);
            owner.settle(&key, true, 1)
        })
        .await
        .unwrap();
    assert_eq!(
        queue_texts(&data.shared, channel().get()).await,
        ["beta".to_owned(), item(C).text]
    );
}
#[test]
fn cancel_queued_p2_1_queued_direct_cancel_preserves_both_originals() {
    isolated(ambiguous_cancel());
}
async fn seeded(data: &Data) -> (ChannelMailboxHandle, PathBuf) {
    let (handle, path) = empty_owner(data).await;
    for id in [D, E, 700, 800, 900, 1000] {
        enqueue(&handle, &[id]).await;
        handle.v2_request(move |s| {
            let o=s.as_mut().ok_or("no owner")?;
            let key=o.reserve(serde_json::from_value(attempt(id)).unwrap(),serde_json::from_value(payload(vec![])).unwrap())?;
            drop(o.arm(&key,0)?);
            let mut input=o.snapshot.head_injection.take().unwrap();
            o.snapshot.items.clear();
            input.phase=serde_json::from_value(json!(if id==E {"unknown"} else {"reserved"})).unwrap();
            if [800,900].contains(&id) {input.attempt=None;}
            let (reason,disposition)=if id==E {(json!({"kind":"unconfirmed"}),Value::Null)}
                else if id==900 {(json!({"kind":"rejected","reason":"opaque"}),json!("opaque_unsent"))}
                else if id==800 {(json!({"kind":"rejected","reason":"start_rejected: fixture"}),Value::Null)}
                else {(json!({"kind":"rejected","reason":if id==1000 {"known_not_sent: vetoed: InvalidInput"}
                    else {"known_not_sent: start_target_unready"}}),json!("known_not_sent"))};
            o.snapshot.retained_inputs.push(serde_json::from_value(json!({"input":input,"reason":reason,
                "disposition":disposition,"notice":{"kind":"retained_retry_required","enqueued":id==700}})).map_err(|e|e.to_string())?);
            o.tick(0)
        }).await.unwrap();
    }
    enqueue(&handle, &[A]).await;
    handle
        .v2_request(|s| {
            let o = s.as_mut().ok_or("no owner")?;
            let key = o.reserve(
                serde_json::from_value(attempt(A)).unwrap(),
                serde_json::from_value(payload(vec![])).unwrap(),
            )?;
            drop(o.arm(&key, u64::MAX - 60000)?);
            Ok(())
        })
        .await
        .unwrap();
    enqueue(&handle, &[B, C, S]).await;
    (handle, path)
}
fn ids(state: &Value) -> Vec<u64> {
    state["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["message_id"].as_u64().unwrap())
        .collect()
}
fn content(result: &Value) -> String {
    result["replies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["data"]["content"].as_str().unwrap_or_default())
        .chain(
            result["messages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["content"].as_str().unwrap_or_default()),
        )
        .collect::<Vec<_>>()
        .join("\n")
}
async fn authorized() -> Data {
    let mut data = data(ProviderKind::Claude);
    Arc::get_mut(&mut data.shared).unwrap().token_hash = uuid::Uuid::new_v4().to_string();
    data.shared.settings.write().await.owner_user_id = Some(42);
    data
}
fn feedback(data: &Data, id: u64) {
    assert!(
        data.shared
            .turn_view_reconciler
            .ops()
            .iter()
            .any(|op| op.target.channel_id == channel()
                && op.target.message_id.get() == id
                && op.add
                && op.emoji
                    == crate::services::chat::queue_exit_feedback_emoji(
                        crate::services::turn_orchestrator::QueueExitKind::Cancelled
                    )),
        "cancel feedback for {id}"
    );
}
#[test]
fn cancel_queued_live_delivered_and_cleared_items_are_absent() {
    isolated(async {
        let rig = Rig::new().await;
        let data = authorized().await;
        let (handle, _) = empty_owner(&data).await;
        enqueue(&handle, &[A, B]).await;
        handle
            .v2_request(|slot| {
                let owner = slot.as_mut().unwrap();
                let key = owner.reserve(
                    serde_json::from_value(attempt(A)).unwrap(),
                    serde_json::from_value(payload(vec![])).unwrap(),
                )?;
                drop(owner.arm(&key, 0)?);
                owner.settle(&key, true, 1)
            })
            .await
            .unwrap();
        let choices = queued_choices(&rig, &data, "").await;
        assert_eq!(choices["choices"].as_array().unwrap().len(), 1);
        assert_eq!(choices["choices"][0]["value"], B.to_string());
        assert!(content(&rig.invoke_cancel(&data, None).await).contains("비웠어요"));
        rig.writes.lock().unwrap().clear();
        rig.replies.lock().unwrap().clear();
        enqueue(&handle, &[C]).await;
        let choices = queued_choices(&rig, &data, "").await;
        assert_eq!(choices["choices"].as_array().unwrap().len(), 1);
        assert_eq!(choices["choices"][0]["value"], C.to_string());
        let retained_data = authorized().await;
        seeded(&retained_data).await;
        assert!(content(&rig.invoke_cancel(&retained_data, None).await).contains("비웠어요"));
        rig.writes.lock().unwrap().clear();
        rig.replies.lock().unwrap().clear();
        assert_eq!(
            queued_choices(&rig, &retained_data, "").await["choices"],
            json!([])
        );
    });
}
#[test]
fn cancel_queued_live_just_notified_front_is_present_and_cancelable() {
    isolated(async {
        let rig = Rig::new().await;
        let data = authorized().await;
        let _rest = crate::services::chat::rest_for_test(rig.ctx.http.clone());
        let (handle, _) = empty_owner(&data).await;
        let intervention =
            pending_queue_item_to_intervention(item(A), SystemTime::now(), Instant::now());
        let original =
            input_owner::ingress::original(&data.provider, channel(), None, &intervention).unwrap();
        assert!(matches!(
            original.admit(&handle).await,
            input_owner::admission::Admission::Accepted(_)
        ));
        assert!(
            input_owner::ingress::held(
                &data.shared,
                &handle,
                channel(),
                &original,
                input_owner::ingress::Hold::Modal,
            )
            .await
        );
        assert!(rig.messages.lock().unwrap().iter().any(|message| {
            message["content"] == ""
                && message["embeds"][0]["title"] == "전달 대기"
                && message["embeds"][0]["description"]
                    == "글을 보관했어요. 작업 창에서 질문에 답하면 글을 자동으로 전달해요."
        }));
        rig.writes.lock().unwrap().clear();
        handle
            .v2_request(|slot| {
                let owner = slot.as_mut().unwrap();
                let front = owner.front().unwrap();
                owner.grant_front(&front)?;
                assert!(owner.claim_turn(A, &front).is_some());
                Ok(())
            })
            .await
            .unwrap();
        let choices = queued_choices(&rig, &data, "").await;
        assert_eq!(choices["choices"][0]["value"], A.to_string());
        let selected = choices["choices"][0]["value"].as_str().unwrap();
        assert!(content(&rig.invoke_cancel(&data, Some(selected)).await).contains("취소했어요"));
        assert!(ids(&snapshot(&handle).await).is_empty());
    });
}
#[test]
fn cancel_queued_live_latest_waiting_items_take_the_25_choices() {
    isolated(async {
        let rig = Rig::new().await;
        let data = authorized().await;
        let (handle, _) = empty_owner(&data).await;
        enqueue(&handle, &(B..B + 30).collect::<Vec<_>>()).await;
        let choices = queued_choices(&rig, &data, "").await;
        let actual: Vec<_> = choices["choices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|choice| choice["value"].as_str().unwrap().to_string())
            .collect();
        let expected: Vec<_> = (B + 5..B + 30).rev().map(|id| id.to_string()).collect();
        assert_eq!(actual, expected);
        let oldest = queued_choices(&rig, &data, &B.to_string()).await;
        assert_eq!(oldest["choices"].as_array().unwrap().len(), 1);
        assert_eq!(oldest["choices"][0]["value"], B.to_string());
    });
}
#[test]
fn cancel_queued_t4_scope_and_authorization() {
    isolated(async {
        let rig = Rig::new().await;
        let data = authorized().await;
        let (handle, path) = seeded(&data).await;
        let other = data.shared.mailbox(ChannelId::new(channel().get() + 1));
        other
            .v2_adopt(
                path.with_file_name(format!("{}.json", channel().get() + 1)),
                data.shared.token_hash.clone(),
            )
            .await
            .unwrap();
        other
            .v2_request(|s| {
                s.as_mut()
                    .unwrap()
                    .enqueue_fixture(&item(123456))
                    .map_err(String::from)
            })
            .await
            .unwrap();
        let choices = queued_choices(&rig, &data, "").await;
        assert_eq!(choices["choices"].as_array().unwrap().len(), 4);
        assert!(!choices.to_string().contains("123456"));
        data.shared.settings.write().await.owner_user_id = Some(43);
        assert_eq!(queued_choices(&rig, &data, "").await["choices"], json!([]));
        let wrong = Data {
            provider: ProviderKind::Codex,
            ..authorized().await
        };
        let (wrong_handle, wrong_path) = empty_owner(&wrong).await;
        enqueue(&wrong_handle, &[987654]).await;
        let wrong_bytes = std::fs::read(&wrong_path).unwrap();
        assert_eq!(queued_choices(&rig, &wrong, "").await["choices"], json!([]));
        assert_eq!(std::fs::read(&wrong_path).unwrap(), wrong_bytes);
        assert_eq!(ids(&snapshot(&handle).await), [A, B, C, S]);
    });
}
#[test]
fn cancel_queued_t6_single_cancel_reports_storage_and_mailbox_errors() {
    isolated(async {
        for unreachable in [false, true] {
            let rig = Rig::new().await;
            let data = authorized().await;
            let (handle, _) = seeded(&data).await;
            if unreachable {
                data.shared.mailboxes.insert_unreachable_for_test(channel());
            } else {
                handle
                    .v2_request(|s| {
                        s.as_mut().unwrap().cancel_fault_for_tests(true);
                        Ok(())
                    })
                    .await
                    .unwrap();
            }
            let reply = content(&rig.invoke_cancel(&data, Some(&B.to_string())).await);
            assert!(
                reply.contains("취소") && reply.contains("확인하지 못"),
                "{reply}"
            );
            assert!(!reply.contains("이미 처리"), "{reply}");
        }
    });
}
#[test]
fn cancel_queued_t7_clear_retained_is_durable_quiet_and_preserves_evidence() {
    isolated(async {
        let rig = Rig::new().await;
        let data = authorized().await;
        let (handle, path) = seeded(&data).await;
        let before = snapshot(&handle).await;
        let result = rig.invoke_cancel(&data, None).await;
        let reply = content(&result);
        assert!(
            reply.contains("9개") && reply.contains("앞부분") && reply.contains("유지 1"),
            "{result}"
        );
        assert!(reply.contains("불확정"), "{reply}");
        let state = snapshot(&handle).await;
        assert_eq!(ids(&state), [A]);
        assert_eq!(state["head_injection"], before["head_injection"]);
        for entry in state["retained_inputs"].as_array().unwrap() {
            assert_eq!(entry["notice"], json!({"kind":"cleared","enqueued":true}));
        }
        let uncertain = |v: &Value| {
            v["retained_inputs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["input"]["original"]["message_id"] == E)
                .unwrap()
                .clone()
        };
        let mut expected = uncertain(&before);
        expected["notice"] = json!({"kind":"cleared","enqueued":true});
        assert_eq!(uncertain(&state), expected);
        let cancelled: std::collections::BTreeSet<_> = state["owed_drop_receipts"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| o["outcome"] == "cancelled")
            .map(|o| o["message_id"].as_u64().unwrap())
            .collect();
        assert_eq!(cancelled, [B, C, D, S].into_iter().collect());
        feedback(&data, B);
        feedback(&data, C);
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(20))
            .connect_lazy("postgres://unused:unused@127.0.0.1:1/unused")
            .unwrap();
        assert_eq!(
            input_owner::notice::drain_synchronously_for_tests(
                &pool,
                &handle,
                "claude",
                channel().get()
            )
            .await
            .unwrap(),
            0
        );
        handle
            .v2_adopt(path, data.shared.token_hash.clone())
            .await
            .unwrap();
        handle
            .v2_request(|s| {
                let o = s.as_mut().unwrap();
                o.recover()?;
                assert!(o.requeue_known_not_sent()?.is_empty());
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            input_owner::notice::drain_synchronously_for_tests(
                &pool,
                &handle,
                "claude",
                channel().get()
            )
            .await
            .unwrap(),
            0
        );
        assert_eq!(ids(&snapshot(&handle).await), [A]);
        let uncertain = uncertain(&before);
        let key = json!({"identity": uncertain["input"]["identity"], "attempt": uncertain["input"]["attempt"]});
        handle
            .v2_request(move |s| {
                s.as_mut()
                    .unwrap()
                    .settle(&serde_json::from_value(key).unwrap(), true, 0)
            })
            .await
            .unwrap();
        assert!(
            !snapshot(&handle).await["retained_inputs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["input"]["original"]["message_id"] == E)
        );
        assert!(content(&Rig::new().await.invoke_cancel(&data, None).await).contains("0개"));
    });
}
#[test]
fn cancel_queued_t10_invalid_explicit_id_never_clears() {
    isolated(async {
        let data = authorized().await;
        let (handle, path) = seeded(&data).await;
        let before = std::fs::read(&path).unwrap();
        for id in ["", "  ", "abc", "0", "https://discord.com/channels/a/b/123"] {
            let rig = Rig::new().await;
            let reply = content(&rig.invoke_cancel(&data, Some(id)).await);
            assert!(reply.contains("원문 링크"), "{id:?}: {reply}");
            assert_eq!(before, std::fs::read(&path).unwrap());
        }
        assert_eq!(ids(&snapshot(&handle).await), [A, B, C, S]);
    });
}
#[test]
fn cancel_queued_t11_follower_cancel_revokes_claim_so_drive_progresses() {
    isolated(async {
        let rig = Rig::new().await;
        let data = authorized().await;
        let (handle, _) = empty_owner(&data).await;
        enqueue(&handle, &[C, D]).await;
        assert!(
            handle
                .v2_request(|s| Ok(s.as_ref().unwrap().followers().is_empty()))
                .await
                .unwrap(),
            "same-author machine starts keep their own turns"
        );
        assert!(content(&rig.invoke_cancel(&data, None).await).contains("비웠어요"));
        enqueue_source(&handle, &[A, B], Some("imessage")).await;
        let front = handle
            .v2_request(|s| {
                let o = s.as_mut().unwrap();
                let f = o.front().unwrap();
                o.grant_front(&f)?;
                Ok(f)
            })
            .await
            .unwrap();
        let claim = input_owner::drive::claim_turn(&handle, A, &front)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claim.followers().len(), 1);
        assert!(
            content(&rig.invoke_cancel(&data, Some(&B.to_string())).await).contains("취소했어요")
        );
        let (front, number, followers) = (
            claim.front().clone(),
            claim.number(),
            claim.followers().to_vec(),
        );
        assert!(
            handle
                .v2_request(move |s| s
                    .as_mut()
                    .unwrap()
                    .reserve_claimed(
                        (&front, number),
                        serde_json::from_value(attempt(A)).unwrap(),
                        serde_json::from_value(payload(followers)).unwrap()
                    )
                    .map_err(String::from))
                .await
                .is_err()
        );
        assert_eq!(
            input_owner::drive::grant_stalled_for_tests(handle.clone(), channel().get())
                .await
                .expect("A must progress after follower cancellation")
                .1
                .message_id,
            A
        );
    });
}
#[test]
fn cancel_queued_t12_clear_keeps_active_token_and_held_watch_cannot_restart() {
    isolated(async {
        let data = authorized().await;
        let (handle, _) = empty_owner(&data).await;
        enqueue(&handle, &[S]).await;
        let v2_token = Arc::new(crate::services::provider::CancelToken::new());
        assert!(
            handle
                .try_start_turn(v2_token.clone(), UserId::new(7), MessageId::new(43))
                .await
        );
        handle
            .v2_request(|s| {
                let o = s.as_mut().unwrap();
                let f = o.front().unwrap();
                o.grant_front(&f)?;
                o.hold_front(&f)
            })
            .await
            .unwrap();
        let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = seen.clone();
        let rechecked = Arc::new(tokio::sync::Notify::new());
        let done = rechecked.clone();
        let drive = Arc::new(input_owner::drive::Drive {
            shutdown: None,
            notice: None,
            mailbox: handle.clone(),
            channel: channel().get(),
            settled: Some(Arc::new(move || {
                done.notify_one();
                Box::pin(async {})
            })),
            handoff: Arc::new(move |_| {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Box::pin(async { Ok(()) })
            }),
        });
        let (cleared, wait_for_clear) = std::sync::mpsc::sync_channel(1);
        input_owner::held_watch::arm(
            channel().get(),
            Box::new(move || {
                wait_for_clear.recv_timeout(Duration::from_secs(5)).unwrap();
                crate::services::claude_tui::busy_inject::Screen::Ready
            }),
        );
        let (generation, completed) = input_owner::held_watch::watch_observed(drive, S);
        assert!(content(&Rig::new().await.invoke_cancel(&data, None).await).contains("1개"));
        assert!(
            handle
                .snapshot()
                .await
                .cancel_token
                .as_ref()
                .is_some_and(|t| Arc::ptr_eq(t, &v2_token))
        );
        assert!(!v2_token.cancelled.load(std::sync::atomic::Ordering::SeqCst));
        cleared.send(()).unwrap();
        let observation = tokio::time::timeout(Duration::from_secs(5), completed)
            .await
            .expect("watcher verdict completion timed out")
            .expect("watcher completion closed");
        assert_eq!(observation.generation, generation);
        assert_eq!(observation.verdict, input_owner::held_watch::Verdict::Wake);
        tokio::time::timeout(Duration::from_secs(5), rechecked.notified())
            .await
            .expect("the drive must finish rechecking the empty queue");
        assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 0);
    });
}
#[test]
fn cancel_queued_reads_and_cancels_on_the_owner_node_pg() {
    isolated(async {
        use adk_runtime::services::session_forwarding::loopback_seam::allow_loopback_for_test;
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let _loopback = allow_loopback_for_test(address);
        let url = format!("http://{address}");
        let mut config = crate::config::Config::default();
        config.cluster.nodes.insert(
            "holder-b".into(),
            crate::config::ClusterNodeConfig {
                trusted_forward_origin: Some(url.clone()),
                allow_private_forwarding: true,
                allow_insecure_http_forwarding: true,
                ..Default::default()
            },
        );
        crate::config_live_reload::install(config);
        sqlx::query(
            "INSERT INTO worker_nodes (instance_id, status, capabilities, last_heartbeat_at)
             VALUES ('holder-b', 'online', $1, NOW())",
        )
        .bind(json!({"session_forwarding": true,
            "agentdesk_api": {"base_url": url, "session_forwarding": true}}))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions (session_key, status, provider, channel_id, instance_id, last_heartbeat)
             VALUES ('slash-owner', 'turn_active', 'claude', $1, 'holder-b', NOW())",
        )
        .bind(channel().to_string())
        .execute(&pool)
        .await
        .unwrap();
        let waiting = |id: u64| {
            json!({"message_id": id.to_string(), "author_id": "7",
                "queued_at_ms": 1793923200000_u64, "source": "queued", "text": "owner input"})
        };
        let path = format!("/api/channels/{}/queued-inputs", channel());
        let peer = axum::Router::new()
            .route(
                &path,
                axum::routing::get(move || async move {
                    axum::Json(json!({"count": 2, "inputs": [waiting(A), waiting(B)]}))
                }),
            )
            .route(
                &format!("{path}/cancel"),
                axum::routing::post(move |axum::Json(body): axum::Json<Value>| async move {
                    let removed = match body["message_id"].as_str() {
                        Some(id) if id == A.to_string() => vec![waiting(A)],
                        Some(_) => Vec::new(),
                        None => vec![waiting(A), waiting(B)],
                    };
                    let outcome = if removed.is_empty() {
                        "not_waiting"
                    } else {
                        "cancelled"
                    };
                    axum::Json(
                        json!({"outcome": outcome, "removed": removed, "kept": 1, "error": null}),
                    )
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, peer).await.unwrap() });
        let data = Data {
            shared: crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
                Some(pool.clone()),
            ),
            ..data(ProviderKind::Claude)
        };
        data.shared.settings.write().await.owner_user_id = Some(42);
        let rig = Rig::new().await;
        let choices = queued_choices(&rig, &data, "").await;
        assert_eq!(choices["choices"].as_array().unwrap().len(), 2, "{choices}");
        let one = content(&rig.invoke_cancel(&data, Some(&A.to_string())).await);
        assert_eq!(one.trim(), "대기 중인 글을 취소했어요.");
        let started = content(&rig.invoke_cancel(&data, Some(&C.to_string())).await);
        assert!(started.contains("이미 처리했거나"), "{started}");
        let all = content(&rig.invoke_cancel(&data, None).await);
        assert!(all.contains("대기 중인 글 2개"), "{all}");
        assert!(all.contains("유지 1개"), "{all}");
        sqlx::query(
            "UPDATE worker_nodes SET status='offline', last_heartbeat_at=NOW()-INTERVAL '1 day'",
        )
        .execute(&pool)
        .await
        .unwrap();
        rig.writes.lock().unwrap().clear();
        rig.replies.lock().unwrap().clear();
        let choices = queued_choices(&rig, &data, "").await;
        let choice = &choices["choices"][0];
        assert_eq!(
            choice["name"],
            "담당 컴퓨터가 꺼져 있거나 연결되지 않아 중지 요청을 전달하지 못했어요."
        );
        let picked = content(&rig.invoke_cancel(&data, choice["value"].as_str()).await);
        assert!(picked.contains("목록에서 글을 고르거나"), "{picked}");
        for id in [Some(A.to_string()), None] {
            let offline = content(&rig.invoke_cancel(&data, id.as_deref()).await);
            assert_eq!(
                offline.trim(),
                "담당 컴퓨터가 꺼져 있거나 연결되지 않아 중지 요청을 전달하지 못했어요."
            );
        }
        server.abort();
        pool.close().await;
        db.drop().await;
    });
}
