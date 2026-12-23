//! Input-chunk equality and mailbox ownership at the live busy-inject boundary.
use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::cluster::attachment_transfer::uploads::Upload;
use crate::services::discord::health::{
    HealthRegistry, InjectPane, claim_kinded, register_inject_runtime,
};
use crate::services::tui_o::writer::agy_delivery::{
    Evidence, LiveTransport, Piece, Post, Transport,
};
use crate::services::turn_orchestrator::ActiveTurnKind;
use serde_json::json;
use std::{
    num::NonZeroU64,
    sync::{Arc, Mutex},
};

fn message(channel: u64, text: &str, attachments: usize) -> serenity::Message {
    let mut message = serenity::Message::default();
    message.id = MessageId::new(channel + 100);
    message.channel_id = ChannelId::new(channel);
    message.author.id = serenity::UserId::new(200);
    message.author.name = "lane-user".into();
    message.content = text.into();
    message.attachments = (0..attachments)
        .map(|n| {
            serde_json::from_value(json!({
                "id": (channel + 1000 + n as u64).to_string(),
                "filename": format!("file-{n}.txt"), "size": 3,
                "url": "https://invalid.example/fixture", "proxy_url": ""
            }))
            .unwrap()
        })
        .collect();
    message
}

fn live<'a>(message: &'a serenity::Message, uploads: &'a [Upload]) -> LiveText<'a> {
    LiveText {
        channel_id: message.channel_id,
        parent: None,
        message,
        text: &message.content,
        reply_context: None,
        has_reply_boundary: false,
        uploads,
        merge_consecutive: false,
    }
}

#[derive(Clone, Default)]
pub(in crate::services::discord::router) struct AcpSink(
    pub(in crate::services::discord::router) Arc<Mutex<Vec<String>>>,
);

impl Transport for AcpSink {
    fn bot(&self) -> Option<NonZeroU64> {
        NonZeroU64::new(9)
    }

    async fn post(&self, channel: u64, piece: &Piece) -> Post {
        assert_eq!(channel, 833_900_001);
        let mut messages = self.0.lock().unwrap();
        messages.push(piece.payload.clone());
        Post::Created(NonZeroU64::new(833_900_008 + messages.len() as u64).unwrap())
    }

    async fn history_before(
        &self,
        channel: u64,
        _: Option<NonZeroU64>,
    ) -> Result<Vec<Evidence>, String> {
        assert_eq!(channel, 833_900_001);
        Ok(Vec::new())
    }

    async fn check_history_access(&self, channel: u64) -> Result<(), String> {
        assert_eq!(channel, 833_900_001);
        Ok(())
    }
}

impl LiveTransport for AcpSink {
    async fn activity(&self, _: u64, _: NonZeroU64) -> Result<Option<Evidence>, String> {
        panic!("a text-only fixture has no activity receipt")
    }

    async fn edit_activity(&self, _: u64, _: NonZeroU64, _: &Piece, _: &Piece) -> Post {
        panic!("a text-only fixture has no activity to edit")
    }
}

pub(in crate::services::discord::router) fn acp_child(
    execution: uuid::Uuid,
    answer: bool,
) -> tokio::process::Child {
    use std::process::Stdio;

    let reply = if answer {
        let update = json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"recovered answer"}});
        let chunk = json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":execution,"update":update}});
        let done = json!({"jsonrpc":"2.0","id":1,"result":{"stopReason":"end_turn","usage":{
            "inputTokens":20,"cachedReadTokens":3,"cachedWriteTokens":2,"outputTokens":7,"totalTokens":27}}});
        format!("{chunk}\n{done}\n")
    } else {
        String::new()
    };
    let steered = json!({"jsonrpc":"2.0","id":2,"result":{"stopReason":"end_turn"}});
    let person_steered = json!({"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}});
    let script = r#"ack=
    person=
    while IFS= read -r line; do
        case "$line" in
            *"bot update"*) ack="$2";;
            *"admitted person steering"*) person="$3";;
            *"fixture/complete"*) printf '%s%s%s' "$1" "$ack" "$person"; break;;
        esac
    done"#;
    tokio::process::Command::new("/bin/sh")
        .args([
            "-c",
            script,
            "fixture",
            &reply,
            &format!("{steered}\n"),
            &format!("{person_steered}\n"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

pub(in crate::services::discord::router) async fn steer_bot(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    id: u64,
) {
    use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
    let mock = discord_mock::DiscordMockState::new();
    mock.allow_guild_channel(channel.get(), "agy-fixture");
    let (proxy, gateway, server) = discord_mock::start(mock.clone()).await;
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    let mut bot = message(channel.get(), "bot update", 0);
    bot.id = MessageId::new(id);
    bot.author.bot = true;
    let input = live(&bot, &[]);
    let data = Data {
        shared: shared.clone(),
        token: String::new(),
        provider: ProviderKind::Antigravity,
    };
    for _ in 0..2 {
        assert!(offered(&ctx, &data, &input, false).await);
    }
    let snapshot = shared.mailbox(channel).snapshot().await;
    assert!(snapshot.intervention_queue.is_empty());
    assert!(mock.written_texts().is_empty());
    server.abort();
}

async fn seeded_runtime(channel: u64, pool: Option<sqlx::PgPool>) -> (Arc<SharedData>, InjectPane) {
    let shared = register_inject_runtime(&HealthRegistry::new(), &[channel], pool).await;
    shared.restart.reconcile_done.store(true, Relaxed);
    claim_kinded(&shared, channel, ActiveTurnKind::Background).await;
    (shared, InjectPane::new(channel, "all"))
}

async fn runtime(channel: u64) -> (TestPostgresDb, Arc<SharedData>, InjectPane) {
    let database = TestPostgresDb::create().await;
    let pool = database.connect_and_migrate().await;
    let (shared, pane) = seeded_runtime(channel, Some(pool)).await;
    (database, shared, pane)
}

#[tokio::test(flavor = "current_thread")]
async fn unavailable_pane_hands_back_without_losing_discord_input_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    for (offset, display) in ["exit 0", "printf '1\\n'", "exit 1"]
        .into_iter()
        .enumerate()
    {
        let channel = 7_414_100 + offset as u64;
        let (_database, shared, pane) = runtime(channel).await;
        let _gate = test_support::open_gate(channel);
        let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(channel);
        pane.set(
            "tmux",
            &r#"#!/bin/sh
d='@D@'
echo "$*" >> "$d/log"
case "$2" in
display-message) @DISPLAY@ ;;
capture-pane) exit 1 ;;
paste-buffer|send-keys) echo "$2" >> "$d/keys"; exit 1 ;;
esac
exit 0
"#
            .replace(
                "@D@",
                &pane.path("tmux").parent().unwrap().display().to_string(),
            )
            .replace("@DISPLAY@", display),
        );
        let message = message(channel, "after clear", 0);
        let result = attempt(&shared, &ProviderKind::Claude, &live(&message, &[])).await;
        assert!(
            matches!(
                result,
                Some(InjectAttempt::HandedBack {
                    veto: "pane_unavailable",
                    ..
                })
            ),
            "display={display}: {result:?}"
        );
        assert!(
            pane.keys().is_empty(),
            "unavailable pane must receive no keys"
        );
        let snapshot =
            crate::services::discord::mailbox_snapshot(&shared, message.channel_id).await;
        assert_eq!(snapshot.intervention_queue.len(), 1);
        assert_eq!(snapshot.intervention_queue[0].message_id, message.id);
        assert_eq!(pane.alarm_count("busy_inject_unconfirmed"), 0);
    }
}
