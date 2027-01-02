#[cfg(target_os = "linux")]
use adk_runtime::config;

mod smoke_test;

#[path = "../../src/config/runtime_root_guard/test_process.rs"]
mod test_runtime_process;

#[cfg(target_os = "linux")]
#[path = "../../src/services/chat/terminal/relay_e2e/discord_mock.rs"]
mod discord_mock;

#[cfg(target_os = "linux")]
mod mock_support {
    pub(crate) const BOT_ID: u64 = 940_487_400_000_003;

    pub(crate) fn discord_user_json(id: u64, name: &str, bot: bool) -> serde_json::Value {
        serde_json::json!({"id":id.to_string(),"username":name,"bot":bot,"discriminator":"0",
            "avatar":null,"flags":0,"public_flags":0,"system":false,"mfa_enabled":false})
    }

    pub(crate) async fn wait_gateway_fixture(_: &axum::http::Method, _: &str) {}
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
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::CommandExt;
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

    const NOTIFY_BOT_ID: u64 = crate::mock_support::BOT_ID + 3;
    const THREAD_ID: u64 = CHANNEL_ID + 20;
    const DEFAULT_HUB: &str = "scenario-hub";
    pub(crate) const FAKE_E2E_WAIT_CAP: Duration = Duration::from_secs(60);
    pub(crate) const FAKE_E2E_OUTER_CAP: Duration =
        Duration::from_secs(FAKE_E2E_WAIT_CAP.as_secs() * 2);

    fn binary_name(provider: &str) -> &str {
        match provider {
            "antigravity" => "agy",
            name => name,
        }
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
        started: std::time::Instant,
        provider: &'static str,
        instance_id: &'static str,
        channel: u64,
        first_sent: std::sync::OnceLock<chrono::DateTime<chrono::Utc>>,
        pub(super) database: SmokeDatabase,
        pub(crate) mock: DiscordMockState,
        origin: String,
        health_url: String,
        attachment_proxy: Option<(Process, String, String)>,
        decision_fixture: Option<bool>,
        server: Option<Process>,
        hc: Option<Child>,
        transport: tokio::task::JoinHandle<()>,
    }

    impl DiscordMockState {
        pub(crate) fn visible_texts(&self, channel: u64) -> Vec<String> {
            fn collect_displays<'a>(node: &'a Value, texts: &mut Vec<&'a str>) {
                for part in node["components"].as_array().into_iter().flatten() {
                    if part["type"] == 10
                        && let Some(text) = part["content"].as_str()
                    {
                        texts.push(text);
                    }
                    collect_displays(part, texts);
                }
            }

