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

    const THREAD_ID: u64 = CHANNEL_ID + 20;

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
        started: std::time::Instant,
        provider: &'static str,
        channel: u64,
        first_sent: std::sync::OnceLock<chrono::DateTime<chrono::Utc>>,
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
            eprintln!(
                "{} elapsed {:?}",
                self.evidence.display(),
                self.started.elapsed()
            );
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
            Self::configured(name, false, "claude").await
        }

        pub(crate) async fn configured(name: &str, consent: bool, kind: &'static str) -> Self {
            let started = std::time::Instant::now();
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
                .join(format!("{kind}-{name}-{}", uuid::Uuid::new_v4()));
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
                "codex-home",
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
            let provider = r.join("bin").join(kind);
            let script = include_str!("../fixtures/herdr_t14_fake_provider.py")
                .replace("__ROOT__", &json!(r).to_string())
                .replace("__CASE__", &json!(evidence).to_string())
                .replace("__PROVIDER__", &json!(kind).to_string());
            fs::write(&provider, script).unwrap();
            fs::set_permissions(&provider, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(r.join("prompt.md"), "Answer the current message.").unwrap();
            let port = get_free_port();
            let mut config = json!({
                "server":{"port":port,"host":"127.0.0.1"},
                "cluster":{"instance_id":"single-node"},
                "discord":{"guild_id":GUILD_ID.to_string(),"owner_id":USER_ID,"bots":{
                    "provider":{"provider":"claude","token":"fake-claude"},
                    "provider_2":{"provider":"codex","token":"fake-codex"},
                    "announce":{"token":"fake-announce"},"notify":{"token":"fake-notify"}}},
                "providers":{(kind):{"runtime":"tui"}},
                "agents":[{"id":"scenario","name":"Scenario","provider":kind,"channels":{
                    (kind):{"id":CHANNEL_ID.to_string(),"name":"scenario","workspace":r.join("work"),"prompt_file":r.join("prompt.md"),"runtime":"tui"}
                }}],
                "runtime":{"herdr_turn_enabled":true,"herdr_codex_turn_enabled":true,"followup_prompt_ready_timeout_secs":2},
                "session_hosts":{"herdr":{"default_endpoint":"local","endpoints":{"local":{
                    "mode":"user_default","execution_node":"single-node","socket_path":r.join("home/.config/herdr/herdr.sock"),"herdr_session":"default"
                }}}},
                "github":{"repos":[],"sync_interval_minutes":0},
                "data":{"dir":r.join("data"),"db_name":"test.sqlite"},"database":{"enabled":true}
            });
            if name == "thread" {
                let mut thread = config["agents"][0].clone();
                thread["id"] = json!("thread");
                thread["name"] = json!("Thread");
                thread["channels"][kind]["id"] = json!(THREAD_ID.to_string());
                thread["channels"][kind]["name"] = json!("busy-thread");
                config["agents"].as_array_mut().unwrap().push(thread);
                config["session_hosts"]["herdr"]["channels"] =
                    json!({(THREAD_ID.to_string()):"local"});
            }
            fs::write(
                r.join("agentdesk.yaml"),
                serde_yaml::to_string(&config).unwrap(),
            )
            .unwrap();
            let mock = DiscordMockState::new();
            mock.park_first_placeholder.store(false, Ordering::SeqCst);
            mock.allow_guild_channel(CHANNEL_ID, "scenario");
            mock.allow_guild_channel(CHANNEL_ID + 10, "other");
            mock.add_thread(THREAD_ID, CHANNEL_ID);
            *mock.events.lock().unwrap() =
                Some(fs::File::create(evidence.join("fake-discord-events.jsonl")).unwrap());
            let (origin, _, transport) = discord_mock::start(mock.clone()).await;
            let mut test = Self {
                started,
                provider: kind,
                channel: CHANNEL_ID,
                first_sent: Default::default(),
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
                .env("TMUX_TMPDIR", r.join("tmp"))
                .env("HERDR_SOCKET_PATH", r.join("home/.config/herdr/herdr.sock"))
                .env(
                    "HERDR_CONFIG_PATH",
                    r.join("home/.config/herdr/config.toml"),
                )
                .env("CODEX_HOME", r.join("codex-home"))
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
                .env("AGENTDESK_CODEX_PATH", r.join("bin/codex"))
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

        pub(crate) async fn thread_smoke() {
            let mut t = Self::start(
                "thread",
                json!({"thread9379":{"answer":"thread-ok9379"}}),
                false,
            )
            .await;
            t.channel = THREAD_ID;
            let event = t.send("thread9379");
            t.visible("thread-ok9379").await;
            t.completed(&event).await;
            t.assert_inputs(&["thread9379"]);
            assert!(t.mock.history.lock().unwrap().iter().any(|m| {
                m["channel_id"] == t.channel.to_string()
                    && m["content"]
                        .as_str()
                        .is_some_and(|v| v.contains("thread-ok9379"))
            }));
        }

        pub(crate) async fn replay_excerpt() -> Self {
            let rows: Vec<Value> = include_str!("../fixtures/claude_replay_9379.jsonl")
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            let t = Self::start(
                "replay",
                json!({"excerpt9379":{"answer":"replayed9379","replay":rows}}),
                false,
            )
            .await;
            t.replay(include_str!("../fixtures/claude_replay_9379.inputs.json"))
                .await;
            t
        }

        async fn replay(&self, timeline: &str) {
            let schedule: Vec<Value> = serde_json::from_str(timeline).unwrap();
            let start = tokio::time::Instant::now();
            let mut events: Vec<Value> = Vec::new();
            for row in schedule {
                let at = Duration::from_millis(row["at_ms"].as_u64().unwrap());
                tokio::time::sleep_until(start + at).await;
                if let Some(index) = row["redeliver"].as_u64() {
                    self.mock
                        .dispatch
                        .send(events[index as usize].clone())
                        .unwrap();
                } else {
                    events.push(self.send(row["message"].as_str().unwrap()));
                }
            }
        }

        pub(crate) async fn completed(&self, event: &Value) {
            let id = event["d"]["id"].as_str().unwrap();
            self.until("completion reaction", || {
                let events =
                    fs::read_to_string(self.evidence.join("fake-discord-events.jsonl")).unwrap();
                events
                    .lines()
                    .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                    .any(|row| {
                        let e = &row["event"];
                        e["method"] == "PUT"
                            && e["uri"].as_str().is_some_and(|u| {
                                u.ends_with(&format!("/messages/{id}/reactions/%E2%9C%85/@me"))
                            })
                    })
            })
            .await;
        }

        pub(crate) fn send(&self, marker: &str) -> Value {
            let now = chrono::Utc::now();
            self.first_sent.get_or_init(|| now);
            let id = self.mock.message_id();
            let mut message = discord_mock::history_message_json(id, marker, false);
            message["channel_id"] = json!(self.channel.to_string());
            message["timestamp"] = json!(now);
            message["guild_id"] = json!(GUILD_ID.to_string());
            self.mock.seed_history_message(message.clone());
            let event = json!({"op":0,"t":"MESSAGE_CREATE","d":message});
            self.mock.dispatch.send(event.clone()).unwrap();
            event
        }

        pub(crate) async fn start(name: &str, script: Value, consent: bool) -> Self {
            Self::start_for("claude", name, script, consent).await
        }

        pub(crate) async fn start_for(
            kind: &'static str,
            name: &str,
            script: Value,
            consent: bool,
        ) -> Self {
            let mut test = Self::configured(name, consent, kind).await;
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
            let mut actual = Vec::new();
            for input in &inputs {
                let prompt = input["prompt"].as_str().unwrap();
                let mut matches: Vec<_> = markers
                    .iter()
                    .flat_map(|&m| prompt.match_indices(m))
                    .collect();
                assert!(!matches.is_empty(), "{prompt}");
                matches.sort_unstable();
                actual.extend(matches.into_iter().map(|(_, m)| m));
            }
            assert_eq!(actual, markers, "{inputs:?}");
            if let Some(first) = inputs.first() {
                let sent = *self.first_sent.get().unwrap();
                Self::check_delay(self.provider, "first", sent, first);
            }
            let starts = self.receipts("starts");
            for start in &starts {
                assert_eq!(
                    start["script"],
                    json!(self.root.path().join("bin").join(self.provider))
                );
            }
            for input in &inputs {
                assert!(starts.iter().any(|start| start["pid"] == input["pid"]));
            }
            self.assert_handled();
        }

        pub(crate) fn assert_injection_delay(&self, event: &Value, marker: &str) {
            let input = self
                .receipts("inputs")
                .into_iter()
                .find(|input| input["prompt"].as_str().is_some_and(|p| p.contains(marker)))
                .unwrap();
            let sent: chrono::DateTime<chrono::Utc> =
                serde_json::from_value(event["d"]["timestamp"].clone()).unwrap();
            Self::check_delay(self.provider, marker, sent, &input);
        }

        fn check_delay(
            provider: &str,
            marker: &str,
            sent: chrono::DateTime<chrono::Utc>,
            input: &Value,
        ) {
            let got: chrono::DateTime<chrono::Utc> =
                serde_json::from_value(input["at"].clone()).unwrap();
            let delay = (got - sent).num_milliseconds();
            eprintln!("{provider} {marker} input delay {delay}ms");
            assert!((0..=10000).contains(&delay), "{marker} injection {delay}ms");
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
