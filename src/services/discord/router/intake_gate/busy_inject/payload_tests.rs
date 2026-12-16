//! Input-chunk equality and mailbox ownership at the live busy-inject boundary.
use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::cluster::attachment_transfer::uploads::Upload;
use crate::services::discord::health::{
    HealthRegistry, InjectPane, claim_kinded, register_inject_runtime,
};
use crate::services::turn_orchestrator::ActiveTurnKind;
use serde_json::json;
use std::sync::Arc;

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
        author_is_allowed_automation: false,
        text: &message.content,
        reply_context: None,
        has_reply_boundary: false,
        uploads,
        merge_consecutive: false,
    }
}

pub(in crate::services::discord::router) fn enable_acp() -> impl Drop {
    use crate::services::agy_acp::ENABLED;

    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            ENABLED.store(self.0, Relaxed);
        }
    }
    Restore(ENABLED.swap(true, Relaxed))
}

pub(in crate::services::discord::router) fn acp_child(
    execution: uuid::Uuid,
    answer: bool,
) -> tokio::process::Child {
    use std::process::Stdio;

    let reply = if answer {
        let update = json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"recovered answer"}});
        let chunk = json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":execution,"update":update}});
        let done = json!({"jsonrpc":"2.0","id":1,"result":{"stopReason":"end_turn"}});
        format!("{chunk}\n{done}\n")
    } else {
        String::new()
    };
    let steered = json!({"jsonrpc":"2.0","id":2,"result":{"stopReason":"end_turn"}});
    let script = r#"ack=
    while IFS= read -r line; do
        case "$line" in
            *"bot update"*) ack="$2";;
            *"fixture/complete"*) printf '%s%s' "$1" "$ack"; break;;
        esac
    done"#;
    tokio::process::Command::new("/bin/sh")
        .args(["-c", script, "fixture", &reply, &format!("{steered}\n")])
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
    let mut input = live(&bot, &[]);
    input.author_is_allowed_automation = true;
    let data = Data {
        shared: shared.clone(),
        token: String::new(),
        provider: ProviderKind::Antigravity,
    };
    for _ in 0..2 {
        assert!(offered(&ctx, &data, &input).await);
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
