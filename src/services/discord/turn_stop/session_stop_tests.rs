use std::sync::atomic::Ordering;

use poise::serenity_prelude as serenity;
use serde_json::json;

use crate::services::discord::SharedData;
use crate::services::discord::TmuxWatcherHandle;
use crate::services::discord::turn_stop::stop_host::tests::{Fixture, bound_token, run};
use crate::services::discord::turn_stop::{
    judged_stop::CommandStop, session_stop::TestBindingRoot,
};
use crate::services::provider::ProviderKind;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::shadow::capture::file_identity;
use crate::services::tui_o::turn_mode::TestConfirmation;
use crate::services::tui_prompt_dedupe::binding_events as p5;
use poise::serenity_prelude::ChannelId;
use std::sync::Arc;

use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;

fn bind_live(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    session: &str,
    path: &std::path::Path,
) {
    shared.tmux_watchers.insert(
        channel,
        TmuxWatcherHandle {
            tmux_session_name: session.into(),
            output_path: path.display().to_string(),
            paused: Arc::new(false.into()),
            resume_offset: Arc::new(std::sync::Mutex::new(None)),
            cancel: Arc::new(false.into()),
            pause_epoch: Arc::new(0.into()),
            turn_delivered: Arc::new(false.into()),
            last_heartbeat_ts_ms: Arc::new(chrono::Utc::now().timestamp_millis().into()),
        },
    );
    let log = binding_log(channel);
    let _ = std::fs::remove_file(log);
    write_binding_event(provider, channel, session, path, 1);
}

fn binding_log(channel: ChannelId) -> std::path::PathBuf {
    p5::test_root()
        .unwrap()
        .join(p5::BINDING_EVENTS_DIR)
        .join(format!("{}.log", channel.get()))
}

fn bind_owner_only(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    session: &str,
    path: &std::path::Path,
    seq: u64,
) {
    shared
        .tmux_watchers
        .restore_owner_channel_for_tmux_session(session, channel);
    write_binding_event(provider, channel, session, path, seq);
    assert!(
        shared.tmux_watchers.channel_binding(&channel).is_none(),
        "owner authority must not imply watcher coverage"
    );
}

fn write_binding_event(
    provider: &ProviderKind,
    channel: ChannelId,
    session: &str,
    path: &std::path::Path,
    seq: u64,
) {
    let (dev, ino) = file_identity(&std::fs::metadata(path).unwrap());
    let event = p5::BindingEvent {
        seq,
        channel_id: channel.get(),
        provider: provider.as_str().into(),
        tmux_session: session.into(),
        execution_nonce: Some("session-stop-test".into()),
        old: None,
        new: p5::BindingTarget::Source(SourceId {
            session_id: "parent".into(),
            path: path.into(),
            dev,
            ino,
        }),
        cause: p5::BindingCause::Startup,
        parent_hint: None,
        evidence: p5::BindingEvidence {
            hook_event: Some("SessionStart".into()),
            received_at: chrono::Utc::now(),
        },
        committed_at: chrono::Utc::now(),
    };
    let root = p5::test_root().unwrap().join(p5::BINDING_EVENTS_DIR);
    std::fs::create_dir_all(&root).unwrap();
    use std::io::Write as _;
    writeln!(
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(binding_log(channel))
            .unwrap(),
        "{}",
        serde_json::to_string(&event).unwrap()
    )
    .unwrap();
}

fn open(path: &std::path::Path, id: &str) {
    let user = json!({"type":"user","uuid":id,"message":{"content":"direct parent turn"}});
    std::fs::write(path, format!("{user}\n")).unwrap();
}

#[test]
fn c1_stop_some_none_and_unreachable_preserve_exact_authority() {
    if !crate::services::tui_o::cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::c1_stop_some_none_and_unreachable_preserve_exact_authority"
    )) {
        return;
    }
    let _fx = Fixture::new();
    let root = tempfile::tempdir().unwrap();
    let _binding_root = TestBindingRoot::enter(Some(root.path()));
    run(async {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let channel = ChannelId::new(6_325_443);
        let provider = ProviderKind::Claude;
        let session = "c1-stop-parent";
        let path = root.path().join("parent.jsonl");
        open(&path, "first");
        bind_live(&shared, &provider, channel, session, &path);
        let _confirmed = TestConfirmation::new(channel.get());
        let token = bound_token(&provider, session);
        assert!(
            crate::services::discord::mailbox_try_start_turn(
                &shared,
                channel,
                token.clone(),
                serenity::UserId::new(7),
                serenity::MessageId::new(8),
            )
            .await
        );
        let stopped = crate::services::discord::turn_stop::begin_command_stop(
            &shared, &provider, channel, true,
        )
        .await;
        let CommandStop::Stop(stop) = stopped else {
            panic!("Some token must retain ChannelStop authority")
        };
        assert!(Arc::ptr_eq(stop.token(), &token));
        assert!(token.cancelled.load(Ordering::SeqCst));
        crate::services::discord::mailbox_finish_turn(&shared, &provider, channel).await;
        let mailbox = shared.mailbox_peek(channel).unwrap();
        assert!(mailbox.cancel_token().await.unwrap().is_none());
        let empty = crate::services::discord::turn_stop::begin_command_stop(
            &shared, &provider, channel, true,
        )
        .await;
        assert!(
            matches!(empty, CommandStop::Session(_)),
            "Ok(None) retains SessionStop fallback"
        );
        shared.mailboxes.remove_fixture_for_test(channel);
        shared.mailboxes.insert_unreachable_for_test(channel);
        let unreachable = crate::services::discord::turn_stop::begin_command_stop(
            &shared, &provider, channel, true,
        )
        .await;
        assert!(
            matches!(unreachable, CommandStop::HostRefused),
            "Err cannot borrow the parent SessionStop authority"
        );
        shared.mailboxes.remove_fixture_for_test(channel);
    });
}

