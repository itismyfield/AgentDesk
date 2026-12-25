use std::collections::HashMap;
use std::time::Duration;

use axum::{Router, http::StatusCode};
use poise::serenity_prelude::ChannelId;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::tests::{post, router};
use crate::server::routes::agents_turn_target::rotation::advance::advance_all;
use crate::services::discord::admin_host_guard::tests::api_child;
use crate::services::discord::health::test_support::{HeadlessHost, admit_child_thread};
use crate::services::discord::health::{claim_kinded, end_turn};
use crate::services::discord::{OWNER_ADOPTS_FOR_TEST, input_mailbox_for_test};
use crate::services::provider::ProviderKind;
use crate::services::tui_o::turn_mode::TestConfirmation;
use crate::services::turn_orchestrator::ActiveTurnKind;

const AGENT: &str = "thread-start-agent";

struct Rotating {
    host: HeadlessHost,
    app: Router,
    channel: u64,
    unknown: HashMap<String, Instant>,
}

impl Rotating {
    async fn new(channel: u64, provider: ProviderKind) -> Self {
        let (id, thread) = (ChannelId::new(channel), ChannelId::new(channel + 1));
        let host = HeadlessHost::with_thread(id, thread, provider.clone()).await;
        sqlx::query(
            "INSERT INTO agents (id, name, provider, discord_channel_id) VALUES ($1, $1, $2, $3)",
        )
        .bind(AGENT)
        .bind(provider.as_str())
        .bind(channel.to_string())
        .execute(&host.pool)
        .await
        .unwrap();
        host.hold_owner_wakes();
        let generation = crate::services::discord::runtime_store::generation_path().unwrap();
        std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
        std::fs::write(generation, "5").unwrap();
        let app = router(Some(host.pool.clone()), Some(host.registry.clone()));
        Self {
            host,
            app,
            channel,
            unknown: HashMap::new(),
        }
    }

    async fn ask(&self, origin: &str) -> Value {
        let body = json!({
            "channel_id":self.channel.to_string(), "new_session":true,
            "prompt":format!("handoff {origin}"), "origin_id":origin
        })
        .to_string();
        let uri = format!("/agents/{AGENT}/turn/start");
        let (status, answer) = OWNER_ADOPTS_FOR_TEST
            .scope(true, post(&self.app, &uri, &body))
            .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        answer
    }

    async fn advance(&mut self) -> bool {
        let step = advance_all(&self.host.registry, &self.host.pool, "", &mut self.unknown);
        OWNER_ADOPTS_FOR_TEST
            .scope(true, Box::pin(step))
            .await
            .unwrap()
    }

