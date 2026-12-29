#![cfg(unix)]

use crate::services::chat::status::test_support::queued_for_process;
use std::sync::Arc;

use crate::domain::ids::{ChannelId, MessageId, UserId};
use poise::serenity_prelude as serenity;
use serde_json::Value;

use crate::db::session_transcripts::{ChannelClearFence, capture_channel_clear_fence_for_test};
use crate::domain::provider::ProviderKind;
use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
use crate::services::chat::actions::SESSION_CLEARED_RESPONSE;
use crate::services::chat::admin_host_guard::tests::{LiveCore, Recorder, live_core};
use crate::services::chat::host_defer_gate::tests::{Case, map_channel, postgres};
use crate::services::chat::host_teardown_fixture_test_host::shared_on;
use crate::services::chat::host_teardown_gate::test_support::{Stored, channel_key};
use crate::services::chat::terminal::relay_e2e::discord_mock;
use crate::services::chat::{Data, Error, SharedData};
use crate::services::provider_hosting::ForcedHosting;
use crate::services::turn_orchestrator::{Intervention, QueuePersistenceContext};

const NODE: &str = "mac-mini";

struct Rig {
    api: Recorder,
    ctx: serenity::Context,
    data: Data,
    shared: Arc<SharedData>,
    pool: sqlx::PgPool,
    db: crate::db::test_postgres_db::TestPostgresDb,
    gateway: tokio::task::JoinHandle<()>,
}

struct Channel {
    id: ChannelId,
    core: LiveCore,
    fence: ChannelClearFence,
}

impl Rig {
    async fn start() -> Self {
        let (db, pool) = postgres().await;
        let mut shared = shared_on(&pool).await;
        Arc::get_mut(&mut shared).unwrap().token_hash =
            crate::db::dispatched_sessions::hosted_execution::test_support::TOKEN.into();
        let api = Recorder::start().await;
        let (_, gateway_url, gateway) =
            discord_mock::start(discord_mock::DiscordMockState::new()).await;
        let rest = format!("http://127.0.0.1:{}", api.port);
        let ctx = discord_mock::serenity_context(rest, gateway_url).await;
        let data = Data {
            shared: shared.clone(),
            token: "text-clear-test".into(),
            provider: ProviderKind::Claude,
        };
        Self {
            api,
            ctx,
            data,
            shared,
            pool,
            db,
            gateway,
        }
    }

    async fn channel(&self, id: u64, stored: Stored) -> Channel {
        let id = ChannelId::new(id);
        let name = format!("adk-text-clear-{}", uuid::Uuid::new_v4().simple());
        let tmux_name = ProviderKind::Claude.build_tmux_session_name(&name);
        let key = channel_key(&self.shared, &tmux_name);
        map_channel(&self.shared, id, &name).await;
        let mut core = self.shared.core.lock().await;
        core.sessions.get_mut(&id).unwrap().session_id = Some("sid".into());
        drop(core);
        Case::Stored(stored)
            .seed(&self.pool, &key, &tmux_name, id.get())
            .await;
        let queued = MessageId::new(id.get() + 1);
        let persistence =
            QueuePersistenceContext::new(&ProviderKind::Claude, &self.shared.token_hash, None);
        let mailbox = self.shared.mailbox(id);
        crate::services::turn_orchestrator::test_support::admit_v2_fixture(
            &mailbox,
            id,
            input(queued),
            &persistence,
        )
        .await
        .unwrap();
        let core = live_core(&self.pool, id).await;
        let fence = self.clear_fence(id).await;
        Channel { id, core, fence }
    }

    async fn clear_fence(&self, channel: ChannelId) -> ChannelClearFence {
        capture_channel_clear_fence_for_test(Some(&self.pool), &channel.get().to_string()).await
    }

    async fn text_clear(&self, channel: &Channel) -> (Result<bool, Error>, Vec<(u64, String)>) {
        let mut message = serenity::Message::default();
        message.id = serenity::MessageId::new(channel.id.get() + 2);
        message.channel_id = crate::services::chat::ids::sdk_channel(channel.id);
        message.author.id = serenity::UserId::new(1);
        message.author.name = "clear-test".into();
        message.content = "!clear".into();
        self.api.take();
        let handled = Box::pin(super::handle_text_command(
            &self.ctx, &message, &self.data, channel.id, "!clear",
        ))
        .await;
        let posted = format!("POST /api/v10/channels/{}/messages ", channel.id.get());
        let mut writes = self.api.take();
        writes.retain(|call| !call.starts_with("GET "));
        let replies = writes.into_iter().map(|call| {
            let body = call.strip_prefix(&posted);
            let body = body.unwrap_or_else(|| panic!("an unexpected Discord request: {call}"));
            let body: Value = serde_json::from_str(body).expect("a JSON message body");
            let target = body["message_reference"]["message_id"].as_str();
            let target = target.and_then(|id| id.parse::<u64>().ok());
            assert_eq!(target, Some(message.id.get()), "a reply to the command");
            (
                message.id.get(),
                body["content"].as_str().unwrap().to_owned(),
            )
        });
        (handled, replies.collect())
    }

