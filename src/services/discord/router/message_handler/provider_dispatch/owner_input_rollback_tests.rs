//! An owned front reaches real intake; a pre-submit busy refusal is not a completed native turn.
use super::*;
use crate::services::discord::queue_io::input_owner::admission::Admission;
use crate::services::discord::router::message_handler::provider_dispatch::submission_tests::{
    creator_child, d1_execution_proof, d1_fixture_config,
};
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use crate::services::discord::{self as discord, SharedData, turn_completion_events};
use poise::serenity_prelude::ChannelId;
#[path = "owner_input_owned_stop_tests.rs"]
mod owned_stop;
#[derive(Clone, Default)]
pub(in super::super::super) struct Trace(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Trace {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Trace {
    type Writer = Self;
    fn make_writer(&'a self) -> Self {
        self.clone()
    }
}

impl Trace {
    pub(in super::super::super) fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap_or_else(|p| p.into_inner())).into_owned()
    }
}

pub(in super::super::super) struct IntakeRig {
    pub(in super::super::super) shared: Arc<SharedData>,
    pub(in super::super::super) mailbox: ChannelMailboxHandle,
    pub(in super::super::super) channel: ChannelId,
    mock: discord_mock::DiscordMockState,
    server: tokio::task::JoinHandle<()>,
    _env: Vec<crate::config::TestEnvVarGuard>,
    _hook: crate::services::claude_tui::hook_server::HookEndpointGuard,
    _tmux: Fixture,
    _api: discord::admin_host_guard::tests::Recorder,
    pub(in super::super::super) trace: Trace,
    pub(in super::super::super) renderer: std::path::PathBuf,
    pub(in super::super::super) transcript: std::path::PathBuf,
}

impl Drop for IntakeRig {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl IntakeRig {
    async fn new(id: u64, busy: bool) -> Self {
        Self::with_bot(id, busy, ProviderKind::Claude).await
    }

    async fn with_bot(id: u64, busy: bool, bot: ProviderKind) -> Self {
        Self::build(id, busy, bot, None, None, None, None).await
    }

    async fn busy_with_screen(id: u64, screen: String) -> Self {
        Self::build(
            id,
            true,
            ProviderKind::Claude,
            None,
            None,
            None,
            Some(screen),
        )
        .await
    }

    /// A `turn/start` naming `origin` on a stored channel whose pane's transcript its observer finds.
    async fn turn_start_stored(id: u64, pool: sqlx::PgPool, origin: &str) -> Self {
        Self::build(
            id,
            true,
            ProviderKind::Claude,
            Some(pool),
            Some(false),
            Some(origin),
            None,
        )
        .await
    }

