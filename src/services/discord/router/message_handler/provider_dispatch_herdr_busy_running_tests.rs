//! The managed running-turn entry follows the verified source after its native session changes.
use super::*;
use crate::services::claude_tui::host_input::busy::BusyState;
use crate::services::discord::router::message_handler::provider_dispatch as dispatch;
use crate::services::tui_prompt_dedupe::{self, binding_events};

#[test]
fn active_herdr_busy_input_rebinds_the_source_after_session_replacement_pg() {
    for case in ["missing", "old", "foreign", "unknown", "prompt"] {
        let fx = Fixture::with_root(
            &format!("busy-active-rebind-{case}"),
            None,
            crate::config::TestRuntimeRootGuard::new(),
        );
        let launcher = Arc::new(Launcher::default());
        let (_, started) = reconnect::launch(&fx, &launcher);
        let before = fx.rig.sends().len();
        let _registry = fx.rig.registry_on_this_thread();
        let _admission = open_admission();
        let intake = Intake::new(&fx, &started);
        let native = uuid();
        let path = started.path.with_file_name(format!("{native}.jsonl"));
        let working = json!({"type":"assistant","sessionId":native,"uuid":uuid(),
            "message":{"role":"assistant","content":[{"type":"text","text":"working"}]}});
        append(&path, std::slice::from_ref(&working));
        assert_eq!(
            started.hook(
                &fx,
                "PreToolUse",
                &json!({"session_id":native,"transcript_path":path})
            ),
            202
        );
        let binding = tui_prompt_dedupe::runtime_binding_for_tmux_session(fx.logical()).unwrap();
        assert_eq!(binding.session_id.as_deref(), Some(native.as_str()));
        let pin = binding_events::pinned_source(CHANNEL, fx.logical())
            .unwrap()
            .unwrap();
        assert_eq!(pin.path, path);
        assert_eq!(pin.session_id, native);
        if case == "foreign" {
            std::fs::write(
                &path,
                format!(
                    "{}\n",
                    json!({"type":"assistant", "sessionId":uuid(),
                "message":{"role":"assistant","content":[]}})
                ),
            )
            .unwrap();
        } else if case == "unknown" {
            append(
                &path,
                &[json!({"type":"permission-mode","sessionId":native})],
            );
        } else if case == "prompt" {
            // What Claude writes after a submitted prompt, before the first reply record.
            let records = [
                "user",
                "file-history-snapshot",
                "last-prompt",
                "permission-mode",
            ]
            .map(|kind| json!({"type":kind,"sessionId":native,"message":{"content":"next"}}));
            append(&path, &records);
        }
        let heads = Arc::new(Mutex::new(Vec::<Value>::new()));
        let (seen, mailbox, runtime) = (
            heads.clone(),
            intake.mailbox.clone(),
            intake.runtime.handle().clone(),
        );
        fx.rig.on_send(move |_| {
            let snapshot = runtime
                .block_on(mailbox.v2_request(|slot| slot.as_ref().unwrap().json()))
                .unwrap();
            seen.lock()
                .unwrap()
                .push(snapshot["head_injection"].clone());
        });
        intake.runtime.block_on(async {
            intake.install_holder(&fx, &started).await;
            if case == "missing" {
                let mut row =
                    inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL)
                        .unwrap();
                row.output_path = None;
                row.session_id = None;
                inflight::save_inflight_state(&row).unwrap();
            }
            let front = intake.front().await;
            let host = crate::services::turn_host::for_turn(
                Some(&fx.pool),
                &ProviderKind::Claude,
                CHANNEL,
                inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHANNEL)
                    .unwrap()
                    .session_key
                    .as_deref(),
            )
            .await;
            let expected = if matches!(case, "foreign" | "unknown") {
                BusyState::Held
            } else {
                BusyState::Busy
            };
            assert!(
                host::channel_accepts(CHANNEL),
                "{case}: source checks run under a ready O writer"
            );
            assert_eq!(
                claude_handoff::observe_busy(
                    CHANNEL,
                    fx.logical(),
                    &host,
                    &intake.shared.token_hash
                )
                .state(),
                expected
            );
            let result = crate::test_support::wait::await_within(
                dispatch::hand_busy(
                    (intake.mailbox.clone(), Some(fx.pool.clone())),
                    ProviderKind::Claude,
                    (CHANNEL, front),
                    Some(intake.shared.clone()),
                ),
                LIMIT,
            )
            .await;
            let sends = fx.rig.sends();
            if expected == BusyState::Held {
                assert!(
                    result.is_err_and(|error| error.starts_with("NotSent(")),
                    "{case}"
                );
                assert_eq!(
                    sends.len(),
                    before,
                    "{case}: an unverified source cannot key the pane"
                );
            } else {
                assert_eq!(
                    result,
                    Ok(()),
                    "{case}: verified busy input must not wait for turn end"
                );
                assert_eq!(sends.len() - before, 2, "{case}: {sends:?}");
                assert!(sends[before]["text"].as_str().unwrap().contains(INPUT));
                assert_eq!(sends[before + 1]["keys"], json!(["enter"]));
                assert_eq!(heads.lock().unwrap().len(), 2);
                for head in heads.lock().unwrap().iter() {
                    assert_eq!(head["attempt"]["source"]["session_id"], native);
                    assert_eq!(
                        head["attempt"]["source"]["transcript"],
                        path.to_str().unwrap()
                    );
                    assert_eq!(head["attempt"]["source"]["file"], json!([pin.dev, pin.ino]));
                }
                assert!(
                    crate::services::tui_turn_state::observe_claude_jsonl_running_turn_state(&path)
                        .is_busy()
                );
            }
            assert_eq!(intake.mailbox.has_active_turn().await, Ok(true));
        });
    }
}

