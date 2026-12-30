use std::{num::NonZeroU64, sync::Arc};

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::provider::ProviderKind;
#[cfg(unix)]
use crate::services::chat::status::hold_busy_channel;
use crate::services::chat::status::{queue_texts, register_inject_runtime_for_provider};
use crate::services::imsg_reply::agy_input::{self, SELECTED_WRITER, WriterGate, WriterSelection};

use super::tests::{deliver, imsg_reply_obligation_count, post};
use super::{ADMISSION_ENABLED_FOR_TEST, DELIVERY_PROBE_FOR_TEST, DeliveryProbe};

const AGENT: &str = "agent";
const GUID: &str = "p:0/Assistant-GUID";

struct Fixture {
    root: crate::config::TestRuntimeRootGuard,
    spool: tempfile::TempDir,
    db: TestPostgresDb,
    pool: PgPool,
    app: Router,
    state: super::AppState,
    shared: Arc<crate::services::chat::SharedData>,
    destination: u64,
}

impl Fixture {
    async fn new(destination: u64) -> Self {
        Self::with_provider(destination, ProviderKind::Antigravity).await
    }

    async fn with_provider(destination: u64, provider: ProviderKind) -> Self {
        let root = crate::config::TestRuntimeRootGuard::new();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::query(
            "INSERT INTO agents (id, name, provider, discord_channel_id)
             VALUES ($1, $1, $2, $3)",
        )
        .bind(AGENT)
        .bind(provider.as_str())
        .bind(destination.to_string())
        .execute(&pool)
        .await
        .unwrap();
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        let shared = register_inject_runtime_for_provider(
            &registry,
            &[destination],
            Some(pool.clone()),
            provider,
        )
        .await;
        let mut config = crate::config::Config::default();
        config.discord.owner_id = Some(200);
        let state = super::tests::state_with(config, Some(pool.clone()), Some(registry));
        let app = super::super::domains::runtime::router(state.clone()).with_state(state.clone());
        Self {
            root,
            spool: tempfile::tempdir().unwrap(),
            db,
            pool,
            app,
            state,
            shared,
            destination,
        }
    }

    fn selection(&self) -> WriterGate {
        WriterGate::from_selection(
            self.destination,
            Some(WriterSelection {
                root: self.spool.path().to_path_buf(),
                destination: self.destination,
                logical_channel: self.destination,
                generation: NonZeroU64::MIN,
            }),
        )
    }

    async fn request(&self, body: Value) -> (StatusCode, Value) {
        self.request_with_gate(body, self.selection()).await
    }

    async fn request_with_gate(&self, body: Value, gate: WriterGate) -> (StatusCode, Value) {
        if body["source"] == "handoff" {
            let send = super::deliver_turn_input(
                super::HumanInputCaller::CompletedHandoff,
                super::State(self.state.clone()),
                super::Path(AGENT.into()),
                Default::default(),
                body.to_string().into(),
            );
            let (status, super::Json(answer)) = SELECTED_WRITER.scope(gate, send).await;
            return (status, answer);
        }
        SELECTED_WRITER
            .scope(
                gate,
                ADMISSION_ENABLED_FOR_TEST
                    .scope(false, deliver(&self.app, AGENT, &body.to_string())),
            )
            .await
    }

    async fn watcher_start(&self, input: &Value) -> (StatusCode, Value) {
        let start = json!({
            "prompt": input["text"], "channel_id": input["channel_id"],
            "provider": input["provider"], "source": input["source"],
        });
        post(
            &self.app,
            &format!("/agents/{AGENT}/turn/start"),
            &start.to_string(),
        )
        .await
    }