    pub(in super::super::super) async fn build(
        id: u64,
        busy: bool,
        bot: ProviderKind,
        pool: Option<sqlx::PgPool>,
        start: Option<bool>,
        origin: Option<&str>,
        screen: Option<String>,
    ) -> Self {
        let rig = Self::prepare(
            id,
            busy,
            bot.clone(),
            pool,
            (start.is_some(), origin.is_none()),
            screen,
        )
        .await;
        let mailbox = &rig.mailbox;
        let mut original: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
            "message_id":1_479_671_302_387_076_000u64+id,"channel_id":id,
            "queued_generation":1,"text":PROMPT}))
        .unwrap();
        if bot == ProviderKind::Codex {
            original.source_message_ids.push(original.message_id);
            original.source_message_queued_generations.push(serde_json::from_value(json!({
                "message_id": original.message_id, "queued_generation": original.queued_generation,
                "route": {"target": rig.channel, "parent": null, "role": rig.channel}
            })).unwrap());
        }
        let admitted = match start {
            None => admit(mailbox, &original, AdmissionTicket::new()).await,
            Some(fresh) => {
                use crate::services::discord::queue_io::input_owner::{admission, routine, start};
                let generation =
                    crate::services::discord::runtime_store::generation_path().unwrap();
                fs::create_dir_all(generation.parent().unwrap()).unwrap();
                fs::write(generation, "5").unwrap();
                let turn = format!("discord:{id}:9100095826424066539");
                let (original, ticket) = routine::synthetic_original(&turn, id, PROMPT, 1).unwrap();
                let provenance = start::HeadlessProvenance {
                    owner: (7, "imessage"),
                    source: Some("http"),
                    metadata: origin.map(|o| match fresh {
                        true => json!({"human_input": {"origin_id": o},
                            "routine_id": "routine-7772", "execution_strategy": "fresh"}),
                        false => json!({"human_input": {"origin_id": o}}),
                    }),
                    channel_hint: None,
                    label: None,
                    dm: None,
                };
                let context = if bot == ProviderKind::Codex && fresh {
                    native_read::codex::routine_context(origin)
                } else {
                    provenance.json(&turn)
                };
                admission::admit_with_context(mailbox, &original, ticket, context).await
            }
        };
        assert!(matches!(admitted, Admission::Accepted(_)), "{admitted:?}");
        rig
    }

    async fn prepare(
        id: u64,
        busy: bool,
        bot: ProviderKind,
        pool: Option<sqlx::PgPool>,
        (start, no_origin): (bool, bool),
        screen: Option<String>,
    ) -> Self {
        let codex = bot == ProviderKind::Codex && start;
        let trace = Trace::default();
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(trace.clone())
            .try_init()
            .unwrap();
        let f = Fixture::after_shared_test_env_lock();
        crate::services::discord::health::test_support::install_runtime_ports_for_tests();
        let (mut env, mut config) = d1_fixture_config(&f, &[id]);
        if bot == ProviderKind::Codex {
            let path = f.root.path().join("cg-d1-fixture.yaml");
            let mut yaml: serde_yaml::Value =
                serde_yaml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            yaml["providers"]["codex"] = serde_yaml::from_str("{runtime: tui}").unwrap();
            yaml["discord"] =
                serde_yaml::from_str("bots: {codex: {token: test-token, provider: codex}}")
                    .unwrap();
            yaml["agents"][0]["channels"]["claude"]["provider"] = "claude".into();
            if codex {
                let channel = format!("{{codex: {{id: '{id}', runtime: tui, provider: codex}}}}");
                yaml["agents"][0]["channels"] = serde_yaml::from_str(&channel).unwrap();
            }
            fs::write(path, serde_yaml::to_string(&yaml).unwrap()).unwrap();
            config = serde_yaml::from_value(yaml).unwrap();
        }
        env.push(
            crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_CODEX_PATH",
                &f.root.path().join("claude-fixture"),
            ),
        );
        env.push(
            crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
                "ADK_INTAKE_ROUTING_MODE",
                std::ffi::OsStr::new("disabled"),
            ),
        );
        crate::config::session_hosts::install(&config).unwrap();
        crate::services::tui_o::channel_policy::install(&config).unwrap();
        if codex {
            crate::services::provider_hosting::install_provider_hosting_config(&config);
        }
        let hook = crate::services::claude_tui::hook_server::publish_hook_endpoint(
            "http://127.0.0.1:9".into(),
        );
        let api = discord::admin_host_guard::tests::Recorder::start().await;
        discord::internal_api::init(api.port, None);
        let mut shared = discord::make_shared_data_for_tests_with_storage(pool);
        Arc::get_mut(&mut shared).unwrap().api_port = api.port;
        Arc::get_mut(&mut shared).unwrap().provider = bot.clone();
        shared.settings.write().await.provider = bot.clone();
        assert_eq!(discord::resolve_discord_bot_provider("test-token"), bot);
        let mock = discord_mock::DiscordMockState::new();
        mock.park_first_placeholder
            .store(false, std::sync::atomic::Ordering::SeqCst);
        mock.allow_channel(id);
        mock.name_channel(id, &format!("a1-rollback-{id}"));
        let (proxy, gateway, server) = discord_mock::start(mock.clone()).await;
        let ctx = discord_mock::serenity_context(proxy, gateway).await;
        shared.http.cached_serenity_ctx.set(ctx).unwrap();
        shared
            .http
            .cached_bot_token
            .set("test-token".into())
            .unwrap();
        let channel = ChannelId::new(id);
        let label = format!("a1-rollback-{id}");
        let pane = if codex {
            bot.clone()
        } else {
            ProviderKind::Claude
        };
        let name = pane.build_tmux_session_name(&label);
        let workspace = f.root.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let (renderer, sid) = match codex {
            true => (
                super::super::codex_tests::codex_renderer_in(&f, &name, !busy, Some(&workspace)),
                native_read::codex::execution_proof(&name, id),
            ),
            false => {
                let screen = screen.unwrap_or_else(|| view("", false));
                let renderer = renderer_with(&f, &name, "normal", screen, "", PROMPT);
                let proof = d1_execution_proof(&name, id);
                (renderer, proof.context.expected_native_session_id.unwrap())
            }
        };
        let sid = sid.as_str();
        let home = f.root.path().join("codex-home");
        if codex {
            let guard = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
            env.push(guard("CODEX_HOME", &home));
        }
        let transcript = match start && no_origin {
            // The rollout the pane's Codex session writes, named by its id.
            _ if codex => home
                .join("sessions/2026/11/06")
                .join(format!("rollout-2026-11-06T00-00-00-{sid}.jsonl")),
            // Known only through the pane's binding, as when no idle observer can be built.
            true => f
                .root
                .path()
                .join("bound-only")
                .join(format!("{sid}.jsonl")),
            false => crate::services::claude_tui::transcript_tail::claude_transcript_path(
                &workspace,
                sid,
                Some(f.root.path()),
            )
            .unwrap(),
        };
        if codex {
            fs::create_dir_all(transcript.parent().unwrap()).unwrap();
            fs::write(&transcript, native_read::codex::meta(sid, &workspace)).unwrap();
        } else if busy {
            fs::create_dir_all(transcript.parent().unwrap()).unwrap();
            fs::write(&transcript, BUSY).unwrap();
        }
        let kind = match codex {
            true => crate::services::agent_protocol::RuntimeHandoffKind::CodexTui,
            false => crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        };
        crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
            &name,
            crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
                runtime_kind: kind,
                output_path: transcript.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(sid.into()),
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        if !codex {
            crate::services::claude_tui::readiness::test_support::pre_source(&name, &transcript);
        }
        discord::host_defer_gate::tests::map_channel(&shared, channel, &label).await;
        {
            let mut core = shared.core.lock().await;
            let session = core.sessions.get_mut(&channel).unwrap();
            session.current_path = Some(workspace.display().to_string());
            session.session_id = Some(sid.into());
        }
        let mailbox = shared.mailbox(channel);
        let persistence = discord::queue_persistence_context(&shared, &bot, channel);
        mailbox
            .v2_ensure_channel(&persistence, channel)
            .await
            .unwrap();
        Self {
            shared,
            mailbox,
            channel,
            mock,
            server,
            _env: env,
            _hook: hook,
            _tmux: f,
            _api: api,
            trace,
            renderer,
            transcript,
        }
    }

    pub(in super::super::super) fn drive(
        &self,
    ) -> (
        Arc<crate::services::discord::queue_io::input_owner::drive::Drive>,
        tokio::sync::mpsc::UnboundedReceiver<Result<(), String>>,
    ) {
        let mut drive = super::super::drive(&self.shared, self.channel);
        let actual = drive.handoff.clone();
        let result = Arc::new(std::sync::Mutex::new(None));
        let reported = result.clone();
        Arc::get_mut(&mut drive).unwrap().handoff = Arc::new(move |front| {
            let actual = actual.clone();
            let reported = reported.clone();
            Box::pin(async move {
                let result = actual(front).await;
                *reported.lock().unwrap_or_else(|p| p.into_inner()) = Some(result.clone());
                result
            })
        });
        let (settled, receiver) = tokio::sync::mpsc::unbounded_channel();
        Arc::get_mut(&mut drive).unwrap().settled = Some(Arc::new(move || {
            let settled = settled.clone();
            let result = result.lock().unwrap_or_else(|p| p.into_inner()).take();
            Box::pin(async move {
                let _ = result.map(|result| settled.send(result));
            })
        }));
        (drive, receiver)
    }

    pub(in super::super::super) async fn state(&self) -> Value {
        self.mailbox
            .v2_request(|slot| slot.as_ref().unwrap().json())
            .await
            .unwrap()
    }
}

