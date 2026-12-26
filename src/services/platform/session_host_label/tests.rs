use super::*;

#[test]
fn the_default_label_is_saved_under_the_runtime_root_and_kept_for_the_process() {
    const NAME: &str = "services::platform::session_host_label::tests::the_default_label_is_saved_under_the_runtime_root_and_kept_for_the_process";
    if let Ok(expected) = std::env::var("ADK_DEFAULT_LABEL_CHILD") {
        for host in ["macbook-pro-14", "renamed-host"] {
            super::super::shell::with_hostname_for_test(host, || {
                assert_eq!(session_host_label(), expected);
            });
        }
        return;
    }
    for (stored, expected) in [
        (None, "macbook-pro-14"),
        (Some("MacBook-Pro-14\n"), "MacBook-Pro-14"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("runtime/session_host_label");
        if let Some(stored) = stored {
            fs::create_dir(root.path().join("runtime")).unwrap();
            fs::write(&path, stored).unwrap();
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env("ADK_DEFAULT_LABEL_CHILD", expected)
            .env("AGENTDESK_ROOT_DIR", root.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed; 0 failed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{expected}\n"));
    }
}

#[test]
fn explicit_path_scope_restores_default_after_unwind() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session_host_label");
    fs::write(&path, "MacBook-Pro-14\n").unwrap();
    super::super::shell::with_hostname_for_test("macbook-pro-14", || {
        let default = session_host_label();
        let blocked = root.path().join("file");
        fs::write(&blocked, "not a directory").unwrap();
        with_session_host_label_path_for_test(&blocked.join("label"), || {
            assert_eq!(session_host_label(), "macbook-pro-14");
            super::super::shell::with_hostname_for_test("changed", || {
                assert_eq!(session_host_label(), "macbook-pro-14");
                with_session_host_label_path_for_test(&root.path().join("nested"), || {
                    assert_eq!(session_host_label(), "changed");
                });
                assert_eq!(session_host_label(), "macbook-pro-14");
            });
        });
        assert_eq!(session_host_label(), default);
        let panic = std::panic::catch_unwind(|| {
            with_session_host_label_path_for_test(&path, || {
                assert_eq!(session_host_label(), "MacBook-Pro-14");
                panic!("unwind the explicit fixture scope");
            });
        });
        assert!(panic.is_err());
        assert_eq!(session_host_label(), default);
    });
}

#[test]
fn spelling_is_preserved_but_real_rename_and_corruption_are_replaced() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session_host_label");
    assert_eq!(
        load_label(&path, "MacBook-Pro-14").unwrap(),
        "MacBook-Pro-14"
    );
    assert_eq!(
        load_label(&path, "macbook-pro-14").unwrap(),
        "MacBook-Pro-14"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "MacBook-Pro-14\n");
    assert_eq!(load_label(&path, "Other-Mac").unwrap(), "Other-Mac");
    assert_eq!(fs::read_to_string(&path).unwrap(), "Other-Mac\n");
    for bytes in [
        b"".as_slice(),
        b"wrong:session",
        b"../elsewhere",
        b"a\nb",
        b"\xff",
    ] {
        fs::write(&path, bytes).unwrap();
        assert_eq!(
            load_label(&path, "MacBook-Pro-14").unwrap(),
            "MacBook-Pro-14"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "MacBook-Pro-14\n");
    }
    assert_eq!(
        normalized("macbook-pro-14.tail9b57d2.ts.net"),
        normalized("MacBook-Pro-14")
    );
}

#[test]
fn concurrent_processes_first_label_agree() {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};
    const NAME: &str =
        "services::platform::session_host_label::tests::concurrent_processes_first_label_agree";
    if std::env::var_os("ADK_LABEL_RACE_CHILD").is_some() {
        std::io::stdin().read_exact(&mut [0]).unwrap();
        let path = std::path::PathBuf::from(std::env::var_os("ADK_LABEL_RACE_PATH").unwrap());
        let label = load_label(&path, "MacBook-Pro-14").unwrap();
        assert_eq!(label, "MacBook-Pro-14");
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || load_label(&path, "macbook-pro-14").unwrap())
            })
            .collect();
        for reader in readers {
            assert_eq!(reader.join().unwrap(), label);
        }
        println!("SESSION_HOST_LABEL={label}");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let mut children: Vec<_> = (0..2)
        .map(|_| {
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture"])
                .env("ADK_LABEL_RACE_CHILD", "1")
                .env(
                    "ADK_LABEL_RACE_PATH",
                    root.path().join("runtime/session_host_label"),
                )
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for child in &mut children {
        child.stdin.take().unwrap().write_all(b"x").unwrap();
    }
    for child in children {
        let out = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(stdout.contains("1 passed; 0 failed"));
        assert!(stdout.contains("SESSION_HOST_LABEL=MacBook-Pro-14"));
    }
    assert_eq!(
        fs::read_to_string(root.path().join("runtime/session_host_label")).unwrap(),
        "MacBook-Pro-14\n"
    );
}
