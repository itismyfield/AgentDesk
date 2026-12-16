use super::test_support::*;
use super::*;
use std::os::unix::process::ExitStatusExt;

#[tokio::test(flavor = "current_thread")]
async fn activation_inventory_counter_crosses_the_blocking_worker() {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("uncreated");
    const CHANNEL: u64 = 69_181_998;
    let trace = ChannelProbeTrace::new(CHANNEL);
    let observed = tokio::task::spawn_blocking(move || {
        let mut command = tmux_command().unwrap();
        command
            .arg("-S")
            .arg(&socket)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE");
        COMMAND.with(|slot| assert!(slot.replace(Some((command, Some(socket)))).is_none()));
        observe_inventory(CHANNEL)
    })
    .await
    .unwrap();
    assert!(matches!(
        observed.inventory,
        Inventory::Empty(EmptyReason::MissingSocket(_))
    ));
    assert!(observed.current());
    assert_eq!(
        trace.calls(),
        1,
        "worker probe was invisible to its positive counter"
    );
    let selector = std::ffi::OsString::from(format!(
        "{},4242,0",
        root.path().join("inherited").display()
    ));
    let _tmux =
        crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock("TMUX", &selector);
    let production = tmux_command().unwrap();
    let snapshot = Namespace::capture(&production, None);
    assert_eq!(
        snapshot.selectors[0].as_ref(),
        Some(&selector),
        "production tmux command removed its inherited namespace selector"
    );
}
fn context(path: &Path) -> Namespace {
    context_for_command(path, &tmux_command().unwrap())
}
fn context_for_command(path: &Path, command: &Command) -> Namespace {
    Namespace::capture(command, Some(path.to_owned()))
}
fn output(code: i32, stdout: &[u8], stderr: &str) -> Output {
    Output {
        status: std::process::ExitStatus::from_raw(code << 8),
        stdout: stdout.to_vec(),
        stderr: stderr.as_bytes().to_vec(),
    }
}
fn failed(result: Inventory) {
    assert!(matches!(result, Inventory::ProbeFailed(_)), "{result:?}");
}

#[test]
fn s1_inventory_runtime_constructor_injects_path() {
    const NAME: &str = "services::platform::tmux::session_inventory::tests::s1_inventory_runtime_constructor_injects_path";
    if std::env::var_os("ADK_S1_PATH_CHILD").is_none() {
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env("ADK_S1_PATH_CHILD", "1")
            .env_remove("PNPM_HOME")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"));
    } else {
        let bin = tempfile::tempdir().unwrap();
        let program = bin.path().join("absolute-tool");
        std::fs::write(&program, "#!/bin/sh\nexit 0\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let command =
            crate::services::platform::binary_resolver::runtime_command(&program).unwrap();
        let explicit = command
            .get_envs()
            .find(|(key, _)| *key == "PATH")
            .and_then(|(_, value)| value);
        assert!(
            explicit.is_some(),
            "production runtime_command omitted PATH injection"
        );
        let snapshot = Namespace::capture(&command, None);
        assert_eq!(snapshot.path.as_deref(), explicit);
        assert_eq!(command.get_program(), program.as_os_str());
        assert_eq!(
            snapshot.runtime_path.as_deref(),
            crate::services::platform::binary_resolver::prepared_runtime_path()
        );
    }
}

#[test]
fn s1_inventory_prepared_snapshot_is_environment_independent() {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let before = std::env::var_os("PNPM_HOME");
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "services::platform::tmux::session_inventory::tests::u_inventory_command_context",
            "--nocapture",
        ])
        .env("PNPM_HOME", "/tmp/pnpm:alternate")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "special environment rejected the independent prepared cache: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"));
    assert_eq!(std::env::var_os("PNPM_HOME"), before);
}

