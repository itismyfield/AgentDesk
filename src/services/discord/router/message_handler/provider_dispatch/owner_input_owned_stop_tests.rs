//! Owner busy inputs reach stop through admission, intake, the pane's Enter and the text command.
use super::*;
use crate::services::discord::Data;
use poise::serenity_prelude::{Message, MessageId, UserId};
use std::io::Write;
use std::sync::atomic::Ordering;

fn isolated(name: &str) -> bool {
    creator_child(&format!(
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::owned_stop::{name}"
    ))
}

struct StopRig {
    intake: IntakeRig,
    session: String,
    sid: String,
}

impl StopRig {
    async fn new(id: u64, marker: Option<&str>) -> Self {
        Self::build(id, marker, false, false).await
    }

    /// As `new`, with the source its launch pinned at SessionStart before the external turn.
    async fn pinned(id: u64) -> Self {
        Self::build(id, None, false, true).await
    }

    async fn build(id: u64, marker: Option<&str>, idle: bool, pinned: bool) -> Self {
        let running = std::fs::read_to_string(
            std::path::Path::new(crate::runtime_layout::REPO_ROOT)
                .join("tests/fixtures/tui_input/claude-2.1.293-tool-running.txt"),
        )
        .expect("read claude-2.1.293-tool-running.txt fixture")
        .lines()
        .filter(|line| !line.contains("Tomfoolering"))
        .collect::<Vec<_>>()
        .join("\n");
        let intake = if idle {
            IntakeRig::new(id, false).await
        } else {
            IntakeRig::busy_with_screen(id, running.clone()).await
        };
        let session = ProviderKind::Claude.build_tmux_session_name(&format!("a1-rollback-{id}"));
        let binding =
            crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(&session).unwrap();
        let sid = binding.session_id.unwrap();
        let opener = || {
            let row = json!({"type":"user","uuid":"external-opener","sessionId":sid,
                "timestamp":chrono::Utc::now(),
                "message":{"role":"user","content":"external parent"}});
            format!("{row}\n")
        };
        fs::create_dir_all(intake.transcript.parent().unwrap()).unwrap();
        if idle {
            fs::write(&intake.transcript, IDLE).unwrap();
        } else if pinned {
            // SessionStart pins the source before the external turn's prompt is written.
            let start = json!({"type":"mode","sessionId":sid});
            fs::write(&intake.transcript, format!("{start}\n")).unwrap();
            crate::services::claude_tui::activity::bind_source_for_tests(&session);
            let mut file = fs::OpenOptions::new()
                .append(true)
                .open(&intake.transcript)
                .unwrap();
            file.write_all(opener().as_bytes()).unwrap();
        } else {
            fs::write(&intake.transcript, opener()).unwrap();
        }
        if !idle {
            append(
                &intake.transcript,
                json!({"type":"assistant","uuid":"external-assistant","timestamp":chrono::Utc::now(),
                "message":{"id":"external-assistant","content":[
                {"type":"tool_use","id":"external-tool","name":"Bash","input":{"command":"sleep 60"}}]},"apiBlockIndex":0}),
            );
        }
        fs::write(
            intake.renderer.join("record-path"),
            intake.transcript.display().to_string(),
        )
        .unwrap();
        if !idle {
            fs::write(intake.renderer.join("queued-row"), "").unwrap();
        }
        fs::write(intake.renderer.join("native-sid"), &sid).unwrap();
        fs::write(intake.renderer.join("native-uuid"), "owned-busy-row").unwrap();
        if let Some(marker) = marker {
            fs::write(intake.renderer.join(marker), "").unwrap();
        }
        fs::write(intake.renderer.join("after"), running).unwrap();
        let shim = intake._tmux.root.path().join("tmux");
        let source = fs::read_to_string(&shim).unwrap();
        let calls = intake.renderer.join("tmux-calls");
        fs::write(
            &shim,
            source.replacen(
                "#!/bin/sh\n",
                &format!(
                    "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n",
                    calls.display()
                ),
                1,
            ),
        )
        .unwrap();
        intake.shared.settings.write().await.owner_user_id = Some(7);
        Self {
            intake,
            session,
            sid,
        }
    }

