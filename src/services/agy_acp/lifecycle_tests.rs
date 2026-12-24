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
    ) -> crate::services::provider::ProviderTurnRequest {
        crate::services::provider::ProviderTurnRequest {
            provider: crate::services::provider::ProviderKind::Antigravity,
            prompt: "hello".into(),
            system_prompt: None,
            tool_policy: Default::default(),
            model: None,
            working_directory: root.join("tmp"),
            timeout: std::time::Duration::from_secs(10),
            cancel: None,
            auth_overlay,
        }
    }

    #[test]
    fn test_instance_recorded_acp_spawn_uses_declared_tmpdir() {
        use crate::config::test_instance::{self, read_json_for_test, test_support as fixture};
        use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
        use crate::db::dispatched_sessions::hosted_execution::{HostedOwner, test_support::owner};
        use crate::services::agy_acp::{
            installed,
            plan::RecordedStdio,
            relay::launch::{RELAY_ENV, RelayLaunch, serve},
        };
        use crate::services::herdr_launch::HerdrLaunchEndpoint;
        use crate::services::provider::ProviderKind;
        use crate::services::provider_auth_profile::{ProviderAuthOverlay, resolve};
        use crate::services::session_host::ServerWitness;
        use crate::test_support::wait::await_within;
        use std::collections::BTreeMap;

        const CHILD: &str = "ADK_AGY_RECORDED_TMP_CHILD";
        const AMBIENT: [&str; 6] = [
            "SYNTHETIC_AMBIENT",
            "HERDR_ENV",
            "HERDR_PANE_ID",
            "HERDR_SESSION",
            "HERDR_PANE_RUNTIME_ID",
            RELAY_ENV,
        ];
        let name = concat!(
            module_path!(),
            "::test_instance_recorded_acp_spawn_uses_declared_tmpdir"
        )
        .split_once("::")
        .unwrap()
        .1;
        if std::env::var_os(CHILD).is_none() {
            let (_temp, root, _) = fixture::agy_fixture();
            let manifest = root.join("manifest.json");
            let mut declaration = read_json_for_test(&manifest).unwrap();
            declaration["profile"]["name"] = json!("agy-acp");
            std::fs::write(&manifest, declaration.to_string()).unwrap();
            let output = fixture::command(&root)
                .current_dir(&root)
                .args(["--exact", name, "--nocapture"])
                .env(CHILD, "1")
                .envs(AMBIENT.map(|key| (key, "fixture")))
                .output()
                .unwrap();
            fixture::assert_single_test_passed(&output, name);
            return;
        }

        test_instance::initialize().unwrap();
        let instance = test_instance::current().unwrap().unwrap();
        let root = &instance.root;
        let destination = 41;
        let old_tmp = root
            .join("agy_acp")
            .join(destination.to_string())
            .join("tmp");
        let overlay = resolve(
            ProviderKind::Antigravity,
            Some("test-antigravity"),
            None,
            &Default::default(),
        )
        .unwrap();
        let validate = |overlay: &ProviderAuthOverlay| {
            test_instance::environment::validate_overlay(
                "antigravity",
                &overlay.profile_id,
                overlay.home.as_deref(),
                &overlay.env,
            )
        };
        validate(&overlay).unwrap();
        let mut invalid = overlay.clone();
        invalid
            .env
            .insert("TMPDIR".into(), old_tmp.to_str().unwrap().into());
        let rejection = "test instance host declaration rejected";
        assert_eq!(validate(&invalid).unwrap_err(), rejection);

        let request = acp_request(root, overlay);
        let capture = root.join("runtime/agy-env");
        std::fs::write(&capture, "").unwrap();
        let provider = installed(
            &request.provider,
            &request.tool_policy,
            &request.working_directory,
            &request.auth_overlay,
            destination,
        )
        .unwrap();
        assert_eq!(provider.unset_env, ["NVIDIA_API_KEY"]);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut relay_keys = Vec::new();
        for reject in [true, false] {
            let mut launch = provider.clone();
            launch.env.push(("HERDR_FUTURE_KEY".into(), "1".into()));
            if reject {
                launch
                    .env
                    .push(("TMPDIR".into(), old_tmp.to_str().unwrap().into()));
            }
            let plan = RecordedStdio {
                logical_channel: destination,
                endpoint: HerdrLaunchEndpoint {
                    execution_node: instance.instance_id.clone(),
                    config_key: instance.herdr.endpoint_key.clone(),
                    socket_addr: instance.herdr.socket.display().to_string(),
                    herdr_session: instance.herdr.session.clone(),
                },
                owner: HostedOwner {
                    provider: "antigravity".into(),
                    runtime_root: root.display().to_string(),
                    owner_node: instance.instance_id.clone(),
                    ..owner(&destination.to_string())
                },
                identity: SessionIdentityKind::DiscordChannel,
                execution_nonce: uuid::Uuid::new_v4(),
                witness: ServerWitness::for_test(1),
            };
            let relay = RelayLaunch::prepare(
                &root.join("ar"),
                plan,
                &launch,
                instance.herdr.endpoint_key.clone(),
                std::path::Path::new("/usr/bin/env"),
            )
            .unwrap();
            let spec = relay.dir().parent().unwrap().join("spec.json");
            let document = read_json_for_test(&spec).unwrap();
            let unset_env = document["unset_env"].as_array().unwrap();
            assert!(unset_env.contains(&json!("NVIDIA_API_KEY")));
            assert!(unset_env.contains(&json!("HERDR_SESSION")));
            if !reject {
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
                relay_keys = env
                    .lines()
                    .filter_map(|line| line.split_once('='))
                    .filter(|(key, _)| key.starts_with("HERDR_"))
                    .map(|(key, _)| key.to_owned())
                    .collect();
            }
            let result = runtime.block_on(await_within(serve(&spec), WAIT_CAP));
            if reject {
                assert_eq!(result.unwrap_err().to_string(), rejection);
                let captured = std::fs::read_to_string(&capture).unwrap();
                assert!(!captured.lines().any(|line| line == "ADK_CHILD acp"));
            } else {
                result.unwrap();
            }
            let mut prefix = Prefix::open(relay.dir(), relay.header()).unwrap();
            let end = prefix.durable_end().unwrap();
            let first = prefix.next_until(end).unwrap().unwrap().record;
            if reject {
                let Record::Intent { epoch: 0, body } = first else {
                    panic!("expected a rejected spawn to record its intent, got {first:?}");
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

        assert!(!old_tmp.exists());
        let captured = std::fs::read_to_string(capture).unwrap();
        assert_eq!(
            captured
                .lines()
                .filter(|line| *line == "ADK_CHILD acp")
                .count(),
            1
        );
        let (_, values) = captured.split_once("ADK_CHILD acp\n").unwrap();
        let values: BTreeMap<_, _> = values
            .lines()
            .filter_map(|line| line.split_once('='))
            .collect();
        assert_eq!(
            values.get("TMPDIR").copied(),
            request.working_directory.to_str()
        );
        let login = root.parent().unwrap().parent().unwrap().join("agy-login");
        assert_eq!(values.get("HOME").copied(), login.to_str());
        let expected_path = std::env::var("PATH").unwrap();
        assert_eq!(values.get("PATH").copied(), Some(expected_path.as_str()));
        assert_eq!(values.get("AGENTDESK_TEST_AGY_LOGIN"), Some(&"1"));
        assert_eq!(values.get("AGY_CLI_DISABLE_AUTO_UPDATE"), Some(&"1"));
        let child_keys: Vec<_> = values
            .keys()
            .filter(|key| key.starts_with("HERDR_"))
            .collect();
        assert!(
            relay_keys.is_empty() && child_keys.is_empty(),
            "relay {relay_keys:?}, agy {child_keys:?}"
        );
        for key in AMBIENT
            .into_iter()
            .chain(["NVIDIA_API_KEY", "GEMINI_API_KEY"])
        {
            assert!(!values.contains_key(key), "unexpected child key: {key}");
        }
    }

    #[test]
    fn agy_installed_non_instance_keeps_channel_tmpdir() {
        use crate::config::test_instance::{requested, test_support as fixture};
        use crate::services::agy_acp::installed;
        use crate::services::provider::ProviderKind;
        use crate::services::provider_auth_profile::{ProviderAuthProfileDef, resolve};

        const CHILD: &str = "ADK_AGY_NON_INSTANCE_TMP_CHILD";
        let name = concat!(
            module_path!(),
            "::agy_installed_non_instance_keeps_channel_tmpdir"
        )
        .split_once("::")
        .unwrap()
        .1;
        if std::env::var_os(CHILD).is_none() {
            let (_temp, root, home) = fixture::agy_fixture();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .current_dir(&root)
                .env_clear()
                .env(CHILD, "1")
                .env("HOME", root.join("home"))
                .env("PATH", "/usr/bin:/bin")
                .env("AGENTDESK_ROOT_DIR", &root)
                .env("AGENTDESK_AGY_PATH", home.join("agy-bin/agy"))
                .args(["--exact", name, "--nocapture"])
                .output()
                .unwrap();
            fixture::assert_single_test_passed(&output, name);
            return;
        }

        assert!(!requested());
        let root = std::path::PathBuf::from(std::env::var_os("AGENTDESK_ROOT_DIR").unwrap());
        let overlay = resolve(
            ProviderKind::Antigravity,
            Some("fixture-agy"),
            None,
            &[(
                "fixture-agy".into(),
                ProviderAuthProfileDef {
                    provider: "antigravity".into(),
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
        )
        .unwrap();
        let request = acp_request(&root, overlay);
        for channel in [41, 42] {
            let launch = installed(
                &request.provider,
                &request.tool_policy,
                &request.working_directory,
                &request.auth_overlay,
                channel,
            )
            .unwrap();
            let tmp = root.join("agy_acp").join(channel.to_string()).join("tmp");
            assert!(tmp.is_dir());
            assert_eq!(
                launch.env,
                [
                    ("AGY_CLI_DISABLE_AUTO_UPDATE".to_owned(), "1".to_owned()),
                    ("TMPDIR".to_owned(), tmp.display().to_string())
                ]
            );
            assert_eq!(
                launch.args,
                [
                    "acp",
                    "--dangerously-skip-permissions",
                    "--app-data-dir",
                    "antigravity-acp"
                ]
            );
            assert_eq!(launch.cwd, request.working_directory);
            assert_eq!(launch.unset_env, ["NVIDIA_API_KEY"]);
        }
    }

    #[test]
    fn claude_and_codex_launch_their_adapter_with_the_installed_cli() {
        use crate::config::TestEnvVarGuard;
        use crate::services::agy_acp::{CLAUDE_CLI, installed};
        use crate::services::claude_command::ClaudeBinary;
        use crate::services::provider::ProviderKind;
        use crate::services::provider_auth_profile::ProviderAuthOverlay;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let cli = root.join("cli");
        std::fs::write(&cli, "#!/bin/sh\necho 1.0.0\n").unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _root = TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", &root);
        let _clis = ["AGENTDESK_CLAUDE_PATH", "AGENTDESK_CODEX_PATH"]
            .map(|name| TestEnvVarGuard::set_path_after_shared_test_env_lock(name, &cli));
        CLAUDE_CLI.get_or_init(|| || ClaudeBinary::resolve().map(|(_, resolution)| resolution));
        let bin = root.join("acp-agents/node_modules/.bin");
        std::fs::create_dir_all(&bin).unwrap();
        let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        for (provider, entry, variable) in [
            (
                ProviderKind::Claude,
                "claude-agent-acp",
                "CLAUDE_CODE_EXECUTABLE",
            ),
            (ProviderKind::Codex, "codex-acp", "CODEX_PATH"),
        ] {
            let mut overlay = ProviderAuthOverlay::default_for(provider.clone());
            overlay.env.insert("ACCOUNT_HOME".into(), "account".into());
            overlay.unset.insert("ACCOUNT_KEY".into());
            let mut request = acp_request(&root, overlay);
            request.provider = provider;
            std::os::unix::fs::symlink(root.join(entry), bin.join(entry)).unwrap();
            let refused = installed(
                &request.provider,
                &request.tool_policy,
                &request.working_directory,
                &request.auth_overlay,
                41,
            )
            .err()
            .unwrap();
            assert!(refused.ends_with("ACP adapter not found"), "{refused}");
            std::fs::write(root.join(entry), "").unwrap();
            let launch = installed(
                &request.provider,
                &request.tool_policy,
                &request.working_directory,
                &request.auth_overlay,
                41,
            )
            .unwrap();
            assert_eq!(launch.program, bin.join(entry));
            assert!(launch.args.is_empty(), "{:?}", launch.args);
            assert_eq!(
                launch.env,
                [
                    pair("ACCOUNT_HOME", "account"),
                    pair(variable, cli.to_str().unwrap())
                ]
            );
            assert_eq!(launch.unset_env, ["ACCOUNT_KEY"]);
            assert_eq!(launch.cwd, request.working_directory);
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

            // An unrelated or incompatible attachment cannot revoke the current seat.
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
                Record::WriteResult { accepted_start, complete: true } if accepted_start == accepted.start)));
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

        // An independent controller exits without reading its ACKs. Its last request crosses
        // the socket in two parts with a controller replacement between them.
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
                if prefix.iter().any(|e| matches!(e.record, Record::WriteResult { accepted_start, complete: false } if accepted_start == accepted.start)) {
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
}