fn foreign_provider_stop_case(name: &str) {
    if !crate::services::tui_o::cutover::test_override::isolated_binding_case(name) {
        return;
    }
    let fx = Fixture::new();
    let root = tempfile::tempdir().unwrap();
    let _binding_root = TestBindingRoot::enter(Some(root.path()));
    run(async {
        use crate::services::discord::commands::{
            HOST_REFUSED_STOP_RESPONSE, stop::run_slash_stop,
        };
        let shared = crate::services::discord::make_shared_data_for_tests();
        let channel = ChannelId::new(discord_mock::CHANNEL_ID);
        let provider = ProviderKind::Claude;
        let _confirmed = TestConfirmation::new(channel.get());
        let session = "owner-only-a";
        let path = root.path().join("parent.jsonl");
        open(&path, "parent");
        bind_owner_only(&shared, &ProviderKind::Codex, channel, session, &path, 1);
        let generation_owner = bound_token(&provider, session);
        let generation = generation_owner.claude_interrupt_generation();
        let reply = run_slash_stop(&shared, &provider, channel).await;
        assert_eq!(
            reply.text(),
            HOST_REFUSED_STOP_RESPONSE,
            "slash stop uses ordinary owner identity"
        );
        reply.finish(&shared, &provider, channel).await;
        let calls = fx.take_calls();
        assert!(
            calls.is_empty(),
            "refusal must perform no provider I/O: {calls:?}"
        );
        assert_eq!(generation_owner.claude_interrupt_generation(), generation);
        assert!(!generation_owner.cancelled.load(Ordering::Acquire));
        assert!(
            shared.tmux_relay_coords.is_empty(),
            "owner-only stop cannot allocate a delivery lease"
        );
        assert!(shared.mailbox_peek(channel).is_none());
        assert!(crate::services::discord::tmux::recent_turn_stop_for_channel(channel).is_none());
        assert!(
            crate::services::discord::inflight::load_inflight_state_read_only(
                &provider,
                channel.get()
            )
            .is_none()
        );
        assert!(shared.tmux_watchers.channel_binding(&channel).is_none());
    });
}

#[test]
fn n2a_foreign_provider_binding_is_host_refused_without_io() {
    foreign_provider_stop_case(concat!(
        module_path!(),
        "::n2a_foreign_provider_binding_is_host_refused_without_io"
    ));
}

#[test]
fn codex_observed_session_stop_rechecks_the_execution_and_hook_before_escape() {
    use crate::services::codex_tui::readiness::stop_hook_for_tests;
    use crate::services::discord::turn_stop::judged_stop::begin_user_stop;

    let fx = Fixture::new();
    let root = tempfile::tempdir().unwrap();
    let _binding_root = TestBindingRoot::enter(Some(root.path()));
    run(async {
        for mode in 0..4 {
            let shared = crate::services::discord::make_shared_data_for_tests();
            let provider = ProviderKind::Codex;
            let channel = ChannelId::new(discord_mock::CHANNEL_ID + 712 + mode);
            let session = format!("codex-observed-stop-{mode}");
            let path = root.path().join(format!("{session}.jsonl"));
            let start = json!({"type":"event_msg","timestamp":chrono::Utc::now(),"payload":{"type":"task_started","turn_id":"a"}});
            let meta = json!({"type":"session_meta","payload":{"id":"parent","cwd":root.path(),"source":"cli","originator":"codex-tui"}});
            std::fs::write(&path, format!("{meta}\n{start}\n")).unwrap();
            bind_owner_only(&shared, &provider, channel, &session, &path, 1);
            let marker = crate::services::session_host::session_temp_path(&session, "spawn_nonce");
            std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
            std::fs::write(&marker, "session-stop-test").unwrap();
            let _confirmed = TestConfirmation::new(channel.get());
            if mode == 1 {
                stop_hook_for_tests(&path, "session-stop-test", "a", chrono::Utc::now());
            } else if mode == 0 {
                stop_hook_for_tests(&path, "another-execution", "a", chrono::Utc::now());
            }
            let judged = begin_user_stop(&shared, &provider, channel, true, "!stop").await;
            if mode == 1 {
                assert!(matches!(judged, CommandStop::NoActiveTurn));
            } else {
                let CommandStop::Session(judged) = judged else {
                    panic!("expected observed stop for {mode}");
                };
                if mode == 2 {
                    stop_hook_for_tests(&path, "session-stop-test", "a", chrono::Utc::now());
                }
                if mode == 3 {
                    std::fs::write(&marker, "another-execution").unwrap();
                }
                assert_eq!(judged.interrupt("!stop").await.sent_keys, mode == 0);
            }
            let sends = fx
                .take_calls()
                .into_iter()
                .filter(|call| call.starts_with("send-keys "))
                .count();
            assert_eq!(sends, usize::from(mode == 0));
        }
    });
}
