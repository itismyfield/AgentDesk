use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

use super::ids::message_id;
use crate::domain::ids::{ChannelId, MessageId};
use dashmap::DashMap;
use poise::serenity_prelude::{ButtonStyle, CreateButton, Http};
use serde_json::json;
use uuid::Uuid;

use super::{
    discord_a2ui::DiscordMessage,
    http::{dispatch_channel_card, dispatch_channel_edit},
};

const PROMPT: &str = "**안전 검토 중단**\n두 번 연속 Claude 안전 검토로 답변이 중단됐어요. 아래에서 선택하거나 `/model`로 모델을 바꿔 이어갈 수 있어요.";

#[derive(Default)]
struct Refusals {
    keys: HashSet<String>,
    card: Option<Uuid>,
    posted: Option<(Arc<Http>, MessageId)>,
}

static REFUSALS: LazyLock<DashMap<u64, Refusals>> = LazyLock::new(DashMap::new);

fn render(choice: Option<Uuid>) -> DiscordMessage {
    let mut parts = vec![json!({"type":10, "content":PROMPT})];
    if let Some(choice) = choice {
        let button = |action, label, style| {
            CreateButton::new(format!("sr:{choice}:{action}"))
                .label(label)
                .style(style)
        };
        let buttons = [
            button("clear", "새 세션으로 시작 (/clear)", ButtonStyle::Primary),
            button("continue", "현재 세션 계속 사용", ButtonStyle::Secondary),
        ];
        parts.push(json!({"type":1, "components":buttons}));
    }
    DiscordMessage::container(parts, json!({"parse":[]}))
}

pub fn refused(
    channel: u64,
    key: &str,
    http: Option<Arc<Http>>,
) -> Option<tokio::task::JoinHandle<()>> {
    let mut state = REFUSALS.entry(channel).or_default();
    if state.keys.len() < 2 {
        state.keys.insert(key.to_owned());
    }
    if state.keys.len() < 2 || state.card.is_some() {
        return None;
    }
    let http = http?;
    let choice = Uuid::new_v4();
    state.card = Some(choice);
    Some(tokio::spawn(async move {
        let id = ChannelId::new(channel);
        let body = render(Some(choice));
        let sent = dispatch_channel_card(&http, id, &body).await;
        if let Some(mut state) = REFUSALS.get_mut(&channel)
            && state.card == Some(choice)
        {
            match sent {
                Ok(message) => state.posted = Some((http, message_id(message.id))),
                Err(error) => {
                    tracing::warn!(channel, %error, "safety refusal card not posted");
                    state.card = None;
                }
            }
            return;
        }
        if let Ok(message) = sent {
            retire(&http, channel, message_id(message.id)).await;
        }
    }))
}

async fn retire(http: &Http, channel: u64, message: MessageId) {
    if let Err(error) =
        dispatch_channel_edit(http, ChannelId::new(channel), message, render(None)).await
    {
        tracing::warn!(channel, %error, "safety refusal card buttons not removed");
    }
}

pub fn reset(
    channel: u64,
    choice: Option<Uuid>,
) -> Option<impl Future<Output = ()> + Send + 'static> {
    let (_, state) = REFUSALS.remove_if(&channel, |_, state| {
        choice.is_none() || state.card == choice
    })?;
    Some(async move {
        if let Some((http, message)) = state.posted {
            retire(&http, channel, message).await;
        }
    })
}