    async fn count(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql)
            .fetch_one(&self.host.pool)
            .await
            .unwrap()
    }

    async fn clears(&self) -> i64 {
        self.count(
            "SELECT COUNT(*) FROM audit_logs
             WHERE action='reset' AND detail->>'reason'='turn/start:new_session'",
        )
        .await
    }

    async fn kept(&self) -> i64 {
        self.count("SELECT COUNT(*) FROM kv_meta WHERE starts_with(key, 'session-rotation:')")
            .await
    }

    async fn owner_input(&self) -> String {
        let owner = input_mailbox_for_test(&self.host.shared, self.channel)
            .v2_request(|owner| owner.as_ref().map(|owner| owner.json()).transpose())
            .await
            .unwrap();
        format!("{owner:?}")
    }

    async fn close(self) {
        drop(self.app);
        self.host.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_session_waits_for_an_undelivered_agy_answer_pg() {
    if !api_child(concat!(
        module_path!(),
        "::new_session_waits_for_an_undelivered_agy_answer_pg"
    )) {
        return;
    }
    let mut f = Rotating::new(9_747_501, ProviderKind::Antigravity).await;
    crate::server::routes::agents_input_result::tests::hold_recorded(f.channel, 77, "running");
    let answer = f.ask("rotate-agy").await;
    assert_eq!(answer["status"], "queued", "{answer}");
    assert!(f.advance().await);
    assert_eq!((f.clears().await, f.kept().await), (0, 1));
    f.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_session_never_discards_input_that_already_waits_pg() {
    use crate::services::turn_orchestrator::queued_head::v2_types::{
        AttemptIdentity, AttemptSource, PreparedPayload, TargetIdentity,
    };

    if !api_child(concat!(
        module_path!(),
        "::new_session_never_discards_input_that_already_waits_pg"
    )) {
        return;
    }
    let provider = ProviderKind::Claude;
    let mut f = Rotating::new(9_747_511, provider.clone()).await;
    let _hosts = crate::config::session_hosts::force_for_test(
        Some("test-node"),
        &[(f.channel, "test-node")],
    );
    let kind =
        crate::services::tui_o::cutover::intake_route::provider_kind(provider.as_str()).unwrap();
    let thread = ChannelId::new(f.channel + 1);
    let _admitted = admit_child_thread(ChannelId::new(f.channel), thread, kind);
    let _running = claim_kinded(&f.host.shared, f.channel, ActiveTurnKind::UserOrAgent).await;
    for origin in ["rotate-1", "rotate-2"] {
        let answer = f.ask(origin).await;
        assert_eq!(answer["status"], "queued", "{answer}");
    }
    end_turn(&f.host.shared, f.channel).await;
    assert!(f.advance().await);
    assert_eq!((f.clears().await, f.kept().await), (1, 1));
    assert!(f.owner_input().await.contains("handoff rotate-1"));

    let direct = f.ask("rotate-3").await;
    assert_eq!(direct["status"], "queued", "{direct}");
    assert!(f.advance().await);
    assert_eq!((f.clears().await, f.kept().await), (1, 2));

    let attempt = AttemptIdentity {
        nonce: "sent-rotation".into(),
        provider: provider.as_str().into(),
        target: TargetIdentity {
            host: "herdr".into(),
            owner: "pane".into(),
            root: "/test".into(),
            execution_nonce: "run".into(),
        },
        source: AttemptSource::PreSource {
            expected_session_id: None,
            expected_transcript: None,
            binding_watermark: None,
        },
    };
    let payload = PreparedPayload {
        frame: "frame".into(),
        digest: "digest".into(),
        attribution: json!({}),
        followers: Vec::new(),
    };
    input_mailbox_for_test(&f.host.shared, f.channel)
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let key = owner.reserve(attempt, payload)?;
            owner.arm(&key, 0).map(drop)
        })
        .await
        .unwrap();
    assert!(f.advance().await);
    assert_eq!((f.clears().await, f.kept().await), (1, 2));
    assert!(f.owner_input().await.contains("handoff rotate-1"));
    f.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_session_keeps_the_handoff_when_the_channel_stays_unknown_pg() {
    if !api_child(concat!(
        module_path!(),
        "::new_session_keeps_the_handoff_when_the_channel_stays_unknown_pg"
    )) {
        return;
    }
    let mut f = Rotating::new(9_747_521, ProviderKind::Antigravity).await;
    let _unknown = TestConfirmation::new(f.channel);
    let answer = f.ask("rotate-unknown").await;
    assert_eq!(answer["status"], "queued", "{answer}");
    assert!(f.advance().await);
    assert_eq!((f.clears().await, f.kept().await), (0, 1));
    for since in f.unknown.values_mut() {
        *since -= Duration::from_secs(61);
    }
    assert!(!f.advance().await);
    assert!(!f.advance().await);
    assert_eq!((f.clears().await, f.kept().await), (0, 1));
    let notices = "SELECT COUNT(*) FROM message_outbox WHERE reason_code='session_rotation.kept'";
    assert_eq!(f.count(notices).await, 1);
    f.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_user_clear_discards_the_waiting_handoff_pg() {
    if !api_child(concat!(
        module_path!(),
        "::a_user_clear_discards_the_waiting_handoff_pg"
    )) {
        return;
    }
    let mut f = Rotating::new(9_747_531, ProviderKind::Claude).await;
    let _hosts = crate::config::session_hosts::force_for_test(
        Some("test-node"),
        &[(f.channel, "test-node")],
    );
    let kind = crate::services::tui_o::cutover::intake_route::provider_kind("claude").unwrap();
    let thread = ChannelId::new(f.channel + 1);
    let _admitted = admit_child_thread(ChannelId::new(f.channel), thread, kind);
    let _running = claim_kinded(&f.host.shared, f.channel, ActiveTurnKind::UserOrAgent).await;
    let answer = f.ask("rotate-discarded").await;
    assert_eq!(answer["status"], "queued", "{answer}");

    let clear = json!({"reason":"user asked", "provider":"claude"}).to_string();
    let uri = format!("/channels/{}/clear", f.channel);
    let (status, cleared) = post(&f.app, &uri, &clear).await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert!(!f.advance().await);
    let started = f.owner_input().await.contains("handoff rotate-discarded");
    assert_eq!((f.clears().await, f.kept().await, started), (0, 0, false));
    f.close().await;
}
