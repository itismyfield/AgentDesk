use super::*;
use crate::services::dcserver_singleton::Singleton;
use crate::services::stream_json_cli::child_ownership;
use crate::services::stream_json_cli::codec::AgyCodec;
use crate::test_support::wait::{WAIT_CAP, await_within};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use tokio::process::Child as TestChild;

const ID: &str = "c1c2e570-1f0e-466a-aa13-6aa3dbf604cb";

fn shell(dir: &std::path::Path, lines: &[Value]) -> PreparedCommand {
    let mut args = vec![
        "-c".into(),
        "printf '%s\\n' \"$@\"".into(),
        "agy-fixture".into(),
    ];
    args.extend(lines.iter().map(Value::to_string));
    PreparedCommand {
        executable: "/bin/sh".into(),
        resolution: BinaryResolution {
            requested_binary: "sh".into(),
            resolved_path: Some("/bin/sh".into()),
            canonical_path: None,
            source: None,
            attempts: vec![],
            failure_kind: None,
            exec_path: None,
        },
        args,
        redacted_args: vec![],
        current_dir: dir.into(),
        env: vec![],
        unset_env: vec![],
        codec: Box::new(AgyCodec::new()),
    }
}

fn transcript() -> Vec<Value> {
    vec![
        json!({"event": "init", "conversation_id": ID}),
        json!({"event": "step_update", "step_type": "agent_response", "text_delta": "draft"}),
    ]
}

fn result(body: &str) -> Value {
    json!({"event": "result", "result": {"status": "SUCCESS", "conversation_id": ID, "response": body}})
}

#[test]
fn legacy_headless_uses_delta_done_and_never_creates_a_spool() {
    let root = tempfile::tempdir().unwrap();
    let mut lines = transcript();
    lines.push(result("final"));
    let (tx, rx) = std::sync::mpsc::channel();
    run_prepared(shell(root.path(), &lines), tx, Duration::ZERO, None).unwrap();
    assert!(rx.try_iter().any(|message| matches!(
        message, StreamMessage::Done { result, .. } if result == "draft"
    )));
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

const OWNERSHIP_FIXTURE: &str = "agy-print-ownership-fixture";

fn spawn_ownership_fixture(root: &Path, test: &str) -> TestChild {
    let module = module_path!();
    let module = module
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .unwrap_or(module);
    tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("{module}::{test}"), "--nocapture"])
        .current_dir(root)
        .env_clear()
        .env("AGENTDESK_ROOT_DIR", root)
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

