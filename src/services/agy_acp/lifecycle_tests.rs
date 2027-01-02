use std::path::Path;
use std::time::{Duration, Instant};

use crate::services::agy_acp::Launch;
use crate::services::process::ProcessGroupProbe;
use crate::test_support::wait::WAIT_CAP;

pub fn pid_file(dir: &Path, name: &str) -> u32 {
    let path = dir.join(name);
    let written = || std::fs::read_to_string(&path).is_ok_and(|pid| pid.ends_with('\n'));
    assert!(eventually(WAIT_CAP, written));
    std::fs::read_to_string(path)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

pub fn eventually(cap: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + cap;
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

pub fn alive(pid: u32) -> bool {
    crate::services::process::unix_process_presence(pid) == ProcessGroupProbe::Live
}

const AGENT: &str = r#"mode=$1; log=$2; echo $$ > "$log.pid"; held=; sid=sess-1
[ "$mode" = uuid ] && sid=7c9e6679-7425-40de-944b-e07fc1f90ae7
send() { printf '%s\n' "$1"; }
chunk() { send "{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"$sid\",\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"$1\"}}}}"; }
stop() { send "{\"jsonrpc\":\"2.0\",\"id\":$1,\"result\":{\"stopReason\":\"$2\"}}"; }
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$log"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
  *'"method":"initialize"'*) [ "$mode" = auth ] && { send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"error\":{\"code\":-32000,\"message\":\"see https://login\"}}"; continue; }
    send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{}}}" ;;
  *'"method":"session/new"'*)
    send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"sessionId\":\"$sid\"}}" ;;
  *'"method":"session/prompt"'*) case "$mode" in
    cancel) held=$id ;;
    *) chunk hello; stop $id end_turn ;;
    esac ;;
  *'"method":"session/cancel"'*) case "$mode" in cancel) stop $held cancelled ;; esac ;;
  esac
done
"#;

pub fn fake_launch(dir: &Path, mode: &str) -> Launch {
    let script = dir.join("agent.sh");
    std::fs::write(&script, AGENT).unwrap();
    let log = dir.join(format!("{mode}.log"));
    Launch {
        program: "/bin/sh".into(),
        resolution: None,
        args: vec![
            script.display().to_string(),
            mode.into(),
            log.display().to_string(),
        ],
        cwd: dir.into(),
        env: Vec::new(),
        unset_env: Vec::new(),
    }
}

#[cfg(test)]
mod recorded_relay {
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::Stdio;

    use serde_json::json;
    use tokio::process::Command;
    use uuid::Uuid;

