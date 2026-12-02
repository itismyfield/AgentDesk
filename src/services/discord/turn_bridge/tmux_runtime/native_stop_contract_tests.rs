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
fn preserve_stop_concurrent_attempt_shares_delivery_and_rejects_previous_native_proof() {
    let fx = Fixture::new();
    fx.pane(&running());
    run(async {
        for success in [true, false] {
            fx.reject_escape(!success);
            let shared = discord::make_shared_data_for_tests();
            let channel = ChannelId::new(7_193_040 + u64::from(success));
            let session = format!("native-stop-coalesced-{success}");
            let (token, path) = generating_turn(&fx, &session);
            start(&shared, channel, &token).await;
            native_inflight_row(channel, &token, &session);
            let (holding, held) = std::sync::mpsc::channel();
            let (release, released) = std::sync::mpsc::channel();
            let session_locked = session.clone();
            let lock = std::thread::spawn(move || {
                crate::services::claude_tui::composer_lock::with_composer_mutation_lock(
                    &session_locked,
                    || {
                        holding.send(()).unwrap();
                        released.recv().unwrap();
                    },
                );
            });
            held.recv_timeout(std::time::Duration::from_secs(1))
                .unwrap();
            let _ = fx.take_calls();
            let first = begin_user_stop(&shared, &ProviderKind::Claude, channel, true, "!stop");
            let second = begin_user_stop(&shared, &ProviderKind::Claude, channel, true, "/stop");
            let unblock = async {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                release.send(()).unwrap();
            };
            let (first, second, ()) = tokio::join!(first, second, unblock);
            lock.join().unwrap();
            let (CommandStop::Native(first), CommandStop::Native(second)) = (first, second) else {
                panic!("native replies");
            };
            assert_eq!(first.wire()["effect_started"], success);
            assert_eq!(second.wire()["effect_started"], success);
            assert_eq!(
                fx.take_calls()
                    .iter()
                    .filter(|call| call.starts_with("send-keys") && call.ends_with("Escape"))
                    .count(),
                1
            );
            assert!(!token.cancelled.load(Ordering::Acquire));
            if success {
                let third =
                    begin_user_stop(&shared, &ProviderKind::Claude, channel, true, "!stop").await;
                assert!(matches!(third, CommandStop::Native(_)));
                assert!(
                    !fx.take_calls()
                        .iter()
                        .any(|call| call.starts_with("send-keys"))
                );
                append(
                    &path,
                    serde_json::json!({"type":"user", "uuid":"successor", "message":{"content":"next"}}),
                );
                append(
                    &path,
                    serde_json::json!({"type":"assistant", "message":{"content":[]}}),
                );
                let next =
                    begin_user_stop(&shared, &ProviderKind::Claude, channel, true, "!stop").await;
                let CommandStop::Native(next) = next else {
                    panic!("a new native identity cannot reuse the previous proof");
                };
                assert_eq!(next.wire()["effect_started"], false);
                assert!(!token.cancelled.load(Ordering::Acquire));
                assert!(
                    !fx.take_calls()
                        .iter()
                        .any(|call| call.starts_with("send-keys"))
                );
            } else {
                assert_eq!(
                    usize::from(first.should_reply()) + usize::from(second.should_reply()),
                    1
                );
                let reset = discord::mailbox_cancel_active_turn(&shared, channel).await;
                assert!(
                    reset
                        .token
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &token))
                );
                assert!(
                    token.cancelled.load(Ordering::Acquire),
                    "forced restart keeps its raw cancellation contract after a failed preserve stop"
                );
            }
            crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&session);
        }
        let shared = discord::make_shared_data_for_tests();
        let channel = ChannelId::new(7_193_042);
        let session = "native-stop-cancelled-caller";
        fx.reject_escape(false);
        let (token, _) = generating_turn(&fx, session);
        start(&shared, channel, &token).await;
        native_inflight_row(channel, &token, session);
        let (holding, held) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            crate::services::claude_tui::composer_lock::with_composer_mutation_lock(
                session,
                || {
                    holding.send(()).unwrap();
                    released.recv().unwrap();
                },
            );
        });
        held.recv_timeout(std::time::Duration::from_secs(3))
            .unwrap();
        let _ = fx.take_calls();
        let mut caller = Box::pin(begin_user_stop(
            &shared,
            &ProviderKind::Claude,
            channel,
            true,
            "!stop",
        ));
        tokio::select! {
            _ = &mut caller => panic!("delivery must wait on the composer"),
            () = until(|| fx.calls().iter().any(|call| call.starts_with("capture-pane"))) => {}
        }
        drop(caller);
        release.send(()).unwrap();
        worker.join().unwrap();
        until(|| {
            fx.calls()
                .iter()
                .any(|call| call.starts_with("send-keys") && call.ends_with("Escape"))
        })
        .await;
        let result = begin_user_stop(&shared, &ProviderKind::Claude, channel, true, "!stop").await;
        let CommandStop::Native(result) = result else {
            panic!("shared delivered result");
        };
        assert_eq!(result.wire()["effect_started"], true);
        assert_eq!(
            fx.take_calls()
                .iter()
                .filter(|call| call.starts_with("send-keys") && call.ends_with("Escape"))
                .count(),
            1
        );
        assert!(!token.cancelled.load(Ordering::Acquire));
        crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(session);
    });
}
