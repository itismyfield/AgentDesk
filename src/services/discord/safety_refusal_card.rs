use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use poise::serenity_prelude::{ChannelId, Error, Http, HttpError, MessageId};
use serde_json::{Value, json};
use std::{collections::VecDeque, sync::Arc};
use uuid::Uuid;

use super::{a2ui::DiscordMessage, http, native_owners::ChannelOwner};

#[derive(Default)]
pub(super) struct State {
    seen: VecDeque<String>,
    consecutive: u8,
    card: Option<Card>,
}

struct Card {
    choice: Uuid,
    message: Option<MessageId>,
    claimed: bool,
    committing: bool,
    clear_target: Option<String>,
    posting: bool,
}

impl State {
    fn record(&mut self, key: &str, transport_ready: bool) -> Option<Uuid> {
        if self.seen.iter().any(|seen| seen == key) {
            return None;
        }
        if self.seen.len() == 64 {
            self.seen.pop_front();
        }
        self.seen.push_back(key.to_owned());
        self.consecutive = (self.consecutive + 1).min(2);
        if self.consecutive != 2 || !transport_ready {
            return None;
        }
        let card = self.card.get_or_insert_with(|| Card {
            choice: Uuid::new_v4(),
            message: None,
            claimed: false,
            committing: false,
            clear_target: None,
            posting: false,
        });
        if card.posting || card.message.is_some() {
            return None;
        }
        card.posting = true;
        Some(card.choice)
    }

    fn post_failed(&mut self, choice: Uuid) {
        if let Some(card) = self.card.as_mut().filter(|card| card.choice == choice) {
            card.posting = false;
        }
    }

    fn install(&mut self, choice: Uuid, message: MessageId) -> bool {
        let Some(card) = self.card.as_mut().filter(|card| card.choice == choice) else {
            return false;
        };
        card.message = Some(message);
        card.posting = false;
        true
    }

    fn claim(&mut self, choice: Uuid, message: MessageId) -> bool {
        let Some(card) = self
            .card
            .as_mut()
            .filter(|card| card.choice == choice && card.message == Some(message) && !card.claimed)
        else {
            return false;
        };
        card.claimed = true;
        true
    }

    fn authorize_commit(&mut self, choice: Uuid, target: &str) -> bool {
        let Some(card) = self.card.as_mut().filter(|card| {
            card.choice == choice
                && card.claimed
                && !card.committing
                && card
                    .clear_target
                    .as_deref()
                    .is_none_or(|previous| previous == target)
        }) else {
            return false;
        };
        if card.clear_target.is_none() {
            card.clear_target = Some(target.to_owned());
        }
        card.committing = true;
        true
    }

    fn release(&mut self, choice: Uuid) {
        if let Some(card) = self.card.as_mut().filter(|card| card.choice == choice) {
            card.claimed = false;
            card.committing = false;
        }
    }

    fn reset(&mut self) -> Option<Card> {
        self.consecutive = 0;
        self.card.take()
    }

    fn reset_claimed(&mut self, choice: Uuid) -> Option<Card> {
        if self
            .card
            .as_ref()
            .is_some_and(|card| card.choice == choice && card.claimed)
        {
            self.reset()
        } else {
            None
        }
    }
}

#[must_use]
pub struct Claim<'a> {
    owner: &'a ChannelOwner,
    choice: Uuid,
}

impl Claim<'_> {
    pub fn is_current(&self) -> bool {
        self.owner
            .safety_refusal
            .lock()
            .unwrap()
            .card
            .as_ref()
            .is_some_and(|card| card.choice == self.choice && card.claimed)
    }

    pub fn authorize_commit(&self, target: &str) -> bool {
        self.owner
            .safety_refusal
            .lock()
            .unwrap()
            .authorize_commit(self.choice, target)
    }

    pub fn complete(self, http: Option<Arc<Http>>, channel: ChannelId) -> bool {
        let card = self
            .owner
            .safety_refusal
            .lock()
            .unwrap()
            .reset_claimed(self.choice);
        let completed = card.is_some();
        retire(http, channel, card);
        completed
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.owner
            .safety_refusal
            .lock()
            .unwrap()
            .release(self.choice);
    }
}

