use std::time::Duration;

use super::accept::{Access, ClosedThread};
use super::prompt::{Answer, asked_in, permission_prompt, permission_window, released_answer};
use super::record::{Card, DELIVERY_UNKNOWN, Ended, Row, State, TIMED_OUT};
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::domain::tool_summary::CardText::Question as QuestionText;
use crate::services::chat::Error;
use crate::services::chat::watch::activity::choice_window::{
    CHOICE_WINDOWS, ChoiceWindow,
    QuestionInput::{CursorAndEnter, NumberAndEnter, Text},
    admitted_execution, channel_execution,
};
use crate::services::claude_tui::composer_lock::try_with_composer_mutation_lock;
use crate::services::claude_tui::hook_server::{
    self, ChoiceRequest, choice_answer, choice_request,
};
use crate::services::session_host::registry::CoreExecution;
use crate::services::session_host::{HostKey, HostMutation, HostStatusObservation};
use adk_runtime::services::agy_acp::relay::launch::recorded_state_for;
use serde_json::json;
use sqlx::PgPool;

pub(crate) const CONFIRM_WITHIN: Duration = Duration::from_secs(5);

pub(crate) const CONFIRM_EVERY: Duration = Duration::from_millis(200);

pub(crate) const RETRY: Duration = Duration::from_secs(3);

pub(crate) const EXPIRED: &str =
    "Claude가 기다리는 시간이 지나 실행하지 않았어요. 필요하면 다시 요청해 주세요.";

pub(crate) const MOVED: &str = "물음이 바뀌었어요. 선택한 답은 보내지 않았어요.";

#[derive(Debug)]
pub(crate) enum Sent {
    Busy,
    Unread,
    Changed,
    Refused,
    Pending(String, tokio::sync::mpsc::Receiver<bool>),
    Confirmed(String),
    Elsewhere,
    Delivered { released: bool },
    DeliveryUnknown,
}

impl Sent {
    pub(crate) fn accepted(label: &str) -> Self {
        Self::Confirmed(format!(
            "‘{}’ 답을 접수했어요.",
            QuestionText.short(label).0
        ))
    }

    pub(crate) async fn confirm(self) -> Self {
        let Self::Pending(name, mut written) = self else {
            return self;
        };
        match tokio::time::timeout(CONFIRM_WITHIN, written.recv()).await {
            Ok(Some(true)) => Self::accepted(&name),
            Ok(Some(false)) => Self::Refused,
            _ => Self::DeliveryUnknown,
        }
    }
}