/// WARN lines written on this thread into `logs` while the guard lives.
fn warn_capture(logs: &Arc<std::sync::Mutex<Vec<u8>>>) -> tracing::subscriber::DefaultGuard {
    crate::logging::test_capture::pin_callsite_interest();
    let logs = logs.clone();
    let fmt = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN);
    let sink = move || Sink(logs.clone());
    tracing::subscriber::set_default(fmt.with_writer(sink).finish())
}

struct Sink(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn warned(logs: &Arc<std::sync::Mutex<Vec<u8>>>, message: &str) -> usize {
    let text = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    text.matches(message).count()
}

/// An unsent front whose owner queue cannot be read gets no queue marker, and says why.
#[tokio::test(flavor = "current_thread")]
async fn an_unsent_front_warns_when_the_owner_queue_cannot_be_read() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = poise::serenity_prelude::ChannelId::new(8_516_201);
    shared.mailboxes.insert_reply_dropping_for_test(channel);
    let item = json!({"author_id": 7, "message_id": 8_516_201_001u64, "text": "held"});
    let before = shared.turn_view_reconciler.ops().len();
    let logs = Arc::new(std::sync::Mutex::new(Vec::new()));
    {
        let _capture = warn_capture(&logs);
        let unsent = Err("NotSent(\"busy\")".to_string());
        let note = crate::services::discord::router::message_handler::busy_retry::note_unsent_front;
        let originals = [serde_json::from_value(item).unwrap()];
        note(&shared, &ProviderKind::Claude, channel, &originals, &unsent).await;
    }
    shared.mailboxes.remove_fixture_for_test(channel);
    assert_eq!(
        shared.turn_view_reconciler.ops().len(),
        before,
        "no queue marker"
    );
    let message = "busy result marker skipped: owner queue unreadable";
    assert_eq!(warned(&logs, message), 1);
}

/// Only a failed thread-parent read is told; an ordinary channel with no parent stays quiet.
#[tokio::test(flavor = "current_thread")]
async fn busy_result_warns_only_when_the_thread_parent_read_fails() {
    use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock::{
        self, DiscordMockState,
    };
    let (plain, failing) = (8_516_202u64, 8_516_203u64);
    let mock = DiscordMockState::new();
    mock.allow_channel(plain);
    mock.fail_channel(failing);
    let (proxy, gateway, _server) = discord_mock::start(mock).await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    assert!(shared.http.cached_serenity_ctx.set(ctx).is_ok());
    let logs = Arc::new(std::sync::Mutex::new(Vec::new()));
    let unsent = Err("NotSent(\"busy\")".to_string());
    let note = crate::services::discord::router::message_handler::busy_retry::note_busy_result;
    let message = "busy result marker skipped: thread parent unreadable";
    for (channel, expected) in [(plain, 0), (failing, 1)] {
        let before = warned(&logs, message);
        let _capture = warn_capture(&logs);
        let fallback = [format!("{channel}001")];
        let channel = poise::serenity_prelude::ChannelId::new(channel);
        note(
            &shared,
            &ProviderKind::Claude,
            channel,
            &[],
            &fallback,
            &unsent,
        )
        .await;
        assert_eq!(warned(&logs, message) - before, expected, "{channel}");
    }
}
