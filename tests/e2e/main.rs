//! E2E smoke test suite for AgentDesk HTTP API.
//!
//! Spawns a real AgentDesk server on a random port, runs the full API lifecycle,
//! and verifies responses. No Discord integration required.

mod smoke_test;

#[path = "../../src/config/runtime_root_guard/test_process.rs"]
mod test_runtime_process;

#[cfg(target_os = "linux")]
#[path = "../../src/services/discord/tui_prompt_relay/relay_e2e/discord_mock.rs"]
#[allow(dead_code)]
mod discord_mock;

#[cfg(target_os = "linux")]
mod mock_support {
    pub(crate) const BOT_ID: u64 = 940_487_400_000_003;

    pub(crate) fn discord_user_json(id: u64, name: &str, bot: bool) -> serde_json::Value {
        serde_json::json!({"id":id.to_string(),"username":name,"bot":bot,"discriminator":"0",
            "avatar":null,"flags":0,"public_flags":0,"system":false,"mfa_enabled":false})
    }
}

#[cfg(target_os = "linux")]
mod pending_admission_e2e {
    pub(super) enum EffectProbe {}
    impl EffectProbe {
        pub(super) async fn observe(&self, _: &axum::http::Method, _: &str) {
            match *self {}
        }
    }
}

#[cfg(target_os = "linux")]
mod scenario {
    use crate::discord_mock::{self, CHANNEL_ID, DiscordMockState, GUILD_ID, USER_ID};
    use crate::smoke_test::{SmokeDatabase, get_free_port};
    use adk_test_support::test_support::wait::poll_within;
    use serde_json::{Value, json};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream;
    use std::{
        path::PathBuf,
        process::{Child, Command, Stdio},
        sync::atomic::Ordering,
        time::Duration,
    };

    pub(crate) fn executable() -> PathBuf {
        std::env::var_os("FAKE_E2E_AGENTDESK")
            .map(PathBuf::from)
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_agentdesk").into())
    }

    struct Process(Child);
    impl Drop for Process {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    pub(crate) struct Scenario {
        pub(crate) root: tempfile::TempDir,
        pub(crate) evidence: PathBuf,
        database: SmokeDatabase,
        pub(crate) mock: DiscordMockState,
        origin: String,
        health_url: String,
        server: Option<Process>,
        herdr: Option<Process>,
        transport: tokio::task::JoinHandle<()>,
    }

