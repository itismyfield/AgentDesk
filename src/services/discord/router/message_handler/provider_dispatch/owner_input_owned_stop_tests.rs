//! Owner busy inputs reach stop through admission, intake, the pane's Enter and the text command.
use super::*;
use crate::services::discord::Data;
use poise::serenity_prelude::{Message, MessageId, UserId};
use std::io::Write;

fn isolated(name: &str) -> bool {
    creator_child(&format!(
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::owned_stop::{name}"
    ))
}

struct StopRig {
    intake: IntakeRig,
    session: String,
}

impl StopRig {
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
        Self { intake, session }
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
