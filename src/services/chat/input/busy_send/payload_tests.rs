use super::*;
use crate::services::chat::agy_delivery::{Evidence, LiveTransport, Piece, Post, Transport};
use crate::services::chat::ids;
use crate::services::cluster::attachment_transfer::uploads::Upload;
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
        channel_id: ids::channel_id(message.channel_id),
        message_id: ids::message_id(message.id),
        author_id: ids::user_id(author.id),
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

#[derive(Clone)]
pub struct AcpSink(pub Arc<Mutex<Vec<String>>>, u64);

impl AcpSink {
    pub fn for_channel(channel: u64) -> Self {
        Self(Arc::default(), channel)
    }
}

impl Default for AcpSink {
    fn default() -> Self {
        Self::for_channel(833_900_001)
    }
}

impl Transport for AcpSink {
    fn bot(&self) -> Option<NonZeroU64> {
        NonZeroU64::new(9)
    }

    async fn post(&self, channel: u64, piece: &Piece) -> Post {
        assert_eq!(channel, self.1);
        let mut messages = self.0.lock().unwrap();
        messages.push(piece.payload.clone());
        Post::Created(NonZeroU64::new(833_900_008 + messages.len() as u64).unwrap())
    }

    async fn history_before(
        &self,
        channel: u64,
        _: Option<NonZeroU64>,
    ) -> Result<Vec<Evidence>, String> {
        assert_eq!(channel, self.1);
        Ok(Vec::new())
    }