    async fn finish(self) {
        self.gateway.abort();
        self.pool.close().await;
        self.db.drop().await;
    }
}

fn input(id: MessageId) -> Intervention {
    Intervention {
        author_id: UserId::new(1),
        text: "queued before the clear".into(),
        ..queued_for_process(id.get())
    }
}

const WAITING: &str = "대기 메시지 1건을 비웠어요.";

async fn assert_cleared(
    rig: &Rig,
    channel: &Channel,
    (handled, replies): (Result<bool, Error>, Vec<(u64, String)>),
    warning: Option<&str>,
) {
    assert!(handled.expect("the clear ran"), "the command is consumed");
    let notice = format!("{SESSION_CLEARED_RESPONSE}\n{WAITING}");
    let notice = match warning {
        Some(warning) => format!("{notice}\n⚠️ {warning}"),
        None => notice,
    };
    assert_eq!(replies, [(channel.id.get() + 2, notice)], "one notice");
    let core = rig.shared.core.lock().await;
    let session = &core.sessions[&channel.id];
    assert_eq!(
        (session.session_id.as_deref(), session.cleared),
        (None, true)
    );
    drop(core);
    let mailbox = rig.shared.mailbox(channel.id).snapshot().await;
    assert!(mailbox.queue_depth() == 0, "the queue is discarded");
    assert_ne!(
        rig.clear_fence(channel.id).await,
        channel.fence,
        "the boundary moved"
    );
}

#[tokio::test]
async fn a_text_clear_of_an_unsettled_hosted_channel_runs_and_warns_pg() {
    let rig = Rig::start().await;
    let channel = rig.channel(1_479_671_304_007_000_000, Stored::Hosted).await;
    let id = channel.id.get();
    let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[(id, NODE)]);
    let stop = std::env::temp_dir().join(format!("adk-text-clear-{}", uuid::Uuid::new_v4()));
    let open = crate::services::hosted_admission::Admission::new(true, Some(stop));
    let _admission = crate::services::hosted_admission::force_for_test(open);
    let runtime_root = crate::config::runtime_root().expect("a runtime root");
    let (store, era) = crate::services::hosted_launch::o_store_for_test(&runtime_root, &[id]);
    let mut seeded = store.open_channel(&era, id).unwrap().unwrap();
    seeded.set_binding_checkpoint(3).unwrap();
    let _owned = crate::services::tui_o::cutover::test_override::force_channels(&[(id, ClaudeTui)]);
    let _writer = crate::services::hosted_launch::force_writer_accepts(Some(true));
    let _unsettled = crate::services::tui_o::writer::host::force_unsettled_for_test(Some(59));

    let (handled, replies) = rig.text_clear(&channel).await;
    assert!(
        handled.expect("the clear was refused"),
        "the command is consumed"
    );
    assert_eq!(
        replies,
        [(id + 2, "세션을 초기화하지 않았어요. 노드 `test-node` · 이전 컴퓨터가 꺼져 있거나 연결되지 않았어요. 다시 연결한 뒤에 시도해 주세요.".to_string())],
        "one refusal notice"
    );
    let core = rig.shared.core.lock().await;
    let session = &core.sessions[&channel.id];
    assert_eq!(
        (session.session_id.as_deref(), session.cleared),
        (Some("sid"), false)
    );
    drop(core);
    let mailbox = rig.shared.mailbox(channel.id);
    assert_eq!(mailbox.snapshot().await.queue_depth(), 1);
    use crate::services::turn_orchestrator::queued_head::v2_types::InputLocation;
    assert!(mailbox.v2_input_location(id + 1).await.unwrap() == InputLocation::Queued);
    assert_eq!(rig.clear_fence(channel.id).await, channel.fence);
    assert!(
        channel.core.untouched(),
        "an execution of another node is left alone"
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_text_clear_of_an_unconfigured_channel_runs_and_warns_pg() {
    let rig = Rig::start().await;
    let channel = rig.channel(1_479_671_304_091_000_000, Stored::Future).await;

    let cleared = rig.text_clear(&channel).await;

    let unconfirmed = "이전 세션 프로세스의 종료를 확인하지 못했어요.";
    assert_cleared(&rig, &channel, cleared, Some(unconfirmed)).await;
    assert!(
        channel.core.untouched(),
        "an execution it cannot verify is left alone"
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_text_clear_that_runs_answers_only_the_cleared_notice_pg() {
    let rig = Rig::start().await;
    let _hosting = ForcedHosting::non_terminal("claude");
    let channel = rig.channel(1_479_671_304_174_000_000, Stored::Legacy).await;

    let cleared = rig.text_clear(&channel).await;

    assert_cleared(&rig, &channel, cleared, None).await;
    rig.finish().await;
}

#[path = "clear_http_overlap_tests.rs"]
mod http_overlap;