            let channel = channel.to_string();
            self.history
                .lock()
                .unwrap()
                .iter()
                .filter(|m| m["channel_id"] == channel && m["author"]["bot"] == true)
                .map(|m| {
                    let mut texts = Vec::new();
                    collect_displays(m, &mut texts);
                    let body = discord_mock::message_text(m);
                    if !body.is_empty() && !texts.contains(&body) {
                        texts.insert(0, body);
                    }
                    texts.join("\n")
                })
                .collect()
        }
    }

    impl Drop for Scenario {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let _ = fs::copy(
                    self.root.path().join("logs/dcserver.stdout.log"),
                    self.evidence.join("runtime.log"),
                );
                let screen = self
                    .hc_call("terminal.list", json!({}))
                    .unwrap_or_else(|e| e.to_string());
                let _ = fs::write(self.evidence.join("hc-terminals.json"), screen);
            }
            self.server.take();
            if let Some(mut owner) = self.hc.take() {
                let status = owner.wait();
                if !std::thread::panicking() {
                    assert!(
                        status.as_ref().is_ok_and(|s| s.success()),
                        "hc owner {status:?}"
                    );
                }
            }
            self.transport.abort();
            eprintln!(
                "{} elapsed {:?}",
                self.evidence.display(),
                self.started.elapsed()
            );
            if std::thread::panicking() {
                eprintln!("evidence {}", self.evidence.display());
                eprintln!(
                    "visible replies {:?}",
                    self.mock.visible_texts(self.channel)
                );
                for file in [
                    "dcserver.stderr.log",
                    "dcserver.stdout.log",
                    "fake-discord-events.jsonl",
                    "provider-error.json",
                    "early-inputs.jsonl",
                    "hook-receipts.jsonl",
                    "runtime.log",
                    "hc-terminals.json",
                    "hc.stderr.log",
                    "provider-inputs.jsonl",
                ] {
                    let log = fs::read_to_string(self.evidence.join(file)).unwrap_or_default();
                    eprintln!(
                        "{file} {}",
                        log.lines()
                            .filter(|line| file != "runtime.log"
                                || line.contains("WARN")
                                || line.contains("ERROR")
                                || line.contains("hc"))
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
        fn hc_call(&self, method: &str, params: Value) -> std::io::Result<String> {
            use std::io::{BufRead, BufReader, Write};
            let mut stream = UnixStream::connect(self.root.path().join("run/hc.sock"))?;
            stream.set_read_timeout(Some(Duration::from_millis(500)))?;
            writeln!(
                stream,
                "{}",
                json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})
            )?;
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line)?;
            Ok(line)
        }

        pub(crate) async fn new(name: &str) -> Self {
            Self::configured(name, "claude", None, |_| {}).await
        }

        pub(crate) async fn configured(
            name: &str,
            kind: &'static str,
            thinking_translate_endpoint: Option<std::net::SocketAddr>,
            configure: impl FnOnce(&mut Value),
        ) -> Self {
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
                "home/.config",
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
            let hc = PathBuf::from(std::env::var_os("ADK_TEST_HC_BIN").expect("real hc required"))
                .canonicalize()
                .unwrap();
            std::os::unix::fs::symlink(hc, r.join("bin/hc")).unwrap();
            let provider = r.join("bin").join(binary_name(kind));
            let script = include_str!("../fixtures/hc_t14_fake_provider.py")
                .replace("__ROOT__", &json!(r).to_string())
                .replace("__CASE__", &json!(evidence).to_string())
                .replace("__PROVIDER__", &json!(kind).to_string());
            let script = if name == "placed9636" {
                fs::write(
                    r.join("bin/probe.py"),
                    script.replace("pathlib.Path(sys.argv[0]).name", "PROVIDER"),
                )
                .unwrap();
                r#"#!/bin/sh
if [ -n "$AGENTDESK_BINDING_CONTEXT" ]; then exit 73; fi
exec /usr/bin/python3 "$(dirname "$0")/probe.py" "$@"
"#
                .to_string()
            } else {
                script
            };
            fs::write(&provider, script).unwrap();
            fs::set_permissions(&provider, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(r.join("prompt.md"), "Answer the current message.").unwrap();
            let port = get_free_port();
            let default_node = name == "default-node";
            let instance_id = if default_node {
                DEFAULT_HUB
            } else {
                "single-node"
            };
            let mut config = json!({
                "server":{"port":port,"host":"127.0.0.1"},
                "cluster":{"instance_id":instance_id},
                "discord":{"guild_id":GUILD_ID.to_string(),"owner_id":USER_ID,"bots":{
                    "provider":{"provider":"claude","token":"fake-claude"},
                    "provider_2":{"provider":"codex","token":"fake-codex"},
                    "command":{"token":"fake-announce"},"notify":{"token":"fake-notify"}}},
                "providers":{(kind):{"runtime":"tui"}},
                "agents":[{"id":"scenario","name":"Scenario","provider":kind,"channels":{
                    (kind):{"id":CHANNEL_ID.to_string(),"name":"scenario","workspace":r.join("work"),"prompt_file":r.join("prompt.md"),"runtime":"tui"}
                }}],
                "session_hosts":{"herdr_core":{"default_endpoint":"local","endpoints":{"local":{
                    "execution_node":instance_id,"socket_path":r.join("run/hc.sock")
                }}}},
                "github":{"repos":[],"sync_interval_minutes":0},
                "data":{"dir":r.join("data")},"database":{"enabled":true}
            });
            if name == "scheduled-prompt" {
                config["routines"] = json!({"enabled": true, "tick_interval_secs": 1, "startup_grace_secs": 0, "dir": r.join("routines")});
            }
            if kind == "antigravity" {
                config["discord"]["bots"]["provider"]["provider"] = json!(kind);
                config["agy_acp"] = json!({"enabled":true});
                if let Some(endpoint) = thinking_translate_endpoint {
                    config["agy_acp"]["thinking_translate_endpoint"] =
                        json!(format!("http://{endpoint}"));
                }
            }
            if name == "new-thread" && kind != "antigravity" {
                config["runtime"]["session_cancel_enabled"] = json!(true);
                config["runtime"]["session_terminate_enabled"] = json!(true);
                config["discord"]["bots"]["provider"]["auth"] =
                    json!({"allowed_bot_ids":[NOTIFY_BOT_ID]});
            }
            if kind == "codex" && matches!(name, "dialog" | "duplicate" | "restart") {
                config["discord"]["bots"]["provider_2"]["auth"] =
                    json!({"allowed_tools":["Read","Grep","Glob"]});
            }
            if name == "idle-first-http-retained" {
                config["runtime"]["session_terminate_enabled"] = json!(false);
            }
            if name == "missing-workspace" {
                config["agents"][0]["channels"][kind]["workspace"] = json!(r.join("offline"));
            }
            if name == "active-clear" {
                config["runtime"]["session_cancel_enabled"] = json!(true);
            }
            if matches!(name, "clear" | "agy-clear" | "active-clear") {
                config["runtime"]["session_terminate_enabled"] = json!(true);
            }
            if default_node {
                let cluster = &mut config["cluster"];
                cluster["enabled"] = json!(true);
                cluster["role"] = json!("hub");
                cluster["gateway_preferred_instance_id"] = json!(instance_id);
                cluster["intake_routing"] = json!({"enabled":true,"mode":"enforce"});
                fs::create_dir_all(r.join("home/.claude")).unwrap();
                fs::write(
                    r.join("home/.claude/.credentials.json"),
                    json!({"claudeAiOauth":{"accessToken":"fake"}}).to_string(),
                )
                .unwrap();
            }
            if name == "upgrade-thread" {
                config["discord"]["bots"]["provider"]["agent"] = json!("scenario");
                config["discord"]["bots"]["provider_2"]["agent"] = json!("other");
                config["session_hosts"]["herdr_core"]
                    .as_object_mut()
                    .unwrap()
                    .remove("default_endpoint");
                config["agents"][0]["channels"][kind]
                    .as_object_mut()
                    .unwrap()
                    .remove("name");
                config["providers"]["codex"] = json!({"runtime":"tui"});
                config["agents"].as_array_mut().unwrap().push(json!({
                    "id":"other","name":"Other","provider":"codex","channels":{
                        "codex":{"id":(CHANNEL_ID + 10).to_string(),"workspace":r.join("work"),
                            "prompt_file":r.join("prompt.md"),"runtime":"tui"}
                    }
                }));
            }
            if kind == "antigravity"
                || matches!(
                    name,
                    "new-thread" | "default-node" | "upgrade-thread" | "missing-workspace"
                )
            {
                config["session_hosts"]["herdr_core"]["channels"] =
                    json!({(CHANNEL_ID.to_string()):"local"});
            } else if name == "thread" {
                let mut thread = config["agents"][0].clone();
                thread["id"] = json!("thread");
                thread["name"] = json!("Thread");
                thread["channels"][kind]["id"] = json!(THREAD_ID.to_string());
                thread["channels"][kind]["name"] = json!("busy-thread");
                config["agents"].as_array_mut().unwrap().push(thread);
                config["session_hosts"]["herdr_core"]["channels"] =
                    json!({(THREAD_ID.to_string()):"local"});
            }
            if name == "model8688" {
                config["discord"]["channel_ai_switch"] = json!([config["agents"][0]["id"]]);
            }
            configure(&mut config);
            fs::write(
                r.join("agentdesk.yaml"),
                serde_yaml::to_string(&config).unwrap(),
            )
            .unwrap();
            let mock = DiscordMockState::new();
            mock.allow_guild_channel(CHANNEL_ID, "scenario");
            mock.allow_guild_channel(CHANNEL_ID + 10, "other");
            mock.add_thread(THREAD_ID, CHANNEL_ID);
            *mock.events.lock().unwrap() =
                Some(fs::File::create(evidence.join("fake-discord-events.jsonl")).unwrap());
            let (origin, _, transport) = discord_mock::start(mock.clone()).await;
            let mut test = Self {
                started,
                provider: kind,
                instance_id,
                channel: CHANNEL_ID,
                first_sent: Default::default(),
                root,
                evidence,
                database: SmokeDatabase::create(matches!(name, "upgrade" | "upgrade-thread")),
                mock,
                origin,
                health_url: format!("http://127.0.0.1:{port}/api/health"),
                attachment_proxy: None,
                decision_fixture: None,
                server: None,
                hc: None,
                transport,
            };
            let mut cmd = test.command("/usr/bin/python3".into(), "hc");
            test.hc = Some(
                cmd.args(["-I", "-c", include_str!("hc_owner.py")])
                    .arg(test.root.path().join("bin/hc"))
                    .process_group(0)
                    .stdin(Stdio::piped())
                    .spawn()
                    .unwrap(),
            );
            test.until("hc socket", || {
                UnixStream::connect(test.root.path().join("run/hc.sock")).is_ok()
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
                .env("HC_SOCKET", r.join("run/hc.sock"))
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

        fn server_command(&self, binary: PathBuf) -> Command {
            let r = self.root.path();
            let mut cmd = self.command(binary, "dcserver");
            if self.provider == "antigravity" {
                cmd.env("AGENTDESK_AGY_PATH", r.join("bin/agy"));
            }
            if let Some(enabled) = self.decision_fixture {
                cmd.env(
                    "AGENTDESK_FAKE_E2E_DECISION_GATE",
                    if enabled { "on" } else { "off" },
                );
            }
            if let Some((_, proxy, cert)) = &self.attachment_proxy {
                cmd.env("HTTPS_PROXY", proxy)
                    .env("NO_PROXY", "127.0.0.1,localhost")
                    .env("SSL_CERT_FILE", cert);
            }
            cmd.arg("dcserver")
                .env("RUST_MIN_STACK", "8388608")
                .env("AGENTDESK_CODEX_PATH", r.join("bin/codex"))
                .env("AGENTDESK_CLAUDE_PATH", r.join("bin/claude"))
                .env("AGENTDESK_INSTANCE_ID", self.instance_id)
                .env("AGENTDESK_CONFIG", r.join("agentdesk.yaml"))
                .env("DATABASE_URL", &self.database.url)
                .env("RUST_LOG", "info")
                .env("NO_COLOR", "1")
                .env(
                    "AGENTDESK_DISCORD_API_BASE_URL",
                    format!("{}/api/v10", self.origin),
                );
            cmd
        }

        fn spawn_server(&self, binary: PathBuf) -> Process {
            Process(self.server_command(binary).spawn().unwrap())
        }

        pub(crate) async fn restart(&mut self) {
            self.restart_with(executable()).await;
        }

        pub(crate) async fn drain(&mut self) {
            self.drain_with_release(false).await;
        }

        pub(crate) async fn drain_releasing_held_input(&mut self) {
            self.drain_with_release(true).await;
        }

        async fn drain_with_release(&mut self, release: bool) {
            let mut server = self.server.take().unwrap();
            assert!(
                Command::new("kill")
                    .arg("-TERM")
                    .arg(server.0.id().to_string())
                    .status()
                    .unwrap()
                    .success()
            );
            if release {
                self.until("published shutdown with queued input", || {
                    self.runtime_log().contains("SIGTERM initial drain")
                })
                .await;
                self.release();
            }
            self.until("previous dcserver drain", || {
                server.0.try_wait().unwrap().is_some_and(|status| {
                    assert!(status.success(), "previous dcserver exited {status}");
                    true
                })
            })
            .await;
        }

        pub(crate) async fn drain_and_upgrade(&mut self) {
            self.drain().await;
            if self.channel == THREAD_ID {
                let path = self.evidence.join("script.json");
                let mut control: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                control["agentdesk"] = json!(executable().canonicalize().unwrap());
                fs::write(path, control.to_string()).unwrap();
            }
            self.restart().await;
        }

        pub(crate) fn runtime_log(&self) -> String {
            fs::read_to_string(self.root.path().join("logs/dcserver.stdout.log")).unwrap()
        }

        async fn restart_with(&mut self, binary: PathBuf) {
            self.restart_until(binary, false).await;
        }

        pub(crate) async fn restart_at_writer_boot(&mut self) {
            self.restart_until(executable(), true).await;
        }

        async fn restart_until(&mut self, binary: PathBuf, first_drain: bool) {
            self.server.take();
            let channel = format!("channel={} ", self.channel);
            let drain_record = || {
                fs::read_to_string(self.root.path().join("logs/dcserver.stdout.log"))
                    .ok()?
                    .lines()
                    .rev()
                    .find(|line| {
                        line.contains("[tui_o] writer boot stage")
                            && line.contains(&channel)
                            && line.contains(r#"stage="first_drain" status="ok""#)
                    })
                    .map(str::to_owned)
            };
            let previous = first_drain.then(&drain_record).flatten();
            let before = self.mock.ready.load(Ordering::SeqCst);
            let mut server = self.spawn_server(binary);
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            poll_within(
                async || {
                    self.assert_handled();
                    if let Some(status) = server.0.try_wait().unwrap() {
                        panic!("dcserver exited before loopback READY ({status})");
                    }
                    let health = client
                        .get(format!("{}/detail", self.health_url))
                        .header(
                            reqwest::header::ORIGIN,
                            self.health_url.strip_suffix("/api/health").unwrap(),
                        )
                        .send()
                        .await
                        .map_err(|e| e.to_string())?
                        .json::<Value>()
                        .await
                        .map_err(|e| e.to_string())?;
                    let refused = format!("provider:{}:native_boot_refused", self.provider);
                    if let Some(reason) = health["degraded_reasons"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .find(|reason| reason.starts_with(&refused))
                    {
                        panic!("dcserver startup refused: {reason}");
                    }
                    if self.mock.ready.load(Ordering::SeqCst) <= before
                        || !health["providers"].as_array().is_some_and(|providers| {
                            providers.iter().any(|provider| {
                                provider["name"] == self.provider && provider["connected"] == true
                            })
                        })
                    {
                        return Err(format!("waiting for {} loopback READY", self.provider));
                    }
                    if first_drain {
                        return drain_record()
                            .filter(|line| Some(line) != previous.as_ref())
                            .map(|_| ())
                            .ok_or_else(|| format!("waiting for {channel} first writer drain"));
                    }
                    let doctor = &health["latest_startup_doctor"];
                    if doctor["available"] != true {
                        return Err(doctor.to_string());
                    }
                    let writers = &health["tui_o_writer_readiness"];
                    let channel = self.channel.to_string();
                    if !writers.as_array().is_some_and(|rows| {
                        rows.iter().any(|row| {
                            row["channel_id"] == channel
                                && row["provider"] == self.provider
                                && row["accepts"] == true
                        })
                    }) {
                        return Err(format!("waiting for {channel} intake: {writers}"));
                    }
                    Ok(())
                },
                FAKE_E2E_WAIT_CAP,
                "startup recovery health",
            )
            .await
            .unwrap();
            self.server = Some(server);
        }

        pub(crate) async fn rejected_gateway(&self, reply: Value) {
            *self.mock.gateway_reply.lock().unwrap() = Some(reply);
            let mut server = self.spawn_server(executable());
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
                FAKE_E2E_WAIT_CAP,
                what,
            )
            .await
            .unwrap();
        }

        pub(crate) fn assert_handled(&self) {
            let unknown = self.mock.unhandled.lock().unwrap().clone();
            assert!(unknown.is_empty(), "unhandled Discord requests {unknown:?}");
        }

        fn snapshot(&self) -> Value {
            let reply = self.hc_call("terminal.list", json!({})).unwrap();
            serde_json::from_str::<Value>(&reply).unwrap()["result"].clone()
        }

        fn assert_no_tmux(&self) {
            let tmp = self.root.path().join("tmp");
            let sockets = tmp.join(format!("tmux-{}", tmp.metadata().unwrap().uid()));
            if sockets.exists() {
                assert_eq!(fs::read_dir(sockets).unwrap().count(), 0);
            }
        }

        async fn assert_bound_session(&self) {
            let input = self.receipts("inputs").pop().unwrap();
            let id = input["session_id"].as_str().unwrap();
            let pool = sqlx::PgPool::connect(&self.database.url).await.unwrap();
            poll_within(
                async || {
                    let stored = sqlx::query_scalar::<_, Option<String>>(
                        "SELECT raw_provider_session_id FROM sessions WHERE identity_kind='discord_channel'
                        AND channel_id=$1 AND provider=$2 AND hosted_execution->>'state'='bound'",
                    )
                    .bind(self.channel.to_string())
                    .bind(self.provider)
                    .fetch_optional(&pool)
                    .await.unwrap().flatten();
                    (stored.as_deref() == Some(id)).then_some(()).ok_or_else(|| format!("{} session saved={} matches=false", self.channel, stored.is_some()))
                },
                FAKE_E2E_WAIT_CAP,
                "first turn session persisted",
            ).await.unwrap();
            pool.close().await;
        }

        pub(crate) async fn scheduled_prompt(missing: bool) {
            let t = Self::start(
                "scheduled-prompt",
                json!({
                    "warm8484":{"answer":"ready8484"},
                    "scheduled8484":{"answer":"delivered8484"}
                }),
            )
            .await;
            let warm = t.send("warm8484");
            t.visible("ready8484").await;
            t.completed(&warm).await;
            t.assert_bound_session().await;
            let nonce = t.receipts("starts")[0]["nonce"]
                .as_str()
                .unwrap()
                .to_owned();
            if missing {
                let snapshot = t.snapshot();
                let terminal = snapshot["terminals"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|entry| entry["labels"]["adk_op"] == nonce)
                    .unwrap();
                let reply = t
                    .hc_call("terminal.kill", json!({"terminal":terminal["address"]}))
                    .unwrap();
                let killed: Value = serde_json::from_str(&reply).unwrap();
                assert!(killed["result"].is_object(), "{killed}");
                assert_ne!(killed["result"]["state"], "live");
            }
            let origin = t.health_url.strip_suffix("/api/health").unwrap();
            let response = reqwest::Client::builder().no_proxy().build().unwrap()
                .post(format!("{origin}/api/routines"))
                .header(reqwest::header::ORIGIN, origin)
                .json(&json!({"agent_id":"scenario","prompt":"scheduled8484","next_due_at":chrono::Utc::now()}))
                .send().await.unwrap();
            let status = response.status();
            let created: Value = response.json().await.unwrap();
            assert_eq!(status, reqwest::StatusCode::CREATED, "{created}");
            let id = created["routine"]["id"].as_str().unwrap();
            let pool = sqlx::PgPool::connect(&t.database.url).await.unwrap();
            poll_within(
                async || {
                    let runs = sqlx::query_scalar::<_, String>(
                        "SELECT status FROM routine_runs WHERE routine_id=$1",
                    )
                    .bind(id)
                    .fetch_all(&pool)
                    .await
                    .unwrap();
                    (runs == ["succeeded"])
                        .then_some(())
                        .ok_or_else(|| format!("{runs:?}"))
                },
                FAKE_E2E_WAIT_CAP,
                "scheduled prompt accepted",
            )
            .await
            .unwrap();
            t.visible("delivered8484").await;
            t.assert_bound_session().await;
            t.assert_inputs(&["warm8484", "scheduled8484"]);
            let starts = t.receipts("starts");
            assert_eq!(starts.len(), 1 + usize::from(missing));
            let bound = sqlx::query_scalar::<_,String>("SELECT hosted_execution->>'execution_nonce' FROM sessions WHERE identity_kind='discord_channel' AND channel_id=$1 AND provider=$2 AND hosted_execution->>'state'='bound'")
                .bind(t.channel.to_string()).bind(t.provider).fetch_one(&pool).await.unwrap();
            assert_eq!(starts.last().unwrap()["nonce"], bound);
            assert_eq!(bound != nonce, missing);
            pool.close().await;
        }

        pub(crate) async fn recover_pending_thread() {
            let mut t = Self::start(
                "new-thread",
                json!({
                    "parent8118":{"answer":"warm-ok8118"},
                    "held8118":{"answer":"recovered-ok8118"},
                    "next8118":{"answer":"next-ok8118"}
                }),
            )
            .await;
            t.channel = CHANNEL_ID;
            let parent = t.send("parent8118");
            t.visible("warm-ok8118").await;
            t.completed(&parent).await;
            t.assert_bound_session().await;
            let parent_nonce = t.receipts("starts")[0]["nonce"].clone();
            t.channel = THREAD_ID;
            let path = t.evidence.join("script.json");
            let mut control: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            control["startup"] =
                json!([{"wait":"release","modal":true},"create",{"hook":"SessionStart"}]);
            fs::write(path, control.to_string()).unwrap();
            let first = t.send("held8118");
            t.until("child SessionStart timed out", || {
                t.runtime_log().contains(":own_timeout")
            })
            .await;
            assert_eq!(t.receipts("inputs").len(), 1);
            t.until("living child still waited for", || {
                t.runtime_log().contains(":unstarted")
            })
            .await;
            assert_eq!(t.receipts("starts").len(), 2);
            assert_eq!(t.receipts("inputs").len(), 1);
            t.release();
            t.visible("recovered-ok8118").await;
            t.completed(&first).await;
            t.assert_bound_session().await;
            let next = t.send("next8118");
            t.visible("next-ok8118").await;
            t.completed(&next).await;
            t.assert_inputs(&["parent8118", "held8118", "next8118"]);
            assert_eq!(t.count("recovered-ok8118"), 1);
            assert_eq!(t.count("next-ok8118"), 1);
            assert_eq!(t.receipts("starts").len(), 2);
            assert!(
                t.snapshot()["terminals"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|pane| pane["labels"]["adk_op"] == parent_nonce)
            );
            t.assert_no_tmux();
        }

        pub(crate) async fn hc_thread(provider: &'static str, warm: bool) {
            let mut t = Self::start_for(
                provider,
                "new-thread",
                json!({
                    "parent8118":{"answer":"warm-ok8118"},
                    "thread9379":{"answer":"thread-ok9379"},
                    "again8118":{"answer":"follow-ok8118"},
                    "halt8118":{"answer":"halt-ok8118","events":["user",{"hook":"UserPromptSubmit"},"interrupt","answer",{"hook":"Stop"},"ready"]},
                    "fresh8118":{"answer":"fresh-ok8118"}
                }),
            )
            .await;
            let mut inputs = vec![];
            let starter = "login page unavailable";
            let original = discord_mock::history_message_json(THREAD_ID, starter, warm);
            if warm {
                t.channel = CHANNEL_ID;
                let event = t.send("parent8118");
                t.visible("warm-ok8118").await;
                t.completed(&event).await;
                t.assert_bound_session().await;
                inputs.push("parent8118");
                t.dispatch_input(t.channel, original);
                t.channel = THREAD_ID;
            } else {
                t.mock.seed_history_message(original);
            }
            t.mock.stall_message_read.store(THREAD_ID, Ordering::SeqCst);
            let first = t.send("thread9379");
            t.until("thread reply", || {
                t.count("thread-ok9379") > 0 || t.count("글을 전달하지 못해 원문을 보관했어요") > 0
            })
            .await;
            assert_eq!(
                t.count("thread-ok9379"),
                1,
                "{:?}",
                t.mock.visible_texts(THREAD_ID)
            );
            t.completed(&first).await;
            t.assert_bound_session().await;
            t.assert_no_tmux();
            let after = t.snapshot();
            let starts = t.receipts("starts");
            assert_eq!(starts.len(), 1 + usize::from(warm));
            let panes = after["terminals"].as_array().unwrap();
            let pane = |i: usize| {
                panes
                    .iter()
                    .find(|p| p["labels"]["adk_op"] == starts[i]["nonce"])
                    .unwrap()
            };
            let child = pane(usize::from(warm));
            assert_eq!(child["labels"]["adk_parent"], CHANNEL_ID.to_string());
            assert_eq!(child["labels"]["adk_channel"], THREAD_ID.to_string());
            if warm {
                assert_eq!(pane(0)["labels"]["adk_channel"], CHANNEL_ID.to_string());
                assert_ne!(pane(0)["address"], child["address"]);
            }
            let follow = t.send("again8118");
            t.visible("follow-ok8118").await;
            t.completed(&follow).await;
            inputs.extend(["thread9379", "again8118"]);
            t.assert_inputs(&inputs);
            assert_eq!(t.count("thread-ok9379"), 1);
            assert_eq!(t.count("follow-ok8118"), 1);
            assert_eq!(t.receipts("starts").len(), starts.len());
            t.assert_no_tmux();
            let prior = t.receipts("inputs");
            let last = prior.len() - 1;
            assert_eq!(
                t.mock.stall_message_read.load(Ordering::SeqCst),
                if warm { THREAD_ID } else { 0 }
            );
            assert_eq!(
                prior[last - 1]["prompt"]
                    .as_str()
                    .unwrap()
                    .contains(starter),
                warm
            );
            assert_eq!(prior[last]["session_id"], prior[last - 1]["session_id"]);
            let idle = "중지할 활성 턴이 없어요.";
            let refused = "지금 멈출 턴을 찾지 못했어요.";
            t.expect_idle_queue_hold(false).await;
            t.send("!stop");
            t.until("idle stop reply", || t.count(idle) + t.count(refused) > 0)
                .await;
            let cleared = "대화 세션을 초기화했어요.";
            let held = "세션 정리를 아직 확인하지 못했어요.";
            if warm {
                t.channel = CHANNEL_ID;
                t.send("!clear");
                t.until("parent clear reply", || {
                    t.count(cleared) + t.count(held) > 0
                })
                .await;
                assert_eq!((t.count(cleared), t.count(held)), (1, 0));
                let snapshot = t.snapshot();
                let remaining = snapshot["terminals"].as_array().unwrap();
                assert!(
                    !remaining
                        .iter()
                        .any(|p| p["labels"]["adk_op"] == starts[0]["nonce"])
                );
                assert!(remaining.iter().any(|p| p["address"] == child["address"]));
                t.channel = THREAD_ID;
            }
            t.send("!clear");
            t.until("thread clear reply", || {
                t.count(cleared) + t.count(held) > 0
            })
            .await;
            assert_eq!(
                (
                    t.count(idle),
                    t.count(refused),
                    t.count(cleared),
                    t.count(held)
                ),
                (1, 0, 1, 0)
            );
            assert_eq!(t.count("턴은 계속 진행돼요."), 0);
            let fresh = t.send("fresh8118");
            t.visible("fresh-ok8118").await;
            t.completed(&fresh).await;
            t.assert_bound_session().await;
            inputs.push("fresh8118");
            t.assert_inputs(&inputs);
            let turns = t.receipts("inputs");
            let last = turns.len() - 1;
            assert!(turns[last]["prompt"].as_str().unwrap().contains(starter));
            assert_ne!(turns[last]["session_id"], turns[last - 1]["session_id"]);
            assert_ne!(turns[last]["source"], turns[last - 1]["source"]);
            let source = turns[last]["source"].as_str().unwrap();
            assert!(
                std::fs::read_to_string(source)
                    .unwrap()
                    .contains("fresh8118")
            );
            assert_eq!(t.count("fresh-ok8118"), 1);
            assert_eq!(t.receipts("starts").len(), starts.len() + 1);
            t.restart().await;
            t.send("halt8118");
            t.blocked().await;
            t.send("!stop");
            t.until("provider received Escape", || {
                t.evidence.join("interrupted.json").is_file()
            })
            .await;
            t.visible("halt-ok8118").await;
            inputs.push("halt8118");
            t.assert_inputs(&inputs);
            let resumed = t.receipts("inputs");
            assert_eq!(resumed[last + 1]["session_id"], turns[last]["session_id"]);
            assert_eq!(t.receipts("starts").len(), starts.len() + 1);
            t.assert_no_tmux();
        }

        pub(crate) async fn thread_smoke(provider: &'static str, name: &str) {
            let t = Self::start_for(
                provider,
                name,
                json!({"thread9379":{"answer":"thread-ok9379"}}),
            )
            .await;
            t.mock.stall_message_read.store(THREAD_ID, Ordering::SeqCst);
            let event = t.send("thread9379");
            t.until("thread reply", || {
                t.count("thread-ok9379") > 0 || t.count("글을 전달하지 못해 원문을 보관했어요") > 0
            })
            .await;
            assert_eq!(
                t.count("thread-ok9379"),
                1,
                "{:?}",
                t.mock.visible_texts(THREAD_ID)
            );
            if name == "thread" {
                t.completed(&event).await;
            }
            t.assert_inputs(&["thread9379"]);
            assert_eq!(t.mock.stall_message_read.load(Ordering::SeqCst), 0);
        }

        pub(crate) async fn agy_clear_held_journal(restart: bool) {
            use crate::discord_mock::NoteAnswer;
            use adk_chat::services::chat::agy_delivery::unfinished_all;

            const CARD: &str = "undelivered-card9802";
            let mut t = Self::start_for(
                "antigravity",
                "agy-clear",
                json!({
                    "held9802":{"events":[{"thought":CARD},{"hold_tool":"parked9802"}]},
                    "fresh9802":{"answer":"accepted-fresh9802"}
                }),
            )
            .await;
            *t.mock.note_answer.lock().unwrap() = NoteAnswer::Refuse;
            let old = t.send("held9802");
            let posts = t.mock.channel_posts.clone();
            let card_post_attempts = || {
                posts
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(channel, text)| *channel == CHANNEL_ID && text.contains(CARD))
                    .count()
            };
            t.until(
                "403 left an unposted activity in the running turn's journal",
                || {
                    t.evidence.join("parked9802").is_file()
                        && card_post_attempts() > 0
                        && t.agy_journal(&old).is_some_and(|j| {
                            j["ended"].is_null()
                                && j["recorded"].is_null()
                                && j["live"]["cards"].as_array().is_some_and(|cards| {
                                    cards.iter().any(|card| {
                                        card["receipt"].is_null()
                                            && card["pending"]["attempt"] == "Prepared"
                                            && card["pending"]["payload"]
                                                .as_str()
                                                .is_some_and(|s| s.contains(CARD))
                                    })
                                })
                        })
                },
            )
            .await;
            let journal = t.agy_journal_path(&old);
            let pre_clear = restart.then(|| fs::read(&journal).unwrap());
            let clear = t.slash("clear", "fixture-agy-held-clear").await;
            assert!(clear.starts_with("대화 세션을 초기화했어요."), "{clear}");
            assert_eq!(t.agy_journal(&old).unwrap()["ended"], "Cleared");
            let root = t.root.path().to_owned();
            let unfinished = || unfinished_all(&root, CHANNEL_ID).unwrap();
            assert!(unfinished().is_empty());
            let attempts_at_clear = card_post_attempts();
            *t.mock.note_answer.lock().unwrap() = NoteAnswer::Create;

            if let Some(open_journal) = pre_clear {
                drop(t.server.take());
                let pool = sqlx::PgPool::connect(&t.database.url).await.unwrap();
                let still_bound = sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (SELECT 1 FROM sessions WHERE channel_id=$1
                     AND provider='antigravity' AND identity_kind='discord_channel'
                     AND (raw_provider_session_id IS NOT NULL OR claude_session_id IS NOT NULL
                          OR active_turn_nonce IS NOT NULL
                          OR hosted_execution->>'state' IN ('pending','bound')))",
                )
                .bind(CHANNEL_ID.to_string())
                .fetch_one(&pool)
                .await
                .unwrap();
                pool.close().await;
                assert!(
                    !still_bound,
                    "the cleared channel must have no live session"
                );
                let saved = t.agy_journal_path(&old);
                if saved != journal {
                    fs::rename(saved, &journal).unwrap();
                }
                fs::write(journal, open_journal).unwrap();
                assert!(matches!(unfinished().as_slice(), [turn] if !turn.sealed
                    && turn.lease.key.id.to_string() == old["d"]["id"].as_str().unwrap()));
                t.restart().await;
                t.until(
                    "boot discards the cleared channel's journal without new input",
                    || {
                        t.agy_journal(&old).is_some_and(|j| {
                            j["ended"] == "Cleared" && j["live"]["cards"] == json!([])
                        })
                    },
                )
                .await;
                assert!(unfinished().is_empty());
            }

            let next = t.send("fresh9802");
            t.visible("accepted-fresh9802").await;
            t.until("successor delivery complete", || {
                t.agy_journal(&next)
                    .is_some_and(|j| j["ended"] == "Complete")
            })
            .await;
            t.assert_inputs(&["held9802", "fresh9802"]);
            assert_eq!((t.count(CARD), t.count("accepted-fresh9802")), (0, 1));
            assert_eq!(card_post_attempts(), attempts_at_clear);
            assert!(unfinished().is_empty());
        }

        pub(crate) async fn agy_restart_mid_turn() {
            let mut t = Self::start_for(
                "antigravity",
                "agy-clear",
                json!({
                    "running8339":{"events":[{"hold_tool":"parked8339"}]},
                    "offline8339":{"answer":"offline-answer8339"},
                    "joined8339":{"answer":"joined-answer8339"}
                }),
            )
            .await;
            t.send("running8339");
            t.until("running tool", || t.evidence.join("parked8339").is_file())
                .await;
            t.server.take();
            t.seed_input(
                t.channel,
                discord_mock::history_message_json(t.mock.message_id(), "offline8339", false),
            );
            let booted = t.runtime_log().len();
            let log_path = t.root.path().join("logs/dcserver.stdout.log");
            let log_without_refusal = || {
                let log = fs::read_to_string(&log_path).unwrap();
                let refused = "agy previous output still has custody";
                assert!(!log.contains(refused), "{refused}");
                log
            };
            t.restart().await;
            t.until("boot recovery finished", || {
                log_without_refusal()[booted..]
                    .lines()
                    .any(|line| line.contains("Reconcile complete") && line.contains("antigravity"))
            })
            .await;
            t.expect_mailbox("restarted turn shown active", |mailbox| {
                mailbox["agent_turn_status"] == "active" && mailbox["has_cancel_token"] == true
            })
            .await;
            t.send("joined8339");
            t.until("new input joined the running turn", || {
                log_without_refusal();
                t.receipts("inputs")
                    .iter()
                    .any(|input| input["current"].as_str().unwrap().contains("joined8339"))
            })
            .await;
            assert_eq!(t.receipts("starts").len(), 1);
            let stop = t.slash("stop", "fixture-agy-restarted-stop").await;
            assert!(stop.starts_with("작업을 멈춰 달라고 요청했어요."), "{stop}");
            t.until("provider cancelled the running turn", || {
                t.evidence.join("cancelled.json").is_file()
            })
            .await;
            log_without_refusal();
        }

        pub(crate) async fn agy_owner_restart() {
            use crate::mock_support::{BOT_ID, discord_user_json};
            use adk_engine::services::turn_orchestrator::native_settlement::boot::ActivationRoot;

            let mut t = Self::start_for(
                "antigravity",
                "agy-owner-restart",
                json!({"wake9901": {"answer": "relay9901"}}),
            )
            .await;
            t.server.take();
            {
                let path = t.root.path();
                let command = adk_runtime::runtime_layout::credential_token_path(path, "command");
                fs::create_dir_all(command.parent().unwrap()).unwrap();
                fs::write(command, "fake-announce").unwrap();
                let owned =
                    adk_runtime::services::dcserver_singleton::acquire_for_tests(path).unwrap();
                let hash = adk_runtime::utils::discord::discord_token_hash("fake-claude");
                let root =
                    ActivationRoot::activate(&owned, path, &format!("antigravity/{hash}")).unwrap();
                drop(root.open(t.channel).unwrap());
                assert!(root.channels().unwrap().contains(&t.channel));
            }
            t.restart().await;
            let id = t.mock.message_id();
            let mut message =
                discord_mock::history_message_json(id, &format!("<@{BOT_ID}> wake9901"), true);
            message["author"] = discord_user_json(BOT_ID + 2, "announce", true);
            message["mentions"] = json!([discord_user_json(BOT_ID, "provider", true)]);
            t.dispatch_input(t.channel, message);
            let refusal = "글을 전달하지 못해 원문을 보관했어요";
            t.until("ACP reply after restart or retained-input notice", || {
                t.count("relay9901") > 0 || t.count(refusal) > 0
            })
            .await;
            assert_eq!(t.count(refusal), 0);
            assert_eq!(t.count("relay9901"), 1);
            t.assert_inputs(&["wake9901"]);
        }

        pub(crate) async fn idle_first_http_input() {
            Self::http_after_expiry("idle-first-http-retained", true).await;
            Self::http_after_expiry("idle-first-http", false).await;
        }

        async fn http_after_expiry(name: &str, retained: bool) {
            let mut t = Self::start(
                name,
                json!({
                    "warm9884": {"answer":"warm-done9884"},
                    "idle-http9884": {"answer":"idle-done9884"}
                }),
            )
            .await;
            let warm = t.send("warm9884");
            t.completed(&warm).await;
            t.until("warm turn closed", || t.summaries() == 1).await;
            t.expect_idle_queue_hold(false).await;
            t.restart_with(executable()).await;

            let pool = sqlx::PgPool::connect(&t.database.url).await.unwrap();
            let (id, cwd, session): (i64, String, String) = sqlx::query_as(
                "SELECT id, cwd, claude_session_id FROM sessions
                 WHERE identity_kind = 'discord_channel' AND provider = 'claude' AND channel_id = $1
                 AND status = 'idle' AND hosted_execution->>'state' = 'bound' AND cwd IS NOT NULL AND claude_session_id IS NOT NULL",
            )
            .bind(t.channel.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
            let project = cwd.replace(|c: char| !c.is_ascii_alphanumeric(), "-");
            let transcript = t
                .root
                .path()
                .join("claude-config/projects")
                .join(project)
                .join(format!("{session}.jsonl"));
            let expired =
                filetime::FileTime::from_unix_time(chrono::Utc::now().timestamp() - 8 * 86_400, 0);
            filetime::set_file_mtime(&transcript, expired).unwrap();
            let mismatched_cwd = t.root.path().join("data").to_str().unwrap().to_owned();
            assert_ne!(cwd, mismatched_cwd);
            assert_eq!(
                sqlx::query("UPDATE sessions SET cwd = $1 WHERE id = $2 AND cwd = $3")
                    .bind(&mismatched_cwd)
                    .bind(id)
                    .bind(&cwd)
                    .execute(&pool)
                    .await
                    .unwrap()
                    .rows_affected(),
                1
            );

            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let endpoint = t.health_url.strip_suffix("/api/health").unwrap();
            t.wake_watch("idle-http9884", "idle-first-http9884").await;
            t.visible("idle-done9884").await;
            t.until("HTTP turn completed", || t.summaries() == 2).await;
            let queued = client
                .get(format!(
                    "{endpoint}/api/channels/{}/queued-inputs?provider=claude",
                    t.channel
                ))
                .header(reqwest::header::ORIGIN, endpoint)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            assert_eq!(queued["count"], 0);
            assert_eq!(t.count("idle-done9884"), 1);
            t.assert_inputs(&["warm9884", "idle-http9884"]);
            let inputs = t.receipts("inputs");
            assert_eq!(inputs.len(), 2);
            assert_eq!(inputs[0]["session_id"], session);
            assert!(
                inputs[1]["session_id"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty())
            );
            if retained {
                assert_eq!(inputs[0]["pid"], inputs[1]["pid"]);
                assert_eq!(inputs[1]["session_id"], session);
            } else {
                assert_ne!(inputs[0]["pid"], inputs[1]["pid"]);
                assert_ne!(inputs[1]["session_id"], session);
            }
            pool.close().await;
        }

        pub(crate) async fn wake_watch(&self, prompt: &str, origin_id: &str) {
            let endpoint = self.health_url.strip_suffix("/api/health").unwrap();
            let reply = reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap()
                .post(format!("{endpoint}/api/agents/scenario/turn/start"))
                .header(reqwest::header::ORIGIN, endpoint)
                .json(&json!({
                    "channel_id":self.channel.to_string(),"prompt":prompt,"source":"wake-watch","origin_id":origin_id
                }))
                .send()
                .await
                .unwrap();
            let status = reply.status();
            let body = reply.text().await.unwrap();
            assert_eq!(status, reqwest::StatusCode::OK, "{body}");
        }

        async fn http_start_and_post(&self, answer: &str, new_session: bool) -> String {
            self.http_prompt("cold9747", "fixture-9747", answer, new_session)
                .await
        }

        async fn http_prompt(
            &self,
            prompt: &str,
            origin_id: &str,
            answer: &str,
            new_session: bool,
        ) -> String {
            let origin = self.health_url.strip_suffix("/api/health").unwrap();
            let mut request = json!({"channel_id":self.channel.to_string(),"prompt":prompt,"origin_id":origin_id});
            if new_session {
                request["new_session"] = json!(true);
            }
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let (status, body) = poll_within(
                async || {
                    self.assert_handled();
                    let sent = chrono::Utc::now();
                    let response = client
                        .post(format!("{origin}/api/agents/scenario/turn/start"))
                        .header(reqwest::header::ORIGIN, origin)
                        .json(&request)
                        .send()
                        .await
                        .unwrap();
                    let status = response.status();
                    let body: Value = response.json().await.unwrap();
                    if status == reqwest::StatusCode::SERVICE_UNAVAILABLE
                        && body["status"] == "thread_execution_unavailable"
                        && body["error"] == "thread_output_unready"
                        && body["retryable"] == true
                    {
                        return Err(body.to_string());
                    }
                    self.first_sent.get_or_init(|| sent);
                    Ok((status, body))
                },
                FAKE_E2E_WAIT_CAP,
                "HTTP turn/start",
            )
            .await
            .unwrap();
            assert_eq!(status, reqwest::StatusCode::OK, "{body}");
            assert_eq!(body["ok"], true);
            assert_eq!(body["channel_id"], request["channel_id"]);
            if new_session {
                assert_eq!(body["session_cleared"], true, "{body}");
            }
            let turn = body["turn_id"].as_str().unwrap();
            assert!(
                turn.starts_with(&format!("discord:{}:", self.channel)),
                "{body}"
            );
            self.visible(answer).await;
            assert_eq!(self.count(answer), 1);
            let events =
                fs::read_to_string(self.evidence.join("fake-discord-events.jsonl")).unwrap();
            let post = events
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .find(|row| {
                    row["event"]["channel"] == self.channel
                        && discord_mock::message_text(&row["event"]["post"]).contains(answer)
                })
                .expect("answer POST in requested channel");
            assert!(
                post["event"]["post"]["message_reference"].is_null(),
                "{post}"
            );
            turn.to_owned()
        }

        pub(crate) async fn discord_after_idle_new_session(name: &str) {
            let mut steps = json!({
                "cold9747":{"answer":"started9284","events":["user",{"hook":"UserPromptSubmit"},"answer",{"hook":"Stop"},"ready",{"wait":"release"},{"record":{"type":"system","subtype":"init"}},{"mark":"idle.json"}]},
                "followup9284":{"answer":"delivered9284"}
            });
            let thread = name == "new-thread";
            if thread {
                steps["alert9284"] = json!({"answer":"notified9284"});
                steps["upload9284"] = json!({"answer":"attached9284"});
                steps["http9284"] = json!({"answer":"accepted9284"});
            }
            let t = Self::start_with(
                "claude",
                name,
                json!({"steps":steps,"attachment_proxy":thread}),
                executable(),
            )
            .await;
            t.http_start_and_post("started9284", true).await;
            t.until("HTTP turn closed", || t.summaries() == 1).await;
            t.release();
            t.until("idle provider", || t.evidence.join("idle.json").is_file())
                .await;
            let event = t.send("followup9284");
            t.visible("delivered9284").await;
            let closed = |n: usize| t.summaries() == n;
            t.until("Discord turn closed", || closed(2)).await;
            t.assert_injection_delay(&event, "followup9284");
            let mut markers = vec!["cold9747", "followup9284"];
            let mut answers = vec!["delivered9284"];
            if thread {
                let mut alert =
                    discord_mock::history_message_json(t.mock.message_id(), "alert9284", true);
                alert["author"] =
                    crate::mock_support::discord_user_json(NOTIFY_BOT_ID, "notify", true);
                let alert = t.dispatch_input(t.channel, alert);
                t.visible("notified9284").await;
                t.until("bot turn closed", || closed(3)).await;
                t.assert_injection_delay(&alert, "alert9284");
                let mut message =
                    discord_mock::history_message_json(t.mock.message_id(), "upload9284", false);
                let url = "https://cdn.discordapp.com/attachments/9284/1/one.txt";
                message["attachments"] = json!([{"id":"940632600000060","filename":"one.txt","size":3,"url":url,"proxy_url":url}]);
                let upload = t.dispatch_input(t.channel, message);
                t.visible("attached9284").await;
                t.until("attachment turn closed", || closed(4)).await;
                t.assert_injection_delay(&upload, "upload9284");
                assert!(
                    t.receipts("inputs")[3]["prompt"]
                        .as_str()
                        .unwrap()
                        .contains("one.txt")
                );
                t.http_prompt("http9284", "fixture-9284", "accepted9284", false)
                    .await;
                t.until("HTTP follow-up closed", || closed(5)).await;
                markers.extend(["alert9284", "upload9284", "http9284"]);
                answers.extend(["notified9284", "attached9284", "accepted9284"]);
            }
            t.assert_inputs(&markers);
            let inputs = t.receipts("inputs");
            assert_eq!(inputs.len(), markers.len());
            assert!(
                inputs.iter().all(|input| input["pid"] == inputs[0]["pid"]),
                "{inputs:?}"
            );
            let events = fs::read_to_string(t.evidence.join("fake-discord-events.jsonl")).unwrap();
            let mut replies = Vec::new();
            for line in events.lines() {
                let row: Value = serde_json::from_str(line).unwrap();
                let event = &row["event"];
                if event["channel"] == t.channel && event["post"].is_object() {
                    let text = discord_mock::message_text(&event["post"]);
                    replies.extend(
                        answers
                            .iter()
                            .copied()
                            .filter(|answer| text.contains(*answer)),
                    );
                    assert!(
                        ![
                            "이 입력은",
                            "글을 보관했어요. 준비되면 자동으로 전달해요.",
                            "연결이 불안정해 글을 보관했어요",
                            "입력을 보류하고 있습니다"
                        ]
                        .iter()
                        .any(|notice| text.contains(notice)),
                        "{text}"
                    );
                }
            }
            assert_eq!(replies, answers);
            for answer in answers {
                assert_eq!(t.count(answer), 1, "{answer}");
            }
        }

        pub(crate) async fn idle_channel_http_start() {
            let t = Self::start(
                "idle-http",
                json!({
                    "cold9747":{"answer":"channel-ok9747"},
                    "next9747":{"answer":"followup-ok9747"}
                }),
            )
            .await;
            t.http_start_and_post("channel-ok9747", false).await;
            t.send("next9747");
            t.visible("followup-ok9747").await;
            t.assert_inputs(&["cold9747", "next9747"]);
        }

        pub(crate) async fn agy_thread_http_clear_twice() {
            let mut t = Self::start_for(
                "antigravity",
                "agy-clear",
                json!({
                    "first9747": {"answer":"first-ok9747"}, "second9747": {"answer":"second-ok9747"}
                }),
            )
            .await;
            t.channel = THREAD_ID;
            let pool = sqlx::PgPool::connect(&t.database.url).await.unwrap();
            let mut previous: Option<(String, String)> = None;
            for (prompt, answer) in [
                ("first9747", "first-ok9747"),
                ("second9747", "second-ok9747"),
            ] {
                let turn = t.http_prompt(prompt, prompt, answer, true).await;
                let event = json!({"d":{"id":turn.rsplit(':').next().unwrap()}});
                t.until("agy terminal delivered", || {
                    t.agy_journal(&event)
                        .is_some_and(|j| j["ended"] == "Complete")
                })
                .await;
                let (pane, session): (String, String) = sqlx::query_as("SELECT hosted_execution->'location'->>'pane_id', raw_provider_session_id FROM sessions WHERE channel_id=$1 AND provider=$2 AND identity_kind='discord_channel'")
                    .bind(THREAD_ID.to_string()).bind(t.provider).fetch_one(&pool).await.unwrap();
                let snapshot = t.snapshot();
                let panes = snapshot["terminals"].as_array().unwrap();
                assert!(panes.iter().any(|p| p["address"] == pane));
                assert!(!session.is_empty());
                if let Some((previous_pane, previous_session)) =
                    previous.replace((pane, session.clone()))
                {
                    assert!(panes.iter().all(|p| p["address"] != previous_pane));
                    assert_ne!(session, previous_session);
                }
            }
            t.assert_inputs(&["first9747", "second9747"]);
            pool.close().await;
        }

        pub(crate) async fn cold_thread_http_start() {
            let t = Self::start("new-thread", json!({"cold9747":{"answer":"thread-ok9747"}})).await;
            let thread = THREAD_ID.to_string();
            let pool = sqlx::PgPool::connect(&t.database.url).await.unwrap();
            assert!(
                !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (SELECT 1 FROM sessions WHERE channel_id = $1 OR thread_channel_id = $1)",
                )
                .bind(&thread)
                .fetch_one(&pool)
                .await
                .unwrap(),
                "the initial turn must target a thread without a sessions row"
            );
            assert!(t.receipts("inputs").is_empty());

            let turn = t.http_start_and_post("thread-ok9747", false).await;
            let (input, answer) = poll_within(
                async || {
                    t.assert_handled();
                    sqlx::query_as::<_, (String, String)>(
                        "SELECT user_message, assistant_message FROM transcript_records
                         WHERE turn_id = $1 AND channel_id = $2 AND provider = 'claude'
                           AND assistant_message <> ''",
                    )
                    .bind(&turn)
                    .bind(&thread)
                    .fetch_optional(&pool)
                    .await
                    .unwrap()
                    .ok_or_else(|| format!("pending Claude transcript for {turn}"))
                },
                FAKE_E2E_WAIT_CAP,
                "cold thread turn completion",
            )
            .await
            .unwrap();
            assert_eq!(input, "cold9747");
            assert_eq!(answer, "thread-ok9747");
            t.assert_inputs(&["cold9747"]);
            pool.close().await;
        }

        async fn use_default_node(&self) {
            let origin = self.health_url.strip_suffix("/api/health").unwrap();
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let node = poll_within(
                async || {
                    let request = client.get(format!("{origin}/api/cluster/nodes"));
                    let reply = request.header(reqwest::header::ORIGIN, origin).send().await;
                    let body: Value = reply.unwrap().json().await.unwrap();
                    let ready =
                        &body["nodes"][0]["execution_readiness"]["providers"][self.provider];
                    if ready["eligible"] != true {
                        return Err(ready.to_string());
                    }
                    Ok(body["nodes"][0].clone())
                },
                FAKE_E2E_WAIT_CAP,
                "ready default node",
            )
            .await
            .unwrap();
            assert_eq!(node["instance_id"], DEFAULT_HUB);
            assert!(node["capabilities"]["execution_capacity"].is_null());
            let reply = client
                .put(format!("{origin}/api/agents/scenario/execution-node"))
                .header(reqwest::header::ORIGIN, origin)
                .json(&json!({"default_node_id":node["instance_id"]}))
                .send()
                .await
                .unwrap();
            let status = reply.status();
            let body = reply.text().await.unwrap();
            assert_eq!(status, reqwest::StatusCode::OK, "{body}");
        }

        pub(crate) async fn agy_origins_with_channel_owner() {
            let channel_markers = [
                "chat13246",
                "phone13246",
                "imessage13246",
                "card13246",
                "handoff13246",
                "last13246",
            ];
            let thread_markers = [
                "talk13246",
                "pocket13246",
                "bubble13246",
                "button13246",
                "final13246",
            ];
            let markers = [&channel_markers[..], &thread_markers[..]].concat();
            let steps: serde_json::Map<String, Value> = markers
                .iter()
                .map(|marker| (marker.to_string(), json!({"answer":format!("ok-{marker}")})))
                .collect();
            let mut t = Self::start_for("antigravity", "default-node", json!(steps)).await;
            t.use_default_node().await;
            t.channel = CHANNEL_ID;
            let [chat, phone, imessage, card, handoff, last] = channel_markers;
            t.origins_reach_owner_once(
                [chat, phone, imessage, card, last],
                Some(handoff),
                ["channel-press", "channel-repress"],
            )
            .await;
            t.channel = THREAD_ID;
            t.origins_reach_owner_once(thread_markers, None, ["thread-press", "thread-repress"])
                .await;
            t.assert_inputs(&markers);
        }

        async fn origins_reach_owner_once(
            &self,
            [chat, phone, imessage, card, last]: [&str; 5],
            handoff: Option<&str>,
            [press, repress]: [&'static str; 2],
        ) {
            self.send(chat);
            self.answered_once(chat, 1).await;
            self.unauthorized_origins_refused().await;
            for (source, text, turns) in [("phone", phone, 2), ("imessage", imessage, 3)] {
                let body = self.human_input(source, USER_ID, text);
                let (status, accepted) = self.deliver_turn(&body).await;
                assert_eq!(status, reqwest::StatusCode::OK, "{source} {accepted}");
                self.answered_once(text, turns).await;
                let (status, replayed) = self.deliver_turn(&body).await;
                assert_eq!(status, reqwest::StatusCode::OK, "{source} {replayed}");
                assert!(accepted["turn_id"].is_string(), "{source} {accepted}");
                assert_eq!(replayed["turn_id"], accepted["turn_id"], "{source}");
            }
            let posted = self.post_button_card(card).await;
            self.press_card(press, &posted);
            self.answered_once(card, 4).await;
            self.press_card(repress, &posted);
            assert_eq!(
                self.component_reply(repress).await,
                "지금은 이 선택을 받을 수 없어요."
            );
            assert!(self.mock.slash.lock().unwrap()[press].reply.is_none());
            let mut turns = 4;
            if let Some(text) = handoff {
                turns += 1;
                let id = self.approve_handoff(text).await;
                self.approved_input(&id).await;
                self.answered_once(text, turns).await;
                self.approved_input(&id).await;
            }
            self.send(last);
            self.answered_once(last, turns + 1).await;
            for text in [chat, phone, imessage, card, last]
                .into_iter()
                .chain(handoff)
            {
                assert_eq!(self.count(&format!("ok-{text}")), 1, "{text}");
            }
        }

        async fn answered_once(&self, marker: &str, turns: usize) {
            let answer = format!("ok-{marker}");
            let refusal = || {
                self.runtime_log()
                    .lines()
                    .find(|line| line.contains("agy iMessage custody changed before handoff"))
                    .map(str::to_owned)
            };
            self.until(&format!("{marker} answered or refused"), || {
                self.count(&answer) > 0 || refusal().is_some()
            })
            .await;
            assert_eq!(refusal(), None, "{marker}");
            self.until(&format!("{marker} turn released"), || {
                self.completed_agy_turns() == turns
            })
            .await;
            assert_eq!(self.count(&answer), 1, "{marker}");
        }

        fn completed_agy_turns(&self) -> usize {
            let dir = self.agy_delivery_dir();
            [dir.clone(), dir.join("done")]
                .into_iter()
                .filter_map(|dir| fs::read_dir(dir).ok())
                .flatten()
                .filter_map(|entry| fs::read(entry.unwrap().path()).ok())
                .filter_map(|raw| serde_json::from_slice::<Value>(&raw).ok())
                .filter(|journal| journal["ended"] == "Complete")
                .count()
        }

        async fn unauthorized_origins_refused(&self) {
            let mut pressless = self.human_input("a2ui_card", USER_ID, "refused-card13246");
            pressless["origin_id"] = json!(format!("a2ui:{}:r1:0", "0".repeat(32)));
            let mut unfinished = self.human_input("handoff", USER_ID, "refused-handoff13246");
            unfinished["handoff_parent"] = json!(CHANNEL_ID);
            for (body, error) in [
                (
                    self.human_input("phone", USER_ID + 1, "refused-phone13246"),
                    "author_not_allowed",
                ),
                (
                    self.human_input("imessage", USER_ID + 1, "refused-imessage13246"),
                    "author_not_allowed",
                ),
                (pressless, "invalid_card_input"),
                (unfinished, "invalid_handoff"),
            ] {
                let (status, refused) = self.deliver_turn(&body).await;
                assert_eq!(status, reqwest::StatusCode::FORBIDDEN, "{body} {refused}");
                assert!(refused.to_string().contains(error), "{body} {refused}");
            }
        }

        fn human_input(&self, source: &str, author: u64, text: &str) -> Value {
            json!({
                "author_discord_user_id":author.to_string(),"source":source,
                "origin_id":format!("{source}-{}-{text}", self.channel),
                "channel_id":self.channel.to_string(),"provider":self.provider,"text":text
            })
        }

        async fn post_api(&self, path: &str, body: &Value) -> reqwest::Response {
            let origin = self.health_url.strip_suffix("/api/health").unwrap();
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            client
                .post(format!("{origin}{path}"))
                .header(reqwest::header::ORIGIN, origin)
                .json(body)
                .send()
                .await
                .unwrap()
        }

        async fn deliver_turn(&self, body: &Value) -> (reqwest::StatusCode, Value) {
            let reply = self
                .post_api("/api/agents/scenario/turn/deliver", body)
                .await;
            (reply.status(), reply.json().await.unwrap())
        }

        async fn post_button_card(&self, event: &str) -> Value {
            let card = json!({"version":"1.0","createSurface":{
                "surfaceId":"owner-card","catalogId":"https://openui.com/catalogs/channels",
                "components":[
                    {"component":"Card","id":"root","children":["go"]},
                    {"component":"Button","id":"go","child":"label","action":{"event":{"name":event}}},
                    {"component":"Text","id":"label","text":"Continue"}
                ]
            }});
            let body = json!({"channel_id":self.channel.to_string(),"card":card});
            let reply = self.post_api("/api/discord/card", &body).await;
            let (status, receipt) = (reply.status(), reply.text().await.unwrap());
            assert_eq!(status, reqwest::StatusCode::OK, "{receipt}");
            let channel = self.channel.to_string();
            let history = self.mock.history.lock().unwrap();
            let posted = history
                .iter()
                .rev()
                .find(|m| m["channel_id"] == channel && Self::card_button(m).is_some());
            posted.expect("posted button card").clone()
        }

        fn card_button(part: &Value) -> Option<&str> {
            if let Some(id) = part["custom_id"]
                .as_str()
                .filter(|id| id.starts_with("a2c:"))
            {
                return Some(id);
            }
            part["components"]
                .as_array()?
                .iter()
                .find_map(Self::card_button)
        }

        fn press_card(&self, token: &'static str, card: &Value) {
            let data = json!({"component_type":2,"custom_id":Self::card_button(card).unwrap()});
            self.press(token, card, data);
        }

        pub(crate) async fn held_setup_notice_disappears(resume: &'static str) {
            const NOTICE: &str = "AI가 켜지지 않아 글을 보관했어요.";
            let held = ["first9307", "second9307", "third9307", "fourth9307"];
            let steps: serde_json::Map<String, Value> = held
                .iter()
                .chain(&["next9307"])
                .map(|marker| (marker.to_string(), json!({"answer":format!("ok-{marker}")})))
                .collect();
            let name = if resume == "thread" {
                "new-thread"
            } else {
                "held-setup"
            };
            let mut t = Self::start_for("antigravity", name, json!(steps)).await;
            let agy = t.root.path().join("bin/agy");
            let working = fs::read_to_string(&agy).unwrap();
            let refusal = "\nimport sys\nif 'acp' in sys.argv:\n    open(sys.argv[0] + '.failed', 'a').write('x')\n    sys.exit(1)\n";
            fs::write(&agy, working.replacen('\n', refusal, 1)).unwrap();
            let failures = || fs::metadata(agy.with_extension("failed")).map_or(0, |m| m.len());
            let mut last = Value::Null;
            for marker in held {
                let before = failures();
                last = t.send(marker);
                t.until("failed agy start", || failures() > before).await;
            }
            t.visible(NOTICE).await;
            let mock = t.mock.clone();
            let shown = || -> Vec<Value> {
                let history = mock.history.lock().unwrap();
                let shown = history
                    .iter()
                    .filter(|m| discord_mock::message_text(m).contains(NOTICE));
                shown.cloned().collect()
            };
            let notices = shown();
            assert_eq!(notices.len(), 1, "{notices:?}");
            assert_eq!(notices[0]["channel_id"], t.channel.to_string());
            assert_eq!(
                Self::card_button(&notices[0]).unwrap(),
                format!("a2c:resend:{}", last["d"]["id"].as_str().unwrap())
            );
            assert!(t.receipts("inputs").is_empty());

            fs::write(&agy, working).unwrap();
            let mut expected = held.to_vec();
            match resume {
                "button" => {
                    let reply = t.press_card("resend9307", &notices[0]).await;
                    assert_eq!(reply, "선택을 기록했어요.");
                }
                "restart" => t.restart().await,
                _ => {
                    t.send("next9307");
                    expected.push("next9307");
                }
            }
            t.until("every held input answered", || {
                expected.iter().all(|m| t.count(&format!("ok-{m}")) > 0)
            })
            .await;
            poll_within(
                async || {
                    t.assert_handled();
                    let left = shown();
                    left.is_empty().then_some(()).ok_or(format!("{left:?}"))
                },
                Duration::from_secs(20),
                "held notice removed after the answer",
            )
            .await
            .unwrap();
            let prompts: String = t
                .receipts("inputs")
                .iter()
                .map(|input| input["current"].as_str().unwrap().to_owned())
                .collect();
            let order: Vec<_> = expected
                .iter()
                .map(|m| {
                    assert_eq!(prompts.matches(m).count(), 1, "{m} {prompts}");
                    assert_eq!(t.count(&format!("ok-{m}")), 1, "{m}");
                    prompts.find(m)
                })
                .collect();
            assert!(order.is_sorted(), "{prompts}");
            if t.channel == THREAD_ID {
                assert!(t.mock.visible_texts(CHANNEL_ID).is_empty());
            }
        }

        async fn approve_handoff(&self, text: &str) -> String {
            let id = format!("handoff:{}", "13246abc".repeat(8));
            let mut body = self.human_input("handoff", USER_ID, text);
            body["origin_id"] = json!(id);
            body["handoff_parent"] = json!(CHANNEL_ID);
            let pool = sqlx::PgPool::connect(&self.database.url).await.unwrap();
            sqlx::query(
                "INSERT INTO kv_meta(setting_name,scope_key,value) VALUES ('approved',$1,$2)",
            )
            .bind(&id)
            .bind(json!(["scenario", body]).to_string())
            .execute(&pool)
            .await
            .unwrap();
            pool.close().await;
            id
        }

        async fn approved_input(&self, id: &str) {
            let reference = json!({"kind":"handoff","id":id});
            let reply = self
                .post_api("/api/internal/approved-input", &reference)
                .await;
            assert_eq!(reply.status(), reqwest::StatusCode::NO_CONTENT);
        }

        pub(crate) async fn default_node_new_thread() {
            let t = Self::start(
                "default-node",
                json!({"fresh8115":{"answer":"fresh-ok8115"}}),
            )
            .await;
            t.use_default_node().await;

            let first = t.send("fresh8115");
            t.visible("fresh-ok8115").await;
            t.completed(&first).await;
            assert_eq!(t.count("fresh-ok8115"), 1);
            t.assert_inputs(&["fresh8115"]);
            assert_eq!(t.receipts("starts").len(), 1);
        }

        pub(crate) async fn refused_thread() {
            let t = Self::start(
                "missing-workspace",
                json!({
                    "refused8118": {"answer":"unexpected8118"},
                    "next8118": {"answer":"accepted8118"}
                }),
            )
            .await;
            let notice = "글을 전달하지 못해 원문을 보관했어요";
            let refused = t.send("refused8118");
            t.visible(notice).await;
            fs::create_dir(t.root.path().join("offline")).unwrap();
            t.mock.dispatch.send(refused).unwrap();
            t.send("next8118");
            t.visible("accepted8118").await;
            assert_eq!(t.count("accepted8118"), 1);
            t.assert_inputs(&["next8118"]);
            assert!(
                t.receipts("inputs")
                    .iter()
                    .all(|input| !input["prompt"].as_str().unwrap().contains("refused8118"))
            );
            assert_eq!(t.count(notice), 1);
            assert_eq!(t.count("session turn refused"), 0);
        }

        pub(crate) async fn replay_bundle(
            kind: &'static str,
            name: &str,
            bundle: &str,
        ) -> (Self, Vec<Value>) {
            let bundle: Value = serde_json::from_str(bundle).unwrap();
            let t = Self::start_with(kind, name, bundle.clone(), executable()).await;
            let mut events: Vec<Value> = Vec::new();
            let mut start = tokio::time::Instant::now();
            for row in bundle["inputs"].as_array().unwrap() {
                if let Some(text) = row["after_text"].as_str() {
                    t.visible(text).await;
                    start = tokio::time::Instant::now();
                }
                let at = Duration::from_millis(row["at_ms"].as_u64().unwrap());
                tokio::time::sleep_until(start + at).await;
                if let Some(index) = row["redeliver"].as_u64() {
                    t.mock
                        .dispatch
                        .send(events[index as usize].clone())
                        .unwrap();
                } else {
                    events.push(t.send(row["message"].as_str().unwrap()));
                }
                start = tokio::time::Instant::now();
            }
            (t, events)
        }

        pub(crate) fn reaction_changes(&self, event: &Value) -> Vec<(bool, String)> {
            let id = event["d"]["id"].as_str().unwrap();
            let prefix = format!("/messages/{id}/reactions/");
            let mut changes = Vec::new();
            let events =
                fs::read_to_string(self.evidence.join("fake-discord-events.jsonl")).unwrap();
            for row in events
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            {
                let event = &row["event"];
                let Some(encoded) = event["uri"]
                    .as_str()
                    .and_then(|uri| uri.split_once(&prefix))
                    .and_then(|(_, tail)| tail.strip_suffix("/@me"))
                else {
                    continue;
                };
                let emoji = url::form_urlencoded::parse(encoded.as_bytes())
                    .next()
                    .unwrap()
                    .0
                    .into_owned();
                if event["method"] == "PUT" {
                    changes.push((true, emoji));
                } else if event["method"] == "DELETE" {
                    changes.push((false, emoji));
                }
            }
            changes
        }

        pub(crate) fn reactions(&self, event: &Value) -> std::collections::BTreeSet<String> {
            let mut visible = std::collections::BTreeSet::new();
            for (added, emoji) in self.reaction_changes(event) {
                if added {
                    visible.insert(emoji);
                } else {
                    visible.remove(&emoji);
                }
            }
            visible
        }

        pub(crate) async fn completed(&self, event: &Value) {
            self.until("completion reaction", || {
                self.reactions(event).contains("✅")
            })
            .await;
        }

        pub(crate) async fn upgrade_completed(&self, event: &Value) {
            poll_within(
                async || {
                    self.assert_handled();
                    let done = self.reactions(event).contains("✅");
                    let busy = self.reactions(event).contains("⏳");
                    if !done || busy {
                        return Err(format!("done={done} busy={busy}"));
                    }
                    Ok(())
                },
                FAKE_E2E_WAIT_CAP,
                "upgraded turn completion",
            )
            .await
            .unwrap();
        }

        pub(crate) fn send(&self, marker: &str) -> Value {
            self.send_to(self.channel, marker)
        }

        pub(crate) fn send_to(&self, channel: u64, marker: &str) -> Value {
            let message = discord_mock::history_message_json(self.mock.message_id(), marker, false);
            self.dispatch_input(channel, message)
        }

        pub(crate) fn send_to_as(
            &self,
            channel: u64,
            author_id: u64,
            author_name: &str,
            marker: &str,
        ) -> Value {
            let mut message =
                discord_mock::history_message_json(self.mock.message_id(), marker, false);
            message["author"] = discord_mock::discord_user_json(author_id, author_name, false);
            self.dispatch_input(channel, message)
        }

        fn dispatch_input(&self, channel: u64, message: Value) -> Value {
            let event = self.seed_input(channel, message);
            self.mock.dispatch.send(event.clone()).unwrap();
            event
        }

        fn seed_input(&self, channel: u64, mut message: Value) -> Value {
            let now = chrono::Utc::now();
            self.first_sent.get_or_init(|| now);
            message["channel_id"] = json!(channel.to_string());
            message["timestamp"] = json!(now);
            message["guild_id"] = json!(GUILD_ID.to_string());
            self.mock.seed_history_message(message.clone());
            json!({"op":0,"t":"MESSAGE_CREATE","d":message})
        }

        pub(crate) fn agy_delivery_dir(&self) -> PathBuf {
            self.root
                .path()
                .join("o_store")
                .join(self.channel.to_string())
                .join("agy-delivery")
                .join(self.provider)
        }

        fn agy_journal_path(&self, event: &Value) -> PathBuf {
            let name = format!("{}.json", event["d"]["id"].as_str().unwrap());
            let dir = self.agy_delivery_dir();
            let active = dir.join(&name);
            let done = dir.join("done").join(&name);
            if active.is_file() || !done.is_file() {
                active
            } else {
                done
            }
        }

        pub(crate) fn agy_journal(&self, event: &Value) -> Option<Value> {
            serde_json::from_slice(&fs::read(self.agy_journal_path(event)).ok()?).ok()
        }

        fn interaction(&self, token: &'static str, original: Option<Value>) -> (u64, u64) {
            let bot = discord_mock::BOT_ID + u64::from(self.provider == "codex");
            let interaction = self.mock.message_id();
            assert!(
                self.mock
                    .slash
                    .lock()
                    .unwrap()
                    .insert(
                        token,
                        discord_mock::SlashExchange {
                            bot,
                            interaction,
                            channel: self.channel,
                            deferred: false,
                            reply: None,
                            original,
                        }
                    )
                    .is_none()
            );
            (bot, interaction)
        }

        pub(crate) async fn model_component(
            &self,
            token: &'static str,
            card: &Value,
            data: Value,
        ) -> Value {
            self.press(token, card, data);
            self.component_reply(token).await;
            self.mock.slash.lock().unwrap()[token]
                .original
                .clone()
                .unwrap()
        }

        fn press(&self, token: &'static str, card: &Value, data: Value) {
            let (bot, id) = self.interaction(token, Some(card.clone()));
            self.mock.dispatch.send(json!({"op":0,"t":"INTERACTION_CREATE","d":{
                "id":id.to_string(),"application_id":bot.to_string(),"guild_id":GUILD_ID.to_string(),
                "type":3,"channel_id":self.channel.to_string(),"data":data,
                "member":{"user":discord_mock::discord_user_json(USER_ID,"queue-user",false),
                          "roles":[],"deaf":false,"mute":false,"flags":0,"permissions":"274877909056"},
                "token":token,"version":1,"locale":"ko","entitlements":[],"attachment_size_limit":10485760,"message":card
            }})).unwrap();
        }

        async fn component_reply(&self, token: &'static str) -> String {
            let reply = || self.mock.slash.lock().unwrap()[token].reply.clone();
            self.until("component reply", || reply().is_some()).await;
            reply().unwrap()
        }

        pub(crate) async fn slash(&self, command: &str, token: &'static str) -> String {
            assert_eq!(self.channel, CHANNEL_ID);
            let (bot, interaction) = self.interaction(token, None);
            let command_id = match command {
                "stop" => 98021,
                "clear" => 98022,
                "model" => 8688,
                _ => panic!("unexpected slash command"),
            };
            self.mock
                .dispatch
                .send(json!({"op":0,"t":"INTERACTION_CREATE","d":{
                    "id":interaction.to_string(),"application_id":bot.to_string(),
                    "guild_id":GUILD_ID.to_string(),"type":2,"channel_id":self.channel.to_string(),
                    "channel":discord_mock::guild_channel_json(self.channel,"scenario"),
                    "data":{"id":command_id.to_string(),"name":command,"type":1,"options":[]},
                    "member":{"user":discord_mock::discord_user_json(USER_ID,"queue-user",false),
                              "roles":[],"deaf":false,"mute":false,"flags":0},
                    "token":token,"version":1,"locale":"ko","guild_locale":"ko","entitlements":[],
                    "attachment_size_limit":10485760
                }}))
                .unwrap();
            let reply = || self.mock.slash.lock().unwrap()[token].reply.clone();
            self.until("slash reply", || reply().is_some()).await;
            reply().unwrap()
        }

        pub(crate) async fn auto_gate_fixture(name: &str, enabled: bool, script: Value) -> Self {
            Self::auto_gate_fixture_with(name, enabled, script, |_| {}, |_| {}).await
        }

        pub(crate) async fn auto_gate_fixture_with(
            name: &str,
            enabled: bool,
            script: Value,
            configure_yaml: impl FnOnce(&mut Value),
            configure_mock: impl FnOnce(&DiscordMockState),
        ) -> Self {
            let mut test = Self::configured(name, "codex", None, |_| {}).await;
            let r = test.root.path();
            fs::set_permissions(r, fs::Permissions::from_mode(0o700)).unwrap();
            let path = r.join("agentdesk.yaml");
            let mut config: Value = serde_yaml::from_slice(&fs::read(&path).unwrap()).unwrap();
            config["config_hot_reload"] = json!(false);
            config["agents"][0]["channels"]["codex"]["model"] = json!("gpt-5-codex");
            config["agents"][0]["channels"]["codex"]["reasoning_effort"] = json!("medium");
            configure_yaml(&mut config);
            fs::write(path, serde_yaml::to_string(&config).unwrap()).unwrap();

            let catalog = json!({"models":[
                {"slug":"gpt-5-codex","display_name":"Fixture usual","visibility":"list",
                    "supported_reasoning_levels":[{"effort":"medium"}]},
                {"slug":"gpt-6.3-astra","display_name":"Fixture picked","visibility":"list",
                    "supported_reasoning_levels":[{"effort":"high"}]}
            ]});
            for home in [r.join("home/.codex"), r.join("codex-home")] {
                fs::create_dir_all(&home).unwrap();
                fs::write(home.join("models_cache.json"), catalog.to_string()).unwrap();
                let auth = home.join("auth.json");
                fs::write(
                    &auth,
                    json!({"tokens":{"access_token":"fake-codex-login"}}).to_string(),
                )
                .unwrap();
                fs::set_permissions(&auth, fs::Permissions::from_mode(0o600)).unwrap();
            }
            let control = json!({"steps":script, "endpoint":test.health_url.strip_suffix("/api/health").unwrap(),
                "agentdesk":executable().canonicalize().unwrap()});
            fs::write(test.evidence.join("script.json"), control.to_string()).unwrap();
            test.decision_fixture = Some(enabled);
            *test.mock.decision_fixture.lock().unwrap() =
                Some(discord_mock::DecisionFixture::Answer);
            configure_mock(&test.mock);
            test
        }

        pub(crate) async fn wait_channel_ready(&self, channel: u64) {
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let channel = channel.to_string();
            poll_within(
                async || {
                    self.assert_handled();
                    let health = client
                        .get(format!("{}/detail", self.health_url))
                        .header(
                            reqwest::header::ORIGIN,
                            self.health_url.strip_suffix("/api/health").unwrap(),
                        )
                        .send()
                        .await
                        .map_err(|e| e.to_string())?
                        .json::<Value>()
                        .await
                        .map_err(|e| e.to_string())?;
                    let writers = &health["tui_o_writer_readiness"];
                    if writers.as_array().is_some_and(|rows| {
                        rows.iter().any(|row| {
                            row["channel_id"] == channel
                                && row["provider"] == self.provider
                                && row["accepts"] == true
                        })
                    }) {
                        Ok(())
                    } else {
                        Err(format!("waiting for {channel} intake: {writers}"))
                    }
                },
                FAKE_E2E_WAIT_CAP,
                "channel readiness",
            )
            .await
            .unwrap();
        }

        pub(crate) async fn auto_gate_capacity(&self) {
            let origin = self.health_url.strip_suffix("/api/health").unwrap();
            let now = chrono::Utc::now().timestamp_millis();
            let reply = reqwest::Client::builder().no_proxy().build().unwrap()
                .post(format!("{origin}/api/rate-limits/ingest"))
                .json(&json!({"provider":"codex","profile_id":"default",
                    "available":true, "observed_at_millis":now,"captured_at_millis":now,
                    "windows":[{"key":"session","remaining_pct":90.0,"resets_at_millis":now+3600000},
                               {"key":"weekly","remaining_pct":90.0,"resets_at_millis":now+3600000}]}))
                .send().await.unwrap();
            assert_eq!(reply.status(), reqwest::StatusCode::NO_CONTENT);
        }

        pub(crate) async fn rejected_auto_gate(
            &self,
            alter: impl FnOnce(&mut Command),
            reason: &str,
        ) {
            let mut cmd = self.server_command(executable());
            alter(&mut cmd);
            let log_path = self.evidence.join("dcserver.stderr.log");
            let previous = fs::metadata(&log_path).map_or(0, |meta| meta.len()) as usize;
            let mut process = Process(cmd.spawn().unwrap());
            self.until("fake decision startup rejection", || {
                process.0.try_wait().unwrap().is_some_and(|status| {
                    assert!(!status.success());
                    true
                })
            })
            .await;
            let log = fs::read(log_path).unwrap();
            let current = String::from_utf8_lossy(&log[previous..]);
            assert!(current.contains(reason), "{current}");
        }

        pub(crate) async fn start(name: &str, script: Value) -> Self {
            Self::start_for("claude", name, script).await
        }

        pub(crate) async fn start_for(kind: &'static str, name: &str, steps: Value) -> Self {
            Self::start_with(kind, name, json!({"steps":steps}), executable()).await
        }

        pub(crate) async fn start_with(
            kind: &'static str,
            name: &str,
            control: Value,
            binary: PathBuf,
        ) -> Self {
            Self::start_configured(kind, name, control, binary, None).await
        }

        pub(crate) async fn start_agy_translation(
            steps: Value,
            endpoint: std::net::SocketAddr,
        ) -> Self {
            Self::start_configured(
                "antigravity",
                "agy-thinking-translate",
                json!({"steps":steps}),
                executable(),
                Some(endpoint),
            )
            .await
        }

        async fn start_configured(
            kind: &'static str,
            name: &str,
            mut control: Value,
            binary: PathBuf,
            endpoint: Option<std::net::SocketAddr>,
        ) -> Self {
            let mut test = Self::configured(name, kind, endpoint, |_| {}).await;
            if control.get("attachment_proxy") == Some(&Value::Bool(true)) {
                use std::io::{BufRead, BufReader};
                let mut proxy = Process(
                    test.command("/usr/bin/python3".into(), "attachment")
                        .args(["-c", include_str!("attachment_proxy.py")])
                        .stdout(Stdio::piped())
                        .spawn()
                        .unwrap(),
                );
                let mut line = String::new();
                BufReader::new(proxy.0.stdout.take().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let (port, cert) = line.trim().split_once(' ').expect("attachment proxy ready");
                test.attachment_proxy =
                    Some((proxy, format!("http://127.0.0.1:{port}"), cert.into()));
            }
            control["endpoint"] = json!(test.health_url.strip_suffix("/api/health").unwrap());
            control["agentdesk"] = json!(binary.canonicalize().unwrap());
            fs::write(test.evidence.join("script.json"), control.to_string()).unwrap();
            test.restart_with(binary).await;
            if matches!(
                name,
                "thread" | "new-thread" | "default-node" | "upgrade-thread" | "missing-workspace"
            ) {
                test.channel = THREAD_ID;
            }
            test
        }

        pub(crate) async fn failed_clear_then_completion() {
            let t = Self::start("active-clear", json!({
                "held10184":{"answer":"finished10184","events":["user",{"hook":"UserPromptSubmit"},{"stream":"running10184"},{"wait":"release"},"answer",{"hook":"Stop"},"ready"]},
                "next10184":{"answer":"fresh10184"}
            })).await;
            let event = t.send("held10184");
            t.until("active provider and hourglass", || {
                t.evidence.join("streaming.json").is_file() && t.reactions(&event).contains("⏳")
            })
            .await;
            let socket = t.root.path().join("run/hc.sock");
            let permissions = socket.metadata().unwrap().permissions();
            fs::set_permissions(&socket, fs::Permissions::from_mode(0o0)).unwrap();
            let failure = t.slash("clear", "fixture-refused-clear").await;
            fs::set_permissions(&socket, permissions).unwrap();
            assert!(failure.contains("현재 턴이 계속 실행 중"), "{failure}");
            t.release();
            t.visible("finished10184").await;
            t.upgrade_completed(&event).await;
            t.expect_idle_queue_hold(false).await;
            let cleared = t.slash("clear", "fixture-retry-clear").await;
            assert!(
                cleared.starts_with("대화 세션을 초기화했어요."),
                "{cleared}"
            );
            let next = t.send("next10184");
            t.visible("fresh10184").await;
            t.completed(&next).await;
            t.assert_inputs(&["held10184", "next10184"]);
        }

        pub(crate) async fn clear_active_turn(provider: &'static str, thread: bool) {
            let name = if thread { "new-thread" } else { "active-clear" };
            let t = Self::start_for(
                provider, name, json!({
                    "held10184":{"answer":"old10184","events":["user",{"hook":"UserPromptSubmit"},{"stream":"running10184"},{"wait":"release"},"answer",{"hook":"Stop"},"ready"]},
                    "next10184":{"answer":"fresh10184","events":["user",{"hook":"UserPromptSubmit"},"interrupt","answer",{"hook":"Stop"},"ready"]}
                })
            ).await;
            let sent = std::time::Instant::now();
            let event = t.send("held10184");
            t.until("active provider and hourglass", || {
                t.evidence.join("streaming.json").is_file() && t.reactions(&event).contains("⏳")
            })
            .await;
            let cleared = "대화 세션을 초기화했어요.";
            if thread {
                t.send("!clear");
                t.visible(cleared).await;
            } else {
                if provider == "claude" {
                    assert!(
                        sent.elapsed() < Duration::from_secs(5),
                        "late clear at {:?}",
                        sent.elapsed()
                    );
                }
                let reply = t.slash("clear", "fixture-active-clear").await;
                assert!(reply.starts_with(cleared), "{reply}");
            }
            t.until("cleared original hourglass", || {
                !t.reactions(&event).contains("⏳")
            })
            .await;
            let starts = t.receipts("starts");
            assert_eq!(starts.len(), 1);
            assert!(
                !t.snapshot()["terminals"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|pane| pane["labels"]["adk_op"] == starts[0]["nonce"])
            );
            t.send("next10184");
            t.blocked().await;
            if thread {
                t.send("!stop");
            } else {
                t.slash("stop", "fixture-active-stop").await;
            }
            t.until("provider received Escape", || {
                t.evidence.join("interrupted.json").is_file()
            })
            .await;
            t.visible("fresh10184").await;
            t.assert_inputs(&["held10184", "next10184"]);
            let inputs = t.receipts("inputs");
            assert_eq!(inputs.len(), 2);
            assert_ne!(inputs[0]["session_id"], inputs[1]["session_id"]);
            assert_eq!(inputs[1]["seq"], 1);
            assert!(
                !t.reaction_changes(&event)
                    .iter()
                    .any(|(added, emoji)| *added && emoji == "✅")
            );
            assert_eq!(t.count("old10184"), 0);
            assert_eq!(t.count("fresh10184"), 1);
        }

        pub(crate) async fn clear_after_receipt(provider: &'static str, via_api: bool) {
            let mut test = Self::start_for(
                provider,
                "clear",
                json!({
                    "held9054":{"answer":"old9054","events":["user",{"hook":"UserPromptSubmit"},{"stream":"running9054"},{"wait":"release"},"answer",{"hook":"Stop"},"ready"]},
                    "next9054":{"answer":"fresh9054"}
                }),
            )
            .await;
            test.send("held9054");
            test.until("streaming", || {
                test.evidence.join("streaming.json").is_file()
            })
            .await;
            test.restart().await;
            if via_api {
                let origin = test.health_url.strip_suffix("/api/health").unwrap();
                let response = reqwest::Client::builder()
                    .no_proxy()
                    .build()
                    .unwrap()
                    .post(format!("{origin}/api/channels/{}/clear", test.channel))
                    .header(reqwest::header::ORIGIN, origin)
                    .json(&json!({"provider":provider,"reason":"restart clear regression"}))
                    .send()
                    .await
                    .unwrap();
                let status = response.status();
                let body: Value = response.json().await.unwrap();
                assert_eq!(status, reqwest::StatusCode::OK, "{body}");
                assert_eq!(body["cleared"], true, "{body}");
            } else {
                test.send("!clear");
            }
            test.visible("대화 세션을 초기화했어요.").await;
            assert!(
                !test
                    .runtime_log()
                    .contains("native turn receipt conflicts with stored execution")
            );
            test.send("next9054");
            test.visible("fresh9054").await;
            test.assert_inputs(&["held9054", "next9054"]);
            let inputs = test.receipts("inputs");
            let [prior, fresh] = inputs.as_slice() else {
                panic!("expected one input per session, got {inputs:?}");
            };
            assert_ne!(prior["session_id"], fresh["session_id"]);
            assert_eq!(fresh["seq"], 1);
            assert_eq!(test.count("fresh9054"), 1);
            assert_eq!(test.count("old9054"), 0);
        }

        async fn retain_prior_execution(
            &self,
            queue: &std::path::Path,
            namespace: &str,
            mut target: Value,
        ) {
            use adk_engine::services::turn_orchestrator::{
                ChannelMailboxRegistry,
                native_settlement::{
                    AttemptId, Command, Disposition, EffectCapture, EffectReason, Outcome,
                    boot::ActivationRoot,
                },
            };
            let path = self.root.path();
            let _root = crate::config::set_agentdesk_root_for_test(path);
            let owned = adk_runtime::services::dcserver_singleton::acquire_for_tests(path).unwrap();
            let root = ActivationRoot::activate(&owned, path, namespace).unwrap();
            let mut store = root.open(self.channel).unwrap();
            let mailbox = ChannelMailboxRegistry::default()
                .handle(adk_runtime::domain::ids::ChannelId::new(self.channel));
            mailbox
                .v2_adopt(queue.to_owned(), namespace.to_owned())
                .await
                .unwrap();
            target["execution_nonce"] = json!("previous-execution");
            for n in 0..6 {
                let message = self.mock.message_id();
                let channel = self.channel;
                let attempt = serde_json::from_value(json!({
                    "nonce":format!("held-{n}"), "provider":"codex", "target":target,
                    "source":{"kind":"pre_source"}
                }))
                .unwrap();
                let (key, item) = mailbox
                    .v2_request(move |slot| {
                        let owner = slot.as_mut().unwrap();
                        let item = serde_json::from_value(json!({
                            "author_id":USER_ID,"message_id":message,"channel_id":channel,
                            "text":format!("prior9054-{n}"),"queued_generation":1
                        }))
                        .unwrap();
                        assert!(owner.enqueue(&item)?);
                        let key = owner
                            .reserve_unit(attempt, |item| Some(("a".into(), item.text.clone())))?;
                        Ok((key, item))
                    })
                    .await
                    .unwrap();
                store
                    .with_first_key(
                        store.settlement().epoch(),
                        &mailbox,
                        &key,
                        &item,
                        |_, _, _| (),
                    )
                    .await
                    .unwrap();
                let id = AttemptId {
                    namespace: namespace.to_owned(),
                    key: key.attempt.nonce.clone(),
                };
                store.retain_native_custody(&mailbox, &id).await.unwrap();
                if n >= 2 {
                    let proof = (n == 2).then(|| {
                        let mut ticket = json!(store.native_ticket(&id).unwrap());
                        ticket["source"] = json!({
                            "target":target, "provider":"codex", "session_id":"prior9054",
                            "transcript":path.join("prior9054.jsonl"), "file":[1,2], "offset":0
                        });
                        json!({"evidence":{"namespace":namespace,"ticket":ticket,
                            "range":[0,1],"disposition":"withdrawn_not_executed"},
                            "transcript_digest":null})
                    });
                    store
                        .publish_effect(
                            id,
                            Command::CommitOutcome(if n == 2 {
                                Outcome {
                                    disposition: Disposition::Withdrawn,
                                    range: Some([0, 1]),
                                }
                            } else {
                                Outcome {
                                    disposition: Disposition::Transferred,
                                    range: None,
                                }
                            }),
                            EffectCapture {
                                row: None,
                                proof,
                                joined: vec![],
                                origins: vec![],
                                confirmed_at: chrono::Utc::now(),
                                reason: EffectReason::Outcome,
                            },
                        )
                        .await
                        .unwrap();
                }
            }
        }

        pub(crate) async fn clear_settled_native_held() {
            use adk_runtime::utils::discord::discord_token_hash;

            let mut test = Self::start_for(
                "codex",
                "clear",
                json!({
                    "held9054":{"answer":"old9054","events":["user",{"hook":"UserPromptSubmit"},{"stream":"working9054","modal":true},{"wait":"release","modal":true},"answer",{"hook":"Stop"},"ready"]},
                    "next9054":{"answer":"fresh9054"}
                }),
            )
            .await;
            let event = test.send("held9054");
            let id = event["d"]["id"].as_str().unwrap().parse::<u64>().unwrap();
            let hash = discord_token_hash("fake-codex");
            let root = test.root.path();
            let queue = root.join(format!(
                "runtime/discord_pending_queue/codex/{hash}/{}.json",
                test.channel
            ));
            let settlement = root.join(format!(
                "runtime/native-settlement/codex~{hash}/{}.json",
                test.channel
            ));
            let read = |path: &std::path::Path| -> Option<Value> {
                serde_json::from_slice(&fs::read(path).ok()?).ok()
            };
            let mut retained = None;
            test.blocked().await;
            test.until("native-held original", || {
                retained = read(&queue).and_then(|snapshot| {
                    snapshot["retained_inputs"]
                        .as_array()?
                        .iter()
                        .find(|entry| {
                            entry["input"]["identity"]["primary"] == id
                                && entry["input"]["phase"] == "may_have_sent"
                                && entry["reason"]["kind"] == "unconfirmed"
                                && entry["disposition"] == "native_held"
                        })
                        .cloned()
                });
                retained.is_some()
            })
            .await;
            let retained = retained.unwrap();
            let nonce = &retained["input"]["attempt"]["nonce"];
            assert!(nonce.as_str().is_some_and(|value| !value.is_empty()));
            test.release();
            test.visible("old9054").await;
            test.completed(&event).await;
            test.until("settled receipt and empty queue", || {
                read(&settlement).is_some_and(|record| {
                    record["state"]["attempts"]
                        .as_array()
                        .is_some_and(|attempts| {
                            attempts.iter().any(|attempt| {
                                &attempt[0]["key"] == nonce
                                    && attempt[1]["phase"]["Retired"]["disposition"] == "Executed"
                            }) && attempts.iter().all(|attempt| {
                                ["CleanupDone", "Retired", "NotSent", "Abandoned"]
                                    .into_iter()
                                    .any(|phase| attempt[1]["phase"].get(phase).is_some())
                            })
                        })
                }) && read(&queue).is_some_and(|snapshot| snapshot["retained_inputs"] == json!([]))
                    && test.summaries() == 1
            })
            .await;

            test.drain().await;
            let message_ids = |test: &Self| {
                test.mock
                    .messages
                    .lock()
                    .unwrap()
                    .keys()
                    .copied()
                    .collect::<std::collections::BTreeSet<_>>()
            };
            let before = message_ids(&test);
            test.retain_prior_execution(
                &queue,
                &format!("codex/{hash}"),
                retained["input"]["attempt"]["target"].clone(),
            )
            .await;
            let mut snapshot = read(&queue).unwrap();
            snapshot["terminal_identities"]
                .as_array_mut()
                .unwrap()
                .retain(|entry| entry["identity"]["primary"] != id);
            let entries = snapshot["retained_inputs"].as_array_mut().unwrap();
            assert_eq!(entries.len(), 6);
            entries.push(retained.clone());
            fs::write(&queue, serde_json::to_vec(&snapshot).unwrap()).unwrap();
            test.restart().await;
            test.expect_idle_queue_hold(true).await;
            test.until("only original native-held input remains", || {
                read(&queue).is_some_and(|saved| saved["retained_inputs"] == json!([retained]))
            })
            .await;
            let after_boot = read(&queue).unwrap();
            assert_eq!(message_ids(&test), before);
            test.assert_inputs(&["held9054"]);
            let command = test.send("!clear");
            let command_id = command["d"]["id"].as_str().unwrap().parse::<u64>().unwrap();
            test.until("clear response", || {
                test.count("대화 세션을 초기화했어요.") > 0
                    || test.count("세션 정리를 아직 확인하지 못했어요.") > 0
            })
            .await;
            assert_eq!(test.count("대화 세션을 초기화했어요."), 1);
            assert_eq!(after_boot["retained_inputs"], json!([retained]));
            let after = message_ids(&test);
            let mut replies = after.difference(&before).filter(|&&id| id != command_id);
            let reply = replies.next().unwrap();
            assert_eq!(
                test.mock.messages.lock().unwrap()[reply].reply_to,
                Some(command_id)
            );
            assert!(replies.next().is_none());
            assert_eq!(read(&queue).unwrap()["retained_inputs"], json!([]));
            test.expect_idle_queue_hold(false).await;

            test.restart().await;
            test.expect_idle_queue_hold(false).await;
            assert_eq!(message_ids(&test), after);
            test.mock.dispatch.send(event).unwrap();
            let fresh = test.send("next9054");
            test.visible("fresh9054").await;
            test.completed(&fresh).await;
            test.assert_inputs(&["held9054", "next9054"]);
            assert_eq!(test.count("old9054"), 1);
            assert_eq!(test.count("fresh9054"), 1);
        }

        async fn expect_idle_queue_hold(&self, held: bool) {
            self.expect_mailbox(&format!("idle queue hold={held}"), |mailbox| {
                mailbox["agent_turn_status"] == "idle"
                    && mailbox["has_cancel_token"] == false
                    && mailbox["queue_depth"] == 0
                    && mailbox["queue_holds_input"] == held
            })
            .await;
        }

        async fn expect_mailbox(&self, what: &str, ready: impl Fn(&Value) -> bool) {
            let origin = self.health_url.strip_suffix("/api/health").unwrap();
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            poll_within(
                async || {
                    let detail = client
                        .get(format!("{}/detail", self.health_url))
                        .header(reqwest::header::ORIGIN, origin)
                        .send()
                        .await
                        .map_err(|error| error.to_string())?
                        .error_for_status()
                        .map_err(|error| error.to_string())?
                        .json::<Value>()
                        .await
                        .map_err(|error| error.to_string())?;
                    let mailbox = detail["mailboxes"]
                        .as_array()
                        .and_then(|rows| {
                            rows.iter().find(|row| {
                                row["channel_id"] == self.channel.to_string()
                                    && row["provider"] == self.provider
                            })
                        })
                        .ok_or("expected mailbox missing")?;
                    ready(mailbox)
                        .then_some(())
                        .ok_or_else(|| format!("waiting for {what}: {mailbox}"))
                },
                FAKE_E2E_WAIT_CAP,
                what,
            )
            .await
            .unwrap();
        }

        async fn expect_writer(&self, blocked: bool) {
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let alarm = format!("tui_o:blocked:{}", self.channel);
            poll_within(
                async || {
                    let health = client
                        .get(format!("{}/detail", self.health_url))
                        .header(
                            reqwest::header::ORIGIN,
                            self.health_url.strip_suffix("/api/health").unwrap(),
                        )
                        .send()
                        .await
                        .unwrap()
                        .json::<Value>()
                        .await
                        .unwrap();
                    let reasons = &health["degraded_reasons"];
                    let writers = &health["tui_o_writer_readiness"];
                    let raised = reasons
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|r| r.as_str() == Some(alarm.as_str()));
                    let ready = writers.as_array().unwrap().iter().any(|r| {
                        r["channel_id"] == self.channel.to_string() && r["accepts"] == true
                    });
                    (raised == blocked && ready != blocked)
                        .then_some(())
                        .ok_or_else(|| format!("{reasons} {writers}"))
                },
                FAKE_E2E_WAIT_CAP,
                "writer alarm and intake",
            )
            .await
            .unwrap();
        }

        pub(crate) async fn clear_rejected(restart: bool) {
            use adk_runtime::services::tui_o::store::{OStore, ledger};
            let mut test = Self::start_for(
                "claude",
                "clear",
                json!({
                    "before9935":{"answer":"refused9935"},
                    "after9935":{"answer":"fresh9935"}
                }),
            )
            .await;
            *test.mock.invalid_post.lock().unwrap() = Some((test.channel, "refused9935".into()));
            test.send("before9935");
            test.expect_writer(true).await;
            let replay = || {
                let init = OStore::existing(test.root.path())
                    .unwrap()
                    .read_init(test.channel)
                    .unwrap()
                    .unwrap();
                let snapshot = test.evidence.join("ledger.snapshot");
                fs::copy(
                    test.root
                        .path()
                        .join(format!("o_store/{}/ledger.jsonl", test.channel)),
                    &snapshot,
                )
                .unwrap();
                let state = ledger::recover(&snapshot, init.initial_anchor).unwrap();
                assert_eq!(state.violation(), None);
                state.blocked()
            };
            assert_eq!(replay().map(|(_, status)| status), Some(400));
            test.send("!clear");
            test.visible("대화 세션을 초기화했어요.").await;
            if restart {
                assert_eq!(replay(), None);
                test.restart().await;
            }
            test.expect_writer(false).await;
            test.send("after9935");
            test.visible("fresh9935").await;
            assert_eq!(test.count("refused9935"), 0);
            assert_eq!(test.count("fresh9935"), 1);
        }

        pub(crate) async fn clear_and_turn(provider: &'static str) {
            let test = Self::start_for(
                provider,
                "clear",
                json!({
                    "before9054":{"answer":"prior9054"},
                    "after9054":{"answer":"fresh9054"}
                }),
            )
            .await;
            let origin = test.health_url.strip_suffix("/api/health").unwrap();
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let mut inputs = Vec::new();
            for (marker, reply) in [("before9054", "prior9054"), ("after9054", "fresh9054")] {
                if !inputs.is_empty() {
                    test.send("!clear");
                    test.visible("대화 세션을 초기화했어요.").await;
                }
                test.send(marker);
                test.visible(reply).await;
                let input = test.receipts("inputs").pop().unwrap();
                let id = input["session_id"].as_str().unwrap();
                poll_within(
                    async || {
                        let evidence = client
                            .get(format!(
                                "{origin}/api/agents/{}/session-evidence",
                                test.channel
                            ))
                            .header(reqwest::header::ORIGIN, origin)
                            .send()
                            .await
                            .unwrap()
                            .error_for_status()
                            .unwrap()
                            .json::<Value>()
                            .await
                            .unwrap();
                        (evidence["raw_provider_session_id"] == id)
                            .then_some(())
                            .ok_or_else(|| format!("{marker} expected {id}, observed {evidence}"))
                    },
                    FAKE_E2E_WAIT_CAP,
                    "native session evidence",
                )
                .await
                .unwrap();
                inputs.push(input);
            }
            let [prior, fresh] = inputs.as_slice() else {
                unreachable!()
            };
            assert_ne!(prior["session_id"], fresh["session_id"]);
            assert_eq!(fresh["seq"], 1);
            let path = PathBuf::from(prior["source"].as_str().unwrap());
            assert!(path.is_file());
            let id = prior["session_id"].as_str().unwrap();
            let reference =
                format!("[직전 세션 provider={provider} session_id={id} path={path:?}]");
            let prompt = fresh["prompt"].as_str().unwrap();
            let end = "[이전 대화 복원 끝 — 여기까지는 참고용이며, 아래가 지금 처리할 사용자 요청입니다.]";
            let (history, _) = prompt.split_once(end).expect("restore boundary");
            assert!(history.contains(&reference), "{fresh}");
            assert!(history.contains("before9054"), "{fresh}");
            test.assert_inputs(&["before9054", "after9054"]);
            assert_eq!(test.count("prior9054"), 1);
        }

        pub(crate) async fn restart_with_changed_worktree() {
            use sqlx::Connection;

            let mut test = Self::new("changed-worktree").await;
            let base = test.root.path().join("work");
            let relative = "worktrees/i9804-live";
            let live = test.root.path().join(relative);
            fs::create_dir_all(live.parent().unwrap()).unwrap();
            for (args, extra) in [
                (&["init", "-q"][..], None),
                (
                    &[
                        "-c",
                        "user.name=Fixture",
                        "-c",
                        "user.email=fixture@example.invalid",
                        "commit",
                        "--allow-empty",
                        "-qm",
                        "fixture",
                    ][..],
                    None,
                ),
                (
                    &["worktree", "add", "-b", "fixture-i9804"][..],
                    Some(live.as_os_str()),
                ),
            ] {
                let out = Command::new("git")
                    .env_clear()
                    .env("PATH", "/usr/bin:/bin")
                    .env("HOME", test.root.path().join("home"))
                    .current_dir(&base)
                    .args(args)
                    .args(extra)
                    .output()
                    .unwrap();
                assert!(
                    out.status.success(),
                    "{}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
            let control = json!({
                "endpoint":test.health_url.strip_suffix("/api/health").unwrap(),
                "agentdesk":executable().canonicalize().unwrap(),
                "steps":{
                    "before9804":{"answer":"old-worktree9804","events":["user",{"hook":"UserPromptSubmit"},"answer",{"hook":"Stop"},{"move":relative},"ready"]},
                    "after9804":{"answer":"same-execution9804","events":["user",{"wait":"release"},{"hook":"UserPromptSubmit"},"answer",{"hook":"Stop"},"ready"]}
                }
            });
            fs::write(test.evidence.join("script.json"), control.to_string()).unwrap();
            test.restart().await;
            let first = test.send("before9804");
            test.visible("old-worktree9804").await;
            test.completed(&first).await;
            test.until("first turn summary", || test.summaries() == 1)
                .await;
            let moved = test.evidence.join("moved.json");
            test.until("same provider changed working directory", || {
                moved.is_file()
            })
            .await;
            let moved: Value = serde_json::from_slice(&fs::read(moved).unwrap()).unwrap();
            assert_eq!(moved["cwd"], json!(live));
            let source = PathBuf::from(moved["source"].as_str().unwrap());
            assert!(source.starts_with(test.root.path()) && source.is_file());
            let missing = source
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join(
                    live.to_str()
                        .unwrap()
                        .replace(|c: char| !c.is_alphanumeric(), "-"),
                )
                .join(source.file_name().unwrap());
            assert!(!missing.exists());
            fs::OpenOptions::new()
                .write(true)
                .open(&source)
                .unwrap()
                .set_times(
                    fs::FileTimes::new()
                        .set_modified(std::time::SystemTime::now() - Duration::from_secs(86_400)),
                )
                .unwrap();

            let row = "SELECT cwd, claude_session_id, hosted_execution->>'execution_nonce'
                FROM sessions WHERE channel_id=$1 AND provider='claude' AND hosted_execution->>'state'='bound'";
            let channel = test.channel.to_string();
            let mut db = sqlx::PgConnection::connect(&test.database.url)
                .await
                .unwrap();
            let before: (String, String, String) = sqlx::query_as(row)
                .bind(&channel)
                .fetch_one(&mut db)
                .await
                .unwrap();
            assert_ne!(before.0, live.to_str().unwrap());
            assert_eq!(source.file_stem().unwrap().to_str().unwrap(), before.1);
            let original = test.receipts("starts");
            assert_eq!(original.len(), 1);
            test.restart().await;
            let after = test.send("after9804");
            test.until("live pane received post-restart input", || {
                test.receipts("inputs").len() == 2
            })
            .await;
            let restored: (String, String, String) = sqlx::query_as(row)
                .bind(&channel)
                .fetch_one(&mut db)
                .await
                .unwrap();
            assert_eq!(restored, (live.display().to_string(), before.1, before.2));
            test.release();
            test.visible("same-execution9804").await;
            test.completed(&after).await;
            assert_eq!(test.count("same-execution9804"), 1);
            test.assert_inputs(&["before9804", "after9804"]);
            assert_eq!(test.receipts("starts"), original);
            assert!(
                test.receipts("inputs")
                    .iter()
                    .all(|input| input["pid"] == original[0]["pid"])
            );
            for log in ["dcserver.stdout.log", "dcserver.stderr.log"] {
                let log = fs::read_to_string(test.evidence.join(log)).unwrap();
                assert!(!log.contains("expired_hosted_not_closed"));
            }
            db.close().await.unwrap();
            test.assert_handled();
        }

        pub(crate) async fn unregistered(&self) {
            reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap()
                .get(format!("{}/api/v10/unregistered", self.origin))
                .header("authorization", "Bot fake-claude")
                .send()
                .await
                .unwrap();
            self.assert_handled();
        }

        pub(crate) fn assert_inputs(&self, markers: &[&str]) {
            self.assert_inputs_due(markers, None);
        }

        pub(crate) fn assert_inputs_due(
            &self,
            markers: &[&str],
            due: Option<chrono::DateTime<chrono::Utc>>,
        ) {
            assert!(
                !self.evidence.join("early-inputs.jsonl").exists(),
                "input before release"
            );
            let inputs = self.receipts("inputs");
            let mut actual = Vec::new();
            for input in &inputs {
                let body = input["current"].as_str().unwrap();
                let mut matches: Vec<_> = markers
                    .iter()
                    .flat_map(|&m| body.match_indices(m))
                    .collect();
                assert!(!matches.is_empty(), "{input}");
                matches.sort_unstable();
                actual.extend(matches.into_iter().map(|(_, m)| m));
            }
            assert_eq!(actual, markers, "{inputs:?}");
            if let Some(first) = inputs.first() {
                let sent = due.unwrap_or_else(|| *self.first_sent.get().unwrap());
                Self::check_delay(self.provider, "first", sent, first);
            }
            let starts = self.receipts("starts");
            for start in &starts {
                assert_eq!(
                    start["script"],
                    json!(
                        self.root
                            .path()
                            .join("bin")
                            .join(binary_name(self.provider))
                    )
                );
            }
            for input in &inputs {
                assert!(starts.iter().any(|start| start["pid"] == input["pid"]));
            }
            self.assert_handled();
        }

        fn input_receipt(&self, marker: &str) -> Option<Value> {
            self.receipts("inputs").into_iter().find(|input| {
                input["current"]
                    .as_str()
                    .is_some_and(|p| p.contains(marker))
            })
        }

        pub(crate) async fn assert_background_followup(
            &self,
            event: &Value,
            marker: &str,
            ended: chrono::DateTime<chrono::Utc>,
        ) {
            let id = event["d"]["id"].as_str().unwrap();
            let sent: chrono::DateTime<chrono::Utc> =
                serde_json::from_value(event["d"]["timestamp"].clone()).unwrap();
            eprintln!("{marker} parent_end={ended} message={id} sent={sent}");
            assert!((0..=2000).contains(&(sent - ended).num_milliseconds()));
            let receipt = poll_within(
                async || {
                    self.assert_handled();
                    self.input_receipt(marker)
                        .ok_or_else(|| format!("no receipt for {id}"))
                },
                Duration::from_secs(10),
                "background parent follow-up injection",
            )
            .await;
            let injected: Option<chrono::DateTime<chrono::Utc>> = receipt
                .as_ref()
                .ok()
                .map(|input| serde_json::from_value(input["at"].clone()).unwrap());
            let log = self.runtime_log();
            let intake = format!("intake_stage msg_id={id} stage=intake ");
            let mut lines = log.lines();
            let accepted = lines
                .find(|line| line.contains(&intake))
                .and_then(|line| line.split_whitespace().next())
                .map(|stamp| stamp.parse::<chrono::DateTime<chrono::Utc>>().unwrap());
            let channel = format!("channel_id={} ", self.channel);
            let mut first_hold = None;
            let mut refused = None;
            let mut cleanup = None;
            for line in lines.filter(|line| line.contains(&channel)) {
                let at = line
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .parse::<chrono::DateTime<chrono::Utc>>()
                    .unwrap();
                if injected.is_some_and(|got| at > got) {
                    continue;
                }
                if line.contains("native cleanup deferred") {
                    cleanup.get_or_insert(at);
                }
                if line.contains("another turn's durable inflight row holds") {
                    refused.get_or_insert(at);
                }
                if line.contains("busy entry decision")
                    || line.contains("owner front not delivered")
                {
                    first_hold.get_or_insert(line);
                }
            }
            eprintln!(
                "{marker} intake={accepted:?} first_hold={first_hold:?} cleanup_deferred={cleanup:?} inflight_refusal={refused:?} injected={injected:?}"
            );
            let accepted = accepted.expect("missing Discord follow-up intake");
            assert!(accepted >= sent && injected.is_none_or(|at| at >= accepted));
            assert!(refused.is_none(), "durable inflight row refused {id}");
            assert!(
                !first_hold.is_some_and(|line| line.contains("turn_completion_pending")),
                "completed background parent held {id} on first delivery"
            );
            Self::check_delay(self.provider, marker, sent, &receipt.unwrap());
        }

        pub(crate) async fn joined_while_working(&self, event: &Value, marker: &str) {
            let joined = poll_within(
                async || {
                    self.input_receipt(marker)
                        .ok_or_else(|| "not delivered".to_owned())
                },
                Duration::from_secs(10),
                marker,
            )
            .await;
            let log = self.runtime_log();
            let mut decisions = log
                .lines()
                .filter(|line| line.contains("busy entry decision"));
            assert!(
                joined.is_ok(),
                "{marker} held while the turn keeps working: {:?}",
                decisions.next_back()
            );
            self.assert_injection_delay(event, marker);
        }

        pub(crate) fn assert_injection_delay(&self, event: &Value, marker: &str) {
            let input = self.input_receipt(marker).unwrap();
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
            self.count_in(self.channel, text)
        }

        pub(crate) fn count_in(&self, channel: u64, text: &str) -> usize {
            self.mock
                .visible_texts(channel)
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
            self.visible_in(self.channel, text).await;
        }

        pub(crate) async fn visible_in(&self, channel: u64, text: &str) {
            self.until(text, || self.count_in(channel, text) > 0).await;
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
                .visible_texts(self.channel)
                .iter()
                .flat_map(|text| text.lines())
                .filter(|line| line.starts_with("-# ⏱") || line.starts_with("-# ✅"))
                .count()
        }
    }
}
