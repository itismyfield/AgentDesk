use super::super::{Data, Error};
use crate::config_live_reload::current as live_config;
use crate::db::postgres::PooledAdvisoryLock;
use crate::db::{chat_cards, intake_outbox, my_tasks};
use crate::domain::agent_handoff::AgentHandoffChannelKind;
use crate::domain::ids::ChannelId;
use crate::domain::message_split::byte_index_at_discord_message_units;
use crate::services::channel_roles::config_projection::{
    channel_name, find_channel_binding, known_thread_parent,
};
use crate::services::chat::bot_runtime::UPLOAD_MAX_AGE;
use crate::services::chat::button_cards;
use crate::services::chat::cards::receipt::resend_token;
use crate::services::chat::formatting::text_reply;
use crate::services::chat::handoff::handoff_channel;
use crate::services::chat::ids;
use crate::services::chat::input::receive::forwarded_message;
use crate::services::chat::local_api::{self, IntakeFailure};
use crate::services::chat::queue::waiting_inputs::load_waiting_queue;
use crate::services::cluster::intake_router_hook::SessionOwnerResolution;
use crate::services::cluster::node_registry::list_worker_nodes;
use crate::services::session_forwarding::ForwardCallerContext;
use crate::services::session_host::thread_host;
use crate::services::turn_orchestrator::queued_head::v2_types::InputLocation;
use chrono::{DateTime, Days, Duration, NaiveDateTime, NaiveTime, TimeZone, Utc};
use poise::serenity_prelude::{
    self as serenity, CreateInteractionResponse as Response, Interaction,
};
use serde_json::{Value, json};
use std::time::Instant;

pub const NAME: &str = "message-menu";
pub const PRESS_AGAIN: &str =
    "이미 처리했거나 시간이 지나 이어갈 수 없어요. 원래 글에서 메뉴를 다시 눌러 주세요.";

const CUSTOM_ID: &str = "agentdesk:message-menu:";
const TASK: &str = "할 일로 만들기";
const SCHEDULE: &str = "예약하기";
const HAND_OFF: &str = "다른 에이전트에게 보내기";
const RESEND: &str = "다시 보내기";
const MENUS: [(&str, &str); 4] = [
    ("message-task", TASK),
    ("message-schedule", SCHEDULE),
    ("message-handoff", HAND_OFF),
    ("message-resend", RESEND),
];
const PROMPT_LIMIT: usize = 8 * 1024;
const AGENTS_PER_PAGE: usize = 25;
const TITLE_LIMIT: usize = 4096;
const OPEN_FOR: std::time::Duration = std::time::Duration::from_secs(15 * 60);
const EMPTY: &str = "보낼 글이나 첨부가 없어요.";
const UNBOUND: &str = "이 채널을 맡은 에이전트가 없어요.";

struct Press {
    message: serenity::Message,
    guild: u64,
    user: u64,
    agent: Option<String>,
    opened: Instant,
}

#[derive(Default)]
pub struct Presses(dashmap::DashMap<u64, Press>);

impl Presses {
    fn keep(&self, id: u64, press: Press) {
        self.0.retain(|_, press| press.opened.elapsed() < OPEN_FOR);
        self.0.insert(id, press);
    }

    fn take(&self, id: u64, user: u64) -> Option<Press> {
        self.0
            .remove_if(&id, |_, kept| kept.open_to(user))
            .map(|(_, press)| press)
    }
}

pub fn commands() -> Vec<poise::Command<Data, Error>> {
    MENUS
        .iter()
        .map(|(name, label)| poise::Command {
            name: (*name).into(),
            context_menu_name: Some((*label).into()),
            context_menu_action: Some(poise::ContextMenuCommandAction::Message(|_, _| {
                Box::pin(async { Ok(()) })
            })),
            guild_only: true,
            ..Default::default()
        })
        .collect()
}

pub fn is_menu(command: &serenity::CommandInteraction) -> bool {
    command.data.kind == serenity::CommandType::Message
        && MENUS.iter().any(|(_, label)| *label == command.data.name)
}

pub fn target(custom_id: &str) -> Option<&str> {
    parse(custom_id).map(|(tag, ..)| tag)
}