pub(crate) fn send<W: FnOnce()>(
    window: &ChoiceWindow,
    card: &Card,
    at: usize,
    owner: impl FnOnce() -> Option<HostedExecution>,
    claim: impl FnOnce() -> bool,
    wake: impl FnOnce() -> Option<W>,
) -> Sent {
    let (Some((seq, id)), Some(choice)) = (&card.prompt.request, card.prompt.choices.get(at))
    else {
        return Sent::Changed;
    };
    let Some(record) = &window.record else {
        let asked = window.question.as_ref().map(|q| &q.request.2);
        let survey = matches!(asked, Some(ChoiceRequest::Survey(_)));
        let picked = || {
            let mut picked = card.answers.clone();
            picked.push(card.survey_answer(at, &card.selected));
            picked
        };
        let label = match choice {
            Answer::Option(..) | Answer::Select(_) | Answer::Write if survey => json!(picked()),
            Answer::Option(_, label) => json!(label),
            Answer::Select(_) => json!(card.selected),
            Answer::Write => json!({"written":card.selected.concat()}),
            Answer::AllowOnce => json!("allow"),
            Answer::Deny => json!("deny"),
            Answer::Trust => return Sent::Changed,
        };
        let name = if survey {
            let names = picked().into_iter().map(|answer| answer.text());
            names.collect::<Vec<_>>().join(" · ")
        } else {
            card.answer_name(at).unwrap_or_default()
        };
        let Some(execution) =
            owner().filter(|run| run.execution_nonce == window.nonce && run.owner == window.owner)
        else {
            return Sent::Changed;
        };
        if window.location.is_some() {
            if execution.location == window.location
                && execution.external().is_none()
                && claim()
                && let Some(written) = hook_server::decide(&window.nonce, *seq, id, label)
            {
                return Sent::Pending(name, written);
            }
        } else if claim()
            && let Some(turn) = recorded_state_for(card.channel, &card.provider)
            && turn.execution == window.opened
            && turn.question.as_ref() == window.question.as_ref().map(|q| &q.request)
            && turn.relay_running()
            && let Some(wake) = wake()
            && let Some(written) = turn.pick(label, wake)
        {
            return Sent::Pending(name, written);
        }
        return Sent::Changed;
    };
    let text = match choice {
        Answer::Option(_, label) if window.answers_with(Text) => Some(label.as_str()),
        _ => None,
    };
    let menu = window.reads_screen();
    let waiting = HostStatusObservation::Reported(record.clone());
    let same_report = |seen: &HostStatusObservation| {
        *seen == waiting
            && (!menu
                || matches!(seen, HostStatusObservation::Reported(status)
            if status.window_stamp() == record.window_stamp()))
    };
    let pressed = try_with_composer_mutation_lock(&window.owner.logical_key, || {
        let execution = owner().ok_or(Sent::Unread)?;
        if execution.execution_nonce != window.nonce
            || execution.owner != window.owner
            || execution.location != window.location
            || execution.external().is_some()
        {
            return Err(Sent::Changed);
        }
        let core = CoreExecution::of(&execution).ok_or(Sent::Changed)?;
        let seen = core.host().observe_status(core.session());
        if matches!(seen, HostStatusObservation::Unavailable(_)) {
            return Err(Sent::Unread);
        }
        if !same_report(&seen) {
            return Err(Sent::Changed);
        }
        let keys = || {
            if menu && let Answer::Option(number, _) = choice {
                return window.menu_keys(&core, *number);
            }
            let down = choice == &Answer::Trust && card.prompt.down;
            let first = if down {
                Some(HostKey::Down)
            } else {
                choice.key()
            };
            Ok(first.map(|first| {
                let enter = down || window.answers_with(NumberAndEnter);
                let mut keys = vec![first];
                keys.extend(enter.then_some(HostKey::Enter));
                keys
            }))
        };
        let planned = keys().map_err(|_| Sent::Unread)?;
        let planned = planned.filter(|_| claim()).ok_or(Sent::Changed)?;
        let current = || {
            let windows = CHOICE_WINDOWS.borrow();
            let same = windows.active.get(&card.channel).and_then(Option::as_ref) == Some(window);
            drop(windows);
            if !matches!(choice, Answer::Option(..)) {
                return same
                    && !hook_server::permission_open(&window.nonce)
                    && permission_prompt(window, &core, card.prompt.waiting.is_some()).as_ref()
                        == Some(&card.prompt);
            }
            if menu {
                return same
                    && !hook_server::permission_open(&window.nonce)
                    && (!window.answers_with(CursorAndEnter)
                        || keys().is_ok_and(|now| now.as_ref() == Some(&planned)));
            }
            if !same || window.question.is_some() {
                return same && window.current_question(card.channel) == Some(true);
            }
            choice_request(&window.nonce, |asked| asked_in(window, asked))
                .map(|(seq, id, ..)| (seq, id))
                == card.prompt.request
        };
        use crate::services::tui_prompt_dedupe as inputs;
        let session = (card.provider.as_str(), window.owner.logical_key.as_str());
        let nonce = card.opened.to_string();
        let at = (card.channel, window.nonce.as_str());
        if text.is_some_and(|label| !inputs::register_discord_frame(session, at, &nonce, label)) {
            return Err(Sent::Refused);
        }
        let sent = core.press_in(record.clone(), &planned, text, current);
        if text.is_some() && !matches!(sent, Some(Ok(HostMutation::Confirmed))) {
            inputs::withdraw_injected_steer(session.0, session.1, &nonce);
        }
        match sent {
            None => Err(Sent::Changed),
            Some(Ok(HostMutation::Refused(_))) => Err(Sent::Refused),
            Some(sent) => Ok((core, sent == Ok(HostMutation::Confirmed))),
        }
    });
    let (core, delivered) = match pressed.unwrap_or(Err(Sent::Busy)) {
        Ok(sent) => sent,
        Err(unsent) => return unsent,
    };
    if delivered && let Some(label) = text {
        return Sent::accepted(label);
    }
    let deadline = std::time::Instant::now() + CONFIRM_WITHIN;
    let mut released = false;
    loop {
        if !released {
            let seen = core.host().observe_status(core.session());
            use HostStatusObservation::{Exited, Reported};
            let same = same_report(&seen);
            released = !same && matches!(seen, Reported(_) | Exited);
            if same && menu && !window.claude_dialog() {
                released = matches!(window.recheck_menu(&core), Ok(None));
            }
        }
        if menu {
            if !delivered {
                return Sent::DeliveryUnknown;
            }
            if released && let Answer::Option(number, label) = choice {
                let label = QuestionText.short(label).0;
                return Sent::Confirmed(format!(
                    "‘{number}. {label}’ 선택을 보냈고 앞 메뉴가 닫혔어요."
                ));
            }
        }
        if released && let Some(answer) = choice_answer(&window.nonce, *seq, id) {
            match choice {
                Answer::Trust | Answer::AllowOnce => return Sent::DeliveryUnknown,
                Answer::Deny => return Sent::Elsewhere,
                Answer::Option(number, label) if answer.as_str() == Some(label.as_str()) => {
                    return Sent::Confirmed(format!("{number}. {}", QuestionText.short(label).0));
                }
                Answer::Option(..) if answer.is_string() => return Sent::Elsewhere,
                _ => {}
            }
        }
        if window.question.is_some() && !menu
            || released && !matches!(choice, Answer::Option(..))
            || std::time::Instant::now() >= deadline
        {
            return if delivered {
                Sent::Delivered { released }
            } else {
                Sent::DeliveryUnknown
            };
        }
        std::thread::sleep(CONFIRM_EVERY);
    }
}

