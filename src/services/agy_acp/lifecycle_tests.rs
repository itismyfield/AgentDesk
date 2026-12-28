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

    use super::WAIT_CAP;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedExecution, HostedState, test_support,
    };
    use crate::services::agy_acp::relay::{
        Action, Controller, Direction, Entry, Header, LOG, Prefix, Record, Relay, SOCKET,
    };
    use crate::services::tui_o::store::fault::{self, Keep, Step};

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
            provider: crate::services::provider::ProviderKind::Antigravity,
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
        let temp = tempfile::tempdir().unwrap();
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
            .env("PATH", "/usr/bin:/bin")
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

    fn relay_launch(
        root: &Path,
        provider: &str,
        launch: &super::Launch,
    ) -> crate::services::agy_acp::relay::launch::RelayLaunch {
        use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
        use crate::db::dispatched_sessions::hosted_execution::{HostedOwner, test_support::owner};
        use crate::services::hosted_launch::HostedLaunchEndpoint;

        let plan = crate::services::agy_acp::plan::RecordedStdio {
            logical_channel: 41,
            core: Some(crate::services::agy_acp::plan::RelayCore {
                endpoint: HostedLaunchEndpoint {
                    execution_node: "node".into(),
                    config_key: "host".into(),
                    socket_addr: root.join("hosted.sock").display().to_string(),
                    session_name: "session".into(),
                },
                witness: crate::services::session_host::ServerWitness::for_test(1),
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
        use crate::services::agy_acp::{
            installed,
            relay::launch::{RELAY_ENV, serve},
        };
        use crate::services::provider::ProviderKind;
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
            let relay = relay_launch(&root, "antigravity", &launch);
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
        const AMBIENT: [&str; 6] = [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "OPENAI_API_KEY",
            "CLAUDECODE",
            "AGENTDESK_BINDING_CONTEXT",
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
            let mut overlay = ProviderAuthOverlay::default_for(dialect.provider());
            let mut request = acp_request(&root, overlay.clone());
            request.provider = dialect.provider();
            let missing = installed(&request, 41).err().unwrap();
            assert_eq!(missing, "공식 통신 프로그램이 설치되어 있지 않아요.");
            let seen = root.join(entry);
            let script = format!("#!/bin/sh\n/usr/bin/env > '{}'\n", seen.display());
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
                let relay = relay_launch(&root, dialect.id(), &launch);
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
                "while [ ! -f go ]; do sleep 0.02; done; echo inbound; read line",
            );
            let mut client = Controller::attach(&dir, &id).await.unwrap();
            let before = client.frontier().await.unwrap();
            let _fault = fault::plant(
                &dir,
                Step::Append(Keep::All),
                std::io::ErrorKind::Other,
                Some(1),
            );
            std::fs::write(dir.join("go"), []).unwrap();
            assert_eq!(
                server.await.unwrap().unwrap_err().kind(),
                std::io::ErrorKind::Other
            );
            let physical_end = std::fs::metadata(dir.join(LOG)).unwrap().len();
            assert!(physical_end > before);
            assert!(client.frontier().await.is_err());
            let mut prefix = Prefix::open(&dir, &id).unwrap();
            assert_eq!(prefix.durable_end().unwrap(), before);
            assert!(prefix.next_until(physical_end).is_err());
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

    async fn serve_recorded(root: &Path, script: &str) -> (HostedExecution, Served, Controller) {
        let provider = super::Launch {
            program: "/bin/sh".into(),
            resolution: None,
            args: vec!["-c".into(), script.into()],
            cwd: root.to_owned(),
            env: Vec::new(),
            unset_env: Vec::new(),
        };
        let launch = relay_launch(root, "antigravity", &provider);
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
        let (record, relay, mut client) = serve_recorded(&root, script).await;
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
    return f"echo $$ > {name}; sleep 600 && pwd -P >| {tmp}/claude-ab12-cwd"
other_claude = """import os, subprocess
subprocess.run(["/bin/sh", "-c", os.environ["TOOL"]], start_new_session=True)"""
tool = start("/bin/sh", "-c", tool_command("tool"))
start(sys.executable, "-c", other_claude, TOOL=tool_command("other"))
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
        ] {
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let root = tmp.path().canonicalize().unwrap();
            std::fs::write(root.join("claude.py"), CLAUDE).unwrap();
            let script = format!(
                "python3 claude.py {claude} >/dev/null & read -r line; echo '{HELLO}'; while read -r line; do :; done"
            );
            let (record, relay, mut client) = serve_recorded(&root, &script).await;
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
            if claude == "killed" {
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
    use crate::services::session_host::model::{HostMutation, HostStatusObservation};
    use crate::services::tui_o::{ownership::OwnershipGate, store::agy_delivery::TurnKey};
    use crate::test_support::wait::WAIT_CAP;

    struct Terminal {
        state: std::sync::Mutex<&'static str>,
        sent: std::sync::Mutex<Vec<String>>,
        interrupt_rests: std::sync::atomic::AtomicBool,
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
            let state = *self.state.lock().unwrap();
            if state == "exited" {
                return HostStatusObservation::Exited;
            }
            let state = serde_json::json!({"state": state});
            let seen = crate::services::session_host::model::Osc7501Record::root(&state, None);
            HostStatusObservation::Reported(seen.unwrap())
        }

        fn submit(&self, text: &str) -> HostMutation {
            *self.state.lock().unwrap() = "working";
            self.sent.lock().unwrap().push(text.into());
            if text == "queued" {
                self.write(&[(2, "USER_INPUT", text, 0)]);
                return HostMutation::Confirmed;
            }
            if text == "follow up" {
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

        fn merge(&self) {
            panic!("not running a tool")
        }

        fn stop(&self, end: bool) -> Result<(), String> {
            if end {
                *self.state.lock().unwrap() = "exited";
            } else if self
                .interrupt_rests
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                *self.state.lock().unwrap() = "idle";
            }
            Ok(())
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
            interrupt_rests: Default::default(),
            log: logs.join("transcript_full.jsonl"),
        });
        terminal.write(&[
            (0, "USER_INPUT", "original", 0),
            (1, "PLANNER_RESPONSE", "old answer", 0),
        ]);
        let screen = Screen(std::sync::Arc::new(terminal.clone()));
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
                fast: None,
                resume: Some(id),
                cancel: None,
                budget: WAIT_CAP,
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

    #[tokio::test(start_paused = true)]
    async fn a_recovered_screen_consumes_whole_inputs_and_stops_on_unreadable_log() {
        use crate::services::agy_acp::recorded_steering::cancel_recovered;
        use crate::services::agy_acp::relay::output::{RecordedTerminal, StopReason};
        use crate::services::provider::CancelToken;
        use std::sync::Arc;
        use std::time::Duration;

        let cases = [
            (
                &["A", "B"][..],
                Some("A B"),
                "done",
                None,
                false,
                Some("answer"),
                Some((vec![], RecordedTerminal::Stop(StopReason::EndTurn))),
            ),
            (
                &["A\tB"],
                Some("A    B"),
                "done",
                None,
                false,
                Some("answer"),
                Some((vec![], RecordedTerminal::Stop(StopReason::EndTurn))),
            ),
            (
                &["A", "B"],
                Some("B"),
                "done",
                None,
                false,
                Some("답이 끝나기 전에 터미널에서 다른 글이 들어와 여기서 멈췄어요."),
                Some((vec![20, 21], RecordedTerminal::Refused)),
            ),
            (
                &["alpha"],
                Some("alphabet"),
                "done",
                None,
                false,
                Some("답이 끝나기 전에 터미널에서 다른 글이 들어와 여기서 멈췄어요."),
                Some((vec![20], RecordedTerminal::Refused)),
            ),
            (
                &["A", "A"],
                Some("A"),
                "exited",
                None,
                false,
                Some("answer"),
                Some((vec![21], RecordedTerminal::Stop(StopReason::EndTurn))),
            ),
            (
                &[],
                None,
                "working",
                Some("explicit_stop"),
                true,
                Some(""),
                Some((vec![], RecordedTerminal::Stop(StopReason::Cancelled))),
            ),
            (
                &[],
                None,
                "idle",
                Some("explicit_stop"),
                false,
                Some(""),
                Some((vec![], RecordedTerminal::Stop(StopReason::Cancelled))),
            ),
            (
                &[],
                None,
                "working",
                Some("explicit_stop"),
                false,
                None,
                None,
            ),
            (
                &[],
                None,
                "working",
                Some("session_teardown"),
                false,
                None,
                None,
            ),
            (
                &[],
                None,
                "gone_after_read",
                None,
                false,
                Some(
                    "answer\n\n화면 agy가 끝나서 답을 끝까지 받지 못했어요. 다시 보내면 같은 대화를 다시 열어요.",
                ),
                Some((vec![], RecordedTerminal::Refused)),
            ),
        ];
        let id = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
        let gate = crate::services::tui_o::ownership::gate("agy-screen-input-stop-fixture");
        let mut actual = Vec::new();
        let mut expected = Vec::new();
        for (inputs, joined, status, cancellation, reacts, body, terminal) in cases {
            let root = tempfile::tempdir_in("/tmp").unwrap();
            let (launch, screen, host) = fixture(root.path(), id);
            let key = TurnKey {
                destination: NonZeroU64::new(411415).unwrap(),
                id: NonZeroU64::new(19).unwrap(),
                nonce: Uuid::new_v4(),
            };
            let token = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
                key.nonce.to_string(),
            )));
            let routed = cancellation == Some("explicit_stop");
            let supplied = cancellation.filter(|_| !routed).map(|reason| {
                token.publish_cancel(reason);
                &token
            });
            host.interrupt_rests
                .store(reacts, std::sync::atomic::Ordering::Relaxed);
            let first = serde_json::json!({"step_index":2, "type":"USER_INPUT", "created_at":10, "content":"initial"});
            std::fs::write(&host.log, format!("{first}\n")).unwrap();
            if status == "gone_after_read" {
                host.write(&[(3, "PLANNER_RESPONSE", "answer", 0)]);
            } else if let Some(joined) = joined {
                host.write(&[
                    (
                        3,
                        "USER_INPUT",
                        &format!("<USER_REQUEST>{joined}</USER_REQUEST>"),
                        0,
                    ),
                    (4, "PLANNER_RESPONSE", "answer", 0),
                ]);
            } else {
                use std::io::Write;
                let mut log = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&host.log)
                    .unwrap();
                write!(log, "{{broken").unwrap();
                if status != "idle" {
                    writeln!(log).unwrap();
                }
            }
            *host.state.lock().unwrap() = if status == "gone_after_read" {
                "working"
            } else {
                status
            };
            let inputs = inputs
                .iter()
                .enumerate()
                .map(|(i, text)| (20 + i as u64, (*text).to_owned()))
                .collect();
            let written = Arc::new(tokio::sync::Notify::new());
            let mut seen = Observation {
                written: (status == "gone_after_read").then(|| written.clone()),
                ..Default::default()
            };
            let folder = root.path().join(".gemini/antigravity-cli");
            let mut header = launch.header().clone();
            header.destination = key.destination.get();
            let recovery = screen.recover(
                (&header, key),
                (&folder, id, "initial", 10),
                inputs,
                Vec::new(),
                ((&gate, gate.acquired()), supplied),
                &mut seen,
            );
            let (result, requested) = tokio::join!(biased;
                tokio::time::timeout(Duration::from_secs(45), recovery),
                async {
                    if routed {
                        cancel_recovered(key, header.execution_nonce)
                    } else if status == "gone_after_read" {
                        if tokio::time::timeout(Duration::from_secs(5), written.notified()).await.is_err() {
                            return false;
                        }
                        use std::io::Write;
                        writeln!(std::fs::OpenOptions::new().append(true).open(&host.log).unwrap(), "{{broken").unwrap();
                        *host.state.lock().unwrap() = "exited";
                        true
                    } else {
                        true
                    }
                },
            );
            let (settled, finished) = match result {
                Ok(Ok(Some(prompt))) => (
                    Some((prompt.screen_pending.unwrap(), prompt.terminal.unwrap().1)),
                    true,
                ),
                Ok(Err(_)) => (None, true),
                _ => (None, false),
            };
            actual.push((seen.terminal, settled, finished, requested));
            expected.push((
                body.map(str::to_owned),
                terminal,
                !(routed && status == "working" && !reacts),
                true,
            ));
        }
        assert_eq!(actual, expected);
    }

    #[tokio::test]
    async fn a_queued_screen_followup_reaches_the_same_turn_once_pg() {
        use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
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
            fast: None,
        };
        let first = std::sync::Arc::new(tokio::sync::Notify::new());
        let mut seen = Observation {
            written: Some(first.clone()),
            ..Default::default()
        };
        let send = prompt_on(
            (&launch, Some(&screen)),
            request,
            (&gate, gate.acquired()),
            &mut seen,
        );
        let offer = async {
            first.notified().await;
            if let Some(seat) = active(41) {
                seat.offer(
                    &pool,
                    &owner.discord_token_hash,
                    20,
                    "follow up".into(),
                    |act| {
                        act();
                        true
                    },
                    |_, _, _| Ok(()),
                )
                .await;
            }
            terminal.write(&[
                (3, "PLANNER_RESPONSE", "first answer", 0),
                (4, "USER_INPUT", "<USER_REQUEST>follow up</USER_REQUEST>", 0),
                (5, "PLANNER_RESPONSE", "second answer", 0),
            ]);
            *terminal.state.lock().unwrap() = "done";
        };
        let (sent, ()) =
            crate::test_support::wait::await_within(async { tokio::join!(send, offer) }, WAIT_CAP)
                .await;
        let typed = terminal.sent.lock().unwrap().clone();
        assert_eq!(
            (sent.is_ok(), typed, seen.terminal.as_deref()),
            (
                true,
                vec!["queued".to_owned(), "follow up".to_owned()],
                Some("first answer\n\nsecond answer")
            )
        );
    }
}