fn parse(custom_id: &str) -> Option<(&str, u64, &str)> {
    let mut fields = custom_id.strip_prefix(CUSTOM_ID)?.splitn(3, ':');
    Some((fields.next()?, fields.next()?.parse().ok()?, fields.next()?))
}

fn custom_id(tag: &str, press: u64, step: &str) -> String {
    format!("{CUSTOM_ID}{tag}:{press}:{step}")
}

pub async fn handle(
    presses: &Presses,
    ctx: &serenity::Context,
    event: &Interaction,
    data: &Data,
    tag: &str,
) {
    let result = match event {
        Interaction::Command(command) => Box::pin(open(presses, ctx, command, data, tag)).await,
        Interaction::Component(component) => Box::pin(choose(presses, ctx, component, data)).await,
        Interaction::Modal(modal) => Box::pin(submit(presses, ctx, modal, data)).await,
        _ => Ok(()),
    };
    if let Err(error) = result {
        tracing::warn!(%error, "message menu response failed");
    }
}

async fn respond(
    ctx: &serenity::Context,
    event: (serenity::InteractionId, &str),
    response: Response,
) -> serenity::Result<()> {
    ctx.http
        .create_interaction_response(event.0, event.1, &response, Vec::new())
        .await
}

async fn refuse(
    ctx: &serenity::Context,
    event: (serenity::InteractionId, &str),
    reason: &str,
) -> serenity::Result<()> {
    let reply = text_reply::response().content(reason).ephemeral(true);
    respond(ctx, event, Response::Message(reply)).await
}

async fn finish(ctx: &serenity::Context, token: &str, text: String) -> serenity::Result<()> {
    let end = byte_index_at_discord_message_units(&text, 2000);
    let edit = text_reply::edit()
        .content(&text[..end])
        .components(Vec::new());
    ctx.http
        .edit_original_interaction_response(token, &edit, Vec::new())
        .await
        .map(drop)
}

async fn open(
    presses: &Presses,
    ctx: &serenity::Context,
    command: &serenity::CommandInteraction,
    data: &Data,
    tag: &str,
) -> serenity::Result<()> {
    let event = (command.id, command.token.as_str());
    let (Some(serenity::ResolvedTarget::Message(message)), Some(guild)) =
        (command.data.target(), command.guild_id)
    else {
        return refuse(ctx, event, "원래 글을 읽지 못했어요.").await;
    };
    let press = Press {
        message: message.clone(),
        guild: guild.get(),
        user: command.user.id.get(),
        agent: None,
        opened: Instant::now(),
    };
    let id = command.id.get();
    if press.text().is_empty() && press.attachments().is_empty() {
        return refuse(ctx, event, EMPTY).await;
    }
    let (content, components) = match command.data.name.as_str() {
        SCHEDULE => ("언제 보낼까요?", vec![schedule_row(tag, id)]),
        HAND_OFF => match agent_rows(tag, id, &press, 0) {
            Some(rows) => ("어느 에이전트에게 보낼까요?", rows),
            None => return refuse(ctx, event, "보낼 수 있는 다른 에이전트가 없어요.").await,
        },
        name => {
            let ack = serenity::CreateInteractionResponseMessage::new().ephemeral(true);
            respond(ctx, event, Response::Defer(ack)).await?;
            let answer = if name == TASK {
                Box::pin(press.make_task(data, id)).await
            } else {
                let member = command.member.as_ref().and_then(|m| m.permissions);
                Box::pin(press.resend(data, id, member)).await
            };
            return finish(ctx, event.1, answer).await;
        }
    };
    presses.keep(id, press);
    let reply = text_reply::response()
        .content(content)
        .components(components)
        .ephemeral(true);
    respond(ctx, event, Response::Message(reply)).await
}

