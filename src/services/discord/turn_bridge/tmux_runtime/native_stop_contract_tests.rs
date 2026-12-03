use super::*;
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use crate::services::discord::turn_bridge::bridge_entry_persist::entry_abort_mailbox_tests::{
    Shown, seed_context,
};
use crate::services::discord::turn_bridge::cancel_backstop_test_support::{BridgePause, pause};
use crate::services::discord::{self as discord, Data};
use poise::serenity_prelude as serenity;
use std::io::Write;
use std::time::Duration;

fn run<F: std::future::Future>(future: F) -> F::Output {
    // This fixture owns Legacy delivery with a verified empty O selection.
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    super::run(future)
}

pub(super) fn running() -> String {
    include_str!("../../../../../tests/fixtures/tui_input/claude-2.1.293-tool-running.txt")
        .lines()
        .filter(|line| !line.contains("Tomfoolering"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn append(path: &std::path::Path, line: serde_json::Value) {
    writeln!(
        std::fs::OpenOptions::new().append(true).open(path).unwrap(),
        "{line}"
    )
    .unwrap();
}

async fn until(mut ready: impl FnMut() -> bool) {
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        while !ready() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("native stop contract must converge");
}

async fn mailbox_released(
    shared: &SharedData,
    channel: ChannelId,
    token: &Arc<CancelToken>,
    reader: &std::thread::JoinHandle<()>,
    fx: &Fixture,
    path: &std::path::Path,
) {
    // turn_duration completes through the reader's 15s idle fallback and EOF probes.
    let started = std::time::Instant::now();
    let released = tokio::time::timeout(std::time::Duration::from_secs(60), async {
        while mailbox_holds(shared, channel, token).await {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(
        released.is_ok(),
        "mailbox release timed out: channel={} elapsed={:?} reader_finished={} cancelled={} completion_cleanup={} transcript={:?} tmux_calls={:?}",
        channel.get(),
        started.elapsed(),
        reader.is_finished(),
        token.cancelled.load(Ordering::Acquire),
        token.is_completion_cleanup(),
        std::fs::read_to_string(path),
        fx.calls(),
    );
}

pub(super) async fn paused_bridge(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    token: &Arc<CancelToken>,
    direct: bool,
) -> (
    BridgePause,
    std::sync::mpsc::Sender<crate::services::agent_protocol::StreamMessage>,
) {
    let row =
        inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get()).unwrap();
    let mut context = seed_context("", row);
    context.provider = ProviderKind::Claude;
    context.is_external_input_tui_direct = direct;
    use futures::FutureExt as _;

    assert!(pause(channel).now_or_never().is_some());
    let pause = BridgePause::install(channel);
    let (tx, rx) = std::sync::mpsc::channel();
    discord::turn_bridge::spawn_turn_bridge(shared.clone(), token.clone(), rx, context);
    assert!(pause.wait_for_entry(Duration::from_secs(8)).await);
    assert!(
        discord::live_bridge::retain_original(&ProviderKind::Claude, channel.get(), token)
            .is_none()
    );
    (pause, tx)
}

fn bridge(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    token: &Arc<CancelToken>,
    session: &str,
    path: &std::path::Path,
) -> (std::thread::JoinHandle<()>, Arc<Shown>) {
    let mut row =
        inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get()).unwrap();
    row.turn_nonce = token.turn_nonce().map(str::to_owned);
    row.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
    row.output_path = Some(path.display().to_string());
    inflight::save_inflight_state(&row).unwrap();
    let shown = Arc::new(Shown::default());
    let mut context = seed_context("", row);
    context.provider = ProviderKind::Claude;
    context.user_msg_id = Some(MessageId::new(channel.get() + 1));
    context.current_msg_id = Some(MessageId::new(channel.get() + 2));
    context.gateway = shown.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    discord::increment_global_active(shared, "native_stop_contract");
    discord::turn_bridge::spawn_turn_bridge(shared.clone(), token.clone(), rx, context);
    let (token, path, session) = (
        token.clone(),
        path.display().to_string(),
        session.to_owned(),
    );
    let worker = std::thread::spawn(move || {
        let (_hooks, events) = tokio::sync::broadcast::channel(8);
        crate::services::claude::read_claude_tui_transcript_until_done(
            &path,
            0,
            tx,
            Some(token),
            &session,
            "native-stop-fixture",
            events,
            chrono::Utc::now(),
            None,
        )
        .unwrap();
    });
    (worker, shown)
}

async fn transport(
    shared: &Arc<SharedData>,
    channel: ChannelId,
) -> (
    discord_mock::DiscordMockState,
    serenity::Context,
    tokio::task::JoinHandle<()>,
    Data,
) {
    let mock = discord_mock::DiscordMockState::new();
    mock.allow_channel(channel.get());
    mock.park_first_placeholder.store(false, Ordering::SeqCst);
    let (proxy, gateway, server) = discord_mock::start(mock.clone()).await;
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    shared.http.cached_serenity_ctx.set(ctx.clone()).unwrap();
    shared.settings.write().await.owner_user_id = Some(7);
    let data = Data {
        shared: shared.clone(),
        token: "test-token".into(),
        provider: ProviderKind::Claude,
    };
    (mock, ctx, server, data)
}

async fn command(ctx: &serenity::Context, data: &Data, channel: ChannelId) {
    let mut message = serenity::Message::default();
    message.id = MessageId::new(channel.get() + 900);
    message.channel_id = channel;
    message.author.id = UserId::new(7);
    message.content = "!stop".into();
    assert!(
        Box::pin(discord::commands::handle_text_command(
            ctx, &message, data, channel, "!stop",
        ))
        .await
        .unwrap()
    );
}

mod high_risk_recovery {
    use super::*;

    async fn reader_probe_after_wait_starts(
        mut calls: impl FnMut() -> Vec<String>,
        mut finished: impl FnMut() -> bool,
    ) -> Result<(), tokio::time::error::Elapsed> {
        let probes = |calls: Vec<String>| {
            calls
                .iter()
                .filter(|call| call.starts_with("list-panes"))
                .count()
        };
        let baseline = probes(calls());
        tokio::time::timeout(std::time::Duration::from_secs(60), async {
            loop {
                if probes(calls()) > baseline {
                    break;
                }
                assert!(
                    !finished(),
                    "native reader exited before terminal records: {:?}",
                    calls()
                );
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
    }

}

#[test]
fn preserve_stop_failed_command_notice_once_and_reader_continues() {
    let fx = Fixture::new();
    run(async {
        for (n, failure) in ["modal", "capture", "io", "draft"].into_iter().enumerate() {
            fx.serve(Server::Live);
            fx.reject_escape(failure == "io");
            let pane = if failure == "draft" {
                "· Working… (4s · esc to interrupt)\n❯ preserve draft".to_owned()
            } else if failure == "modal" {
                "Allow\nDeny\nEnter to confirm\n❯".to_owned()
            } else {
                running()
            };
            fx.pane(&pane);
            fx.reject_capture(failure == "capture");
            let shared = discord::make_shared_data_for_tests();
            let channel = ChannelId::new(7_193_200 + n as u64);
            let (mock, ctx, server, data) = transport(&shared, channel).await;
            let session = format!("native-stop-failed-{failure}");
            let (token, path) = generating_turn(&fx, &session);
            start(&shared, channel, &token).await;
            native_inflight_row(channel, &token, &session);
            let mut events = shared.turn_completion_events.subscribe();
            let (reader, shown) = bridge(&shared, channel, &token, &session, &path);
            let before = inflight::InflightTurnIdentity::from_state(
                &inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get())
                    .unwrap(),
            );
            command(&ctx, &data, channel).await;
            command(&ctx, &data, channel).await;
            assert!(!token.cancelled.load(Ordering::Acquire));
            assert!(mailbox_holds(&shared, channel, &token).await);
            let after =
                inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get())
                    .expect("the running reader keeps its row");
            assert_eq!(inflight::InflightTurnIdentity::from_state(&after), before);
            assert!(
                events.try_recv().is_err(),
                "failed stop never submits a finalizer"
            );
            assert_eq!(tombstone(channel), None);
            // The mock exposes each POST in its request history and minted-message map.
            assert_eq!(
                mock.written_texts()
                    .iter()
                    .filter(|text| text.contains("중단 미확인"))
                    .count(),
                2,
                "one successful notice POST, including concurrent and repeated stops: {failure}"
            );
            assert!(
                !mock
                    .written_texts()
                    .iter()
                    .any(|text| text.contains("[Stopped]"))
            );
            fx.reject_capture(false);
            fx.reject_escape(false);
            append(
                &path,
                serde_json::json!({"type":"assistant", "message":{"content":[{"type":"text","text":"NATIVE_READER_CONTINUES"}]}}),
            );
            append(
                &path,
                serde_json::json!({"type":"system", "subtype":"turn_duration"}),
            );
            mailbox_released(&shared, channel, &token, &reader, &fx, &path).await;
            assert!(
                token.is_completion_cleanup(),
                "an unconfirmed stop leaves normal completion intact"
            );
            until(|| {
                shown
                    .0
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|body| body.contains("NATIVE_READER_CONTINUES"))
            })
            .await;
            assert!(
                !shown
                    .0
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|body| body.contains("[Stopped]"))
            );
            tokio::task::spawn_blocking(move || reader.join().unwrap())
                .await
                .unwrap();
            crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&session);
            server.abort();
        }
    });
}