#[test]
fn u_inventory_command_context() {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let bin = tempfile::tempdir().unwrap();
    let tool = bin.path().join("tmux");
    std::fs::write(&tool, "#!/bin/sh\nexit 0\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
    // The first prepared cache and each command's PATH are independent snapshots.
    let _ = crate::services::platform::binary_resolver::merged_runtime_path();
    let prepared = crate::services::platform::binary_resolver::prepared_runtime_path();
    let mut runtime = crate::services::platform::binary_resolver::command_with_path(
        std::ffi::OsStr::new("tmux"),
        Some(bin.path().as_os_str()),
    )
    .unwrap();
    runtime.arg("-u");
    let effective_path = runtime
        .get_envs()
        .find(|(key, _)| *key == "PATH")
        .and_then(|(_, value)| value)
        .unwrap();
    let snapshot = Namespace::capture(&runtime, None);
    assert!(Path::new(&snapshot.program).is_absolute());
    assert_eq!(runtime.get_program(), tool.as_os_str());
    assert_eq!(effective_path, bin.path().as_os_str());
    assert_eq!(snapshot.path.as_deref(), Some(effective_path));
    assert_eq!(snapshot.runtime_path.as_deref(), prepared);
    runtime
        .env("TMUX", "/tmp/test-socket,10,0")
        .env("LISTEN_PID", "10")
        .env("LISTEN_FDS", "3")
        .env("LISTEN_CUSTOM", "bad");
    let command = prepare(runtime);
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        ["-u", "-N", "list-sessions", "-F", "#{session_name}"]
    );
    let env: std::collections::BTreeMap<_, _> = command.get_envs().collect();
    assert_eq!(
        env[std::ffi::OsStr::new("PATH")],
        Some(bin.path().as_os_str())
    );
    assert_eq!(
        env[std::ffi::OsStr::new("TMUX")],
        Some(std::ffi::OsStr::new("/tmp/test-socket,10,0"))
    );
    assert_eq!(
        env[std::ffi::OsStr::new("LC_ALL")],
        Some(std::ffi::OsStr::new("C"))
    );
    for key in ["LISTEN_PID", "LISTEN_FDS", "LISTEN_CUSTOM"] {
        assert_eq!(env[std::ffi::OsStr::new(key)], None);
    }
}

fn with_competing_namespace<R>(check: impl FnOnce() -> R) -> R {
    std::thread::scope(|scope| {
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(0);
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let contender = scope.spawn(move || {
            // Probe contention only; the actual environment change uses the canonical guard.
            let available = match crate::config::shared_test_env_lock().try_lock() {
                Ok(probe) => {
                    drop(probe);
                    true
                }
                Err(std::sync::TryLockError::Poisoned(poison)) => {
                    drop(poison.into_inner());
                    true
                }
                Err(std::sync::TryLockError::WouldBlock) => false,
            };
            let _env = available.then(crate::config::test_env_lock::acquire_shared_test_env_lock);
            let _tmux = available.then(|| {
                crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
                    "TMUX",
                    std::ffi::OsStr::new("/tmp/inventory-competing-socket,42,0"),
                )
            });
            ready_tx.send(()).unwrap();
            // Dropping the sender on either success or panic releases the competing owner.
            let _ = release_rx.recv();
        });
        ready_rx
            .recv()
            .expect("namespace contender reached the lock");
        let result = check();
        drop(release_tx);
        contender.join().unwrap();
        result
    })
}