    async fn check_history_access(&self, channel: u64) -> Result<(), String> {
        assert_eq!(channel, self.1);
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

pub fn acp_child(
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
            *'"id":2,'*) ack="$2";;
            *'"id":3,'*) person="$3";;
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

pub async fn steer_bot(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    id: u64,
) -> Box<serenity::Message> {
    use crate::services::chat::terminal::relay_e2e::discord_mock;
    let mock = discord_mock::DiscordMockState::new();
    mock.allow_guild_channel(channel.get(), "agy-fixture");
    let (proxy, gateway, server) = discord_mock::start(mock.clone()).await;
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    let _rest = crate::services::chat::state::test_rest::install(ctx.http.clone());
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
    assert!(offered((&data, &data), &input).await);
    crate::services::chat::actions::while_switching(shared, channel, async {
        let next = message(channel.get(), "first after switch", 0);
        assert!(!offered((&data, &data), &live(&next, &[])).await);
        assert!(offered((&data, &data), &input).await);
    })
    .await;
    assert_eq!(queue().await.unwrap(), before);
    assert!(mock.written_texts().is_empty());
    settle((&data, &data), &input, BusyOffer::Held).await;
    assert!(
        mock.written_texts()
            .iter()
            .any(|text| text == "❓ 보낸 글이 전달됐는지 확인하지 못했어요. 중복이면 무시하세요.")
    );
    server.abort();
    bot
}

pub async fn unread_context(
    shared: &SharedData,
    channel: ChannelId,
    message: u64,
    http: Option<&serenity::Http>,
) -> String {
    crate::services::chat::prompt::ChannelRecentContextManifestInput::unread(
        shared.pg_pool.as_ref(),
        shared.provider.as_str(),
        http,
        channel,
        Some("agy-session"),
        (message, &[]),
        (
            crate::services::chat::actions::text_command_match::is_text_command,
            shared.messenger(channel).post_url,
        ),
    )
    .await
    .unwrap()
    .1
    .unwrap()
    .rendered_context
}

pub async fn check_unread_steering(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    message: &serenity::Message,
    admit: impl std::future::Future<Output = ()>,
) {
    use crate::services::chat::{input::start::owner_drive_for_test, queue::input_owner::drive};
    let ch = channel.get();
    assert!(shared.ready_for_input(channel, true).await);
    let data = Data {
        shared: shared.clone(),
        provider: shared.provider.clone(),
        token: String::new(),
    };
    assert!(!offered((&data, &data), &live(message, &[])).await);
    admit.await;
    let mailbox = shared.mailbox(channel);
    let drive = owner_drive_for_test(
        (mailbox.clone(), shared.pg_pool.clone()),
        (shared.provider.clone(), ch),
        Arc::new(|_| panic!("first turn is still active")),
        Some(shared.clone()),
    );
    assert!(
        !drive::steer_waiting(drive.clone()).await,
        "m2 joined m1 without the Claude result"
    );
    let front = mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            let front = owner.front().ok_or("m2 missing")?;
            owner.grant_front(&front)?;
            Ok(front)
        })
        .await
        .unwrap();
    let held = (drive.handoff)(front).await.map_err(String::from);
    assert_eq!(held, Err(r#"NotSent("acp_turn_running")"#.into()));
}

use crate::services::chat::agy_delivery::{
    TurnLease, projection::AgyProjection, recovery_ports::ChannelLeases,
};
use crate::services::tui_o::{ownership, store::agy_delivery::TurnKey};

pub async fn send_fresh_prompt(
    root: &std::path::Path,
    turn: TurnKey,
    fresh: uuid::Uuid,
    text: &str,
) -> (std::path::PathBuf, crate::services::agy_acp::relay::Header) {
    use crate::services::agy_acp::relay::{Action, Controller, Direction, Header, Relay, output};

    let dir = root.join(format!("r{:x}", fresh.as_u64_pair().0));
    let header = Header::new(turn.destination.get(), fresh, "fixture".into());
    let relay = Relay::create(&dir, header.clone()).unwrap();
    let child = acp_child(fresh, &["fresh answer"], &root.join("acp-received"));
    let running = tokio::spawn(relay.run(child));
    let mut controller = Controller::attach(&dir, &header).await.unwrap();
    let cause = controller
        .intent(output::prompt_intent(turn))
        .await
        .unwrap()
        .start;
    let prompt = json!({"jsonrpc":"2.0","id":1,"method":"session/prompt","params":{
            "sessionId":fresh,"prompt":[{"type":"text","text":text}]}});
    controller
        .accept(Action {
            key: output::prompt_action(turn),
            cause,
            members: Vec::new(),
            direction: Direction::Request,
            rpc_id: Some(1.into()),
            raw: format!("{prompt}\n").into_bytes(),
        })
        .await
        .unwrap();
    let cause = controller
        .intent(json!({"kind":"complete_fixture"}))
        .await
        .unwrap()
        .start;
    let done = json!({"jsonrpc":"2.0","method":"fixture/complete"});
    if let Err(error) = controller
        .accept(Action {
            key: "fixture-complete".into(),
            cause,
            members: Vec::new(),
            direction: Direction::Notification,
            rpc_id: None,
            raw: format!("{done}\n").into_bytes(),
        })
        .await
    {
        assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
    }
    running.await.unwrap().unwrap();
    (dir, header)
}

pub async fn deliver_fresh_prompt(
    root: &std::path::Path,
    turn: TurnKey,
    fresh: uuid::Uuid,
    text: &str,
    wire: &AcpSink,
    projection: &AgyProjection,
) {
    use crate::services::chat::agy_delivery::{LiveReplay, recover_custody};
    use crate::services::session_host::HostRecovery;

    let gate = ownership::gate(projection.0.provider.as_str());
    let channel = turn.destination.get();
    let lease = TurnLease {
        key: turn,
        revision: NonZeroU64::MIN,
    };
    LiveReplay::reserve_for_test(
        root,
        &gate,
        gate.current().epoch().unwrap(),
        lease,
        (fresh, &[], None),
    );
    let (dir, header) = send_fresh_prompt(root, turn, fresh, text).await;
    let leases = ChannelLeases::from_shared(projection.0.clone());
    for _ in 0..2 {
        assert!(
            recover_custody(
                root,
                channel,
                (&dir, &header, Some(HostRecovery::Gone), None),
                &gate,
                wire,
                &leases,
                projection
            )
            .await
            .unwrap()
        );
    }
}