async fn choose(
    presses: &Presses,
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
) -> serenity::Result<()> {
    let event = (component.id, component.token.as_str());
    let user = component.user.id.get();
    let Some((tag, id, step)) = parse(&component.data.custom_id) else {
        return Ok(());
    };
    let value = match &component.data.kind {
        serenity::ComponentInteractionDataKind::StringSelect { values } => {
            values.first().map(String::as_str).unwrap_or_default()
        }
        _ => "",
    };
    let page = step
        .strip_prefix("page-")
        .and_then(|page| page.parse().ok());
    let shown = presses.0.get_mut(&id).filter(|press| press.open_to(user));
    let Some(mut press) = shown else {
        return refuse(ctx, event, PRESS_AGAIN).await;
    };
    let response = if let Some(page) = page {
        let Some(rows) = agent_rows(tag, id, &press, page) else {
            drop(press);
            return refuse(ctx, event, PRESS_AGAIN).await;
        };
        Response::UpdateMessage(text_reply::response().components(rows))
    } else if step == "agent" {
        press.agent = Some(value.to_owned());
        form(
            custom_id(tag, id, "note"),
            "다른 에이전트에게 보내기",
            serenity::CreateInputText::new(
                serenity::InputTextStyle::Paragraph,
                "덧붙일 말 (비워도 돼요)",
                "text",
            )
            .required(false)
            .max_length(2000),
        )
    } else if value == "custom" {
        form(
            custom_id(tag, id, "at"),
            "예약하기",
            serenity::CreateInputText::new(
                serenity::InputTextStyle::Short,
                "보낼 때 (예: 2027-01-02 09:00 또는 21:30)",
                "text",
            )
            .max_length(16),
        )
    } else {
        drop(press);
        let Some(due) = preset(value).filter(|due| *due > Utc::now()) else {
            return refuse(ctx, event, PAST).await;
        };
        let Some(press) = presses.take(id, user) else {
            return refuse(ctx, event, PRESS_AGAIN).await;
        };
        if let Err(error) = respond(ctx, event, Response::Acknowledge).await {
            presses.keep(id, press);
            return Err(error);
        }
        let answer = press.schedule(data, id, due).await;
        return finish(ctx, event.1, answer).await;
    };
    drop(press);
    respond(ctx, event, response).await
}

async fn submit(
    presses: &Presses,
    ctx: &serenity::Context,
    modal: &serenity::ModalInteraction,
    data: &Data,
) -> serenity::Result<()> {
    let event = (modal.id, modal.token.as_str());
    let user = modal.user.id.get();
    let Some((_, id, step)) = parse(&modal.data.custom_id) else {
        return Ok(());
    };
    let text = modal
        .data
        .components
        .iter()
        .flat_map(|row| &row.components)
        .find_map(|field| match field {
            serenity::ActionRowComponent::InputText(input) => input.value.as_deref(),
            _ => None,
        })
        .unwrap_or_default()
        .trim();
    let due = if step == "at" {
        match typed_time(text) {
            Some(due) if due > Utc::now() => Some(due),
            Some(_) => return refuse(ctx, event, PAST).await,
            None => {
                let reason = "시각을 읽지 못했어요. 2027-01-02 09:00 또는 21:30처럼 적어 주세요.";
                return refuse(ctx, event, reason).await;
            }
        }
    } else {
        None
    };
    let Some(press) = presses.take(id, user) else {
        return refuse(ctx, event, PRESS_AGAIN).await;
    };
    if let Err(error) = respond(ctx, event, Response::Acknowledge).await {
        presses.keep(id, press);
        return Err(error);
    }
    let answer = match due {
        Some(due) => press.schedule(data, id, due).await,
        None => press.hand_off(data, id, text, *modal.id.created_at()).await,
    };
    finish(ctx, event.1, answer).await
}

fn form(id: String, title: &str, input: serenity::CreateInputText) -> Response {
    let row = serenity::CreateActionRow::InputText(input);
    Response::Modal(serenity::CreateModal::new(id, title).components(vec![row]))
}

fn schedule_row(tag: &str, press: u64) -> serenity::CreateActionRow {
    let choices = [
        ("30분 뒤", "30m"),
        ("1시간 뒤", "1h"),
        ("오늘 저녁 7시", "evening"),
        ("내일 아침 9시", "morning"),
    ];
    let mut options: Vec<_> = choices
        .into_iter()
        .filter(|(_, value)| preset(value).is_some_and(|due| due > Utc::now()))
        .map(|(label, value)| serenity::CreateSelectMenuOption::new(label, value))
        .collect();
    options.push(serenity::CreateSelectMenuOption::new("직접 입력", "custom"));
    let kind = serenity::CreateSelectMenuKind::String { options };
    let menu = serenity::CreateSelectMenu::new(custom_id(tag, press, "when"), kind);
    serenity::CreateActionRow::SelectMenu(menu.placeholder("보낼 때"))
}

