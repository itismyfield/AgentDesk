//! Agents post through the announce bot and cannot run slash commands: their `!clear`,
//! `!restart` and `!stop` work through intake, a removed name only gets an answer, other `!` is chat.

use std::sync::atomic::Ordering;
use std::time::Duration;

use poise::serenity_prelude as serenity;

use super::stop_command_catch_up_e2e::{assert_no_unhandled, hold_a_turn, recent_snowflake_base};
use super::{RelayE2eHarness, wait_until};
use crate::domain::bot_role::UtilityBotRole;
use crate::services::discord::host_defer_gate::tests::ScriptedTmux;

/// The announce bot, which agent-to-agent sends post as.
const ANNOUNCE_ID: u64 = 940_487_400_000_021;

async fn harness_with_announce() -> RelayE2eHarness {
    let harness = RelayE2eHarness::start_with_health_registry().await;
    let registry = harness.health_registry.clone().expect("a health registry");
    registry
        .set_utility_bot_user_id_for_tests(UtilityBotRole::Announce, ANNOUNCE_ID)
        .await;
    harness.register_channel_in_role_map();
    harness
}

/// Production intake of `text` posted by the announce bot, run to completion.
async fn from_announce(harness: &RelayE2eHarness, message: u64, text: &str) {
    let mut arrival = super::discord_mock::user_message(message, text);
    arrival.author.id = serenity::UserId::new(ANNOUNCE_ID);
    arrival.author.name = "announce-bot".to_string();
    arrival.author.bot = true;
    harness
        .spawn_message(arrival)
        .await
        .expect("intake task")
        .expect("intake result");
}

async fn session_id(harness: &RelayE2eHarness) -> Option<String> {
    let core = harness.shared.core.lock().await;
    let channel = serenity::ChannelId::new(super::CHANNEL_ID);
    core.sessions.get(&channel)?.session_id.clone()
}

fn replies_to(harness: &RelayE2eHarness, message: u64) -> Vec<String> {
    harness
        .messages()
        .into_iter()
        .filter(|(reply_to, _)| *reply_to == Some(message))
        .map(|(_, text)| text)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn announce_bot_stop_interrupts_the_active_turn() {
    let harness = harness_with_announce().await;
    let base = recent_snowflake_base();
    let (_held, token) = hold_a_turn(&harness, base | 1).await;

    from_announce(&harness, base | 2, "!stop").await;

    assert!(
        token.cancelled.load(Ordering::SeqCst),
        "the agent's stop cancels the turn"
    );
    assert_no_unhandled(&harness);
}

/// The classifier swap keeps `!clear` a handled command: a mention-led `!clear` resets the
/// session and nothing of it reaches chat, the mailbox or the provider.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_clear_stays_a_command_and_never_reaches_chat() {
    let harness = harness_with_announce().await;
    harness.answer_placeholders_immediately();
    let _tmux = ScriptedTmux::install();
    let clear = recent_snowflake_base() | 1;
    let text = format!("<@{}> !clear", super::discord_mock::BOT_ID);

    harness
        .deliver_user_message(clear, &text)
        .await
        .expect("live intake handles the command");

    assert_eq!(session_id(&harness).await, None, "the clear ran");
    let mailbox = harness.mailbox().await;
    assert!(mailbox.cancel_token.is_none(), "no turn started");
    assert!(mailbox.intervention_queue.is_empty(), "nothing queued");
    assert_eq!(
        harness.placeholder_posts(),
        0,
        "no chat turn was dispatched"
    );
    assert_eq!(harness.provider_starts(), 0);
    assert_eq!(replies_to(&harness, clear).len(), 1);
    assert_no_unhandled(&harness);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn announce_bot_restart_restarts_the_session() {
    let harness = harness_with_announce().await;
    harness.answer_placeholders_immediately();
    let _tmux = ScriptedTmux::install();
    let restart = recent_snowflake_base() | 1;

    from_announce(&harness, restart, "!restart").await;

    let replies = replies_to(&harness, restart);
    assert_eq!(
        replies.first().map(String::as_str),
        Some("♻ 세션 재시작 중...")
    );
    let result = replies.last().expect("a restart result");
    assert!(
        result.starts_with("♻ 세션 재시작 요청 결과 (provider=claude)."),
        "{replies:?}"
    );
    assert!(
        result.contains("인사말 turn이 시작됐습니다."),
        "{replies:?}"
    );
    let seeded = wait_until(Duration::from_secs(15), {
        let root = harness.root.path().to_path_buf();
        move || {
            let inputs = std::fs::read_to_string(root.join(super::PROVIDER_INPUTS_FILE));
            let seeded = inputs.is_ok_and(|inputs| inputs.contains("세션 재시작 완료"));
            Box::pin(async move { seeded })
        }
    })
    .await;
    assert!(seeded, "the restart's seed turn reaches the provider");
    assert_no_unhandled(&harness);
}
