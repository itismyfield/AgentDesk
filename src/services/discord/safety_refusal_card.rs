use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

use crate::domain::ids::{ChannelId, MessageId};
use dashmap::DashMap;
use poise::serenity_prelude::{ButtonStyle, CreateButton, Http};
use serde_json::json;
use uuid::Uuid;

use super::http::{dispatch_channel_edit, message_payload};

#[derive(Default)]
struct Refusals {
    keys: HashSet<String>,
    card: Option<Uuid>,
    posted: Option<(Arc<Http>, MessageId)>,
}

static REFUSALS: LazyLock<DashMap<u64, Refusals>> = LazyLock::new(DashMap::new);

fn render(choice: Option<Uuid>) -> serde_json::Value {
    let text =
        crate::domain::outbound::alert_origin::notice("답변 제한\n요청 내용을 고쳐서 보내 주세요.");
    let mut body = json!({"content":text});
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
        body["components"] = json!([{"type":1,"components":buttons}]);
    }
    message_payload(body, None, true)
}

pub fn refused(
    channel: u64,
    key: &str,
    posted: Option<(Arc<Http>, u64)>,
) -> Option<tokio::task::JoinHandle<()>> {
    let mut state = REFUSALS.entry(channel).or_default();
    if state.keys.len() < 2 {
        state.keys.insert(key.to_owned());
    }
    if state.keys.len() < 2 || state.card.is_some() {
        return None;
    }
    let (http, message) = posted?;
    let message = MessageId::new(message);
    let choice = Uuid::new_v4();
    state.card = Some(choice);
    Some(tokio::spawn(async move {
        let id = ChannelId::new(channel);
        let body = render(Some(choice));
        let sent = dispatch_channel_edit(&http, id, message, body).await;
        if let Some(mut state) = REFUSALS.get_mut(&channel)
            && state.card == Some(choice)
        {
            match sent {
                Ok(_) => state.posted = Some((http, message)),
                Err(error) => {
                    tracing::warn!(channel, %error, "safety refusal card not posted");
                    state.card = None;
                }
            }
            return;
        }
        if sent.is_ok() {
            retire(&http, channel, message).await;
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