#[test]
fn u_inventory_complete_stdout() {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let ctx = context(Path::new("/tmp/s0u-none"));
    let bin = tempfile::tempdir().unwrap();
    let tool = bin.path().join("tmux");
    std::fs::write(&tool, "#!/bin/sh\nexit 0\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = crate::services::platform::binary_resolver::command_with_path(
        std::ffi::OsStr::new("tmux"),
        Some(bin.path().as_os_str()),
    )
    .unwrap();
    let path = bin.path().join("socket");
    let portable = context_for_command(&path, &runtime);
    assert_eq!(
        portable.program,
        runtime.get_program(),
        "resolved executable is preserved"
    );
    for (out, expected) in [
        (
            output(0, "alpha\n한글-β\n".as_bytes(), ""),
            Inventory::Sessions(vec!["alpha".into(), "한글-β".into()]),
        ),
        (output(0, b"", ""), Inventory::Sessions(vec![])),
        (
            output(
                1,
                b"",
                &format!(
                    "error connecting to {} (No such file or directory)\n",
                    path.display()
                ),
            ),
            Inventory::Empty(EmptyReason::MissingSocket(path.clone())),
        ),
        (
            output(
                1,
                b"",
                &format!("no server running on {}\n", path.display()),
            ),
            Inventory::Empty(EmptyReason::NoServer(path.clone())),
        ),
    ] {
        assert_eq!(
            with_competing_namespace(|| {
                classify_output(&out, &portable, |_| SocketState::Missing)
            }),
            expected
        );
    }
    let parse = |bytes: &[u8]| {
        classify_output(&output(0, bytes, ""), &ctx, |_| {
            panic!("success must not invent a socket path")
        })
    };
    assert_eq!(
        parse("alpha\n한글-β\n".as_bytes()),
        Inventory::Sessions(vec!["alpha".into(), "한글-β".into()])
    );
    assert_eq!(parse(b""), Inventory::Sessions(vec![]));
    for bytes in [
        b"alpha\npartial".as_slice(),
        b"alpha\n\n",
        b"alpha\nbad:name\n",
        b"alpha\nbad.name\n",
        b"alpha\n\xff\n",
        b"alpha\nx\r\n",
        b"alpha\n\t\n",
    ] {
        failed(parse(bytes));
    }
    failed(classify_output(
        &output(0, b"alpha\n", "warning\n"),
        &ctx,
        |_| SocketState::Missing,
    ));
}

#[test]
fn u_inventory_absence_recheck() {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("socket");
    let ctx = context(&path);
    let out = output(
        1,
        b"",
        &format!(
            "error connecting to {} (No such file or directory)\n",
            path.display()
        ),
    );
    assert_eq!(
        classify_output(&out, &ctx, filesystem),
        Inventory::Empty(EmptyReason::MissingSocket(path.clone()))
    );
    std::os::unix::fs::symlink(root.path().join("gone"), &path).unwrap();
    failed(classify_output(&out, &ctx, filesystem));
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, "appeared").unwrap();
    failed(classify_output(&out, &ctx, filesystem));
    failed(classify_output(&out, &ctx, |_| SocketState::Other));
    let denied = root.path().join("denied");
    std::fs::create_dir(&denied).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o000)).unwrap();
    let denied_path = denied.join("socket");
    let state = filesystem(&denied_path);
    std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        matches!(state, SocketState::Other),
        "metadata permission failure is not ENOENT"
    );
    let mut changed = ctx.clone();
    changed.ambient[0] = Some("changed".into());
    failed(classify_output(&out, &changed, |_| SocketState::Missing));
    changed = ctx.clone();
    changed.runtime_path = Some("changed".into());
    failed(classify_output(&out, &changed, |_| SocketState::Missing));
    let executable = root.path().join("executable");
    std::fs::write(&executable, "before").unwrap();
    let fixed = Namespace::capture(&Command::new(&executable), Some(path.clone()));
    std::fs::remove_file(&executable).unwrap();
    std::fs::write(&executable, "replacement").unwrap();
    failed(classify_output(&out, &fixed, |_| SocketState::Missing));
    let fixed = Namespace::capture(&Command::new(&executable), Some(path.clone()));
    failed(classify_output(&out, &fixed, |_| {
        std::fs::remove_file(&executable).unwrap();
        SocketState::Missing
    }));
    for reported in ["relative", "/different/socket"] {
        failed(classify_output(
            &output(
                1,
                b"",
                &format!("error connecting to {reported} (No such file or directory)"),
            ),
            &ctx,
            |_| SocketState::Missing,
        ));
    }
    let mut selected = Command::new("tmux");
    selected.env("TMUX", format!("{},12,0", path.display()));
    assert!(Namespace::capture(&selected, None).matches(&path));
    assert!(!Namespace::capture(&selected, None).matches(Path::new("/foreign/socket")));
}