fn agent_rows(
    tag: &str,
    id: u64,
    press: &Press,
    page: usize,
) -> Option<Vec<serenity::CreateActionRow>> {
    let config = live_config()?;
    let own = press.owner();
    let agents: Vec<_> = config
        .agents
        .iter()
        .filter(|agent| Some(&agent.id) != own.as_ref() && !agent.channels.is_empty())
        .collect();
    let options: Vec<_> = agents
        .iter()
        .skip(page * AGENTS_PER_PAGE)
        .take(AGENTS_PER_PAGE)
        .map(|agent| {
            let name = agent.name_ko.as_deref().unwrap_or(&agent.name);
            let end = byte_index_at_discord_message_units(name, 100);
            serenity::CreateSelectMenuOption::new(&name[..end], agent.id.clone())
        })
        .collect();
    if options.is_empty() {
        return None;
    }
    let kind = serenity::CreateSelectMenuKind::String { options };
    let menu = serenity::CreateSelectMenu::new(custom_id(tag, id, "agent"), kind);
    let mut rows = vec![serenity::CreateActionRow::SelectMenu(
        menu.placeholder("받을 에이전트"),
    )];
    let turn = |label: &str, page: usize| {
        serenity::CreateButton::new(custom_id(tag, id, &format!("page-{page}"))).label(label)
    };
    let mut buttons = Vec::new();
    if page > 0 {
        buttons.push(turn("이전", page - 1));
    }
    if agents.len() > (page + 1) * AGENTS_PER_PAGE {
        buttons.push(turn("다음", page + 1));
    }
    if !buttons.is_empty() {
        rows.push(serenity::CreateActionRow::Buttons(buttons));
    }
    Some(rows)
}

const PAST: &str = "이미 지난 시각이에요. 앞으로 올 시각을 골라 주세요.";

fn timezone() -> chrono_tz::Tz {
    live_config()
        .and_then(|config| config.routines.default_timezone.parse().ok())
        .unwrap_or(chrono_tz::Asia::Seoul)
}

fn preset(value: &str) -> Option<DateTime<Utc>> {
    let now = Utc::now();
    let (days, hour) = match value {
        "30m" => return Some(now + Duration::minutes(30)),
        "1h" => return Some(now + Duration::hours(1)),
        "evening" => (0, 19),
        "morning" => (1, 9),
        _ => return None,
    };
    let day = now.with_timezone(&timezone()).date_naive();
    zoned(
        day.checked_add_days(Days::new(days))?
            .and_hms_opt(hour, 0, 0)?,
    )
}

fn typed_time(text: &str) -> Option<DateTime<Utc>> {
    let time = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").or_else(|_| {
        let today = Utc::now().with_timezone(&timezone()).date_naive();
        NaiveTime::parse_from_str(text, "%H:%M").map(|time| today.and_time(time))
    });
    zoned(time.ok()?)
}

fn zoned(time: NaiveDateTime) -> Option<DateTime<Utc>> {
    let time = timezone().from_local_datetime(&time).earliest()?;
    Some(time.with_timezone(&Utc))
}

fn not_accepted(failure: IntakeFailure, place: &str) -> String {
    match failure {
        IntakeFailure::Refused(reason) => format!("접수하지 못했어요. {reason}"),
        IntakeFailure::Unconfirmed(error) => {
            tracing::warn!(%error, "message menu intake unconfirmed");
            format!("접수됐는지 확인하지 못했어요. 다시 보내지 않았으니 {place}에서 확인해 주세요.")
        }
    }
}

const WAITING: &str = "이 글은 대기 중이거나 답하는 중이라 다시 보내지 않았어요.";
const UNSURE: &str =
    "앞서 다시 보낸 글이 전달됐는지 확인하지 못해 또 보내지 않았어요. 채널에서 확인해 주세요.";