#[tokio::test]
async fn agy_print_retries_after_guardian_preparation_fails() {
    let cwd = std::env::current_dir().unwrap();
    if cwd
        .file_name()
        .is_some_and(|name| name == OWNERSHIP_FIXTURE)
    {
        let owner = Singleton::acquire(Some(&cwd)).unwrap();
        child_ownership::initialize(Some(&cwd), owner.recovery_root().as_ref());
        let directory = cwd.join("runtime/agy-print");
        let saved = directory.with_extension("saved");
        let run_turn = || {
            let mut lines = transcript();
            lines.push(result("final"));
            let mut prepared = shell(&cwd, &lines);
            prepared.resolution.requested_binary = "agy".into();
            prepared.args[2] = "--print".into(); // The shell receives this as $0.
            let (tx, rx) = std::sync::mpsc::channel();
            (run_prepared(prepared, tx, Duration::ZERO, None), rx)
        };

        fs::rename(&directory, &saved).unwrap();
        let (failed, events) = run_turn();
        fs::rename(&saved, &directory).unwrap();
        assert!(failed.is_err());
        assert!(events.try_recv().is_err(), "the provider must not start");

        let (retried, events) = run_turn();
        retried.expect("a new turn must launch after the ownership directory is restored");
        assert!(events.try_iter().any(|message| matches!(
            message, StreamMessage::Done { result, .. } if result == "draft"
        )));
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(OWNERSHIP_FIXTURE);
    fs::create_dir_all(root.join("runtime")).unwrap();
    let mut child =
        spawn_ownership_fixture(&root, "agy_print_retries_after_guardian_preparation_fails");
    assert!(
        await_within(child.wait(), WAIT_CAP)
            .await
            .unwrap()
            .success()
    );
    assert!(root.join("runtime/agy-print").is_dir());
}

#[tokio::test]
async fn agy_print_restart_reclaims_the_previous_group_before_running_a_turn() {
    use crate::services::process::{ProcessIdentity, kill_pid_tree_if_identity_matches};
    use crate::services::provider::CancelToken;
    use crate::test_support::wait::{join_within, poll_within};
    use std::io::{self, Read};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use tokio::io::AsyncWriteExt;

    const LOCAL_NODE: &str = "local-node";
    const PEER_NODE: &str = "peer-node";
    const AGY: &str = r#"#!/bin/sh
/bin/sleep 120 &
printf '%s %s\n' "$$" "$!" > "$2.pending"
/bin/mv "$2.pending" "$2"
wait
"#;

    fn pids(root: &Path, name: &str) -> io::Result<[u32; 2]> {
        let text = fs::read_to_string(root.join(name))?;
        let mut fields = text.split_whitespace();
        Ok(std::array::from_fn(|_| {
            fields.next().unwrap().parse().unwrap()
        }))
    }

    fn alive(pid: u32) -> bool {
        let status = Command::new("/bin/ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        status.status.success()
            && !String::from_utf8_lossy(&status.stdout)
                .trim_start()
                .starts_with('Z')
    }

    fn run_fixture(root: &Path) {
        let mut mode = [0];
        std::io::stdin().read_exact(&mut mode).unwrap();
        let owner = (mode != [b'u']).then(|| Singleton::acquire(Some(root)).unwrap());
        if let Some(owner) = &owner {
            let node = if mode == [b'p'] {
                PEER_NODE
            } else {
                LOCAL_NODE
            };
            child_ownership::unix::initialize_with_node(
                Some(root),
                owner.recovery_root().as_ref(),
                || Ok(node.into()),
            );
        }
        let restarting = mode == [b'n'];
        if restarting {
            assert!(
                pids(root, "previous")
                    .unwrap()
                    .into_iter()
                    .all(|pid| !alive(pid)),
                "the previous agy process and its tool must exit before the first turn"
            );
        }
        let mut prepared = shell(root, &[]);
        prepared.executable = root.join("agy");
        prepared.resolution.requested_binary = "agy".into();
        prepared.resolution.resolved_path =
            Some(prepared.executable.to_string_lossy().into_owned());
        let marker = match mode[0] {
            b'n' => "current",
            b'p' => "peer",
            _ => "previous",
        };
        prepared.args = vec!["--print".into(), marker.into()];
        let token = Arc::new(CancelToken::new());
        let cancel = token.clone();
        let listener = std::thread::spawn(move || {
            let _ = std::io::stdin().read_exact(&mut [0]);
            cancel.publish_cancel("fixture_shutdown");
        });
        let (tx, _rx) = std::sync::mpsc::channel();
        run_prepared(prepared, tx, Duration::ZERO, Some(token)).unwrap();
        join_within(listener, WAIT_CAP);
    }

    struct Cleanup(Vec<(u32, ProcessIdentity)>);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            for (pid, identity) in self.0.drain(..) {
                if alive(pid) {
                    kill_pid_tree_if_identity_matches(pid, identity);
                }
            }
        }
    }

    async fn spawn_runtime(root: &Path, mode: u8) -> TestChild {
        let mut child = spawn_ownership_fixture(
            root,
            "agy_print_restart_reclaims_the_previous_group_before_running_a_turn",
        );
        await_within(child.stdin.as_mut().unwrap().write_all(&[mode]), WAIT_CAP)
            .await
            .unwrap();
        child
    }

    async fn crash(child: &mut TestChild) {
        child.start_kill().unwrap();
        assert!(
            !await_within(child.wait(), WAIT_CAP)
                .await
                .unwrap()
                .success()
        );
    }

    async fn await_turn(
        child: &mut TestChild,
        root: &Path,
        name: &str,
        cleanup: &mut Cleanup,
    ) -> [u32; 3] {
        let processes = poll_within(
            async || {
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "fixture runtime exited before starting {name}"
                );
                pids(root, name).map_err(|error| error.to_string())
            },
            WAIT_CAP,
            name,
        )
        .await
        .unwrap();
        let group = unsafe { libc::getpgid(processes[0] as i32) };
        assert!(group > 1);
        let group_members = [group as u32, processes[0], processes[1]];
        for pid in group_members {
            cleanup.0.push((pid, ProcessIdentity::capture(pid)));
        }
        assert!(group_members.into_iter().all(alive));
        group_members
    }

    let cwd = std::env::current_dir().unwrap();
    if cwd
        .file_name()
        .is_some_and(|name| name == OWNERSHIP_FIXTURE)
    {
        run_fixture(&cwd);
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fixture.sh");
    fs::write(&script, AGY).unwrap();
    let make_root = |name: &str| {
        let root = dir.path().join(name).join(OWNERSHIP_FIXTURE);
        fs::create_dir_all(root.join("runtime")).unwrap();
        // Keep the write-open executable out of the multithreaded test process.
        assert!(
            Command::new("/bin/cp")
                .arg(&script)
                .arg(root.join("agy"))
                .status()
                .unwrap()
                .success()
        );
        fs::set_permissions(root.join("agy"), fs::Permissions::from_mode(0o700)).unwrap();
        root.canonicalize().unwrap()
    };
    let local = make_root("local");
    let unowned = make_root("unowned");
    let mut cleanup = Cleanup(Vec::new());
    let mut peer = spawn_runtime(&local, b'p').await;
    let peer_pids = await_turn(&mut peer, &local, "peer", &mut cleanup).await;
    let peer_owner = fs::read_dir(local.join("runtime/agy-print"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("owner.json");
    let peer_record = fs::read(&peer_owner).unwrap();
    let owner: Value = serde_json::from_slice(&peer_record).unwrap();
    assert_eq!(owner["owner"]["node"], PEER_NODE);
    assert_eq!(owner["pgid"], peer_pids[0]);
    // Release the real singleton while leaving the peer's guardian and agy group live.
    crash(&mut peer).await;

    let mut unmarked = spawn_runtime(&unowned, b'u').await;
    let unmarked_pids = await_turn(&mut unmarked, &unowned, "previous", &mut cleanup).await;
    crash(&mut unmarked).await;

    let mut previous = spawn_runtime(&local, b'o').await;
    let previous_pids = await_turn(&mut previous, &local, "previous", &mut cleanup).await;
    crash(&mut previous).await;
    assert!(
        previous_pids.into_iter().all(alive),
        "the crash must leave an orphaned group"
    );

    let mut next = spawn_runtime(&local, b'n').await;
    let current = await_turn(&mut next, &local, "current", &mut cleanup).await;
    assert!(previous_pids.into_iter().all(|pid| !alive(pid)));
    drop(next.stdin.take());
    assert!(await_within(next.wait(), WAIT_CAP).await.unwrap().success());
    assert!(current.into_iter().all(|pid| !alive(pid)));
    assert_eq!(
        fs::read(peer_owner).expect("restart must retain the other node's record"),
        peer_record
    );
    assert!(
        peer_pids.into_iter().all(alive),
        "the other node's group must survive"
    );
    assert!(unmarked_pids.into_iter().all(alive));
}
