use super::*;
use crate::services::discord::queue_persistence_context;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, PendingQueueItem,
    pending_queue_item_to_intervention,
};
use poise::serenity_prelude::ChannelId;
use std::path::PathBuf;
use std::time::{Instant, SystemTime};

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
        "target":{"host":"herdr","owner":"cancel-fixture","root":"/fixture","execution_nonce":"fixture"},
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
            "metadata":{"human_input":{"origin_id":format!("origin-{id}")}}}),
            )
            .await
            .unwrap();
    }
}
async fn ambiguous(data: &Data, retained: bool) -> ChannelMailboxHandle {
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
        if retained && text == "alpha" {
            handle.v2_request(|s| {
                let o = s.as_mut().unwrap();
                let key = o.reserve(serde_json::from_value(attempt(S)).unwrap(),
                    serde_json::from_value(payload(vec![])).unwrap())?;
                drop(o.arm(&key, 0)?);
                    let mut input = o.snapshot.head_injection.take().unwrap();
                    input.phase = serde_json::from_value(json!("reserved")).unwrap();
                o.snapshot.items.clear();
                o.snapshot.retained_inputs.push(serde_json::from_value(json!({"input":input,
                    "reason":{"kind":"rejected","reason":"known_not_sent: synthetic_waits_idle"},
                    "disposition":"known_not_sent","notice":{"kind":"retained_retry_required","enqueued":false}}))
                    .map_err(|e|e.to_string())?);
                o.tick(0)
            }).await.unwrap();
        }
    }
    enqueue(&handle, &[C]).await;
    handle
}
async fn ambiguous_choice(retained: bool) {
    let rig = Rig::new().await;
    let data = authorized().await;
    let handle = ambiguous(&data, retained).await;
    let before = snapshot(&handle).await;
    let choices = rig
        .invoke(&data, "cancel-queued", Some(("message_id", "beta")))
        .await;
    assert_eq!(choices["choices"], json!([]), "{choices}");
    let all = rig
        .invoke(&data, "cancel-queued", Some(("message_id", "")))
        .await;
    assert_eq!(all["choices"].as_array().unwrap().len(), 1, "{all}");
    assert_eq!(all["choices"][0]["value"], C.to_string());
    assert_eq!(snapshot(&handle).await, before);
}
async fn ambiguous_cancel(retained: bool) {
    let rig = Rig::new().await;
    let data = authorized().await;
    let handle = ambiguous(&data, retained).await;
    let before = snapshot(&handle).await;
    let reply = content(&rig.invoke_cancel(&data, Some(&S.to_string())).await);
    assert!(reply.contains("모호") && reply.contains("원본"), "{reply}");
    assert_eq!(
        snapshot(&handle).await,
        before,
        "both originals must survive"
    );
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
                    else {"known_not_sent: synthetic_waits_idle"}}),json!("known_not_sent"))};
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
                    == crate::services::discord::queue_exit_feedback_emoji(
                        crate::services::turn_orchestrator::QueueExitKind::Cancelled
                    )),
        "cancel feedback for {id}"
    );
}
#[test]
fn cancel_queued_live_latest_waiting_items_take_the_25_choices() {
    isolated(async {
        let rig = Rig::new().await;
        let data = authorized().await;
        let (handle, _) = empty_owner(&data).await;
        enqueue(&handle, &(B..B + 30).collect::<Vec<_>>()).await;
        let choices = rig
            .invoke(&data, "cancel-queued", Some(("message_id", "")))
            .await;
        let actual: Vec<_> = choices["choices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|choice| choice["value"].as_str().unwrap().to_string())
            .collect();
        let expected: Vec<_> = (B + 5..B + 30).rev().map(|id| id.to_string()).collect();
        assert_eq!(actual, expected);
        let oldest = rig
            .invoke(&data, "cancel-queued", Some(("message_id", &B.to_string())))
            .await;
        assert_eq!(oldest["choices"].as_array().unwrap().len(), 1);
        assert_eq!(oldest["choices"][0]["value"], B.to_string());
    });
}
async fn seed_v1(data: &Data, ids: &[u64]) -> ChannelMailboxHandle {
    let handle = data.shared.mailbox(channel());
    for &id in ids {
        let mut i = pending_queue_item_to_intervention(item(id), SystemTime::now(), Instant::now());
        i.merge_consecutive = false;
        i.has_reply_boundary = true;
        assert!(
            handle
                .enqueue(
                    i,
                    queue_persistence_context(&data.shared, &data.provider, channel())
                )
                .await
                .enqueued
        );
    }
    handle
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
        let choices = rig
            .invoke(&data, "cancel-queued", Some(("message_id", "")))
            .await;
        assert_eq!(choices["choices"].as_array().unwrap().len(), 4);
        assert!(!choices.to_string().contains("123456"));
        data.shared.settings.write().await.owner_user_id = Some(43);
        assert_eq!(
            rig.invoke(&data, "cancel-queued", Some(("message_id", "")))
                .await["choices"],
            json!([])
        );
        let wrong = Data {
            provider: ProviderKind::Codex,
            ..authorized().await
        };
        let (wrong_handle, wrong_path) = empty_owner(&wrong).await;
        enqueue(&wrong_handle, &[987654]).await;
        let wrong_bytes = std::fs::read(&wrong_path).unwrap();
        assert_eq!(
            rig.invoke(&wrong, "cancel-queued", Some(("message_id", "")))
                .await["choices"],
            json!([])
        );
        assert_eq!(std::fs::read(&wrong_path).unwrap(), wrong_bytes);
        assert_eq!(ids(&snapshot(&handle).await), [A, B, C, S]);
    });
}
#[test]
fn cancel_queued_t5_selected_id_cancels_only_that_original() {
    isolated(async {
        let rig = Rig::new().await;
        let data = authorized().await;
        let (handle, _) = seeded(&data).await;
        let choices = rig
            .invoke(&data, "cancel-queued", Some(("message_id", &B.to_string())))
            .await;
        let id = choices["choices"][0]["value"].as_str().expect("B choice");
        let result = rig.invoke_cancel(&data, Some(id)).await;
        assert!(content(&result).contains("취소했어요"), "{result}");
        assert_eq!(ids(&snapshot(&handle).await), [A, C, S]);
        feedback(&data, B);
    });
}
#[test]
fn cancel_queued_t10_invalid_explicit_id_never_clears() {
    isolated(async {
        let data = authorized().await;
        let (handle, path) = seeded(&data).await;
        let before = std::fs::read(&path).unwrap();
        for id in ["", "  ", "abc", "0"] {
            let rig = Rig::new().await;
            let reply = content(&rig.invoke_cancel(&data, Some(id)).await);
            assert!(reply.contains("유효한 큐 메시지 ID"), "{id:?}: {reply}");
            assert_eq!(before, std::fs::read(&path).unwrap());
        }
        assert_eq!(ids(&snapshot(&handle).await), [A, B, C, S]);
    });
}
