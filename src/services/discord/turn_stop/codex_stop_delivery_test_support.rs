use super::codex_stop_delivery::{HerdrDelivery, admit_herdr_command, interrupt_herdr};
use super::codex_stop_delivery_hook_test_support::{
    AFTER_CODEX_PIN, AFTER_IDENTITY, AFTER_SEND, BEFORE_LATE_STOP,
};
use super::stop_host::tests::{Mark, mark};
use crate::db::dispatched_sessions::hosted_execution::{
    HOSTED_EXECUTION_SCHEMA, HostedExecution, HostedLocation, HostedOwner, HostedState, SourceRef,
};
use crate::services::discord::SharedData;
use crate::services::provider::cancel_token_claude_interrupt::{
    HERDR_CANCEL_OVERRIDE, HerdrSubmission, HostedTurnStart,
};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, KEY, NODE, PANE, SESSION};
use crate::services::tui_prompt_dedupe::{self as dedupe, binding_events as events};
use poise::serenity_prelude::{ChannelId, MessageId, UserId};
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub struct Switch;
impl Switch {
    pub fn on() -> Self {
        HERDR_CANCEL_OVERRIDE.set(Some(true));
        Self
    }
}
impl Drop for Switch {
    fn drop(&mut self) {
        HERDR_CANCEL_OVERRIDE.set(None);
        *AFTER_IDENTITY.lock().unwrap() = None;
        *AFTER_SEND.lock().unwrap() = None;
        *AFTER_CODEX_PIN.lock().unwrap() = None;
        *BEFORE_LATE_STOP.lock().unwrap() = None;
    }
}

pub struct Case {
    pub shared: Arc<SharedData>,
    pub token: Arc<CancelToken>,
    pub provider: ProviderKind,
    pub owner: HostedOwner,
    pub channel: ChannelId,
    pub path: PathBuf,
    pub rig: HerdrRig,
    pub record: HostedExecution,
}
impl Case {
    pub async fn new(
        make: fn(Option<sqlx::PgPool>) -> Arc<SharedData>,
        pool: &sqlx::PgPool,
        root: &Path,
        provider: ProviderKind,
        n: u64,
    ) -> Self {
        Self::with_transcript(make, pool, root, provider, n, true).await
    }

    pub async fn unwritten_claude(
        make: fn(Option<sqlx::PgPool>) -> Arc<SharedData>,
        pool: &sqlx::PgPool,
        root: &Path,
        n: u64,
    ) -> Self {
        Self::with_transcript(make, pool, root, ProviderKind::Claude, n, false).await
    }