    impl Drop for Scenario {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let _ = fs::copy(
                    self.root.path().join("logs/dcserver.stdout.log"),
                    self.evidence.join("runtime.log"),
                );
                let screen = self.screen().unwrap_or_else(|e| e.to_string());
                let _ = fs::write(self.evidence.join("herdr-pane-screen.txt"), screen);
            }
            self.server.take();
            self.herdr.take();
            self.transport.abort();
            self.database.drop_database();
            if std::thread::panicking() {
                eprintln!("evidence {}", self.evidence.display());
                for file in [
                    "dcserver.stderr.log",
                    "dcserver.stdout.log",
                    "fake-discord-events.jsonl",
                    "provider-error.json",
                    "hook-receipts.jsonl",
                    "runtime.log",
                    "herdr-pane-screen.txt",
                    "herdr.stderr.log",
                    "provider-inputs.jsonl",
                ] {
                    let log = fs::read_to_string(self.evidence.join(file)).unwrap_or_default();
                    eprintln!(
                        "{file} {}",
                        log.lines()
                            .filter(|line| file != "runtime.log"
                                || line.contains("WARN")
                                || line.contains("ERROR")
                                || line.contains("herdr"))
                            .rev()
                            .take(18)
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect::<Vec<_>>()
                            .join("\n")
                    );
                }
            }
        }
    }

    impl Scenario {
        fn screen(&self) -> std::io::Result<String> {
            use std::io::{BufRead, BufReader, Write};
            let mut stream =
                UnixStream::connect(self.root.path().join("home/.config/herdr/herdr.sock"))?;
            stream.set_read_timeout(Some(Duration::from_millis(500)))?;
            let (method, params) = match self.receipts("starts").last() {
                Some(start) => (
                    "pane.read",
                    json!({"pane_id":start["pane"],"source":"visible","strip_ansi":true}),
                ),
                None => ("session.snapshot", json!({})),
            };
            writeln!(
                stream,
                "{}",
                json!({"id":"evidence","method":method,"params":params})
            )?;
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line)?;
            Ok(line)
        }

        pub(crate) async fn new(name: &str) -> Self {
            Self::configured(name, false).await
        }

        pub(crate) async fn configured(name: &str, consent: bool) -> Self {
            assert!(fs::read_dir("/sys/class/net").is_ok());
            let interfaces = fs::read_to_string("/proc/net/dev").unwrap();
            assert_eq!(
                interfaces
                    .lines()
                    .skip(2)
                    .map(|line| line.split(':').next().unwrap().trim())
                    .collect::<Vec<_>>(),
                ["lo"],
                "requires loopback-only namespace"
            );
            let root = tempfile::Builder::new()
                .prefix("adk-")
                .tempdir_in("/tmp")
                .unwrap();
            let evidence = std::env::var_os("FAKE_E2E_EVIDENCE")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join(format!("{name}-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&evidence).unwrap();
            let evidence = evidence.canonicalize().unwrap();
            for file in ["provider-starts.jsonl", "provider-inputs.jsonl"] {
                fs::File::create(evidence.join(file)).unwrap();
            }
            let r = root.path();
            for dir in [
                "bin",
                "home/.config/herdr",
                "tmp",
                "run",
                "work",
                "data",
                "claude-config",
            ] {
                fs::create_dir_all(r.join(dir)).unwrap();
            }
            fs::set_permissions(r.join("run"), fs::Permissions::from_mode(0o700)).unwrap();
            let config = r.join("home/.config/herdr/config.toml");
            fs::write(
                &config,
                format!("[session]\nresume_agents_on_restore = {consent}\n"),
            )
            .unwrap();
            fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
            let herdr =
                PathBuf::from(std::env::var_os("ADK_TEST_HERDR_BIN").expect("real Herdr required"))
                    .canonicalize()
                    .unwrap();
            std::os::unix::fs::symlink(herdr, r.join("bin/herdr")).unwrap();
            let provider = r.join("bin/claude");
            let script = include_str!("../fixtures/herdr_t14_fake_provider.py")
                .replace("__ROOT__", &json!(r).to_string())
                .replace("__CASE__", &json!(evidence).to_string())
                .replace("__PROVIDER__", "'claude'");
            fs::write(&provider, script).unwrap();
            fs::set_permissions(&provider, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(r.join("prompt.md"), "Answer the current message.").unwrap();
            let port = get_free_port();
            let config = json!({
                "server":{"port":port,"host":"127.0.0.1"},
                "cluster":{"instance_id":"single-node"},
                "discord":{"guild_id":GUILD_ID.to_string(),"owner_id":USER_ID,"bots":{
                    "provider":{"provider":"claude","token":"fake-claude"},
                    "provider_2":{"provider":"codex","token":"fake-codex"},
                    "announce":{"token":"fake-announce"},"notify":{"token":"fake-notify"}}},
                "providers":{"claude":{"runtime":"tui"}},
                "agents":[{"id":"scenario","name":"Scenario","provider":"claude","channels":{
                    "claude":{"id":CHANNEL_ID.to_string(),"name":"scenario","workspace":r.join("work"),"prompt_file":r.join("prompt.md"),"runtime":"tui"}
                }}],
                "runtime":{"herdr_turn_enabled":true,"followup_prompt_ready_timeout_secs":2},
                "session_hosts":{"herdr":{"default_endpoint":"local","endpoints":{"local":{
                    "mode":"user_default","execution_node":"single-node","socket_path":r.join("home/.config/herdr/herdr.sock"),"herdr_session":"default"
                }}}},
                "github":{"repos":[],"sync_interval_minutes":0},
                "data":{"dir":r.join("data"),"db_name":"test.sqlite"},"database":{"enabled":true}
            });
            fs::write(
                r.join("agentdesk.yaml"),
                serde_yaml::to_string(&config).unwrap(),
            )
            .unwrap();
            let mock = DiscordMockState::new();
            mock.park_first_placeholder.store(false, Ordering::SeqCst);
            mock.allow_guild_channel(CHANNEL_ID, "scenario");
            mock.allow_guild_channel(CHANNEL_ID + 10, "other");
            *mock.events.lock().unwrap() =
                Some(fs::File::create(evidence.join("fake-discord-events.jsonl")).unwrap());
            let (origin, _, transport) = discord_mock::start(mock.clone()).await;
            let mut test = Self {
                root,
                evidence,
                database: SmokeDatabase::create(),
                mock,
                origin,
                health_url: format!("http://127.0.0.1:{port}/api/health"),
                server: None,
                herdr: None,
                transport,
            };
            let mut cmd = test.command(test.root.path().join("bin/herdr"), "herdr");
            test.herdr = Some(Process(cmd.arg("server").spawn().unwrap()));
            test.until("Herdr socket", || {
                UnixStream::connect(test.root.path().join("home/.config/herdr/herdr.sock")).is_ok()
            })
            .await;

            test
        }

        fn command(&self, bin: PathBuf, name: &str) -> Command {
            let r = self.root.path();
            let log = |stream: &str| {
                fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(self.evidence.join(format!("{name}.{stream}.log")))
                    .unwrap()
            };
            let mut cmd = Command::new(bin);
            cmd.env_clear()
                .current_dir(r.join("work"))
                .env("PATH", format!("{}:/usr/bin:/bin", r.join("bin").display()))
                .env("AGENTDESK_ROOT_DIR", r)
                .env("HOME", r.join("home"))
                .env("XDG_CONFIG_HOME", r.join("home/.config"))
                .env("XDG_RUNTIME_DIR", r.join("run"))
                .env("TMPDIR", r.join("tmp"))
                .env("HERDR_SOCKET_PATH", r.join("home/.config/herdr/herdr.sock"))
                .env(
                    "HERDR_CONFIG_PATH",
                    r.join("home/.config/herdr/config.toml"),
                )
                .env("CLAUDE_CONFIG_DIR", r.join("claude-config"))
                .env("SHELL", "/bin/bash")
                .env("TERM", "xterm-256color")
                .env("LANG", "C.UTF-8")
                .stdin(Stdio::null())
                .stdout(log("stdout"))
                .stderr(log("stderr"));
            cmd
        }

        fn spawn_server(&self) -> Process {
            let r = self.root.path();
            let mut cmd = self.command(executable(), "dcserver");
            cmd.arg("dcserver")
                .env("AGENTDESK_CLAUDE_PATH", r.join("bin/claude"))
                .env("AGENTDESK_INSTANCE_ID", "single-node")
                .env("AGENTDESK_CONFIG", r.join("agentdesk.yaml"))
                .env("DATABASE_URL", &self.database.url)
                .env("RUST_LOG", "info")
                .env(
                    "AGENTDESK_DISCORD_API_BASE_URL",
                    format!("{}/api/v10", self.origin),
                );
            Process(cmd.spawn().unwrap())
        }

        pub(crate) async fn restart(&mut self) {
            self.server.take();
            let before = self.mock.ready.load(Ordering::SeqCst);
            let mut server = self.spawn_server();
            self.until("loopback READY", || {
                if let Some(status) = server.0.try_wait().unwrap() {
                    panic!("dcserver exited before loopback READY ({status})");
                }
                self.mock.ready.load(Ordering::SeqCst) > before
            })
            .await;
            self.server = Some(server);
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            poll_within(
                async || {
                    self.assert_handled();
                    let health = client
                        .get(&self.health_url)
                        .send()
                        .await
                        .map_err(|e| e.to_string())?
                        .json::<Value>()
                        .await
                        .map_err(|e| e.to_string())?;
                    let doctor = &health["latest_startup_doctor"];
                    (doctor["available"] == true)
                        .then_some(())
                        .ok_or_else(|| doctor.to_string())
                },
                Duration::from_secs(8),
                "startup recovery health",
            )
            .await
            .unwrap();
        }

        pub(crate) async fn rejected_gateway(&self, reply: Value) {
            *self.mock.gateway_reply.lock().unwrap() = Some(reply);
            let mut server = self.spawn_server();
            self.until("Gateway rejection", || {
                if let Some(exit) = server.0.try_wait().unwrap() {
                    assert!(!exit.success());
                    true
                } else {
                    false
                }
            })
            .await;
            let stderr = fs::read_to_string(self.evidence.join("dcserver.stderr.log")).unwrap();
            assert!(
                stderr.contains("Discord loopback Gateway rejected"),
                "{stderr}"
            );
            assert_eq!(self.mock.ready.load(Ordering::SeqCst), 0);
        }

        pub(crate) async fn until(&self, what: &str, mut condition: impl FnMut() -> bool) {
            poll_within(
                async || {
                    self.assert_handled();
                    condition()
                        .then_some(())
                        .ok_or_else(|| format!("pending {what}"))
                },
                Duration::from_secs(12),
                what,
            )
            .await
            .unwrap();
        }

        pub(crate) fn assert_handled(&self) {
            let unknown = self.mock.unhandled.lock().unwrap().clone();
            assert!(unknown.is_empty(), "unhandled Discord requests {unknown:?}");
        }

        pub(crate) fn send(&self, marker: &str) -> Value {
            let now = chrono::Utc::now();
            let id = self.mock.message_id();
            let mut message = discord_mock::history_message_json(id, marker, false);
            message["timestamp"] = json!(now);
            message["guild_id"] = json!(GUILD_ID.to_string());
            self.mock.seed_history_message(message.clone());
            let event = json!({"op":0,"t":"MESSAGE_CREATE","d":message});
            self.mock.dispatch.send(event.clone()).unwrap();
            event
        }

        pub(crate) async fn start(name: &str, script: Value, consent: bool) -> Self {
            let mut test = Self::configured(name, consent).await;
            let control = json!({"steps":script,"endpoint":test.health_url.strip_suffix("/api/health").unwrap(),
                "agentdesk":executable().canonicalize().unwrap()});
            fs::write(test.evidence.join("script.json"), control.to_string()).unwrap();
            test.restart().await;
            test
        }

        pub(crate) async fn unregistered(&self) {
            reqwest::get(format!("{}/api/v10/unregistered", self.origin))
                .await
                .unwrap();
            self.assert_handled();
        }

        pub(crate) fn assert_inputs(&self, markers: &[&str]) {
            let inputs = self.receipts("inputs");
            assert_eq!(inputs.len(), markers.len(), "{inputs:?}");
            let starts = self.receipts("starts");
            for start in &starts {
                assert_eq!(start["script"], json!(self.root.path().join("bin/claude")));
            }
            for (input, marker) in inputs.iter().zip(markers) {
                assert!(starts.iter().any(|start| start["pid"] == input["pid"]));
                assert!(
                    input["prompt"].as_str().unwrap().contains(marker),
                    "{input}"
                );
            }
            self.assert_handled();
        }

        pub(crate) fn count(&self, text: &str) -> usize {
            self.mock
                .delivered_texts()
                .iter()
                .map(|v| v.matches(text).count())
                .sum()
        }

        pub(crate) async fn queued(&self, event: &Value) {
            let id = event["d"]["id"].as_str().unwrap().parse::<u64>().unwrap();
            self.until("queued reaction", || {
                self.mock.queued.lock().unwrap().contains(&id)
            })
            .await;
        }

        pub(crate) async fn visible(&self, text: &str) {
            self.until(text, || self.count(text) > 0).await;
        }

        pub(crate) async fn blocked(&self) {
            self.until("provider screen", || {
                self.evidence.join("blocked.json").is_file()
            })
            .await;
        }

        pub(crate) fn release(&self) {
            fs::write(self.evidence.join("release"), "").unwrap();
        }

        pub(crate) fn card(&self, choice: &str) -> Option<Value> {
            let history = self.mock.history.lock().unwrap();
            let (message, custom) = history.iter().find_map(|message| {
                let buttons = message.pointer("/components/0/components")?.as_array()?;
                let custom = buttons.iter().find_map(|button| {
                    let id = button["custom_id"].as_str()?;
                    (id.starts_with("hresume:v1:")
                        && id.ends_with(choice)
                        && button["disabled"] != true)
                        .then_some(id)
                })?;
                Some((message, custom))
            })?;
            Some(json!({"op":0,"t":"INTERACTION_CREATE","d":{
                "id":"9379","application_id":message["author"]["id"],"type":3,
                "data":{"custom_id":custom,"component_type":2},
                "channel_id":CHANNEL_ID.to_string(),"guild_id":GUILD_ID.to_string(),
                "user":crate::mock_support::discord_user_json(USER_ID,"queue-user",false),
                "version":1,"token":"fixture","locale":"ko","entitlements":[],"attachment_size_limit":8388608,
                "message":message
            }}))
        }

        pub(crate) fn receipts(&self, kind: &str) -> Vec<Value> {
            fs::read_to_string(self.evidence.join(format!("provider-{kind}.jsonl")))
                .unwrap_or_default()
                .split_inclusive('\n')
                .filter(|line| line.ends_with('\n'))
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        }

        pub(crate) fn summaries(&self) -> usize {
            self.mock
                .delivered_texts()
                .iter()
                .flat_map(|text| text.lines())
                .filter(|line| line.starts_with("-# ⏱") || line.starts_with("-# ✅"))
                .count()
        }
    }
}