async fn held_back(
    data: &Data,
    pool: &sqlx::PgPool,
    channel: ChannelId,
    message: u64,
) -> Result<Option<&'static str>, String> {
    let (shared, provider) = (&data.shared, &data.provider);
    let failed = |error: sqlx::Error| error.to_string();
    let mut inputs = vec![message];
    let token = resend_token(message);
    let resent = chat_cards::resent(pool, channel.get(), message, &token).await;
    for (state, turn) in resent.map_err(failed)? {
        match state.as_str() {
            "pending" => return Ok(Some(WAITING)),
            "unknown" => return Ok(Some(UNSURE)),
            _ => inputs.extend(turn.and_then(|turn| turn.rsplit(':').next()?.parse::<u64>().ok())),
        }
    }
    let routed = intake_outbox::holds_message(pool, provider.as_str(), channel.get(), message);
    if routed.await.map_err(failed)? {
        return Ok(Some(WAITING));
    }
    let queue = load_waiting_queue(shared, provider, channel).await?;
    for &input in &inputs {
        let location = queue.v2_input_location(input).await?;
        if matches!(location, InputLocation::Queued | InputLocation::Held) {
            return Ok(Some(WAITING));
        }
    }
    let turn = shared.observed_mailbox(channel).await;
    let turn = turn.map_err(|_| "mailbox unreachable")?.unwrap_or_default();
    let mut running = turn.active_absorbed_source_ids;
    running.extend(turn.active_user_message_id);
    for &input in &inputs {
        #[cfg(unix)]
        if let Some(owners) = shared.restart.native_channel_owners.get()
            && owners.owes_answer(channel.get(), input).await?
        {
            return Ok(Some(WAITING));
        }
        if running.iter().any(|id| id.get() == input)
            || intake_outbox::joined_running_turn(pool, channel.get(), input)
                .await
                .map_err(failed)?
        {
            return Ok(Some(WAITING));
        }
    }
    Ok(None)
}

impl Press {
    fn open_to(&self, user: u64) -> bool {
        self.user == user && self.opened.elapsed() < OPEN_FOR
    }

    fn channel(&self) -> ChannelId {
        ids::channel_id(self.message.channel_id)
    }

    fn parent(&self) -> Option<ChannelId> {
        known_thread_parent(self.channel()).map(ChannelId::new)
    }

    fn owner(&self) -> Option<String> {
        let channel = self.parent().unwrap_or(self.channel());
        let config = live_config()?;
        let name = channel_name(channel.get());
        find_channel_binding(&config, channel, name.as_deref()).map(|(agent, ..)| agent.id.clone())
    }

    fn link(&self) -> String {
        let (guild, message) = (self.guild, &self.message);
        format!(
            "https://discord.com/channels/{guild}/{}/{}",
            message.channel_id, message.id
        )
    }

    fn original(&self) -> serenity::Message {
        forwarded_message(&self.message).map_or_else(|| self.message.clone(), |message| *message)
    }

    fn attachments(&self) -> Vec<serenity::Attachment> {
        self.original().attachments
    }

    fn text(&self) -> String {
        let original = self.original();
        let content = original.content.trim();
        if !content.is_empty() {
            return content.to_owned();
        }
        let embeds = original.embeds.iter();
        embeds
            .flat_map(|embed| [embed.title.as_deref(), embed.description.as_deref()])
            .flatten()
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }

    async fn prompt(&self, data: &Data, note: &str) -> Result<String, &'static str> {
        let text = [note, &self.text(), &format!("원래 글: {}", self.link())]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        button_cards::stored_prompt(data, self.channel(), &self.original(), text).await
    }

    async fn make_task(&self, data: &Data, id: u64) -> String {
        let user = self.user.to_string();
        let config = live_config();
        let linked = config.as_ref().and_then(|config| {
            let reminders = config.integrations.reminders.as_ref()?;
            Some((config.discord.owner_id, reminders.owner_id.as_str()))
        });
        let Some((owner, reminders)) = linked else {
            return "할 일 연결이 꺼져 있어요. 설정에서 할 일을 연결해 주세요.".into();
        };
        if owner != Some(self.user) || reminders != user {
            return "할 일은 연결한 소유자만 만들 수 있어요.".into();
        }
        let failed =
            "할 일 저장소를 확인하지 못했어요. 다시 만들지 않았으니 할 일 목록을 확인해 주세요.";
        let Some(pool) = data.shared.pg_pool.as_ref() else {
            return failed.into();
        };
        let Ok(page) = my_tasks::page(pool, &user, "", None, None, None, 1).await else {
            return failed.into();
        };
        let Some(list) = page.lists.into_iter().next() else {
            return "할 일 목록이 없어요. 휴대폰에서 할 일을 한 번 맞춘 뒤 다시 눌러 주세요."
                .into();
        };
        let text = self.text();
        let files = self.attachments();
        let mut names = files.iter().map(|file| file.filename.as_str());
        let (title, rest) = match text.split_once('\n') {
            Some((title, rest)) => (title.trim(), rest.trim()),
            None if text.is_empty() => (names.next().unwrap_or_default(), ""),
            None => (text.as_str(), ""),
        };
        let (title, rest) = match title.floor_char_boundary(TITLE_LIMIT) {
            end if end < title.len() => (&title[..end], text.as_str()),
            _ => (title, rest),
        };
        let files = names.collect::<Vec<_>>().join("\n");
        let notes = [rest, &files, &self.link()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        let fields = my_tasks::TaskFields {
            list_id: list.id,
            title: title.to_owned(),
            notes,
            due_at: None,
            completed: false,
        };
        let key = format!("{NAME}-{id}");
        match my_tasks::create(pool, &user, &user, &key, fields).await {
            Ok(Ok(_)) => format!("할 일 ‘{}’에 넣었어요.", list.name),
            Ok(Err(_)) => "할 일로 만들지 못했어요. 글이 너무 길거나 목록이 바뀌었어요.".into(),
            Err(_) => failed.into(),
        }
    }

    async fn schedule(&self, data: &Data, id: u64, due: DateTime<Utc>) -> String {
        let Some(agent) = self.owner() else {
            return UNBOUND.into();
        };
        let kept = Duration::from_std(UPLOAD_MAX_AGE).unwrap_or_default() - Duration::hours(1);
        if !self.attachments().is_empty() && due > Utc::now() + kept {
            return "첨부 파일은 사흘까지만 보관해요. 첨부가 있는 글은 더 가까운 시각으로 예약해 주세요.".into();
        }
        let prompt = match self.prompt(data, "").await {
            Ok(prompt) => prompt,
            Err(reason) => return reason.into(),
        };
        if prompt.len() > PROMPT_LIMIT {
            return format!(
                "글과 링크, 첨부 기록을 더한 길이가 {}바이트라 예약하지 못했어요. {PROMPT_LIMIT}바이트까지 예약할 수 있어요.",
                prompt.len()
            );
        }
        let channel = self.channel().to_string();
        let body = json!({
            "agent_id": agent, "provider": data.provider.as_str(), "prompt": prompt, "next_due_at": due, "one_shot": true,
            "requester_channel_id": channel, "delivery_channel_id": channel,
            "source_message_url": self.link(), "origin_id": format!("{NAME}-{id}"),
        });
        match local_api::schedule_prompt(&body).await {
            Ok(_) => {
                let at = due.with_timezone(&timezone());
                format!("{}에 보내도록 예약했어요.", at.format("%-m월 %-d일 %H:%M"))
            }
            Err(failure) => not_accepted(failure, "예약 목록"),
        }
    }

    async fn hand_off(
        &self,
        data: &Data,
        id: u64,
        note: &str,
        pressed_at: DateTime<Utc>,
    ) -> String {
        let (Some(from), Some(agent)) = (self.owner(), self.agent.as_deref()) else {
            return UNBOUND.into();
        };
        if !self.attachments().is_empty() {
            match runs_here(data, agent).await {
                Ok(true) => {}
                Ok(false) => {
                    return "받을 에이전트가 다른 컴퓨터에서 실행 중이라 첨부를 넘기지 못해요. 그 에이전트 채널에 직접 올려 주세요.".into();
                }
                Err(error) => {
                    tracing::warn!(%error, "message menu handoff owner unavailable");
                    return "받을 에이전트의 실행 컴퓨터를 확인하지 못해 보내지 않았어요.".into();
                }
            }
        }
        let prompt = match self.prompt(data, note).await {
            Ok(prompt) => prompt,
            Err(reason) => return reason.into(),
        };
        let body = json!({
            "from_agent_id": from, "requester_channel_id": self.channel().to_string(),
            "prompt": prompt, "source": NAME, "origin_id": format!("{NAME}-{id}"),
            "delegation": true, "expect_reply": false,
        });
        match local_api::hand_off(agent, &body, pressed_at).await {
            Ok(answer) => match sent_to(&answer) {
                Some(channel) => format!("<#{channel}>에 보냈어요."),
                None => format!("{agent}에게 보냈어요."),
            },
            Err(failure) => not_accepted(failure, "받을 에이전트 채널"),
        }
    }

    async fn resend(
        &self,
        data: &Data,
        id: u64,
        permissions: Option<serenity::Permissions>,
    ) -> String {
        if !ids::prompt_origin(&self.message).verified_human() {
            return "봇이 쓴 글은 다시 보낼 수 없어요.".into();
        }
        if self.message.author.id.get() != self.user {
            return "내가 쓴 글만 다시 보낼 수 있어요.".into();
        }
        let parent = self.parent();
        let needed = match parent {
            Some(_) => serenity::Permissions::SEND_MESSAGES_IN_THREADS,
            None => serenity::Permissions::SEND_MESSAGES,
        };
        if !permissions.is_some_and(|held| held.contains(needed)) {
            return "여기에 글을 보낼 권한이 없어요.".into();
        }
        let unseen = "대기 중인 글인지 확인하지 못해 다시 보내지 않았어요.";
        let Some(pool) = data.shared.pg_pool.as_ref() else {
            return unseen.into();
        };
        let (channel, message) = (self.channel(), self.message.id.get());
        let key = format!("{channel}:{message}");
        let lock = match PooledAdvisoryLock::acquire(pool, "message_resend", &key).await {
            Ok(lock) => lock,
            Err(error) => {
                tracing::warn!(%error, "message menu resend lock failed");
                return unseen.into();
            }
        };
        let answer = match Box::pin(held_back(data, pool, channel, message)).await {
            Ok(None) => {
                button_cards::resend_pressed(data, id, &self.message, self.user, parent).await
            }
            Ok(Some(reason)) => reason.into(),
            Err(error) => {
                tracing::warn!(%error, "message menu queue lookup failed");
                unseen.into()
            }
        };
        if let Err(error) = lock.unlock().await {
            tracing::warn!(%error, "message menu resend unlock failed");
        }
        answer
    }
}