#[test]
fn u_inventory_execution_failures() {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("socket");
    let ctx = context(&path);
    for stderr in [
        "No such file or directory",
        "tmux: unknown option -- N",
        "permission denied",
        "no server running on /foreign",
        "error connecting to relative (No such file or directory)",
    ] {
        failed(classify_output(&output(1, b"", stderr), &ctx, |_| {
            SocketState::Missing
        }));
    }
    let missing = format!(
        "error connecting to {} (No such file or directory)",
        path.display()
    );
    for out in [
        output(2, b"", &missing),
        output(1, b"extra", &missing),
        output(1, b"", &format!("{missing}\nwarning\n")),
        Output {
            status: std::process::ExitStatus::from_raw(libc::SIGTERM),
            ..output(1, b"", &missing)
        },
    ] {
        failed(classify_output(&out, &ctx, |_| SocketState::Missing));
    }
    failed(probe_command(
        Command::new(root.path().join("missing-exe")),
        Some(path.clone()),
        Duration::from_secs(1),
    ));
    let executable = root.path().join("non-executable");
    std::fs::write(&executable, "#!/bin/sh\nexit 1\n").unwrap();
    failed(probe_command(
        Command::new(&executable),
        Some(path.clone()),
        Duration::from_secs(1),
    ));
    for script in ["sleep 5", "kill -TERM $$"] {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        failed(probe_command(
            command,
            Some(path.clone()),
            Duration::from_millis(40),
        ));
    }
    let resolver = crate::services::platform::binary_resolver::command_with_path;
    assert_eq!(
        resolver(
            std::ffi::OsStr::new("missing-exe"),
            Some(root.path().as_os_str())
        )
        .unwrap_err()
        .kind(),
        std::io::ErrorKind::NotFound
    );
    assert_eq!(
        resolver(
            std::ffi::OsStr::new("non-executable"),
            Some(root.path().as_os_str())
        )
        .unwrap_err()
        .kind(),
        std::io::ErrorKind::PermissionDenied
    );
}

#[test]
fn pane_discovery_accepts_only_confirmed_server_absence() {
    use super::super::list_sessions_with_pane_command;
    use super::super::timeout_tests::{PathOverride, write_fake_tmux};
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("discovery");
    write_fake_tmux(
        root.path(),
        r#"test "$LC_ALL" = C || exit 2; cat "$0.stderr" >&2; exit 1"#,
    );
    let path_guard = PathOverride::prepend(root.path());
    let selector = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "TMUX",
        &OsString::from(format!("{},42,0", socket.display())),
    );
    let probe = |message: &str| {
        std::fs::write(root.path().join("tmux.stderr"), message).unwrap();
        list_sessions_with_pane_command()
    };
    let path = socket.display();
    let missing = format!("error connecting to {path} (No such file or directory)");
    let no_server = format!("no server running on {path}");
    assert_eq!(probe(&missing), Ok(Vec::new()));
    for message in [
        format!("error connecting to {path} (Permission denied)"),
        "no server running on /foreign".to_string(),
        format!("{missing}\nwarning"),
    ] {
        assert!(probe(&message).is_err(), "{message}");
    }
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    assert!(probe(&missing).is_err());
    assert!(probe(&no_server).is_err());
    drop(listener);
    assert_eq!(probe(&no_server), Ok(Vec::new()));
    drop(selector);
    drop(path_guard);
}

#[test]
fn u_inventory_no_server_control() {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let path = Path::new("/tmp/s0u-stale");
    let ctx = context(path);
    let out = output(1, b"", "no server running on /tmp/s0u-stale\n");
    for state in [SocketState::Missing, SocketState::Stale] {
        assert_eq!(
            classify_output(&out, &ctx, |_| state),
            Inventory::Empty(EmptyReason::NoServer(path.to_owned()))
        );
    }
    failed(classify_output(&out, &ctx, |_| SocketState::Other));
}