    use super::super::journal::instance_socket_address;
    use super::WAIT_CAP;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedExecution, HostedState, test_support,
    };
    use crate::services::agy_acp::relay::{
        Action, Controller, Direction, Entry, Header, LOG, Prefix, Record, Relay, SOCKET,
    };
    use crate::services::tui_o::store::fault::{self, Keep, Step};
    use crate::services::tui_prompt_dedupe::binding_context::{CONTEXT_ENV, PreparedIncarnation};

    #[test]
    fn claude_slot_workspace_reaches_instance_relay() {
        let dev = Path::new("/fixture/.adk/dev");
        let id = Uuid::new_v4();
        let root = dev.join(format!("instances/{id}"));
        let slot = dev.join("claude-login/slot-2");
        let relay = format!("ar/{}/relay", Uuid::new_v4().simple());
        let dir = root.join(&relay);
        let address =
            instance_socket_address(&dir, &root, &slot.join("workspace"), Some(&slot)).unwrap();
        assert_eq!(
            address,
            Path::new(&format!("../../../instances/{id}/{relay}/s"))
        );
        std::os::unix::net::SocketAddr::from_pathname(&address).unwrap();
        assert_eq!(
            instance_socket_address(&dir, &root, &root.join("work"), Some(&slot)).unwrap(),
            Path::new("..").join(relay).join(SOCKET)
        );
    }

    #[test]
    fn relay_rejects_unapproved_working_directories() {
        let root = Path::new("/dev/instances/test");
        let dir = root.join(format!("ar/{}/relay", Uuid::new_v4().simple()));
        let slot = Path::new("/dev/claude-login/slot-2");
        for cwd in [
            "/tmp/other",
            "/dev/claude-login/slot-3/workspace",
            "/dev/claude-login/slot-2/profile",
        ] {
            let error =
                instance_socket_address(&dir, root, Path::new(cwd), Some(slot)).unwrap_err();
            assert_eq!(
                error.to_string(),
                "relay test working directory is outside the instance"
            );
        }
    }

    fn header() -> Header {
        Header::new(41, Uuid::new_v4(), "config-A".into())
    }

    fn action(cause: u64, key: &str, raw: &[u8]) -> Action {
        Action {
            key: key.into(),
            cause,
            members: vec!["input-A".into()],
            direction: Direction::Request,
            rpc_id: Some(json!(1)),
            raw: raw.into(),
        }
    }

    fn rows(dir: &Path, id: &Header, end: u64) -> Vec<Entry> {
        let mut reader = Prefix::open(dir, id).unwrap();
        let mut rows = Vec::new();
        while let Some(row) = reader.next_until(end).unwrap() {
            rows.push(row);
        }
        rows
    }

    fn start(
        dir: &Path,
        id: &Header,
        script: &str,
    ) -> tokio::task::JoinHandle<std::io::Result<()>> {
        let relay = Relay::create(dir, id.clone()).unwrap();
        let child = Command::new("/bin/sh")
            .args(["-c", script])
            .current_dir(dir)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        tokio::spawn(relay.run(child))
    }

    fn acp_request(
        root: &Path,
        auth_overlay: crate::services::provider_auth_profile::ProviderAuthOverlay,
    ) -> crate::services::agy_acp::ProviderTurnRequest {
        crate::services::agy_acp::ProviderTurnRequest {
            provider: crate::domain::provider::ProviderKind::Antigravity,
            prompt: "hello".into(),
            system_prompt: None,
            tool_policy: Default::default(),
            model: None,
            effort: None,
            fast: None,
            compact_percent: None,
            env: Vec::new(),
            code_mode: None,
            working_directory: root.join("tmp"),
            timeout: std::time::Duration::from_secs(10),
            auth_overlay,
        }
    }

    fn run_with_fake_agy(name: &str, child: &str, ambient: &[&str]) {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let root = temp.path().canonicalize().unwrap();
        for directory in ["home", "tmp"] {
            std::fs::create_dir(root.join(directory)).unwrap();
        }
        let cli = root.join("agy");
        std::fs::write(
            &cli,
            format!(
                "#!/bin/sh\n{{ echo \"ADK_CHILD $1\"; /usr/bin/env; }} >> {}\n[ \"$1\" = --version ] && echo 1.0.0\nexit 0\n",
                crate::services::process::shell_escape(&root.join("agy-env").to_string_lossy())
            ),
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .current_dir(&root)
            .env_clear()
            .env(child, "1")
            .env("HOME", root.join("home"))
            .env("PATH", format!("{}/service:/usr/bin:/bin", root.display()))
            .env("AGENTDESK_ROOT_DIR", &root)
            .envs(
                ["AGY", "CLAUDE", "CODEX"]
                    .map(|cli| format!("AGENTDESK_{cli}_PATH"))
                    .map(|name| (name, &cli)),
            )
            .envs(ambient.iter().map(|key| (key, "fixture")))
            .args(["--exact", name, "--nocapture"])
            .output()
            .unwrap();
        crate::config::test_instance::test_support::assert_single_test_passed(&output, name);
    }

    fn binding(provider: &str, channel: u64) -> PreparedIncarnation {
        let session = format!("AgentDesk-{provider}-{channel}");
        PreparedIncarnation::prepare_at(provider, &session, Some(channel), None, false, None)
            .unwrap()
    }

    fn assert_thread(env: &str, expected: &PreparedIncarnation) {
        let key = format!("{CONTEXT_ENV}=");
        let paths = env.lines().filter_map(|line| line.strip_prefix(&key));
        assert!(paths.map(Path::new).eq([expected.path.as_path()]));
        let context = crate::config::test_instance::read_json_for_test(&expected.path).unwrap();
        assert_eq!(context["channel_id"], 41);
        assert_eq!(context["tmux_session"], expected.context.tmux_session);
    }

    fn relay_launch(
        root: &Path,
        provider: &str,
        launch: &super::Launch,
        thread: Option<&PreparedIncarnation>,
    ) -> crate::services::agy_acp::relay::launch::RelayLaunch {
        use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
        use crate::db::dispatched_sessions::hosted_execution::{HostedOwner, test_support::owner};
        use crate::services::hosted_launch::HostedLaunchEndpoint;

        let mut plan = crate::services::agy_acp::plan::RecordedStdio {
            logical_channel: 41,
            core: Some(crate::services::agy_acp::plan::RelayCore {
                endpoint: HostedLaunchEndpoint {
                    execution_node: "node".into(),
                    config_key: "host".into(),
                    socket_addr: root.join("hosted.sock").display().to_string(),
                    session_name: "session".into(),
                },
                witness: Some(crate::services::session_host::ServerWitness::for_test(1)),
            }),
            owner: HostedOwner {
                provider: provider.into(),
                runtime_root: root.display().to_string(),
                owner_node: "node".into(),
                ..owner("41")
            },
            identity: SessionIdentityKind::DiscordChannel,
            execution_nonce: Uuid::new_v4(),
        };
        if let Some(thread) = thread {
            plan.logical_channel = 40;
            plan.owner
                .logical_key
                .clone_from(&thread.context.tmux_session);
            plan.execution_nonce = Uuid::parse_str(&thread.context.execution_nonce).unwrap();
        }
        crate::services::agy_acp::relay::launch::RelayLaunch::prepare(
            &root.join("ar"),
            plan,
            launch,
            "host".into(),
            Path::new("/usr/bin/env"),
        )
        .unwrap()
    }

    #[test]
    fn recorded_acp_spawn_keeps_operating_keys_out_of_agy() {
        use crate::config::test_instance::read_json_for_test;
        use crate::domain::provider::ProviderKind;
        use crate::services::agy_acp::{
            installed,
            relay::launch::{RELAY_ENV, serve},
        };
        use crate::services::provider_auth_profile::ProviderAuthOverlay;
        use crate::test_support::wait::await_within;
        use std::collections::BTreeMap;

        const CHILD: &str = "ADK_AGY_RECORDED_ENV_CHILD";
        const AMBIENT: [&str; 5] = [
            "HC_SOCKET",
            "REX_SERVER",
            "REX_RUNTIME_DIR",
            "NVIDIA_API_KEY",
            RELAY_ENV,
        ];
        let name = concat!(
            module_path!(),
            "::recorded_acp_spawn_keeps_operating_keys_out_of_agy"
        )
        .split_once("::")
        .unwrap()
        .1;
        if std::env::var_os(CHILD).is_none() {
            run_with_fake_agy(name, CHILD, &AMBIENT);
            return;
        }

        let root = std::path::PathBuf::from(std::env::var_os("AGENTDESK_ROOT_DIR").unwrap());
        let destination = 41;
        let _parent =
            crate::config::TestEnvVarGuard::set_path(CONTEXT_ENV, &binding("antigravity", 40).path);
        let thread = binding("antigravity", destination);
        let mut overlay = ProviderAuthOverlay::default_for(ProviderKind::Antigravity);
        overlay.unset.insert("NVIDIA_API_KEY".into());
        let provider = installed(&acp_request(&root, overlay), destination).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for missing in [true, false] {
            let mut launch = provider.clone();
            launch.env.push(("HC_FUTURE_KEY".into(), "1".into()));
            if missing {
                launch.program = root.join("missing-agy");
            }
            let relay = relay_launch(&root, "antigravity", &launch, (!missing).then_some(&thread));
            let spec = relay.dir().parent().unwrap().join("spec.json");
            let document = read_json_for_test(&spec).unwrap();
            let unset_env = document["unset_env"].as_array().unwrap();
            assert!(unset_env.contains(&json!("NVIDIA_API_KEY")));
            if !missing {
                let output = std::process::Command::new("/bin/sh")
                    .args(["-c", relay.command()])
                    .output()
                    .unwrap();
                assert!(output.status.success());
                let env = String::from_utf8(output.stdout).unwrap();
                assert!(
                    env.lines()
                        .any(|line| line.starts_with(&format!("{RELAY_ENV}=")))
                );
                assert!(
                    !env.lines()
                        .any(|line| line.starts_with("HC_") || line.starts_with("REX_"))
                );
            }
            let result = runtime.block_on(await_within(serve(&spec, |_, _| {}), WAIT_CAP));
            assert_eq!(result.is_err(), missing);
            let mut prefix = Prefix::open(relay.dir(), relay.header()).unwrap();
            let end = prefix.durable_end().unwrap();
            let first = prefix.next_until(end).unwrap().unwrap().record;
            if missing {
                let Record::Intent { epoch: 0, body } = first else {
                    panic!("expected a failed spawn to record its intent, got {first:?}");
                };
                assert_eq!(body, json!({"kind": "spawn_failed"}));
            } else {
                assert!(matches!(
                    first,
                    Record::Exit {
                        code: Some(0),
                        signal: None
                    }
                ));
            }
            assert!(matches!(
                prefix.next_until(end).unwrap().unwrap().record,
                Record::Seal
            ));
            assert!(prefix.next_until(end).unwrap().is_none());
        }

        let captured = std::fs::read_to_string(root.join("agy-env")).unwrap();
        let launches: Vec<_> = captured.split("ADK_CHILD acp\n").collect();
        assert_eq!(launches.len(), 2);
        assert_thread(launches[1], &thread);
        let values: BTreeMap<_, _> = launches[1]
            .lines()
            .filter_map(|line| line.split_once('='))
            .collect();
        let tmp = root.join("agy_acp/41/tmp");
        assert_eq!(values.get("TMPDIR").copied(), tmp.to_str());
        assert_eq!(values.get("AGY_CLI_DISABLE_AUTO_UPDATE"), Some(&"1"));
        for key in AMBIENT.into_iter().chain(["HC_FUTURE_KEY"]) {
            assert!(!values.contains_key(key), "unexpected child key: {key}");
        }
    }

    #[test]
    fn official_child_uses_only_selected_profile() {
        use crate::services::agy_acp::{
            CLAUDE_CLI, dialect::Dialect, installed, relay::launch::serve,
        };
        use crate::services::claude_command::ClaudeBinary;
        use crate::services::provider_auth_profile::ProviderAuthOverlay;
        use crate::test_support::wait::await_within;

        const CHILD: &str = "ADK_OFFICIAL_ADAPTER_ENV_CHILD";
        const AMBIENT: [&str; 5] = [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "OPENAI_API_KEY",
            "CLAUDECODE",
            "HC_SOCKET",
        ];
        let name = concat!(
            module_path!(),
            "::official_child_uses_only_selected_profile"
        )
        .split_once("::")
        .unwrap()
        .1;
        if std::env::var_os(CHILD).is_none() {
            run_with_fake_agy(name, CHILD, &AMBIENT);
            return;
        }

        let root = std::path::PathBuf::from(std::env::var_os("AGENTDESK_ROOT_DIR").unwrap());
        CLAUDE_CLI.get_or_init(|| || ClaudeBinary::resolve().map(|(_, resolution)| resolution));
        let bin = root.join("acp-agents/node_modules/.bin");
        std::fs::create_dir_all(&bin).unwrap();
        let node = root.join("node22");
        std::fs::create_dir(&node).unwrap();
        std::os::unix::fs::symlink("/usr/bin/false", root.join("node")).unwrap();
        std::os::unix::fs::symlink("/usr/bin/true", node.join("node")).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for (dialect, entry, cli, key, too_old) in [
            (
                Dialect::Claude,
                "claude-agent-acp",
                "CLAUDE_CODE_EXECUTABLE",
                "ANTHROPIC_API_KEY",
                true,
            ),
            (
                Dialect::Codex,
                "codex-acp",
                "CODEX_PATH",
                "OPENAI_API_KEY",
                false,
            ),
        ] {
            let _parent = crate::config::TestEnvVarGuard::set_path(
                CONTEXT_ENV,
                &binding(dialect.id(), 40).path,
            );
            let _node = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_WSL_NODE_BIN",
                &node,
            );
            let mut overlay = ProviderAuthOverlay::default_for(dialect.provider());
            let mut request = acp_request(&root, overlay.clone());
            request.provider = dialect.provider();
            let missing = installed(&request, 41).err().unwrap();
            assert_eq!(missing, "공식 통신 프로그램이 설치되어 있지 않아요.");
            let seen = root.join(entry);
            let mut script = format!(
                "#!/bin/sh\nnode --version >/dev/null || exit 1\n/usr/bin/env > '{}'\n",
                seen.display()
            );
            if dialect == Dialect::Codex {
                script.push_str("exec \"$CODEX_PATH\" app-server\n");
            }
            std::fs::write(bin.join(entry), script).unwrap();
            std::fs::set_permissions(bin.join(entry), std::fs::Permissions::from_mode(0o700))
                .unwrap();
            for account in [None, Some("account")] {
                overlay
                    .env
                    .extend(account.map(|value| (key.to_owned(), value.to_owned())));
                request.auth_overlay = overlay.clone();
                let launch = installed(&request, 41).unwrap();
                assert_eq!(launch.supported(dialect).is_err(), too_old);
                let thread = binding(dialect.id(), 41);
                let relay = relay_launch(&root, dialect.id(), &launch, Some(&thread));
                let spec = relay.dir().parent().unwrap().join("spec.json");
                runtime
                    .block_on(await_within(serve(&spec, |_, _| {}), WAIT_CAP))
                    .unwrap();
                let seen = std::fs::read_to_string(&seen).unwrap();
                let value = |name: &str| {
                    seen.lines()
                        .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
                };
                assert_eq!(value(cli), root.join("agy").to_str());
                assert!(
                    std::env::split_paths(value("PATH").unwrap())
                        .any(|dir| dir == root.join("service"))
                );
                assert_thread(&seen, &thread);
                if dialect == Dialect::Codex {
                    let log = std::fs::read_to_string(root.join("agy-env")).unwrap();
                    let (_, server) = log.rsplit_once("ADK_CHILD app-server\n").unwrap();
                    assert_thread(server, &thread);
                }
                for name in AMBIENT {
                    let selected = account.filter(|_| name == key);
                    assert_eq!(value(name), selected, "{entry} received {name}");
                }
            }
        }
    }

    #[tokio::test]
    async fn blocked_stdin_and_detach_preserve_accepted_work_across_barrier() {
        tokio::time::timeout(WAIT_CAP, async {
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let dir = tmp.path().join("episode");
            let id = header();
            let server = start(&dir, &id, "while [ ! -f go ]; do sleep 0.02; done; head -c 2097153 > received; exit $?");
            let mut old = Controller::attach(&dir, &id).await.unwrap();
            let intent = json!({"source":"input-A","text":"first\nsecond", "turn":17});
            let cause = old.intent(intent.clone()).await.unwrap().start;
            let mut raw = vec![b'x'; 2 << 20];
            raw.push(b'\n');
            let sent = action(cause, "prompt/A", &raw);
            let accepted = old.accept(sent.clone()).await.unwrap();

            assert!(Controller::attach(&dir, &header()).await.is_err());
            let mut incompatible = id.clone();
            incompatible.wire_version += 1;
            assert!(Controller::attach(&dir, &incompatible).await.is_err());
            old.frontier().await.unwrap();
            let mut current = Controller::attach(&dir, &id).await.unwrap();
            let frozen = rows(&dir, &id, current.barrier().end);
            assert!(matches!(&frozen.last().unwrap().record, Record::Barrier { frozen_epoch: 1, epoch: 2 }));
            assert!(frozen.iter().any(|row| matches!(&row.record, Record::Intent { body, .. } if body == &intent)));
            assert!(frozen.iter().any(|row| row.span == accepted && matches!(&row.record, Record::Accepted { action, .. } if action == &sent)));
            assert!(!frozen.iter().any(|row| matches!(row.record, Record::WriteResult { .. })));
            assert!(old.intent(json!("stale")).await.is_err());
            assert!(current.accept(sent).await.is_err());
            drop(old);
            drop(current);
            std::fs::write(dir.join("go"), []).unwrap();
            server.await.unwrap().unwrap();
            let end = std::fs::metadata(dir.join(LOG)).unwrap().len();
            assert!(rows(&dir, &id, end).iter().any(|row| matches!(row.record,
                Record::WriteResult { accepted_start, complete: true, .. } if accepted_start == accepted.start)));
            assert_eq!(std::fs::read(dir.join("received")).unwrap(), raw);
        }).await.unwrap();
    }

    #[tokio::test]
    async fn stdout_and_exit_remain_checkable_after_controller_disconnects() {
        tokio::time::timeout(WAIT_CAP, async {
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let dir = tmp.path().join("episode");
            let id = header();
            let server = start(&dir, &id, r#"read line; while [ ! -f go ]; do sleep 0.02; done; printf '\377\000\r\nlast'; exit 7"#);
            assert!(Relay::create(&dir, id.clone()).is_err());
            let mut client = Controller::attach(&dir, &id).await.unwrap();
            let source = client.intent(json!("go")).await.unwrap();
            client.accept(action(source.start, "go", b"go\n")).await.unwrap();
            drop(client);
            std::fs::write(dir.join("go"), []).unwrap();
            server.await.unwrap().unwrap();
            for (path, mode) in [(&dir, 0o700), (&dir.join(LOG), 0o600)] {
                assert_eq!(std::fs::metadata(path).unwrap().permissions().mode() & 0o777, mode);
            }
            let end = std::fs::metadata(dir.join(LOG)).unwrap().len();
            let all = rows(&dir, &id, end);
            let raw: Vec<_> = all.iter().filter_map(|row| match &row.record {
                Record::Inbound { raw, .. } => Some(raw.as_slice()), _ => None,
            }).collect();
            assert_eq!(raw, [b"\xff\0\r\n".as_slice(), b"last"]);
            assert!(all.iter().any(|row| matches!(row.record, Record::Exit { code: Some(7), .. })));
            assert!(matches!(all.last().unwrap().record, Record::Seal));
            assert!(all.windows(2).all(|pair| pair[0].span.end == pair[1].span.start));
            assert!(Prefix::open(&dir, &header()).is_err());
            let log = dir.join(LOG);
            std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o640)).unwrap();
            assert!(Prefix::open(&dir, &id).is_err());
            std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o600)).unwrap();
            let original = dir.join("original");
            std::fs::rename(&log, &original).unwrap();
            std::os::unix::fs::symlink(&original, &log).unwrap();
            assert!(Prefix::open(&dir, &id).is_err());
            std::fs::remove_file(&log).unwrap();
            std::fs::rename(original, &log).unwrap();

            let bad = source.end - 1;
            let mut file = std::fs::OpenOptions::new().read(true).write(true).open(dir.join(LOG)).unwrap();
            file.seek(SeekFrom::Start(bad)).unwrap();
            let mut byte = [0];
            file.read_exact(&mut byte).unwrap();
            file.seek(SeekFrom::Start(bad)).unwrap();
            file.write_all(&[byte[0] ^ 1]).unwrap();
            let mut reader = Prefix::open(&dir, &id).unwrap();
            while reader.position() < source.start {
                reader.next_until(end).unwrap().unwrap();
            }
            assert!(reader.next_until(end).is_err());
            assert!(reader.next_until(end).is_err());
        }).await.unwrap();
    }

    #[tokio::test]
    async fn torn_accept_is_neither_public_nor_sent() {
        tokio::time::timeout(WAIT_CAP, async {
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let dir = tmp.path().join("episode");
            let id = header();
            let server = start(&dir, &id, "read line && echo unexpected > received");
            assert_eq!(
                std::fs::metadata(dir.join(SOCKET))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            let mut client = Controller::attach(&dir, &id).await.unwrap();
            let source = client.intent(json!("A")).await.unwrap();
            let _fault = fault::plant(
                &dir,
                Step::Append(Keep::Half),
                std::io::ErrorKind::Other,
                Some(1),
            );
            assert!(
                client
                    .accept(action(source.start, "A", b"A\n"))
                    .await
                    .is_err()
            );
            assert!(Controller::attach(&dir, &id).await.is_err());
            let physical = std::fs::metadata(dir.join(LOG)).unwrap().len();
            assert!(physical > source.end);
            let mut reader = Prefix::open(&dir, &id).unwrap();
            while reader.next_until(source.end).unwrap().is_some() {}
            assert!(reader.next_until(physical).is_err());
            assert_eq!(reader.position(), source.end);
            assert!(!dir.join("received").exists());
            server.abort();
            let _ = server.await;
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn lost_ack_and_partial_old_frame_leave_one_submission_in_the_prefix() {
        use tokio::io::{AsyncWrite, AsyncWriteExt};

        async fn frame(pipe: &mut (impl AsyncWrite + Unpin), value: serde_json::Value) {
            let payload = serde_json::to_vec(&value).unwrap();
            pipe.write_u32(payload.len() as u32).await.unwrap();
            pipe.write_all(&payload).await.unwrap();
        }

        const PEER: &str = r#"import os, socket, sys
source = sys.stdin.buffer
def frame():
    size = source.read(4)
    return size + source.read(int.from_bytes(size, "big"))
sock = socket.socket(socket.AF_UNIX)
sock.connect("control.sock")
sock.sendall(frame())
sock.sendall(frame())
last = frame()
sock.sendall(last[:5])
open("partial", "wb").close()
source.read(1)
try:
    sock.sendall(last[5:])
except OSError:
    pass
os._exit(0)"#;

        tokio::time::timeout(WAIT_CAP, async {
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let dir = tmp.path().join("episode");
            let id = header();
            let server = start(&dir, &id,
                "while IFS= read -r line; do echo \"$line\" >> received; if [ \"$line\" = done ]; then while [ ! -f finish ]; do sleep 0.02; done; exit 0; fi; done");
            let mut first = Controller::attach(&dir, &id).await.unwrap();
            let cause = first.intent(json!("dispatch")).await.unwrap().start;
            drop(first);
            let mut lost = Command::new("python3").args(["-c", PEER]).current_dir(&dir)
                .stdin(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
            let mut pipe = lost.stdin.take().unwrap();
            frame(&mut pipe, json!({"op":"attach","data":id})).await;
            frame(&mut pipe, json!({"op":"accept", "data":action(cause, "A", b"first\n")})).await;
            frame(&mut pipe, json!({"op":"accept", "data":action(cause, "B", b"stale\n")})).await;
            while !dir.join("partial").exists() || !dir.join("received").exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let mut next = Controller::attach(&dir, &id).await.unwrap();
            pipe.write_all(b"!").await.unwrap();
            assert!(lost.wait().await.unwrap().success());
            let at_barrier = rows(&dir, &id, next.barrier().end);
            assert_eq!(at_barrier.iter().filter(|e| matches!(&e.record, Record::Accepted { action, .. } if action.key == "A")).count(), 1);
            next.accept(action(cause, "C", b"done\n")).await.unwrap();
            std::fs::write(dir.join("finish"), []).unwrap();
            server.await.unwrap().unwrap();
            assert_eq!(std::fs::read(dir.join("received")).unwrap(), b"first\ndone\n");
            let end = Prefix::open(&dir, &id).unwrap().durable_end().unwrap();
            assert!(!rows(&dir, &id, end).iter().any(|e| matches!(&e.record, Record::Accepted { action, .. } if action.key == "B")));
        }).await.unwrap();
    }

    #[test]
    fn host_hangup_ends_recorded_tools_before_the_seal() {
        const CHILD: &str = "ADK_RECORDED_HANGUP_CHILD";
        let name = concat!(
            module_path!(),
            "::host_hangup_ends_recorded_tools_before_the_seal"
        )
        .split_once("::")
        .unwrap()
        .1;
        if std::env::var_os(CHILD).is_none() {
            run_with_fake_agy(name, CHILD, &[]);
            return;
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let (dir, id) = (tmp.path().join("episode"), header());
            let script = "sleep 600 >/dev/null & echo $! > tool; while read -r line; do :; done";
            let relay = start(&dir, &id, script);
            let client = Controller::attach(&dir, &id).await.unwrap();
            let tool = super::pid_file(&dir, "tool");
            assert_eq!(unsafe { libc::raise(libc::SIGHUP) }, 0);
            tokio::time::timeout(WAIT_CAP, relay)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            drop(client);
            assert!(!super::alive(tool));
            let end = Prefix::open(&dir, &id).unwrap().durable_end().unwrap();
            let last = rows(&dir, &id, end).pop().unwrap();
            assert!(matches!(last.record, Record::Seal));
        });
    }

    #[tokio::test]
    async fn complete_stdout_bytes_without_sync_never_enter_the_frontier() {
        tokio::time::timeout(WAIT_CAP, async {
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let dir = tmp.path().join("episode");
            let id = header();
            let server = start(
                &dir,
                &id,
                "while [ ! -f go ]; do sleep 0.02; done; cat burst; read line",
            );
            let mut client = Controller::attach(&dir, &id).await.unwrap();
            let before = client.frontier().await.unwrap();
            let _fault = fault::plant(
                &dir,
                Step::Append(Keep::All),
                std::io::ErrorKind::Other,
                Some(1),
            );
            std::fs::write(dir.join("burst"), "one\ntwo\nthree\n").unwrap();
            std::fs::write(dir.join("go"), []).unwrap();
            assert_eq!(
                server.await.unwrap().unwrap_err().kind(),
                std::io::ErrorKind::Other
            );
            let written = std::fs::read(dir.join(LOG)).unwrap();
            let physical_end = written.len() as u64;
            let burst = String::from_utf8_lossy(&written[before as usize..]).into_owned();
            assert_eq!(burst.matches(r#""kind":"inbound""#).count(), 3, "{burst}");
            assert!(client.frontier().await.is_err());
            let mut prefix = Prefix::open(&dir, &id).unwrap();
            assert_eq!(prefix.durable_end().unwrap(), before);
            assert!(prefix.next_until(physical_end).is_err());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn streamed_text_waits_for_a_shared_save_but_questions_and_ends_do_not() {
        const SCRIPT: &str = r#"
chunk() { printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"a"}}}}'; }
step() { while [ ! -f "$1" ]; do sleep 0.01; done; }
step first; chunk
step more; chunk; chunk
step ask; chunk
printf '%s\n' '{"jsonrpc":"2.0","id":7,"method":"session/request_permission","params":{"sessionId":"s"}}'
step end; chunk; chunk
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"stopReason":"end_turn"}}'
step quit"#;
        tokio::time::timeout(WAIT_CAP, async {
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let dir = tmp.path().join("episode");
            let id = header();
            let server = start(&dir, &id, SCRIPT);
            let mut client = Controller::attach(&dir, &id).await.unwrap();
            let mut prefix = Prefix::open(&dir, &id).unwrap();
            let mut end = prefix.durable_end().unwrap();
            let mut count = 0;
            let mut step = async |name: &str, records: usize| {
                let saves = fault::watch(&dir.join(LOG));
                std::fs::write(dir.join(name), []).unwrap();
                count += records;
                while rows(&dir, &id, end)
                    .iter()
                    .filter(|row| matches!(row.record, Record::Inbound { .. }))
                    .count()
                    < count
                {
                    end = client.after(end).await.unwrap();
                }
                let saved = std::fs::read(dir.join("durable-end")).unwrap();
                let saved: serde_json::Value = serde_json::from_slice(&saved).unwrap();
                assert_eq!(prefix.durable_end().unwrap(), end);
                (saved["end"] == end, saves)
            };
            assert!(step("first", 1).await.0);
            let (saved, saves) = step("more", 2).await;
            assert!(!saved);
            while saves.syncs().is_empty() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert_eq!(saves.syncs().len(), 1);
            assert!(step("ask", 2).await.0);
            assert!(step("end", 3).await.0);
            std::fs::write(dir.join("quit"), []).unwrap();
            server.await.unwrap().unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn closed_stdin_records_failed_delivery_while_the_child_is_alive() {
        tokio::time::timeout(WAIT_CAP, async {
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let dir = tmp.path().join("episode");
            let id = header();
            let server = start(&dir, &id,
                "exec 0<&-; touch closed; while [ ! -f quit ]; do sleep 0.02; done; exit 9");
            while !dir.join("closed").exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let mut client = Controller::attach(&dir, &id).await.unwrap();
            let cause = client.intent(json!("one")).await.unwrap().start;
            let accepted = client.accept(action(cause, "one", b"one\n")).await.unwrap();
            loop {
                let prefix = rows(&dir, &id, client.frontier().await.unwrap());
                assert!(!prefix.iter().any(|e| matches!(e.record, Record::Exit { .. })));
                if prefix.iter().any(|e| matches!(e.record, Record::WriteResult { accepted_start, complete: false, .. } if accepted_start == accepted.start)) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let mut new = Controller::attach(&dir, &id).await.unwrap();
            assert!(new.accept(action(cause, "next", b"next\n")).await.is_err());
            std::fs::write(dir.join("quit"), []).unwrap();
            server.await.unwrap().unwrap();
            let end = Prefix::open(&dir, &id).unwrap().durable_end().unwrap();
            let prefix = rows(&dir, &id, end);
            assert_eq!(prefix.iter().filter(|e| matches!(e.record, Record::Accepted { .. })).count(), 1);
            assert!(prefix.iter().any(|e| matches!(e.record, Record::Exit { code: Some(9), .. })));
        }).await.unwrap();
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Peer {
        Finishes,
        Dies,
        DiesUnrecorded,
        Refuses,
    }

    type Served = tokio::task::JoinHandle<std::io::Result<()>>;

    async fn serve_recorded(
        root: &Path,
        script: &str,
        name: &str,
    ) -> (HostedExecution, Served, Controller) {
        let provider = super::Launch {
            program: "/bin/sh".into(),
            resolution: None,
            args: vec!["-c".into(), script.into()],
            cwd: root.to_owned(),
            env: Vec::new(),
            unset_env: Vec::new(),
        };
        let launch = relay_launch(root, name, &provider, None);
        let (plan, dir) = (launch.plan(), launch.dir().to_owned());
        let nonce = plan.execution_nonce.to_string();
        let mut record = test_support::record(&plan.owner, &nonce, HostedState::Bound);
        record.source_ref.initial_source = launch.cancel_source();
        let spec = dir.with_file_name("spec.json");
        let relay = tokio::spawn(async move {
            crate::services::agy_acp::relay::launch::serve(&spec, |_, _| {}).await
        });
        let client = loop {
            match Controller::attach(&dir, launch.header()).await {
                Ok(client) => break client,
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
            }
        };
        (record, relay, client)
    }

    fn relay_dir(record: &HostedExecution) -> std::path::PathBuf {
        let source = record.source_ref.initial_source.as_deref().unwrap();
        source.split_once(':').unwrap().1.into()
    }

    async fn close_against(peer: Peer) -> (Option<bool>, bool) {
        let tmp = tempfile::tempdir_in("/tmp").unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let script = "sleep 600 >/dev/null & echo $! > tool; while read -r line; do :; done";
        let (record, relay, mut client) = serve_recorded(&root, script, "antigravity").await;
        let dir = relay_dir(&record);
        let cause = client.intent(json!("one")).await.unwrap().start;
        client.accept(action(cause, "one", b"one\n")).await.unwrap();
        drop(client);
        let tool = super::pid_file(&root, "tool");
        if peer == Peer::DiesUnrecorded {
            std::fs::remove_file(dir.with_file_name("child.json")).unwrap();
        }
        let front = (peer != Peer::Finishes).then(|| {
            let socket = dir.join(SOCKET);
            std::fs::remove_file(&socket).unwrap();
            let front = tokio::net::UnixListener::bind(&socket).unwrap();
            std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
            front
        });
        let running = relay.abort_handle();
        let dropping = tokio::spawn(async move {
            while let Some(front) = &front {
                let connection = front.accept().await.unwrap();
                if peer != Peer::Refuses {
                    relay.abort();
                    let _ = relay.await;
                    return;
                }
                drop(connection);
            }
        });
        let close = crate::services::agy_acp::close_relay(&record);
        let closed = tokio::time::timeout(std::time::Duration::from_secs(5), close).await;
        assert_eq!(running.is_finished(), peer != Peer::Refuses);
        let ended = super::eventually(std::time::Duration::from_secs(1), || !super::alive(tool));
        dropping.abort();
        running.abort();
        if !ended {
            assert_eq!(unsafe { libc::kill(tool as i32, libc::SIGKILL) }, 0);
        }
        (closed.ok().map(|closed| closed.unwrap_or(false)), ended)
    }

    #[tokio::test]
    async fn i8834_relay_that_finishes_or_dies_during_the_close_request_ends_closed() {
        for peer in [Peer::Finishes, Peer::Dies] {
            assert_eq!(close_against(peer).await, (Some(true), true), "{peer:?}");
        }
    }

    #[tokio::test]
    async fn i8834_dropped_connection_fails_at_once_while_the_relay_or_a_tool_runs() {
        for peer in [Peer::Refuses, Peer::DiesUnrecorded] {
            assert_eq!(close_against(peer).await, (Some(false), false), "{peer:?}");
        }
    }

    #[tokio::test]
    async fn close_ends_the_tool_of_a_killed_claude_and_spares_detached_commands() {
        const CLAUDE: &str = r#"
import os, signal, subprocess, sys
tmp = os.environ.get("CLAUDE_CODE_TMPDIR", "/tmp")
def start(*argv, **env):
    return subprocess.Popen(argv, start_new_session=True, env={**os.environ, **env}).pid
def tool_command(name):
    if sys.argv[1] == "agy": return f"echo $$ > {name}; sleep 600 && :"
    return f"echo $$ > {name}; sleep 600 && pwd -P >| {tmp}/claude-ab12-cwd"
other_claude = """import os, subprocess
child = subprocess.Popen(["/bin/sh", "-c", os.environ["TOOL"]], start_new_session=True)
if "DETACH" not in os.environ: child.wait()"""
tool = start("/bin/sh", "-c", tool_command("tool"))
start(sys.executable, "-c", other_claude, TOOL=tool_command("other"))
if sys.argv[1] == "agy" and sys.platform == "darwin":
    start(sys.executable, "-c", other_claude, DETACH="1",
          TOOL=tool_command("detached"), CLAUDE_CODE_TMPDIR="", TMPDIR="")
elif sys.argv[1] == "agy":
    start("/bin/sh", "-c", tool_command("detached"), CLAUDE_CODE_TMPDIR="", TMPDIR="")
else:
    start("/bin/sh", "-c", "echo $$ > detached; exec sleep 600")
def stop(*_):
    os.killpg(tool, signal.SIGKILL)
    os._exit(0)
signal.signal(signal.SIGTERM, signal.SIG_IGN if sys.argv[1] == "stuck" else stop)
print(os.getpid(), file=open("claude", "w"), flush=True)
while True: signal.pause()
"#;
        const HELLO: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"agentInfo":{"name":"@agentclientprotocol/claude-agent-acp"}}}"#;
        const INITIALIZE: &[u8] = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n";
        for (claude, relay_dies) in [
            ("stops", false),
            ("stuck", false),
            ("killed", false),
            ("killed", true),
            ("agy", false),
        ] {
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let root = tmp.path().canonicalize().unwrap();
            std::fs::write(root.join("claude.py"), CLAUDE).unwrap();
            let hello = if claude == "agy" {
                HELLO.replace("@agentclientprotocol/claude-agent-acp", "agy")
            } else {
                HELLO.to_owned()
            };
            let script = format!(
                "python3 claude.py {claude} >/dev/null & read -r line; echo '{hello}'; while read -r line; do :; done"
            );
            let name = if claude == "agy" {
                "antigravity"
            } else {
                "claude"
            };
            let (record, relay, mut client) = serve_recorded(&root, &script, name).await;
            let cause = client.intent(json!("setup")).await.unwrap().start;
            client
                .accept(action(cause, "setup:1", INITIALIZE))
                .await
                .unwrap();
            let log = relay_dir(&record).join(LOG);
            while !String::from_utf8_lossy(&std::fs::read(&log).unwrap()).contains("inbound") {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let [cli, tool, other, detached] =
                ["claude", "tool", "other", "detached"].map(|name| super::pid_file(&root, name));
            #[cfg(target_os = "macos")]
            if claude == "agy" {
                let receipt = relay_dir(&record).with_file_name("child.json");
                crate::test_support::wait::await_within(
                    async {
                        loop {
                            let body = std::fs::read(&receipt).unwrap();
                            let group: serde_json::Value = serde_json::from_slice(&body).unwrap();
                            if group["shells"].get(tool.to_string()).is_some() {
                                break;
                            }
                            tokio::task::yield_now().await;
                        }
                    },
                    WAIT_CAP,
                )
                .await;
            }
            if matches!(claude, "killed" | "agy") {
                assert_eq!(unsafe { libc::kill(cli as i32, libc::SIGKILL) }, 0);
                let parent = || crate::services::process::tree::parents().unwrap()[&tool];
                assert!(super::eventually(WAIT_CAP, || parent() != cli));
            }
            if relay_dies {
                relay.abort();
                let _ = relay.await;
            }
            let closed = crate::services::agy_acp::close_relay(&record).await;
            let ended =
                super::eventually(std::time::Duration::from_secs(1), || !super::alive(tool));
            let spared = super::alive(other) && super::alive(detached);
            for pid in [tool, other, detached] {
                unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
            }
            assert_eq!(
                (closed.unwrap(), ended, spared),
                (true, true, true),
                "{claude} {relay_dies}"
            );
        }
    }
}

#[cfg(test)]
mod screen_turns {
    use std::num::NonZeroU64;

    use uuid::Uuid;

    use crate::services::agy_acp::relay::launch::{
        PromptFailure, RecordedRequest, RelayLaunch, Screen, ScreenHost, prompt_on,
        recorded_fixture::{Observation, TestRelay},
    };
    use crate::services::session_host::model::{
        HostMutation, HostStatusObservation, InterruptOutcome,
    };
    use crate::services::tui_o::{ownership::OwnershipGate, store::agy_delivery::TurnKey};
    use crate::test_support::wait::WAIT_CAP;

    struct Terminal {
        state: std::sync::Mutex<&'static str>,
        sent: std::sync::Mutex<Vec<String>>,
        log: std::path::PathBuf,
    }

    impl Terminal {
        fn write(&self, steps: &[(u64, &str, &str, usize)]) {
            use std::io::Write;
            let mut log = std::fs::File::options();
            let mut log = log.create(true).append(true).open(&self.log).unwrap();
            for (step_index, kind, content, tools) in steps {
                let step = serde_json::json!({"step_index": step_index, "type": kind,
                    "status": "DONE", "content": content, "tool_calls": vec![(); *tools]});
                writeln!(log, "{step}").unwrap();
            }
        }
    }

    impl ScreenHost for std::sync::Arc<Terminal> {
        fn status(&self) -> HostStatusObservation {
            let state = serde_json::json!({"state": *self.state.lock().unwrap()});
            let seen = crate::services::session_host::model::Osc7501Record::root(&state, None);
            HostStatusObservation::Reported(seen.unwrap())
        }

        fn submit(&self, text: &str) -> HostMutation {
            *self.state.lock().unwrap() = "working";
            self.sent.lock().unwrap().push(text.into());
            if text == "queued" {
                self.write(&[
                    (2, "USER_INPUT", text, 0),
                    (3, "PLANNER_RESPONSE", "first answer", 1),
                ]);
            }
            if text != "original" {
                return HostMutation::Confirmed;
            }
            self.write(&[
                (2, "USER_INPUT", "<REQUEST>\noriginal\n</REQUEST>", 0),
                (3, "PLANNER_RESPONSE", "looking", 1),
                (4, "PLANNER_RESPONSE", "new answer", 0),
                (5, "USER_INPUT", "typed at the terminal", 0),
                (6, "PLANNER_RESPONSE", "another answer", 0),
            ]);
            HostMutation::Confirmed
        }

        fn merge(&self) {}

        fn interrupt(&self) -> InterruptOutcome {
            unreachable!()
        }

        fn close(&self) -> Result<(), String> {
            unreachable!()
        }
    }

    fn fixture(
        root: &std::path::Path,
        id: &str,
    ) -> (RelayLaunch, Screen, std::sync::Arc<Terminal>) {
        let mut provider = crate::services::agy_acp::Launch {
            program: "agy".into(),
            resolution: None,
            args: Vec::new(),
            cwd: root.to_owned(),
            env: vec![("HOME".into(), root.to_str().unwrap().into())],
            unset_env: Vec::new(),
        };
        provider.on_screen(Some(id), &Default::default());
        let plan = TestRelay::plan();
        let launch = RelayLaunch::on_screen(plan, &provider, Default::default(), true).unwrap();
        let logs = root.join(".gemini/antigravity-cli/brain").join(id);
        let logs = logs.join(".system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let terminal = std::sync::Arc::new(Terminal {
            state: std::sync::Mutex::new("idle"),
            sent: Default::default(),
            log: logs.join("transcript_full.jsonl"),
        });
        terminal.write(&[
            (0, "USER_INPUT", "original", 0),
            (1, "PLANNER_RESPONSE", "old answer", 0),
        ]);
        let screen = Screen::new(std::sync::Arc::new(terminal.clone()));
        (launch, screen, terminal)
    }

    #[tokio::test(start_paused = true)]
    async fn a_screen_turn_delivers_only_its_own_answer_and_never_types_into_a_question() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let id = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
        let (launch, screen, terminal) = fixture(root.path(), id);
        let gate = OwnershipGate::default();
        let authority = (&gate, gate.acquired());
        let turn = async |id_of_turn: u64| {
            let request = RecordedRequest {
                key: TurnKey {
                    destination: NonZeroU64::new(41).unwrap(),
                    id: NonZeroU64::new(id_of_turn).unwrap(),
                    nonce: Uuid::new_v4(),
                },
                prompt: "original",
                system: None,
                model: None,
                effort: None,
                cswap_account: None,
                fast: None,
                resume: Some(id),
                cancel: None,
                budget: WAIT_CAP,
                project: false,
            };
            let mut seen = Observation::default();
            let sent = prompt_on((&launch, Some(&screen)), request, authority, &mut seen).await;
            (sent, seen.terminal)
        };
        let (sent, answer) = turn(19).await;
        assert!(sent.is_ok(), "{sent:?}");
        assert_eq!(answer.as_deref(), Some("looking\n\nnew answer"));

        *terminal.state.lock().unwrap() = "blocked";
        let (held, answer) = turn(20).await;
        assert!(matches!(held, Err(PromptFailure::Refused(_))), "{held:?}");
        assert_eq!((answer, terminal.sent.lock().unwrap().len()), (None, 1));
    }

    #[tokio::test]
    async fn a_queued_screen_followup_reaches_the_same_turn_once_pg() {
        use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
        use crate::services::agy_acp::relay::{
            launch::recorded_fixture::Seen, output::RecordedPrompt,
        };
        use crate::services::agy_acp::{recorded_steering::active, relay::steering_tests};
        let root = crate::config::TestRuntimeRootGuard::with_env_lock();
        let _enabled = steering_tests::enable();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let id = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
        let (launch, screen, terminal) = fixture(root.path(), id);
        let key = TurnKey {
            destination: NonZeroU64::new(41).unwrap(),
            id: NonZeroU64::new(19).unwrap(),
            nonce: Uuid::new_v4(),
        };
        let plan = launch.plan();
        let owner = &plan.owner;
        let nonce = plan.execution_nonce.simple().to_string();
        let execution = test_support::record(owner, &nonce, HostedState::Bound);
        sqlx::query("INSERT INTO sessions(session_key,provider,status,identity_kind,channel_id,discord_token_hash,instance_id,hosted_execution)
                     VALUES ('screen','antigravity','idle','discord_channel','41',$1,$2,$3)")
            .bind(&owner.discord_token_hash).bind(&owner.owner_node).bind(test_support::wire(&execution))
            .execute(&pool).await.unwrap();
        let turn = key.nonce.to_string();
        assert!(
            execution
                .bind_selector_pg(&pool, id, None, Some(&turn), None)
                .await
                .unwrap()
        );
        let gate = crate::services::tui_o::ownership::gate(&owner.provider);
        let request = RecordedRequest {
            key,
            prompt: "queued",
            resume: Some(id),
            budget: WAIT_CAP,
            cancel: None,
            system: None,
            model: None,
            effort: None,
            cswap_account: None,
            fast: None,
            project: false,
        };
        let first = tokio::sync::Notify::new();
        let later = tokio::sync::Notify::new();
        let mut replies = Vec::new();
        let mut seen = Seen(|prompt: &RecordedPrompt| {
            first.notify_one();
            if prompt.output.body.ends_with("같은 답") {
                later.notify_one();
            }
            if prompt.terminal.is_some() {
                replies.push((
                    prompt.output.body.clone(),
                    prompt
                        .screen_decision
                        .as_ref()
                        .map(|end| end.pending().to_vec()),
                    prompt.completed(),
                ));
            }
        });
        let send = prompt_on(
            (&launch, Some(&screen)),
            request,
            (&gate, gate.acquired()),
            &mut seen,
        );
        let offer = async {
            first.notified().await;
            let seat = active(key.destination.get()).unwrap();
            let mut cadence = tokio::time::interval(std::time::Duration::from_millis(47));
            for (message, text) in [
                (20, "구리여우"),
                (21, "연두그늘"),
                (22, "추가 요청\t두  칸\n둘째 줄\t표식 여름비파"),
                (23, "같은 글"),
                (24, "같은 글"),
                (25, "같은 글"),
                (26, "같은 글"),
                (27, "첫 글"),
                (28, "둘째 글"),
                (29, "하나\n\n다음 줄"),
                (30, "둘"),
                (31, "셋"),
            ] {
                cadence.tick().await;
                seat.offer(
                    &pool,
                    &owner.discord_token_hash,
                    message,
                    (text.into(), None),
                    |act| {
                        act();
                        true
                    },
                    |_, _, _| Ok(()),
                )
                .await;
            }
            terminal.write(&[
                (4, "GENERIC", "", 0),
                (5, "USER_INPUT", "<USER_REQUEST>연두그늘</USER_REQUEST>", 0),
                (6, "PLANNER_RESPONSE", "연두그늘 답", 0),
                (
                    9,
                    "USER_INPUT",
                    "<USER_REQUEST>추가 요청    두 칸\n둘째 줄  표식 여름비파</USER_REQUEST>",
                    0,
                ),
                (10, "PLANNER_RESPONSE", "여름비파 답", 0),
                (11, "USER_INPUT", "<USER_REQUEST>같은 글</USER_REQUEST>", 0),
                (12, "PLANNER_RESPONSE", "같은 답", 0),
                (13, "USER_INPUT", "<USER_REQUEST>같은 글</USER_REQUEST>", 0),
                (14, "PLANNER_RESPONSE", "같은 답", 0),
            ]);
            *terminal.state.lock().unwrap() = "done";
            later.notified().await;
            tokio::time::pause();
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            tokio::time::resume();
            for (index, body, reply) in [
                (15, "구리여우", "구리여우 답"),
                (17, "같은 글\n같은 글", "같은 답 같은 답"),
                (19, "첫 글\n둘째 글", "첫 답 둘째 답"),
                (21, "하나\n\n다음 줄\n둘\n셋", "세 글 답"),
            ] {
                let input = format!(
                    "<USER_REQUEST>\n{body}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>context</ADDITIONAL_METADATA>"
                );
                terminal.write(&[
                    (index, "USER_INPUT", &input, 0),
                    (index + 1, "PLANNER_RESPONSE", reply, 0),
                ]);
            }
        };
        let (sent, ()) =
            crate::test_support::wait::await_within(async { tokio::join!(send, offer) }, WAIT_CAP)
                .await;
        sent.unwrap();
        let expected = "first answer\n\n연두그늘 답\n\n여름비파 답\n\n같은 답\n\n같은 답\n\n구리여우 답\n\n같은 답 같은 답\n\n첫 답 둘째 답\n\n세 글 답";
        assert_eq!(replies, [(expected.to_owned(), Some(vec![]), true)]);
    }
}