    async fn paste(&self) {
        let before = events(&self.intake.renderer).len();
        let recorded = self.intake.renderer.join("queue-recorded");
        if recorded.exists() {
            fs::remove_file(recorded).unwrap();
        }
        let (drive, mut settled) = self.intake.drive();
        crate::services::discord::queue_io::input_owner::drive::wake(drive);
        let result = tokio::time::timeout(Duration::from_secs(30), settled.recv())
            .await
            .unwrap_or_else(|_| panic!("{}", self.intake.trace.text()))
            .unwrap();
        assert_eq!(result, Ok(()), "{}", self.intake.trace.text());
        assert_eq!(&events(&self.intake.renderer)[before..], ["paste", "Enter"]);
        if self.intake.renderer.join("queue-mode").exists() {
            wait("the pane finishes its absorption records", || {
                self.intake.renderer.join("queue-recorded").exists()
            });
        }
        if self.intake.renderer.join("unabsorbed").exists() {
            wait("the pane records the enqueue", || {
                fs::read_to_string(&self.intake.transcript)
                    .unwrap()
                    .contains("\"operation\": \"enqueue\"")
            });
            let contents = fs::read_to_string(&self.intake.transcript).unwrap();
            let rows: Vec<Value> = contents
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            let queued = rows
                .iter()
                .find(|row| row["type"] == "queue-operation")
                .unwrap();
            assert_eq!(
                queued["content"],
                fs::read_to_string(self.intake.renderer.join("body")).unwrap()
            );
            assert!(
                !rows
                    .iter()
                    .any(|row| row["attachment"]["type"] == "queued_command")
            );
        } else {
            wait("the pane records the busy row", || {
                fs::read_to_string(&self.intake.transcript)
                    .unwrap()
                    .contains("owned-busy-row")
            });
        }
        assert!(!self.intake.mailbox.has_active_turn().await.unwrap());
        assert!(self.intake.state().await["head_injection"].is_null());
    }

