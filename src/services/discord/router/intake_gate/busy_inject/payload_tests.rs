use super::*;
use crate::services::cluster::attachment_transfer::uploads::Upload;
use crate::services::discord::agy_delivery::{Evidence, LiveTransport, Piece, Post, Transport};
use crate::services::discord::id_bridge;
use poise::serenity_prelude as serenity;
use serde_json::json;
use std::{
    num::NonZeroU64,
    sync::{Arc, Mutex},
};

fn message(channel: u64, text: &str, attachments: usize) -> serenity::Message {
    let mut message = serenity::Message::default();
    message.id = serenity::MessageId::new(channel + 100);
    message.channel_id = serenity::ChannelId::new(channel);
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
    let author = &message.author;
    let nick = message
        .member
        .as_ref()
        .and_then(|member| member.nick.as_deref());
    LiveText {
        channel_id: id_bridge::channel_id(message.channel_id),
        message_id: id_bridge::message_id(message.id),
        author_id: id_bridge::user_id(author.id),
        author_is_bot: author.bot,
        author_name: crate::services::tui_input::human_frame::display_name(
            nick,
            author.global_name.as_deref(),
            &author.name,
        ),
        attachments: message.attachments.len(),
        verified_human_origin: false,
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
    said_around_tools: &[&str],
    received: &std::path::Path,
) -> tokio::process::Child {
    use std::process::Stdio;

    let line = |update: serde_json::Value| {
        let params = json!({"sessionId":execution,"update":update});
        format!(
            "{}\n",
            json!({"jsonrpc":"2.0","method":"session/update","params":params})
        )
    };
    let tool = line(
        json!({"sessionUpdate":"tool_call","toolCallId":"one","kind":"execute",
        "status":"completed","rawInput":{"CommandLine":"git status"}}),
    );
    let said = |text: &&str| {
        line(json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}}))
    };
    let mut reply = said_around_tools
        .iter()
        .map(said)
        .collect::<Vec<_>>()
        .join(&tool);
    if !reply.is_empty() {
        reply.insert_str(0, &line(json!({"sessionUpdate":"config_option_update","configOptions":[
            {"id":"model","type":"select","currentValue":"agy-fixture","options":[{"value":"agy-fixture"}]}]})));
        let done = json!({"jsonrpc":"2.0","id":1,"result":{"stopReason":"end_turn","usage":{
            "inputTokens":20,"cachedReadTokens":3,"cachedWriteTokens":2,"outputTokens":7,"totalTokens":27}}});
        reply.push_str(&format!("{done}\n"));
    }
    let steered = json!({"jsonrpc":"2.0","id":2,"result":{"stopReason":"end_turn"}});
    let person_steered = json!({"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}});
    let script = r#"ack=
    person=
    while IFS= read -r line; do
        printf '%s\n' "$line" >> "$4"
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
        .arg(received)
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
) -> Box<serenity::Message> {
    use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
    let mock = discord_mock::DiscordMockState::new();
    mock.allow_guild_channel(channel.get(), "agy-fixture");
    let (proxy, gateway, server) = discord_mock::start(mock.clone()).await;
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    let _rest = crate::services::discord::shared_state::test_rest::install(ctx.http.clone());
    let mut bot = Box::new(message(channel.get(), "bot update", 0));
    bot.id = serenity::MessageId::new(id);
    bot.author.bot = true;
    let input = live(&bot, &[]);
    let data = Data {
        shared: shared.clone(),
        token: String::new(),
        provider: ProviderKind::Antigravity,
    };
    let mailbox = shared.mailbox(channel);
    let queue = || mailbox.v2_request(|slot| slot.as_ref().map(|owner| owner.json()).transpose());
    let before = queue().await.unwrap();
    assert!(offered(&data, &input).await);
    let mut first = message(channel.get(), "first after switch", 0);
    first.id = serenity::MessageId::new(id - 1);
    let mut a = live(&first, &[]);
    a.verified_human_origin = true;
    crate::services::discord::commands::while_switching(shared, channel, async {
        assert!(!offered(&data, &a).await);
        assert!(offered(&data, &input).await);
    })
    .await;
    assert_eq!(queue().await.unwrap(), before);
    assert!(mock.written_texts().is_empty());

    let waiting = || async {
        crate::services::discord::queue_io::waiting_inputs::list_waiting_inputs(&mailbox)
            .await
            .unwrap()
            .into_iter()
            .map(|item| (item.message_id, item.retained()))
            .collect::<Vec<_>>()
    };
    let before = waiting().await;
    let persisted = crate::services::discord::mailbox_ops::mailbox_enqueue_intervention(
        shared,
        &data.provider,
        channel,
        super::super::busy_queue::spec(&a).into_intervention(),
    )
    .await;
    assert!(persisted.enqueued && persisted.persistence_error.is_none());
    assert!(waiting().await.contains(&(a.message_id.get(), false)));
    let mut next = message(channel.get(), "second after switch", 0);
    next.id = serenity::MessageId::new(id + 1);
    let mut b = live(&next, &[]);
    b.verified_human_origin = true;
    let deferred = !offered(&data, &b).await;
    let duplicate = offered(&data, &input).await;
    let cancelled = crate::services::discord::queue_io::mailbox_cancel_queued_primary_message(
        shared,
        &data.provider,
        channel,
        a.message_id,
    )
    .await;
    assert_eq!(
        cancelled.removed.map(|item| item.message_id),
        Some(a.message_id)
    );
    assert!(cancelled.persistence_error.is_none());
    assert_eq!(waiting().await, before);
    assert_eq!((deferred, duplicate), (true, true));
    settle(&data, &input, BusyOffer::Held).await;
    assert!(mock.written_texts().iter().any(|text| text == "❓ 보낸 글이 전달됐는지 확인하지 못했습니다. 중복이면 무시하세요."));
    server.abort();
    bot
}