/// Real drive and intake: a pane busy with a turn AgentDesk did not start takes the owned front
/// once, settled delivered, with no completion, requeue or provider failure from the intake turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owned_front_on_a_busy_pane_is_pasted_once_without_completion() {
    if !creator_child(concat!(
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::",
        "owned_front_on_a_busy_pane_is_pasted_once_without_completion"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = IntakeRig::new(7_676_101, true).await;
    let _gate = crate::services::discord::router::busy_inject_support::open_gate(rig.channel.get());
    let mut completions = turn_completion_events::subscribe_turn_completion_events(&rig.shared);
    let (drive, mut settled) = rig.drive();
    crate::services::discord::queue_io::input_owner::drive::wake(drive.clone());
    let result = crate::test_support::wait::await_within(
        settled.recv(),
        crate::test_support::wait::WAIT_CAP,
    )
    .await
    .unwrap();
    assert_eq!(result, Ok(()), "{}", rig.trace.text());
    assert!(
        rig.trace
            .text()
            .contains("prior turn genuinely busy per JSONL"),
        "{}",
        rig.trace.text()
    );
    assert_eq!(events(&rig.renderer), ["paste", "Enter"]);
    let pasted = fs::read_to_string(rig.renderer.join("body")).unwrap();
    assert!(pasted.ends_with(PROMPT), "{pasted:?}");
    let state = rig.state().await;
    assert_eq!(state["items"], json!([]), "{state}");
    assert!(state["head_injection"].is_null(), "{state}");
    assert_eq!(state["retained_inputs"], json!([]), "{state}");
    assert!(!rig.mailbox.has_active_turn().await.unwrap());
    assert!(
        completions.try_recv().is_err(),
        "the released intake turn is not a native completion"
    );
    assert!(rig.shared.restart.deferred_hook_channels.is_empty());
    assert!(rig.mailbox.snapshot().await.intervention_queue.is_empty());
    assert!(
        !rig.mock
            .written_texts()
            .iter()
            .any(|s| s.contains("provider가 응답을 완료하지 못했어요"))
    );
    let ops: Vec<_> = rig
        .shared
        .turn_view_reconciler
        .ops()
        .into_iter()
        .filter(|op| op.target.channel_id == rig.channel)
        .map(|op| (op.emoji, op.add))
        .collect();
    assert_eq!(
        ops,
        [('➕', true)],
        "a busy input decides its display only after injection"
    );
    drop(drive);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_injection_matrix_pg() {
    const CASE: &str = "ADK_TEST_OWNER_INJECTION_CASE";
    const TEST: &str = concat!(
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::",
        "rollback::owner_injection_matrix_pg"
    );
    let Some(case) = std::env::var_os(CASE) else {
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let mut failures = Vec::new();
        let cases = [
            "discord", "imessage", "http", "routine", "decision", "handoff",
        ]
        .into_iter()
        .flat_map(|source| ["idle", "busy"].map(|phase| format!("{source}:{phase}")))
        .chain(["decision:unread".into(), "routine:fresh".into()]);
        for case in cases {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env(CASE, &case)
                .output()
                .unwrap();
            if !output.status.success() {
                failures.push(format!(
                    "{case}\n{}\n{}",
                    String::from_utf8_lossy(&output.stderr),
                    String::from_utf8_lossy(&output.stdout)
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        return;
    };
    let case = case.to_str().unwrap();
    let (source, phase) = case.split_once(':').unwrap();
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _generation =
        discord::runtime_store::allocate_and_publish_process_generation_for_tests(true);
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let rig = IntakeRig::prepare(
        7_676_431,
        matches!(phase, "busy" | "fresh"),
        ProviderKind::Claude,
        Some(pool.clone()),
        (false, false),
        None,
    )
    .await;
    let channel = rig.channel.get();
    let _gate = crate::services::discord::router::busy_inject_support::open_gate(channel);
    let key = discord::adk_session::build_adk_session_key(
        &rig.shared,
        rig.channel,
        &ProviderKind::Claude,
        None,
    )
    .await
    .unwrap();
    discord::inflight::seed_session_row_keyed(&pool, &key, channel, None).await;
    let initial = if matches!(phase, "busy" | "fresh") {
        BUSY
    } else {
        IDLE
    };
    fs::create_dir_all(rig.transcript.parent().unwrap()).unwrap();
    fs::write(&rig.transcript, initial).unwrap();
    fs::write(
        rig.renderer.join("record-path"),
        rig.transcript.as_os_str().as_encoded_bytes(),
    )
    .unwrap();
    let fresh_label = (phase == "fresh").then_some("matrix-fresh");
    let fresh_renderer = fresh_label.map(|label| new_launch_renderer(&rig, label));

    use discord::queue_io::input_owner::{admission, start};
    let turn = format!("discord:{channel}:1479671302387076431");
    let admitted = if source == "discord" {
        let original = serde_json::from_value(json!({"author_id":7,
            "message_id":1479671302387076431_u64,"channel_id":channel,
            "queued_generation":1,"text":PROMPT}))
        .unwrap();
        admit(&rig.mailbox, &original, AdmissionTicket::new()).await
    } else {
        let metadata = match source {
            "imessage" => Some(json!({"human_input":{"origin_id":"owner-input-imessage"}})),
            "routine" => Some(json!({"routine_id":"matrix",
                "execution_strategy":if fresh_label.is_some() { "fresh" } else { "persistent" }})),
            "decision" => {
                use crate::db::decisions::{EventKind, test_support::insert_event};
                let event = insert_event(
                    &pool,
                    (EventKind::Selection, channel, 7),
                    PROMPT,
                    "normal_wait",
                )
                .await;
                Some(json!({"human_input":{"origin_id":format!("decision:{event}")}}))
            }
            _ => None,
        };
        let mut context = start::HeadlessProvenance {
            owner: (7, source),
            source: Some(source),
            metadata,
            channel_hint: None,
            label: fresh_label,
            dm: Some(false),
        }
        .json(&turn);
        if source == "routine" {
            context["origin"] = "routine".into();
        }
        let (original, ticket) =
            start::original(&rig.mailbox, (&turn, channel, PROMPT), &mut context)
                .await
                .unwrap();
        admission::admit_with_context(&rig.mailbox, &original, ticket, context).await
    };
    assert!(
        matches!(admitted, Admission::Accepted(_)),
        "{case}: {admitted:?}"
    );
    if phase == "unread" {
        let path = discord::inflight::inflight_state_path(
            &discord::inflight::inflight_runtime_root().unwrap(),
            &ProviderKind::Claude,
            channel,
        );
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "{").unwrap();
        let next: Handoff = Arc::new(|_| {
            Box::pin(async { Err(effect::unsent("session_selection_witness".into())) })
        });
        let mut drive = super::super::owner_drive(
            (rig.mailbox.clone(), Some(pool.clone())),
            (ProviderKind::Claude, channel),
            next,
            None,
        );
        let (reported, mut result) = tokio::sync::mpsc::unbounded_channel();
        let handoff = drive.handoff.clone();
        Arc::get_mut(&mut drive).unwrap().handoff = Arc::new(move |front| {
            let (handoff, reported) = (handoff.clone(), reported.clone());
            Box::pin(async move {
                let result = handoff(front).await;
                let _ = reported.send(result.clone());
                result
            })
        });
        discord::queue_io::input_owner::drive::wake(drive);
        assert_eq!(
            next_settle(&mut result, &rig.trace).await,
            Err(effect::unsent("session_selection_witness".into())),
            "an unread row reaches the same target entry as other inputs"
        );
        drop(rig);
        pool.close().await;
        db.drop().await;
        return;
    }
    let (drive, mut settled) = rig.drive();
    discord::queue_io::input_owner::drive::wake(drive);
    let written = fresh_renderer.as_ref().unwrap_or(&rig.renderer);
    if fresh_renderer.is_some() {
        use crate::services::claude_tui::{hook_server::HookEventKind, readiness};
        use crate::services::tui_prompt_dedupe::binding_context::{
            SpawnNonceMarker, execution_context, observe_spawn_nonce_marker,
        };
        use crate::test_support::wait::poll_within;
        let name = written.file_name().unwrap().to_str().unwrap();
        let (context, native, transcript) = poll_within(
            || async {
                let SpawnNonceMarker::Known(nonce) = observe_spawn_nonce_marker(name) else {
                    return Err("new pane has no spawn marker".to_string());
                };
                let context = execution_context("claude", &nonce)?;
                let native = fs::read_to_string(written.join("native-sid"))
                    .map_err(|error| error.to_string())?;
                let path = fs::read_to_string(written.join("record-path"))
                    .map_err(|error| error.to_string())?;
                Ok((context, native, path))
            },
            Duration::from_secs(15),
            "the fresh provider starts",
        )
        .await
        .unwrap();
        readiness::note_hook(
            "claude",
            &HookEventKind::SessionStart,
            &native,
            &json!({"source":"startup","session_id":native,"transcript_path":transcript}),
            Some(&context),
            Some(chrono::Utc::now()),
            false,
        );
        poll_within(
            || async {
                let observed = events(written);
                if observed.iter().any(|event| event == "Enter") {
                    Ok(())
                } else {
                    Err(format!(
                        "events={observed:?}, ready={}",
                        written.join("ready").exists()
                    ))
                }
            },
            Duration::from_secs(15),
            "the fresh pane receives the first input",
        )
        .await
        .unwrap_or_else(|error| panic!("{error}: {}", rig.trace.text()));
    } else {
        assert_eq!(
            next_settle(&mut settled, &rig.trace).await,
            Ok(()),
            "{case}: {}",
            rig.trace.text()
        );
        let state = rig.state().await;
        assert_eq!(state["items"], json!([]), "{case}: {state}");
        assert_eq!(state["retained_inputs"], json!([]), "{case}: {state}");
    }
    assert_eq!(events(written), ["paste", "Enter"], "{case}");
    let pasted = fs::read_to_string(written.join("body")).unwrap();
    assert!(pasted.contains(PROMPT), "{case}: {pasted}");
    if fresh_renderer.is_some() {
        assert!(
            events(&rig.renderer).is_empty(),
            "{case}: the old pane received input"
        );
        let old = rig.renderer.file_name().unwrap().to_str().unwrap();
        rig._tmux.tmux(&["has-session", "-t", &format!("={old}")]);
    }
    drop(rig);
    pool.close().await;
    db.drop().await;
}

fn new_launch_renderer(rig: &IntakeRig, label: &str) -> std::path::PathBuf {
    crate::services::claude_tui::readiness::initialize();
    let root = rig._tmux.root.path();
    let name = ProviderKind::Claude.build_tmux_session_name(label);
    let target = root.join(name);
    fs::create_dir(&target).unwrap();
    for file in ["before", "after", "empty", "stashed", "own", "mode"] {
        fs::copy(rig.renderer.join(file), target.join(file)).unwrap();
    }
    fs::write(target.join("native-uuid"), uuid::Uuid::new_v4().to_string()).unwrap();
    let launch = format!(
        "#!/bin/sh\n\
         while [ \"$#\" -gt 1 ] && [ \"$1\" != --session-id ]; do shift; done\n\
         [ \"$1\" = --session-id ] || exit 1\n\
         printf '%s' \"$2\" > '{target}/native-sid'\n\
         printf '%s/%s.jsonl' '{project}' \"$2\" > '{target}/record-path'\n\
         exec python3 '{script}' '{target}'\n",
        target = target.display(),
        project = rig.transcript.parent().unwrap().display(),
        script = root.join("idle-renderer.py").display(),
    );
    fs::write(root.join("claude-fixture"), launch).unwrap();
    target
}

/// The turn receipts that name `origin`, by outcome.
async fn origin_receipts(pool: &sqlx::PgPool, origin: &str) -> Vec<String> {
    let sql = "SELECT terminal_outcome FROM turns
               WHERE consumed_origin_ids @> ARRAY[$1]::TEXT[] AND terminal_outcome IS NOT NULL";
    let rows = sqlx::query_scalar::<_, String>(sql)
        .bind(origin)
        .fetch_all(pool);
    rows.await.unwrap()
}

async fn next_settle(
    settled: &mut tokio::sync::mpsc::UnboundedReceiver<Result<(), String>>,
    trace: &Trace,
) -> Result<(), String> {
    let recv = tokio::time::timeout(Duration::from_secs(30), settled.recv());
    recv.await
        .unwrap_or_else(|_| panic!("{}", trace.text()))
        .unwrap()
}

/// A start waiting across a restart stays queued: boot recovery hands it again, the earlier process's
/// carried row keeps it unpasted, and that row's close (archive and one kick) runs it once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_waiting_across_a_restart_runs_once_after_the_carried_row_closes_pg() {
    if !creator_child(concat!(
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::",
        "a_start_waiting_across_a_restart_runs_once_after_the_carried_row_closes_pg"
    )) {
        return;
    }
    use crate::services::discord::inflight;
    const ORIGIN: &str = "G-restart-carried";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let rig = IntakeRig::turn_start_stored(7_340_803, pool.clone(), ORIGIN).await;
    let (shared, channel) = (rig.shared.clone(), rig.channel);
    let key =
        discord::adk_session::build_adk_session_key(&shared, channel, &ProviderKind::Claude, None);
    let key = key.await.expect("channel session key");
    discord::inflight::seed_session_row_keyed(&pool, &key, channel.get(), None).await;
    // The carried turn has ended in the transcript; its row from the earlier process still stands.
    let native = rig.renderer.join("transcript");
    fs::write(&native, IDLE).unwrap();
    fs::remove_file(&rig.transcript).unwrap();
    fs::hard_link(&native, &rig.transcript).unwrap();
    let name =
        ProviderKind::Claude.build_tmux_session_name(&format!("a1-rollback-{}", channel.get()));
    let mut row = inflight::InflightTurnState::new(
        ProviderKind::Claude,
        channel.get(),
        None,
        7,
        9_100_095_826_424_000_803,
        9_100_095_826_424_000_804,
        "carried".into(),
        None,
        Some(name.clone()),
        Some(rig.transcript.display().to_string()),
        None,
        0,
    );
    row.born_generation = shared.restart.current_generation.saturating_sub(1);
    row.restart_mode = Some(crate::domain::lifecycle::InflightRestartMode::DrainRestart);
    row.restart_generation = Some(shared.restart.current_generation);
    inflight::save_inflight_state(&row).unwrap();

    // The restarted process recovers the owner's queue and wakes its drive.
    native_read::recover_and_wait_for_held_front(&rig).await;
    let waiting = (
        events(&rig.renderer),
        origin_receipts(&pool, ORIGIN).await,
        rig.state().await["items"].as_array().unwrap().len(),
    );
    assert_eq!(waiting, (vec![], vec![], 1), "{}", rig.trace.text());

    // The close archives the row and kicks the queue once, as carried_turn_close does.
    let outbox = pool.clone();
    let worker = tokio::spawn(async move {
        loop {
            let sent = "UPDATE message_outbox SET status = 'sent' WHERE status = 'pending'";
            let _ = sqlx::query(sent).execute(&outbox).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    let (completed, bridge) = tokio::sync::oneshot::channel();
    *discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE
        .lock()
        .unwrap() = Some((channel, completed));
    let file = inflight::inflight_state_path(
        &inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Claude,
        channel.get(),
    );
    let archive = file.parent().unwrap().join("archive");
    fs::create_dir_all(&archive).unwrap();
    fs::rename(
        &file,
        archive.join(format!("{}.json.carried", channel.get())),
    )
    .unwrap();
    discord::schedule_deferred_idle_queue_kickoff_immediate(
        shared.clone(),
        ProviderKind::Claude,
        channel,
        "carried_turn_closed",
    );
    wait("the start's own user row", || {
        fs::read_to_string(&rig.transcript)
            .unwrap()
            .lines()
            .any(|line| {
                serde_json::from_str::<Value>(line).is_ok_and(|row| {
                    row["type"] == "user"
                        && row["message"]["content"]
                            .as_str()
                            .is_some_and(|s| s.contains(PROMPT))
                })
            })
    });
    let mut native = fs::OpenOptions::new()
        .append(true)
        .open(&rig.transcript)
        .unwrap();
    let answer = json!({"type":"assistant","uuid":"restart-answer","apiBlockIndex":0,"message":
        {"id":"restart-answer","role":"assistant","content":[{"type":"text","text":"after restart"}],
        "stop_reason":"end_turn"}});
    std::io::Write::write_all(&mut native, format!("{answer}\n").as_bytes()).unwrap();
    let end = json!({"type":"system","subtype":"turn_duration"});
    std::io::Write::write_all(&mut native, format!("{end}\n").as_bytes()).unwrap();
    tokio::time::timeout(Duration::from_secs(90), bridge)
        .await
        .unwrap_or_else(|_| panic!("{}", rig.trace.text()))
        .unwrap();
    tokio::time::sleep(Duration::from_secs(6)).await;
    worker.abort();
    let enters = events(&rig.renderer)
        .iter()
        .filter(|e| *e == "Enter")
        .count();
    let ran = (
        enters,
        origin_receipts(&pool, ORIGIN).await,
        rig.state().await["items"].as_array().unwrap().len(),
    );
    assert_eq!(
        ran,
        (1, vec!["completed".to_string()], 0),
        "{}",
        rig.trace.text()
    );
    drop(rig);
    pool.close().await;
    db.drop().await;
}

#[path = "owner_input_native_read_tests.rs"]
mod native_read;
#[path = "owner_input_single_marker_tests.rs"]
mod single_marker;
