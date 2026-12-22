use std::sync::LazyLock;

use dashmap::DashMap;
use poise::serenity_prelude::{ButtonStyle, ChannelId, CreateActionRow, CreateButton, Http};
use uuid::Uuid;

const PROMPT: &str = "⚠️ 연속 2회 Claude 안전 검토로 응답이 중단되었습니다. 아래에서 선택하거나 `/model`로 모델을 바꿔 이어갈 수 있어요.";

#[derive(Default)]
struct Refusals {
    consecutive: u8,
    last_key: Option<String>,
    card: Option<Uuid>,
}

static REFUSALS: LazyLock<DashMap<u64, Refusals>> = LazyLock::new(DashMap::new);

pub fn refused(channel: u64, key: &str) -> Option<Uuid> {
    let mut state = REFUSALS.entry(channel).or_default();
    if state.last_key.as_deref() == Some(key) {
        return None;
    }
    state.last_key = Some(key.to_owned());
    state.consecutive = state.consecutive.saturating_add(1);
    if state.consecutive < 2 || state.card.is_some() {
        return None;
    }
    state.card = Some(Uuid::new_v4());
    state.card
}

pub fn reset(channel: u64) {
    if let Some(mut state) = REFUSALS.get_mut(&channel) {
        state.consecutive = 0;
        state.card = None;
    }
}

pub fn take(channel: u64, choice: Uuid) -> bool {
    REFUSALS.get_mut(&channel).is_some_and(|mut state| {
        let open = state.card.take_if(|card| *card == choice).is_some();
        if open {
            state.consecutive = 0;
        }
        open
    })
}

pub async fn post(http: &Http, channel: u64, choice: Uuid) {
    let button = |action, label, style| {
        CreateButton::new(format!("sr:{choice}:{action}"))
            .label(label)
            .style(style)
    };
    let row = CreateActionRow::Buttons(vec![
        button("clear", "새 세션으로 시작 (/clear)", ButtonStyle::Primary),
        button("continue", "현재 세션 계속 사용", ButtonStyle::Secondary),
    ]);
    let sent = super::http::send_channel_message_with_components(
        http,
        ChannelId::new(channel),
        PROMPT,
        vec![row],
    );
    if let Err(error) = sent.await {
        tracing::warn!(channel, %error, "safety refusal card not posted");
        if let Some(mut state) = REFUSALS.get_mut(&channel) {
            state.card.take_if(|card| *card == choice);
        }
    }
}