    #[cfg(unix)]
    async fn replay(&self, message: u64, expected: &str, retry_writer: bool) {
        use crate::services::chat::queue::input_owner::drive::grant_stalled_for_tests;
        use crate::services::chat::status::test_support::gateway_ready_for_tests;
        use adk_chat::services::chat::input::start::{
            install_root_recovery_launch, start_idle_for_test, test_support::replay_start::OwnedEnd,
        };
        let channel = crate::domain::ids::ChannelId::new(self.destination);
        let shared = register_inject_runtime_for_provider(
            &crate::services::chat::outbound::registry::new_registry(),
            &[self.destination],
            Some(self.pool.clone()),
            ProviderKind::Antigravity,
        )
        .await;
        let _gateway = gateway_ready_for_tests(&shared, &[self.destination]).await;
        let mailbox = shared.mailbox(channel);
        let persistence = shared.queue_persistence_context(&ProviderKind::Antigravity);
        assert!(
            mailbox
                .v2_adopt_kept_file(&persistence, channel)
                .await
                .unwrap()
        );
        let grant = || grant_stalled_for_tests(mailbox.clone(), self.destination);
        if retry_writer {
            let front = grant().await.unwrap();
            let unready = WriterGate::from_selection(self.destination, None);
            let attempt = start_idle_for_test(shared.clone(), channel, front);
            let refusal = SELECTED_WRITER.scope(unready, attempt).await.unwrap_err();
            assert!(
                refusal.as_str().contains("writer unavailable"),
                "{refusal:?}"
            );
        }
        let front = grant()
            .await
            .expect("writer recovery must retry the same input");
        assert_eq!(front.1.message_id, message);
        let author = front.1.author_id;
        let expected = expected.to_owned();
        let _launch = install_root_recovery_launch(
            channel,
            Box::new(move |owner, text| {
                assert_eq!(text, expected);
                assert_eq!(owner.claim().front().1.author_id, 200);
                tokio::spawn(owner.settle(OwnedEnd::HandOff));
                Ok(())
            }),
        );
        let result = SELECTED_WRITER
            .scope(
                self.selection(),
                start_idle_for_test(shared.clone(), channel, front),
            )
            .await;
        assert!(
            result.is_ok(),
            "stored author={author} expected=200 channel={channel}: {result:?}"
        );
        assert!(queue_texts(&shared, self.destination).await.is_empty());
    }

    async fn finish(self) {
        drop((self.app, self.shared, self.state));
        self.pool.close().await;
        self.db.drop().await;
        drop(self.root);
    }
}

fn assistant_input(destination: u64) -> Value {
    json!({
        "author_discord_user_id": "200", "source": "imessage", "origin_id": GUID,
        "channel_id": destination.to_string(), "provider": "antigravity", "text": "status?",
    })
}

fn handoff_input(id: u64) -> Value {
    let mut input = assistant_input(id);
    input["source"] = json!("handoff");
    input["handoff_parent"] = json!(id);
    input["origin_id"] = json!(format!("handoff:{}", "a".repeat(64)));
    input
}