    fn escapes(&self) -> usize {
        fs::read_to_string(self.intake.renderer.join("tmux-calls"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains("send-keys") && line.ends_with("Escape"))
            .count()
    }

    async fn command(&self) {
        command(&self.intake.shared, self.intake.channel).await;
    }
}

fn append(path: &Path, row: Value) {
    writeln!(
        fs::OpenOptions::new().append(true).open(path).unwrap(),
        "{row}"
    )
    .unwrap();
}

async fn command(shared: &Arc<SharedData>, channel: ChannelId) {
    let ctx = shared.http.cached_serenity_ctx.get().unwrap();
    let data = Data {
        shared: shared.clone(),
        token: "test-token".into(),
        provider: ProviderKind::Claude,
    };
    let mut message = Message::default();
    message.id = MessageId::new(channel.get() + 900);
    message.channel_id = channel;
    message.author.id = UserId::new(7);
    message.content = "!stop".into();
    assert!(
        Box::pin(discord::commands::handle_text_command(
            ctx, &message, &data, channel, "!stop"
        ))
        .await
        .unwrap()
    );
}

#[test]
fn owner_busy_absorbed_without_a_token_stops_the_external_turn() {
    if !isolated("owner_busy_absorbed_without_a_token_stops_the_external_turn") {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    // Test builds read and write the binding log only under a root set on the running thread.
    let events = crate::config::runtime_root().unwrap();
    let install =
        move || crate::services::tui_prompt_dedupe::binding_events::set_test_root(Some(&events));
    install();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(install)
        .build()
        .unwrap();
    runtime.block_on(async {
        let _mode = crate::services::tui_o::cutover::test_override::force_channels(&[]);
        let rig = StopRig::pinned(7_755_101).await;
        crate::services::claude_tui::activity::deliver_hook_for_tests(
            &rig.session,
            crate::services::claude_tui::hook_server::HookEventKind::PreToolUse,
            Some("external-tool"),
        );
        rig.paste().await;
        rig.command().await;
        assert_eq!(
            rig.escapes(),
            1,
            "absorbed owner input authorizes its open turn"
        );
        assert!(!rig.intake.mailbox.has_active_turn().await.unwrap());
    });
}

async fn replay_stop(value: Value) {
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .with_writer(std::io::stderr)
        .try_init()
        .unwrap();
    use crate::services::tui_prompt_dedupe::{self as dedupe, binding_events as p5};
    let root = crate::config::runtime_root().expect("the restart retains its runtime root");
    p5::set_test_root(Some(&root));
    let shared = discord::make_shared_data_for_tests();
    let channel = ChannelId::new(value["channel"].as_u64().unwrap());
    let label = value["label"].as_str().unwrap();
    let session = value["session"].as_str().unwrap();
    assert_eq!(
        ProviderKind::Claude.build_tmux_session_name(label),
        session,
        "restart derives the same session from its channel locator"
    );
    discord::host_defer_gate::tests::map_channel(&shared, channel, label).await;
    shared.settings.write().await.owner_user_id = Some(7);
    assert!(
        dedupe::runtime_binding_for_tmux_session(session).is_none(),
        "a restarted process has no runtime binding cache"
    );
    let sources = logged_sources(channel, session);
    let source = sources
        .last()
        .expect("restart retains a durable bound source");
    let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(
        &fs::metadata(&source.path).unwrap(),
    );
    assert_eq!((source.dev, source.ino), (dev, ino));
    let contents = fs::read_to_string(&source.path).unwrap();
    let rows: Vec<Value> = contents
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let queued = rows
        .iter()
        .find(|row| row["uuid"] == "owned-busy-row" || row["uuid"] == "owned-busy-row-absorbed")
        .expect("the prior process's actual Enter left its busy input row");
    if queued["type"] != "queue-operation" {
        let prompt = queued["attachment"]["prompt"].as_str().unwrap();
        use crate::services::tui_input::human_frame::history::{self, RowOwner};
        let RowOwner::Command(attempt) =
            history::row_owner("claude", session, &[prompt.to_owned()], "owned-busy-row")
        else {
            panic!("restart recovers the busy command from its kept ledger");
        };
        assert!(
            history::discord_owner_attempt(session, &source.session_id, &source.path, &attempt)
                .unwrap()
        );
    } else {
        assert_eq!(queued["operation"], "remove");
        assert_eq!(queued["reason"], "absorbed_mid_turn");
    }
    use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding};
    use crate::services::tui_o::writer::input_facts::{InputFacts, TurnState};
    let mut facts = InputFacts::open(SourceBinding {
        channel_id: channel.get(),
        provider: ShadowProvider::Claude,
        source: source.clone(),
    })
    .unwrap();
    let fact = loop {
        let fact = facts
            .poll(crate::services::tui_o::shadow::MAX_READ_BYTES)
            .unwrap();
        if fact.through == facts.source_len().unwrap() {
            break fact;
        }
    };
    assert!(
        matches!(fact.state, TurnState::Open { .. }),
        "the kept transcript still has an open turn"
    );
    eprintln!(
        "REPLAY_INITIAL_PROOF source=true owner=true open=true runtime_cache=false local_tmux={} runtime_kind={:?}",
        discord::host_liveness::local_tmux(session, None),
        crate::services::tmux_common::resolve_tmux_runtime_kind_marker(session)
    );
    let mock = discord_mock::DiscordMockState::new();
    mock.allow_channel(channel.get());
    mock.park_first_placeholder.store(false, Ordering::SeqCst);
    let (proxy, gateway, server) = discord_mock::start(mock.clone()).await;
    shared
        .http
        .cached_serenity_ctx
        .set(discord_mock::serenity_context(proxy, gateway).await)
        .unwrap();
    assert!(
        shared.mailbox_peek(channel).is_none(),
        "restart has no mailbox token"
    );
    command(&shared, channel).await;
    eprintln!("REPLAY_DISCORD_RESPONSES {:?}", mock.written_texts());
    if value["unconfirmed"] == true {
        assert!(
            mock.written_texts()
                .iter()
                .any(|text| text.contains("중단 미확인")),
            "the unchanged pane policy uses the existing unconfirmed response"
        );
    }
    assert!(
        dedupe::runtime_binding_for_tmux_session(session).is_none(),
        "stop reads the kept binding log without recreating a runtime projection"
    );
    server.abort();
    p5::set_test_root(None);
}

fn logged_sources(
    channel: ChannelId,
    session: &str,
) -> Vec<crate::services::tui_o::shadow::SourceId> {
    use crate::services::tui_o::shadow::ShadowProvider;
    use crate::services::tui_o::writer::binding::{BindingEvents, ChannelBindingLog};
    let events = ChannelBindingLog::new(channel.get(), ShadowProvider::Claude)
        .binding_events_since(channel.get(), 0)
        .unwrap();
    let events: Vec<_> = events
        .into_iter()
        .filter(|event| event.tmux_session == session)
        .collect();
    if events.is_empty() {
        return Vec::new();
    }
    crate::services::tui_o::writer::adoption::logged(&events)
        .unwrap()
        .0
        .into_iter()
        .cloned()
        .collect()
}

async fn restarted_variant(
    name: &str,
    spinner: bool,
    expected: usize,
    queue_mode: Option<&str>,
    screen: Option<&str>,
    submitted: bool,
) {
    if let Ok(value) = std::env::var("ADK_I7755_STOP_REPLAY") {
        replay_stop(serde_json::from_str(&value).unwrap()).await;
        return;
    }
    if !isolated(name) {
        return;
    }
    let root = crate::config::TestRuntimeRootGuard::new();
    let _mode = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    use crate::services::tui_prompt_dedupe::{self as dedupe, binding_events as p5};
    p5::set_test_root(Some(root.path()));
    let rig = StopRig::new(if spinner { 7_755_120 } else { 7_755_106 }, None).await;
    if spinner {
        fs::write(
            rig.intake.renderer.join("after"),
            std::fs::read_to_string(
                std::path::Path::new(crate::runtime_layout::REPO_ROOT)
                    .join("tests/fixtures/tui_input/claude-2.1.293-thinking.txt"),
            )
            .expect("read claude-2.1.293-thinking.txt fixture"),
        )
        .unwrap();
    }
    if submitted {
        let source = fs::read_to_string(&rig.intake.transcript).unwrap();
        fs::write(
            &rig.intake.transcript,
            format!("{}\n", source.lines().next().unwrap()),
        )
        .unwrap();
    }
    if let Some(queue_mode) = queue_mode {
        fs::write(rig.intake.renderer.join("queue-mode"), queue_mode).unwrap();
    }
    if let Some(screen) = screen {
        fs::write(rig.intake.renderer.join("after"), screen).unwrap();
    }
    rig.paste().await;
    if logged_sources(rig.intake.channel, &rig.session).is_empty() {
        let binding = dedupe::runtime_binding_for_tmux_session(&rig.session).unwrap();
        dedupe::register_tmux_channel(&rig.session, rig.intake.channel.get());
        dedupe::register_tmux_runtime_binding(&rig.session, binding);
    }
    let sources = logged_sources(rig.intake.channel, &rig.session);
    let source = sources
        .last()
        .expect("the live publication kept its bound source");
    let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(
        &fs::metadata(&rig.intake.transcript).unwrap(),
    );
    assert_eq!(source.path, rig.intake.transcript);
    assert_eq!(source.session_id, rig.sid);
    assert_eq!((source.dev, source.ino), (dev, ino));
    let data = json!({"channel":rig.intake.channel.get(),"label":format!("a1-rollback-{}",rig.intake.channel.get()),
        "session":rig.session,"unconfirmed":expected == 0});
    let id = format!(
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::owned_stop::{name}"
    );
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &id, "--nocapture", "--test-threads=1"])
        .env("ADK_I7755_STOP_REPLAY", data.to_string())
        .output()
        .unwrap();
    eprintln!(
        "REPLAY_CHILD_STDOUT\n{}\nREPLAY_CHILD_STDERR\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "restart child: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    assert_eq!(
        rig.escapes(),
        expected,
        "a restarted process preserves its spinner={spinner} stop policy"
    );
    p5::set_test_root(None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_but_submitted_durable_source_under_live_turn_chrome_stays_unconfirmed() {
    restarted_variant(
        "an_open_but_submitted_durable_source_under_live_turn_chrome_stays_unconfirmed",
        true,
        0,
        None,
        None,
        true,
    )
    .await;
}