pub(crate) enum Delivery {
    Later(Duration),
    Reopened,
    Ended(String, Ended),
}

pub(crate) async fn deliver(
    pool: &PgPool,
    (access, channel): (Access, ChannelId),
    provider: &ProviderKind,
    row: &mut Row,
    window: &ChoiceWindow,
) -> Result<Delivery, Error> {
    let (at, user) = row.card.picked.ok_or("session choice lost its pick")?;
    let provider = provider.clone();
    let live = window.record.is_none();
    let (db, window) = (pool.clone(), window.clone());
    let mut claimed = row.clone();
    let runtime = tokio::runtime::Handle::current();
    let (sent, claimed, closed) = tokio::task::spawn_blocking(move || {
        let card = claimed.card.clone();
        let shared = &access.shared;
        let bot = &shared.token_hash;
        let owner = || {
            if window.location.is_none() {
                runtime.block_on(channel_execution(&db, bot, &provider, channel))
            } else {
                let current = admitted_execution(shared, &provider, channel, Some(&window));
                runtime.block_on(current)
            }
        };
        let mut permission = None;
        let mut closed = false;
        let claim = || {
            let allowed = runtime.block_on(card.authorized(&access, channel, user));
            closed = allowed
                .as_ref()
                .is_err_and(|error| error.is::<ClosedThread>());
            if !allowed.unwrap_or(false) {
                return false;
            }
            permission = permission_window(card.channel, &window);
            let claim = claimed.change(&db, |card| card.state = State::Sending);
            runtime.block_on(claim).unwrap_or(false)
        };
        let wake = || Some(|| (access.io.replay.wake)(shared, channel.get()));
        let sent = send(&window, &card, at, owner, claim, wake);
        if matches!(sent, Sent::Confirmed(_) | Sent::Pending(..)) {
            claimed.card.permission_window = permission;
        }
        (sent, claimed, closed)
    })
    .await?;
    if closed {
        return Err(ClosedThread.into());
    }
    *row = claimed;
    let sent = sent.confirm().await;
    let lane = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT FROM stage_runs WHERE evidence ? 'lane_role' AND evidence->>'thread_id'=$1)"
    ).bind(channel.to_string()).fetch_one(pool).await?;
    let who = if lane {
        "사용자".to_owned()
    } else {
        format!("<@{user}>")
    };
    let released = matches!(sent, Sent::Delivered { released: true });
    let expired = row.card.hook().and_then(hook_server::permission_end) == Some("expired")
        && !matches!(sent, Sent::Confirmed(_));
    let ended = match &sent {
        _ if expired => Ended::ByAi,
        Sent::Confirmed(_) | Sent::Delivered { released: true } => Ended::Answered,
        Sent::Changed | Sent::Elsewhere => Ended::Withdrawn,
        _ => Ended::Unknown,
    };
    let result = match sent {
        _ if expired => EXPIRED.to_owned(),
        Sent::Busy => return Ok(Delivery::Later(CONFIRM_EVERY)),
        Sent::Unread => return Ok(Delivery::Later(RETRY)),
        Sent::Refused => {
            row.change(pool, |card| card.refused(live)).await?;
            return Ok(Delivery::Reopened);
        }
        Sent::Changed => MOVED.to_owned(),
        Sent::Confirmed(_) if row.card.timed_out() => TIMED_OUT.to_owned(),
        Sent::Confirmed(what) => format!("{who}: {what}"),
        Sent::Elsewhere => "다른 곳에서 먼저 답했어요.".to_owned(),
        Sent::Pending(..) | Sent::DeliveryUnknown => DELIVERY_UNKNOWN.into(),
        Sent::Delivered { released: true } => {
            let choice = match &row.card.prompt.choices[at] {
                Answer::Trust => "신뢰",
                Answer::Deny => "거절",
                Answer::AllowOnce => "이번 한 번 허용",
                Answer::Option(..) | Answer::Select(_) | Answer::Write => "선택",
            };
            released_answer(&who, choice)
        }
        Sent::Delivered { released: false } => {
            format!("{who}의 답을 보냈지만 결과를 확인하지 못했어요. 터미널을 확인해 주세요.")
        }
    };
    let result = if row.card.prompt.first_screen
        && row.card.prompt.choices.get(at) == Some(&Answer::Deny)
        && released
    {
        format!("{result} 첫 글은 전달되지 않았어요.")
    } else {
        result
    };
    Ok(Delivery::Ended(result, ended))
}