    async fn with_transcript(
        make: fn(Option<sqlx::PgPool>) -> Arc<SharedData>,
        pool: &sqlx::PgPool,
        root: &Path,
        provider: ProviderKind,
        n: u64,
        seed: bool,
    ) -> Self {
        let mut shared = make(Some(pool.clone()));
        Arc::get_mut(&mut shared).expect("unshared case").provider = provider.clone();
        let channel = ChannelId::new(5_340_103_000 + n);
        let logical = format!("AgentDesk-{}-p10-stop-{n}", provider.as_str());
        let nonce = format!("{n:032x}");
        let owner = HostedOwner {
            provider: provider.as_str().into(),
            discord_token_hash: shared.token_hash.clone(),
            channel_id: channel.to_string(),
            logical_key: logical.clone(),
            owner_node: NODE.into(),
            runtime_root: if seed {
                root.display().to_string()
            } else {
                crate::services::session_host::current_tmux_owner_marker()
            },
        };
        let rig = HerdrRig::start();
        use dedupe::binding_context::{BindingContext, PreparedIncarnation};
        let context = PreparedIncarnation::create(BindingContext {
            schema: 1,
            provider: provider.as_str().into(),
            created_at: chrono::Utc::now(),
            execution_nonce: nonce.clone(),
            tmux_session: logical.clone(),
            channel_id: Some(channel.get()),
            owner_runtime_root: owner.runtime_root.clone(),
            host: Some("herdr".into()),
            expected_native_session_id: (!seed).then(|| "parent".into()),
            launch_mode: "fresh".into(),
            provider_root: (provider == ProviderKind::Claude).then(|| root.to_path_buf()),
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        })
        .unwrap()
        .path;
        rig.run_provider(&context, false);
        rig.show_panes(&[PANE]);
        let mut expected = rig.expected(&nonce);
        expected.binding_provider = provider.as_str().into();
        let record = HostedExecution {
            ownership: Default::default(),
            launch: None,
            schema: HOSTED_EXECUTION_SCHEMA,
            state: HostedState::Bound,
            execution_nonce: nonce.clone(),
            owner: owner.clone(),
            location: Some(HostedLocation {
                host: "herdr".into(),
                execution_node: NODE.into(),
                endpoint_config_key: KEY.into(),
                socket_addr: rig.socket().display().to_string(),
                named_session: SESSION.into(),
                pane_id: PANE.into(),
            }),
            expected: Some(expected),
            source_ref: SourceRef {
                runtime_root: owner.runtime_root.clone(),
                channel: channel.to_string(),
                provider: provider.as_str().into(),
                logical_key: logical.clone(),
                execution_nonce: nonce.clone(),
                initial_source: None,
                baseline_event_seq: None,
            },
        };
        sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, hosted_execution) VALUES ($1, $2, 'idle', 'discord_channel', $3, $4, $5)")
            .bind(format!("{}/{}/{NODE}:{logical}", provider.as_str(), shared.token_hash)).bind(provider.as_str()).bind(&shared.token_hash).bind(channel.to_string()).bind(json!(record)).execute(pool).await.unwrap();
        mark(&logical, Mark::Herdr);
        let path = if provider == ProviderKind::Claude {
            let project = root.join(&logical);
            std::fs::create_dir(&project).unwrap();
            std::fs::write(
                crate::services::session_host::session_temp_path(&logical, "spawn_nonce"),
                &nonce,
            )
            .unwrap();
            project.join("parent.jsonl")
        } else {
            root.join(format!("{logical}.jsonl"))
        };
        let content = if provider == ProviderKind::Claude {
            format!("{}\n", json!({"type":"mode","sessionId":"parent"}))
        } else {
            format!(
                "{}\n{}\n",
                json!({"type":"session_meta","payload":{"id":"parent","source":"cli"}}),
                json!({"timestamp":chrono::Utc::now(),"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-a"}})
            )
        };
        let file = seed.then(|| {
            std::fs::write(&path, content).unwrap();
            crate::services::tui_o::shadow::capture::file_identity(
                &std::fs::metadata(&path).unwrap(),
            )
        });
        let (dev, ino) = file.unwrap_or_default();
        let event = events::BindingEvent {
            seq: 1,
            channel_id: channel.get(),
            provider: provider.as_str().into(),
            tmux_session: logical.clone(),
            execution_nonce: Some(nonce),
            old: None,
            new: events::BindingTarget::Source(events::SourceId {
                session_id: "parent".into(),
                path: path.clone(),
                dev,
                ino,
            }),
            cause: events::BindingCause::Startup,
            parent_hint: None,
            evidence: events::BindingEvidence {
                hook_event: Some("SessionStart".into()),
                received_at: chrono::Utc::now(),
            },
            committed_at: chrono::Utc::now(),
        };
        let log = root.join(events::BINDING_EVENTS_DIR);
        std::fs::create_dir_all(&log).unwrap();
        if seed
            && let (ProviderKind::Claude, events::BindingTarget::Source(source)) =
                (&provider, &event.new)
        {
            let proposal = events::Proposal {
                channel_id: channel.get(),
                provider: "claude",
                tmux_session: &logical,
                session_id: Some("parent"),
                path: path.to_str().unwrap(),
                replaced: None,
                cause: events::CauseSource::Launch,
                hook: None,
            };
            assert!(matches!(
                events::record_verified(&proposal, source).unwrap(),
                events::Committed::Appended
            ));
            writeln!(
                std::fs::OpenOptions::new().append(true).open(&path).unwrap(),
                "{}",
                json!({"type":"user","uuid":"turn-a","sessionId":"parent","timestamp":chrono::Utc::now(),"message":{"role":"user","content":"go"}}),
            )
            .unwrap();
        } else if seed {
            std::fs::write(
                log.join(format!("{}.log", channel.get())),
                format!("{}\n", serde_json::to_string(&event).unwrap()),
            )
            .unwrap();
        }
        dedupe::register_tmux_runtime_binding(
            &logical,
            dedupe::TuiRuntimeBinding {
                runtime_kind: if provider == ProviderKind::Claude {
                    crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui
                } else {
                    crate::services::agent_protocol::RuntimeHandoffKind::CodexTui
                },
                output_path: path.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some("parent".into()),
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        let token = Arc::new(CancelToken::new());
        let observation = token.prepare_herdr_interrupt(provider.clone(), &owner);
        observation.submission.lock().unwrap().submission = HerdrSubmission::Submitted;
        if provider == ProviderKind::Codex {
            assert!(observation.record_turn_start(HostedTurnStart {
                execution_nonce: record.execution_nonce.clone(),
                source: path.clone(),
                file: Some((dev, ino)),
                offset: 0,
                prior_turn: None,
                submitted_at: None,
            }));
        }
        assert!(
            crate::services::discord::mailbox_try_start_turn(
                &shared,
                channel,
                token.clone(),
                UserId::new(7),
                MessageId::new(channel.get() + 1)
            )
            .await
        );
        let case = Self {
            shared,
            token,
            provider,
            owner,
            channel,
            path,
            rig,
            record,
        };
        case.screen(true);
        case
    }
    pub fn screen(&self, busy: bool) {
        let text = match (&self.provider, busy) {
            (ProviderKind::Claude, true) => "· Actioning… (4m 7s · esc to interrupt)",
            (ProviderKind::Codex, true) => "• Working (1s • esc to interrupt)",
            _ => "Ready for input (type message + Enter)",
        };
        self.rig.answer("pane.read", json!({"type":"pane_read","read":{"pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1","source":"recent_unwrapped","format":"text","text":text,"revision":3,"truncated":false}}));
    }
    pub fn show_approval_text(&self) {
        self.rig.answer("pane.read", json!({"type":"pane_read","read":{"pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1","source":"recent_unwrapped","format":"text","text":"Approval required\n› 1. Allow command\n  2. Deny\nenter select · esc back","revision":3,"truncated":false}}));
    }
    pub fn screen_reads(&self) -> usize {
        let requests = self.rig.requests();
        requests
            .iter()
            .filter(|request| request["method"] == "pane.read")
            .count()
    }
    pub fn next_codex_turn(&self) -> Box<dyn FnOnce() + Send> {
        let path = self.path.clone();
        Box::new(move || {
            let mut rollout = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            for (kind, turn) in [("task_complete", "turn-a"), ("task_started", "turn-b")] {
                let row = json!({"timestamp":chrono::Utc::now(),"type":"event_msg","payload":{"type":kind,"turn_id":turn}});
                writeln!(rollout, "{row}").unwrap();
            }
        })
    }
    pub fn append_claude_row(&self, row: serde_json::Value) {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.path)
            .unwrap();
        writeln!(file, "{row}").unwrap();
    }

    pub fn claude_tool_hook(
        &self,
        kind: crate::services::claude_tui::hook_server::HookEventKind,
        id: &str,
    ) {
        crate::services::claude_tui::activity::deliver_hook_for_tests(
            &self.owner.logical_key,
            kind,
            Some(id),
        );
    }
    pub async fn delivery(&self, reason: &str) -> HerdrDelivery {
        match admit_herdr_command(
            &self.token,
            Some(&self.token),
            &self.provider,
            self.channel.get(),
            &self.shared.token_hash,
            reason,
        ) {
            Ok(()) => {
                interrupt_herdr(
                    self.shared.pg_pool.as_ref().unwrap(),
                    &self.token,
                    &self.provider,
                )
                .await
            }
            Err(reason) => HerdrDelivery::NotSent(reason),
        }
    }
    pub fn escapes(&self) -> usize {
        let writes = self.rig.sends();
        for write in &writes {
            assert_eq!(write, &json!({"pane_id":PANE,"keys":["esc"]}));
        }
        writes.len()
    }
}
impl Drop for Case {
    fn drop(&mut self) {
        dedupe::clear_tmux_runtime_binding(&self.owner.logical_key);
    }
}

pub fn capture_stop_events() -> (Arc<Mutex<Vec<String>>>, tracing::subscriber::DefaultGuard) {
    use tracing_subscriber::layer::SubscriberExt;
    struct Events(Arc<Mutex<Vec<String>>>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Events {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            struct Fields(Vec<String>);
            impl tracing::field::Visit for Fields {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    self.0.push(format!("{}={value:?}", field.name()));
                }
            }
            if event.metadata().target().contains("judged_stop")
                || event.metadata().target().contains("codex_stop_delivery")
                || event.metadata().target().ends_with("commands::stop")
            {
                let mut fields = Fields(Vec::new());
                event.record(&mut fields);
                fields.0.sort();
                self.0.lock().unwrap().push(format!(
                    "{} {:?}",
                    event.metadata().target(),
                    fields.0
                ));
            }
        }
    }
    let events = Arc::new(Mutex::new(Vec::new()));
    crate::logging::test_capture::pin_callsite_interest();
    let guard = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(Events(events.clone())),
    );
    (events, guard)
}