pub fn claim(owner: &ChannelOwner, choice_id: Uuid, message: MessageId) -> Option<Claim<'_>> {
    let accepted = owner
        .safety_refusal
        .lock()
        .unwrap()
        .claim(choice_id, message);
    if !accepted {
        return None;
    }
    Some(Claim {
        owner,
        choice: choice_id,
    })
}

pub fn record_refusal(
    http: Option<Arc<Http>>,
    channel: ChannelId,
    owner: &ChannelOwner,
    notice_key: &str,
) {
    let choice = owner
        .safety_refusal
        .lock()
        .unwrap()
        .record(notice_key, http.is_some());
    let (Some(choice), Some(http)) = (choice, http) else {
        return;
    };
    let state = owner.safety_refusal.clone();
    tokio::spawn(async move {
        let pending = || {
            state
                .lock()
                .unwrap()
                .card
                .as_ref()
                .is_some_and(|card| card.choice == choice)
        };
        if !pending() {
            return;
        }
        let body = layout(choice, false);
        let nonce = URL_SAFE_NO_PAD.encode(choice.as_bytes());
        let post = || http::dispatch_channel_v2_message(&http, channel, &body, &nonce);
        let mut result = post().await;
        if result.as_ref().is_err_and(retry_post) && pending() {
            result = post().await;
        }
        match result {
            Ok(message) => {
                let installed = state.lock().unwrap().install(choice, message.id);
                if !installed {
                    disable(&http, channel, choice, message.id).await;
                }
            }
            Err(error) => {
                state.lock().unwrap().post_failed(choice);
                tracing::warn!(%channel, %error, "safety refusal card publication failed");
            }
        }
    });
}

fn retry_post(error: &Error) -> bool {
    match error {
        Error::Http(HttpError::Request(_)) | Error::Io(_) | Error::Json(_) => true,
        Error::Http(error) => error
            .status_code()
            .is_some_and(|status| status.as_u16() == 429 || status.is_server_error()),
        _ => false,
    }
}

pub fn reset(http: Option<Arc<Http>>, channel: ChannelId, owner: &ChannelOwner) {
    let card = owner.safety_refusal.lock().unwrap().reset();
    retire(http, channel, card);
}

fn retire(http: Option<Arc<Http>>, channel: ChannelId, card: Option<Card>) {
    let (
        Some(http),
        Some(Card {
            choice,
            message: Some(message),
            ..
        }),
    ) = (http, card)
    else {
        return;
    };
    tokio::spawn(async move { disable(&http, channel, choice, message).await });
}

async fn disable(http: &Http, channel: ChannelId, choice: Uuid, message: MessageId) {
    let mut edit = json!(layout(choice, true));
    edit["content"] = Value::Null;
    if let Err(error) = http::dispatch_channel_edit(http, channel, message, edit).await {
        tracing::warn!(%channel, %message, %error, "safety refusal card disable failed");
    }
}