fn sent_to(answer: &Value) -> Option<u64> {
    answer["channel_id"].as_str()?.parse().ok()
}

async fn runs_here(data: &Data, agent: &str) -> Result<bool, String> {
    let pool = data.shared.pg_pool.as_ref().ok_or("postgres unavailable")?;
    let bindings = crate::db::agents::load_agent_channel_bindings_pg(pool, agent)
        .await
        .map_err(|error| error.to_string())?
        .ok_or("agent not found")?;
    let kind = AgentHandoffChannelKind::parse(None)?;
    let (_, provider, channel) =
        handoff_channel(&bindings, agent, kind).map_err(|error| error.body().to_string())?;
    let context = ForwardCallerContext::from_live_globals(Some(pool.clone()));
    if !context.config.cluster.enabled {
        return Ok(true);
    }
    let local = context.cluster_instance_id.as_deref().unwrap_or_default();
    let owner = SessionOwnerResolution::handoff_owner(
        pool,
        agent,
        provider.as_str(),
        &channel.to_string(),
        local,
        list_worker_nodes(pool, context.config.cluster.lease_ttl_secs),
    )
    .await?
    .or_else(|| {
        thread_host::execution_for(channel, &provider)
            .endpoint()
            .map(|endpoint| endpoint.execution_node)
    });
    Ok(owner.is_none_or(|owner| owner == local))
}