#[cfg(unix)]
fn accepted_message(answer: &Value) -> u64 {
    let turn = answer["turn_id"].as_str().unwrap();
    turn.rsplit(':').next().unwrap().parse().unwrap()
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn s1b_activated_legacy_watcher_start_409_delivers_the_same_original_once_pg() {
    let fixture = Fixture::new(7_896_450).await;
    let input = assistant_input(fixture.destination);
    let answer = SELECTED_WRITER
        .scope(fixture.selection(), fixture.watcher_start(&input))
        .await;
    assert_eq!(answer.0, StatusCode::CONFLICT, "{}", answer.1);
    assert_eq!(answer.1["error"], "imessage_deliver_required");
    assert_eq!(imsg_reply_obligation_count(&fixture.pool).await, 0);
    assert!(
        queue_texts(&fixture.shared, fixture.destination)
            .await
            .is_empty()
    );
    assert_eq!(std::fs::read_dir(fixture.spool.path()).unwrap().count(), 0);

    let _busy = hold_busy_channel(&fixture.shared, fixture.destination).await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let probe = DeliveryProbe {
        entered: Some(entered.clone()),
        release: Some(release.clone()),
        ..Default::default()
    };
    let (first, racing) = tokio::join!(
        DELIVERY_PROBE_FOR_TEST.scope(probe.clone(), fixture.request(input.clone())),
        async {
            let result =
                tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified()).await;
            let racing = fixture.request(input.clone()).await;
            release.notify_one();
            result.expect("the first delivery owns the origin");
            racing
        },
    );
    assert_eq!(racing.0, StatusCode::ACCEPTED, "{}", racing.1);
    assert_eq!(racing.1["error"], "admission_pending");
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    assert_eq!(first.1["delivery"], "queued", "{}", first.1);
    assert_eq!(first.1["reason"], "accepted");
    assert_eq!(
        fixture
            .request_with_gate(
                input.clone(),
                WriterGate::from_selection(fixture.destination, None)
            )
            .await,
        first
    );
    assert_eq!(probe.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        queue_texts(&fixture.shared, fixture.destination).await,
        ["status?"]
    );
    assert_eq!(imsg_reply_obligation_count(&fixture.pool).await, 1);
    let row = crate::db::imsg_reply::read_obligation(&fixture.pool, GUID)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.source, "external");
    let message = accepted_message(&first.1);
    let bound = agy_input::bound_row(
        Some(&fixture.pool),
        &ProviderKind::Antigravity,
        fixture.destination,
        message,
        true,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(bound.origin_id, GUID);
    let stored = crate::services::turn_orchestrator::read_channel_queue(
        &ProviderKind::Antigravity,
        fixture.shared.queue_fixture_parts().1,
        crate::domain::ids::ChannelId::new(fixture.destination),
    )
    .unwrap()
    .unwrap()
    .into_items();
    assert_eq!(stored[0].message_id, message);
    let restore = |channel, author, text| {
        agy_input::restore_bound(
            &row,
            &ProviderKind::Antigravity,
            (channel, message),
            author,
            text,
        )
    };
    SELECTED_WRITER
        .scope(fixture.selection(), async {
            assert!(restore(fixture.destination, 200, "status?").is_ok());
            for result in [
                restore(fixture.destination, 7, "status?"),
                restore(fixture.destination, 200, "changed"),
                restore(fixture.destination + 1, 200, "status?"),
            ] {
                assert!(matches!(result, Err(agy_input::RestoreError::Mismatch(_))));
            }
        })
        .await;
    {
        use crate::config::session_hosts::force_for_test;
        let id = fixture.destination;
        let _unknown = force_for_test(None, &[]);
        assert!(matches!(
            restore(id, 200, "status?"),
            Err(agy_input::RestoreError::Retry(_))
        ));
        let _remote = force_for_test(Some("local"), &[(id, "remote")]);
        assert!(matches!(
            restore(id, 200, "status?"),
            Err(agy_input::RestoreError::Mismatch(_))
        ));
    }
    fixture.replay(message, "status?", true).await;
    let mut changed = input;
    changed["text"] = json!("changed");
    assert_eq!(fixture.request(changed).await.0, StatusCode::CONFLICT);
    fixture.finish().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn agy_card_origin_delivers_once_pg() {
    for (channel, prefix, resend) in [
        (7_896_459, "a2ui", false),
        (7_896_460, "a2ui-modal", false),
        (7_896_461, "a2ui", true),
    ] {
        let fixture = Fixture::new(channel).await;
        let _busy = hold_busy_channel(&fixture.shared, fixture.destination).await;
        let mut body = if prefix == "a2ui" {
            crate::services::chat::button_cards::fixtures::pressed(
                &fixture.pool,
                "antigravity",
                channel,
                channel,
            )
            .await
        } else {
            let mut body = assistant_input(channel);
            let token = uuid::Uuid::new_v4().simple().to_string();
            let origin = format!("{prefix}:{token}:r1:0");
            body["origin_id"] = json!(origin);
            body["source"] = json!("a2ui_card");
            sqlx::query("INSERT INTO discord_chat_cards(card_token,channel_id,agent_id,provider,card_message_id,snapshot,revision,pending_origin,pending_user_id,pending_payload,delivery_state,expires_at)
            VALUES ($1,$2,$3,'antigravity',19,'{}',1,$4,200,$5,'pending',now()+interval '1 hour')")
            .bind(&token).bind(channel as i64).bind(AGENT).bind(&origin).bind(&body).execute(&fixture.pool).await.unwrap();
            body
        };
        if resend {
            use crate::services::cluster::attachment_transfer as files;
            let identity = files::AttachmentMessageIdentity {
                provider: "antigravity".into(),
                channel_id: channel.to_string(),
                user_msg_id: "90123".into(),
            };
            let bundle = files::validate_attachment_bundle_v1(
                files::AttachmentBundleV1 {
                    version: files::ATTACHMENT_BUNDLE_V1,
                    identity: identity.clone(),
                    source_attachment_count: 1,
                    entries: vec![files::AttachmentEntryV1 {
                        filename: "note.txt".into(),
                        bytes: b"note".to_vec(),
                        sha256: files::attachment_sha256_hex(b"note"),
                    }],
                },
                &identity,
            )
            .unwrap();
            let reference = files::store::put_checked(&fixture.pool, &bundle)
                .await
                .unwrap();
            body["text"] = json!("[Attachments] 1 file(s), message 90123\n\n인용한 글");
            body["resend"] = json!({"uploads":[reference],"prompt":"인용한 글"});
            let mut missing = body.clone();
            missing["resend"]["uploads"][0]["bundle_id"] = json!(uuid::Uuid::new_v4().to_string());
            for pending in [&missing, &body] {
                sqlx::query("UPDATE discord_chat_cards SET pending_payload=$1 WHERE pending_origin=$1::jsonb->>'origin_id'")
                    .bind(pending).execute(&fixture.pool).await.unwrap();
                if pending == &missing {
                    let (status, error) = fixture.request(missing.clone()).await;
                    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
                    assert_eq!(error["error"], "attachment_unavailable");
                    assert!(queue_texts(&fixture.shared, channel).await.is_empty());
                }
            }
        }
        let origin = body["origin_id"].as_str().unwrap();
        let probe = DeliveryProbe::default();
        let first = DELIVERY_PROBE_FOR_TEST
            .scope(probe.clone(), fixture.request(body.clone()))
            .await;
        assert_eq!(first.1["delivery"], "queued", "{first:?}");
        assert_eq!(
            DELIVERY_PROBE_FOR_TEST
                .scope(probe.clone(), fixture.request(body.clone()))
                .await,
            first
        );
        assert_eq!(probe.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        let queued = queue_texts(&fixture.shared, fixture.destination).await;
        assert_eq!(queued.len(), 1);
        let text = queued[0].as_str();
        if resend {
            assert!(
                text.contains("[File uploaded]") && text.ends_with("인용한 글"),
                "{text}"
            );
        } else {
            assert_eq!(text, body["text"].as_str().unwrap());
        }
        let row = crate::db::imsg_reply::read_obligation(&fixture.pool, origin)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.source, "external");
        assert_eq!(row.person_id, 200);
        let message = accepted_message(&first.1);
        let restore = || {
            agy_input::restore_bound(
                &row,
                &ProviderKind::Antigravity,
                (channel, message),
                200,
                text,
            )
        };
        assert!(restore().is_err());
        SELECTED_WRITER
            .scope(fixture.selection(), async {
                assert_eq!(restore().unwrap().guid, origin);
            })
            .await;
        fixture.replay(message, text, false).await;
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM imsg_reply_obligations WHERE source='imessage'"
            )
            .fetch_one(&fixture.pool)
            .await
            .unwrap(),
            0
        );
        body["author_discord_user_id"] = json!("201");
        assert_eq!(fixture.request(body).await.0, StatusCode::FORBIDDEN);
        fixture.finish().await;
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn agy_old_card_releases_next_input_and_reopens_only_that_press_pg() {
    use crate::services::chat::button_cards::{fixtures::pressed, settle};
    use crate::services::chat::queue::input_owner::{
        admission::{Admission, admit},
        drive::grant_stalled_for_tests,
        routine::synthetic_original,
    };
    use crate::services::turn_orchestrator::{QueuePersistenceContext, v2_queue};
    use adk_chat::services::chat::input::start::start_idle_for_test;
    for (id, source, notice) in [
        (7_896_461, "a2ui_card", "단추를 다시 눌러 주세요."),
        (
            7_896_466,
            "handoff",
            "이 채널에 이어서 진행해 달라고 보내 주세요.",
        ),
        (
            7_896_467,
            "imessage",
            "같은 내용을 새 메시지로 보내 주세요.",
        ),
    ] {
        let channel = crate::domain::ids::ChannelId::new(id);
        let fixture = Fixture::new(id).await;
        let _busy = hold_busy_channel(&fixture.shared, id).await;
        let pool = &fixture.pool;
        let card = pressed(pool, "antigravity", id, id).await;
        let body = match source {
            "a2ui_card" => card.clone(),
            "handoff" => handoff_input(id),
            _ => assistant_input(id),
        };
        let (_, accepted) = fixture.request(body.clone()).await;
        assert_eq!(accepted["delivery"], "queued", "{accepted}");
        if source == "a2ui_card" {
            assert_eq!(body["oneShot"], true);
            settle(pool, &body, 200, &accepted, "pending")
                .await
                .unwrap();
        }
        let node = register_inject_runtime_for_provider(
            &crate::services::chat::outbound::registry::new_registry(),
            &[id],
            Some(pool.clone()),
            ProviderKind::Antigravity,
        )
        .await;
        let _gateway =
            crate::services::chat::status::test_support::gateway_ready_for_tests(&node, &[id])
                .await;
        let mailbox = node.mailbox(channel);
        let previous = QueuePersistenceContext::new(&ProviderKind::Antigravity, "previous", None);
        let (path, namespace) = v2_queue(&previous, channel).unwrap();
        mailbox.v2_ensure_channel(&previous, channel).await.unwrap();
        let turn = accepted["turn_id"].as_str().unwrap();
        for (key, text) in [
            (turn, body["text"].as_str().unwrap()),
            (&format!("discord:{id}:999"), "next"),
        ] {
            let (old, ticket) = synthetic_original(key, id, text, 1).unwrap();
            assert!(matches!(
                admit(&mailbox, &old, ticket).await,
                Admission::Accepted(_)
            ));
        }
        mailbox
            .v2_adopt(path.clone(), namespace.clone())
            .await
            .unwrap();
        let front = grant_stalled_for_tests(mailbox.clone(), id).await.unwrap();
        let result = SELECTED_WRITER
            .scope(
                fixture.selection(),
                start_idle_for_test(node.clone(), channel, front),
            )
            .await;
        assert!(result.unwrap_err().as_str().contains("binding mismatch"));
        if source == "a2ui_card" {
            let offline = sqlx::postgres::PgPoolOptions::new()
                .connect_lazy_with((*pool.connect_options()).clone());
            offline.close().await;
            crate::services::queue::settle_v2_drops(
                Some(&offline),
                &mailbox,
                "antigravity",
                channel,
            )
            .await;
            mailbox.v2_adopt(path, namespace).await.unwrap();
        }
        let next = grant_stalled_for_tests(mailbox.clone(), id).await.unwrap();
        assert_eq!(next.1.text, "next");
        for _ in 0..2 {
            crate::services::queue::settle_v2_drops(Some(pool), &mailbox, "antigravity", channel)
                .await;
        }
        let origin = card["origin_id"].as_str().unwrap();
        if source == "a2ui_card" {
            let token = origin.split(':').nth(1).unwrap();
            crate::services::chat::button_cards::fixtures::press_again(
                pool,
                "antigravity",
                id,
                token,
            )
            .await;
        } else {
            let pending: Value = sqlx::query_scalar(
                "SELECT pending_payload FROM discord_chat_cards
                 WHERE pending_origin=$1 AND delivery_state='pending' AND status='active'",
            )
            .bind(origin)
            .fetch_one(pool)
            .await
            .unwrap();
            assert_eq!(pending, card);
        }
        let notices: Vec<String> = sqlx::query_scalar(
            "SELECT content FROM message_outbox WHERE target=$1 AND source='retained_input_notice'",
        )
        .bind(format!("channel:{id}"))
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains(notice), "{notices:?}");
        fixture.finish().await;
    }
}

#[cfg(unix)]
#[test]
fn agy_human_input_after_turn_and_queued_handoff_pg() {
    use crate::services::chat::{button_cards::fixtures::pressed, mailbox_finish_turn};
    use adk_chat::services::chat::input::start::{
        install_root_recovery_launch, test_support::replay_start::OwnedEnd,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for (id, source, busy) in [
        (7_896_462, "handoff", true),
        (7_896_463, "handoff", false),
        (7_896_464, "a2ui_card", false),
        (7_896_465, "imessage", false),
    ] {
        let fixture = runtime.block_on(Fixture::new(id));
        let channel = crate::domain::ids::ChannelId::new(id);
        let writer = fixture.selection();
        let run = async {
            let _busy = hold_busy_channel(&fixture.shared, id).await;
            if !busy {
                let end =
                    mailbox_finish_turn(&fixture.shared, &ProviderKind::Antigravity, channel).await;
                assert!(end.removed_token.is_some());
            }
            let input = match source {
                "handoff" => handoff_input(id),
                "a2ui_card" => pressed(&fixture.pool, "antigravity", id, id).await,
                _ => assistant_input(id),
            };
            let (tx, rx) = tokio::sync::oneshot::channel();
            let _launch = (!busy).then(|| {
                install_root_recovery_launch(
                    channel,
                    Box::new(move |owner, text| {
                        let delivered = (owner.claim().front().1.author_id, text.to_owned());
                        tokio::spawn(async move {
                            owner.settle(OwnedEnd::HandOff).await;
                            let _ = tx.send(delivered);
                        });
                        Ok(())
                    }),
                )
            });
            let (status, reply) = fixture.request(input.clone()).await;
            assert_eq!(status, StatusCode::OK, "{reply}");
            assert_eq!(reply["delivery"], "queued", "{reply}");
            let prompt = input["text"].as_str().unwrap();
            if busy {
                fixture
                    .replay(accepted_message(&reply), prompt, false)
                    .await;
            } else {
                let sent = tokio::time::timeout(std::time::Duration::from_secs(5), rx)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(sent, (200, prompt.to_owned()));
                assert!(queue_texts(&fixture.shared, id).await.is_empty());
            }
            fixture.finish().await;
        };
        SELECTED_WRITER.sync_scope(writer, || runtime.block_on(run));
    }
}