fn layout(choice: Uuid, disabled: bool) -> DiscordMessage {
    let button = |action, label, style| {
        json!({"type": 2, "custom_id": format!("sr:{choice}:{action}"),
               "label": label, "style": style, "disabled": disabled})
    };
    DiscordMessage::container(
        vec![
            json!({"type": 10, "content": "연속 2회 Claude 안전 검토로 응답이 중단되었습니다. 새 요청을 보낼 세션을 선택해 주세요. 이전 요청은 다시 보내지 않습니다. 새 요청의 모델 설정은 `/model`에서 확인할 수 있어요."}),
            json!({"type": 1, "components": [
                button("clear", "새 세션으로 시작 (/clear)", 1),
                button("continue", "현재 세션 계속 사용", 2),
            ]}),
        ],
        json!({"parse": []}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_consecutive_refusal_reserves_once_and_reset_keeps_dedup() {
        let mut state = State::default();
        assert!(state.record("first", true).is_none());
        assert!(state.record("first", true).is_none());
        let choice = state.record("second", true).unwrap();
        assert!(state.record("first", true).is_none());
        assert!(state.record("third", true).is_none());
        assert_eq!(state.card.as_ref().unwrap().choice, choice);
        assert_eq!(state.reset().unwrap().choice, choice);
        assert!(state.record("second", true).is_none());
        assert!(state.record("third", true).is_none());
        assert!(state.record("fourth", true).is_none());
        assert_ne!(state.record("fifth", true).unwrap(), choice);
    }

    #[test]
    fn claims_require_current_choice_and_message_and_failures_can_retry() {
        let mut state = State::default();
        state.record("first", true);
        let choice = state.record("second", true).unwrap();
        let message = MessageId::new(1);
        assert!(!state.claim(choice, message));
        assert!(!State::default().claim(choice, message));
        assert!(state.install(choice, message));
        assert!(!state.claim(Uuid::new_v4(), message));
        assert!(!state.claim(choice, MessageId::new(2)));
        assert!(state.claim(choice, message));
        assert!(!state.claim(choice, message));
        state.release(Uuid::new_v4());
        assert!(!state.claim(choice, message));
        state.release(choice);
        assert!(state.claim(choice, message));
        assert_eq!(state.reset_claimed(choice).unwrap().message, Some(message));
        assert!(!state.claim(choice, message));
    }

    #[test]
    fn destructive_commit_requires_the_current_claim_and_cannot_authorize_twice() {
        let mut state = State::default();
        state.record("first", true);
        let first = state.record("second", true).unwrap();
        let message = MessageId::new(1);
        assert!(state.install(first, message));
        assert!(state.claim(first, message));
        state.reset();
        assert!(!state.authorize_commit(first, "session-1"));

        state.record("third", true);
        let current = state.record("fourth", true).unwrap();
        assert!(state.install(current, message));
        assert!(!state.authorize_commit(current, "session-2"));
        assert!(state.claim(current, message));
        assert!(state.authorize_commit(current, "session-2"));
        assert!(!state.authorize_commit(current, "session-2"));
        state.release(current);
        assert!(state.claim(current, message));
        assert!(!state.authorize_commit(current, "replacement-session"));
        assert!(state.authorize_commit(current, "session-2"));
    }

    #[test]
    fn reset_during_post_or_click_cannot_revive_or_retire_the_new_card() {
        let mut state = State::default();
        state.record("first", true);
        let stale = state.record("second", true).unwrap();
        assert!(state.reset().unwrap().message.is_none());
        state.record("third", true);
        let current = state.record("fourth", true).unwrap();
        let message = MessageId::new(1);
        assert!(!state.install(stale, message));
        assert!(state.install(current, message));
        assert!(state.claim(current, message));
        assert!(state.reset_claimed(stale).is_none());
        assert_eq!(state.card.as_ref().unwrap().choice, current);
    }

    #[test]
    fn final_post_failure_releases_only_the_current_reservation_and_reuses_its_nonce() {
        let mut state = State::default();
        state.record("first", true);
        let choice = state.record("second", true).unwrap();
        state.post_failed(Uuid::new_v4());
        assert!(state.record("third", true).is_none());
        state.post_failed(choice);
        assert!(state.record("third", true).is_none());
        let retry = state.record("fourth", true).unwrap();
        assert_eq!(retry, choice);
        assert_eq!(URL_SAFE_NO_PAD.encode(retry.as_bytes()).len(), 22);
        assert!(state.install(retry, MessageId::new(1)));
        assert!(state.record("fifth", true).is_none());
        assert!(state.claim(choice, MessageId::new(1)));
    }

    #[test]
    fn no_http_keeps_count_and_allows_a_later_unique_refusal_to_publish() {
        let mut state = State::default();
        assert!(state.record("first", false).is_none());
        assert!(state.record("second", false).is_none());
        assert_eq!(state.consecutive, 2);
        assert!(state.record("second", true).is_none());
        assert!(state.record("third", true).is_some());
        assert!(state.record("fourth", true).is_none());
    }

    #[test]
    fn card_keeps_matching_component_ids_when_disabled() {
        let choice = Uuid::new_v4();
        for disabled in [false, true] {
            let data = json!(layout(choice, disabled));
            assert_eq!(data["flags"], 1 << 15);
            assert_eq!(data["components"][0]["type"], 17);
            let actions = data["components"][0]["components"][1]["components"]
                .as_array()
                .unwrap();
            assert_eq!(actions.len(), 2);
            for (button, action) in actions.iter().zip(["clear", "continue"]) {
                assert_eq!(button["custom_id"], format!("sr:{choice}:{action}"));
                assert_eq!(button["disabled"], disabled);
            }
        }
    }
}
