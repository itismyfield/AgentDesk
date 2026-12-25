#[cfg(test)]
use super::*;
#[cfg(test)]
use crate::config::session_hosts::CoreConfig;
#[cfg(test)]
use crate::config::session_hosts::test_instance_validation::{validate_cores, validate_hosts};
#[cfg(test)]
use serde_json::json;

#[cfg(test)]
use super::test_support::write;
pub use super::test_support::{assert_single_test_passed, command, fixture};

pub fn instance_child(test_name: &str, marker: &str) -> bool {
    if std::env::var_os(marker).is_some() {
        return true;
    }
    // Callers in more than one crate pass their own `module_path!()`, so drop whichever crate segment leads.
    let selector = test_name
        .split_once("::")
        .map_or(test_name, |(_, rest)| rest);
    let (_temporary, root) = fixture();
    let output = command(&root)
        .args(["--exact", selector, "--nocapture"])
        .env(marker, "1")
        .output()
        .unwrap();
    assert_single_test_passed(&output, selector);
    false
}

#[test]
fn instance_child_refuses_missing_selector() {
    // libtest exits 0 with "0 passed" when `--exact` matches nothing; a real self-exec here
    // would name no resolvable child test, which the PG classifier rejects.
    let selector = "config::test_instance::tests::__i3a_missing_selector";
    let output = std::process::Output {
        status: std::process::ExitStatus::default(),
        stdout: b"\nrunning 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out; finished in 0.00s\n\n".to_vec(),
        stderr: Vec::new(),
    };
    assert!(output.status.success());
    assert!(std::panic::catch_unwind(|| assert_single_test_passed(&output, selector)).is_err());
}

#[test]
fn host_scope_rejects_foreign_receipt_socket_and_node() {
    let (_temp, root) = fixture();
    let manifest_path = root.join("manifest.json");
    let config_path = root.join("config/agentdesk.yaml");
    let scope = load_instance_declaration(&manifest_path, &root, &config_path).unwrap();
    assert_eq!(scope.tmux.socket, root.join("runtime/tmux/socket"));
    assert!(scope.herdr.home.starts_with(&root));
    let original = read_json(&manifest_path).unwrap();
    for relative in ["config/renamed.yaml", "agentdesk.yaml"] {
        let candidate = root.join(relative);
        write(&candidate, &read_json(&config_path).unwrap());
        let mut changed = original.clone();
        changed["config_path"] = json!(candidate);
        write(&manifest_path, &changed);
        assert!(load_instance_declaration(&manifest_path, &root, &candidate).is_err());
    }
    write(&manifest_path, &original);
    for (relative, key, value) in [
        (
            "receipt.json",
            "/instance_id",
            json!(uuid::Uuid::new_v4().to_string()),
        ),
        (
            "manifest.json",
            "/hosts/tmux/socket",
            json!("/synthetic/release/socket"),
        ),
        ("manifest.json", "/execution_node_id", json!("test-foreign")),
        (
            "config/agentdesk.yaml",
            "/cluster/instance_id",
            json!("foreign"),
        ),
    ] {
        let path = root.join(relative);
        let original = read_json(&path).unwrap();
        let mut changed = original.clone();
        *changed.pointer_mut(key).unwrap() = value;
        write(&path, &changed);
        assert!(
            load_instance_declaration(&manifest_path, &root, &config_path).is_err(),
            "{relative}:{key}"
        );
        write(&path, &original);
    }
}

#[test]
fn host_scope_rejects_linked_manifest_and_socket_ancestor() {
    use std::os::unix::fs::symlink;
    let (_temp, root) = fixture();
    let manifest = root.join("manifest.json");
    let config = root.join("config/agentdesk.yaml");
    let real = root.join("declaration.json");
    std::fs::rename(&manifest, &real).unwrap();
    symlink(&real, &manifest).unwrap();
    assert!(load_instance_declaration(&manifest, &root, &config).is_err());
    std::fs::remove_file(&manifest).unwrap();
    std::fs::rename(&real, &manifest).unwrap();
    let socket_dir = root.join("runtime/tmux");
    std::fs::remove_dir(&socket_dir).unwrap();
    symlink(root.join("runtime/herdr"), &socket_dir).unwrap();
    assert!(load_instance_declaration(&manifest, &root, &config).is_err());
}

#[test]
fn test_instance_herdr_accepts_only_its_dedicated_endpoint() {
    let id = "c48f4954-32b9-4d48-b2eb-bcf7eb2a35a1";
    let host = HerdrHost {
        socket: "/instance/runtime/herdr/socket".into(),
        home: "/instance/herdr-home".into(),
        session: format!("adk-test-{id}"),
        endpoint_key: format!("test-{id}"),
    };
    let mut config = super::super::Config::default();
    config.cluster.instance_id = Some(id.into());
    assert!(validate_hosts(&config, id, &host).is_ok());
    let endpoint = super::super::session_hosts::EndpointConfig {
        mode: super::super::session_hosts::EndpointMode::UserDefault,
        execution_node: id.into(),
        socket_path: host.socket.clone(),
        herdr_home: host.home.clone(),
        herdr_session: host.session.clone(),
    };
    config
        .session_hosts
        .herdr
        .endpoints
        .insert(host.endpoint_key.clone(), endpoint.clone());
    config
        .session_hosts
        .herdr
        .channels
        .insert("41".into(), host.endpoint_key.clone());
    assert!(validate_hosts(&config, id, &host).is_ok());
    config.session_hosts.herdr.default_endpoint = Some("release".into());
    assert!(validate_hosts(&config, id, &host).is_err());
    config.session_hosts.herdr.default_endpoint = Some(host.endpoint_key.clone());
    assert!(validate_hosts(&config, id, &host).is_ok());
    for variant in [
        super::super::session_hosts::EndpointConfig {
            execution_node: "release".into(),
            ..endpoint.clone()
        },
        super::super::session_hosts::EndpointConfig {
            socket_path: "/release/herdr.sock".into(),
            ..endpoint.clone()
        },
        super::super::session_hosts::EndpointConfig {
            herdr_home: "/release/herdr-home".into(),
            ..endpoint.clone()
        },
        super::super::session_hosts::EndpointConfig {
            herdr_session: "default".into(),
            ..endpoint.clone()
        },
        super::super::session_hosts::EndpointConfig {
            socket_path: Default::default(),
            ..endpoint.clone()
        },
    ] {
        config
            .session_hosts
            .herdr
            .endpoints
            .insert(host.endpoint_key.clone(), variant);
        assert!(validate_hosts(&config, id, &host).is_err());
    }
    config.session_hosts.herdr.endpoints.clear();
    config
        .session_hosts
        .herdr
        .endpoints
        .insert("release".into(), endpoint);
    assert!(validate_hosts(&config, id, &host).is_err());
    config.session_hosts.herdr.endpoints.clear();
    config.session_hosts.herdr.channels.clear();
    config.session_hosts.herdr.default_endpoint = None;
    config.cluster.instance_id = Some(format!("test-{id}"));
    assert!(validate_hosts(&config, id, &host).is_err());
}

#[test]
fn a_test_instance_runs_session_cores_only_on_its_own_socket() {
    let id = "c48f4954-32b9-4d48-b2eb-bcf7eb2a35a1";
    let admitted = |execution_node: &str, socket_path: &str| {
        let mut config = super::super::Config::default();
        let core = CoreConfig {
            execution_node: execution_node.into(),
            socket_path: socket_path.into(),
        };
        let cores = &mut config.session_hosts.rex.endpoints;
        cores.insert("own".into(), core);
        validate_cores(&config, id, std::path::Path::new("/instance")).is_ok()
    };
    assert!(admitted(id, "/instance/runtime/rex/socket"));
    for (node, socket) in [
        ("release", "/instance/runtime/rex/socket"),
        (id, "/release/rex.sock"),
        (id, "/instance/../release/rex.sock"),
    ] {
        assert!(!admitted(node, socket), "{node} {socket}");
    }
}

#[cfg(unix)]
#[test]
fn initialized_test_scope_names_sessions_and_refuses_herdr_runtime() {
    use crate::services::herdr_launch::{
        HerdrCreateOutcome, HerdrLaunchEndpoint, HerdrLaunchHost, unplaced::Residue,
    };
    use crate::services::session_host::{
        HerdrEndpoint, ServerWitness, SocketHerdrLaunchHost, autostart,
    };
    use std::os::unix::net::UnixListener;

    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    if std::env::var_os(MARKER).is_none() {
        let (_temp, root) = fixture();
        let output = command(&root)
            .args([
                "--exact",
                concat!(
                    module_path!(),
                    "::initialized_test_scope_names_sessions_and_refuses_herdr_runtime"
                )
                .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
                .unwrap(),
                "--nocapture",
            ])
            .env(MARKER, root.join("manifest.json"))
            .env("AGENTDESK_ROOT_DIR", &root)
            .env("AGENTDESK_CONFIG", root.join("config/agentdesk.yaml"))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(stdout.contains("1 passed; 0 failed; 0 ignored"), "{stdout}");
        return;
    }
    initialize().unwrap();
    let instance = current().unwrap().unwrap();
    let _marker = crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock(MARKER);
    assert!(requested());
    assert_eq!(
        current().unwrap().unwrap().instance_id,
        instance.instance_id
    );
    let provider = crate::services::provider::ProviderKind::Claude;
    let parse = crate::services::provider::parse_provider_and_channel_from_tmux_name;
    let name = provider.build_tmux_session_name("lane-t41");
    assert_eq!(name, format!("{}-claude-lane-t41", instance.tmux.prefix));
    assert_eq!(parse(&name), Some((provider, "lane-t41".into())));
    assert!(parse("AgentDesk-claude-lane-t41").is_none());
    assert!(parse("AdkTest-633db1b8-a92b-4169-a22a-23e9173dbeaa-claude-lane-t41").is_none());

    let scratch = tempfile::Builder::new()
        .prefix("adk-i2a-")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = scratch.path().join("foreign.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = HerdrEndpoint::new("foreign", "release", &socket, "default").unwrap();
    let host = SocketHerdrLaunchHost::new(vec![endpoint], Default::default());
    let launch = HerdrLaunchEndpoint {
        execution_node: "foreign".into(),
        config_key: "release".into(),
        socket_addr: socket.display().to_string(),
        herdr_session: "default".into(),
    };
    let witness = crate::services::herdr_launch::policy::fixture::witness(&launch, 42);
    assert!(host.current_witness(&launch).is_err());
    let permit = crate::services::session_host::policy::permit::create_for_test(
        launch.clone(),
        witness.clone(),
    );
    let request = crate::services::herdr_launch::policy::UserDefaultCreateRequest {
        placement: crate::services::herdr_launch::HerdrPlacement::Workspace,
        endpoint: launch.clone(),
        label: "foreign-workspace".into(),
        nonce: "0123456789abcdef0123456789abcdef".into(),
        cwd: scratch.path().into(),
        command: "bash /run/launch.sh".into(),
        permit,
    };
    assert_eq!(
        host.create_user_default(&request),
        HerdrCreateOutcome::NotSent("test instance host declaration rejected".into())
    );
    assert_eq!(
        host.channel_panes(&launch, "foreign-workspace", &witness),
        Err("test Herdr workspace adoption is not admitted".into())
    );
    let residue = Residue {
        child_tab: false,
        pane_id: "foreign-pane".into(),
        label: "foreign-workspace".into(),
        token: None,
        root: crate::db::dispatched_sessions::hosted_execution::ProcessStamp {
            pid: 42,
            start: "darwin:1000.0".into(),
        },
        witness,
    };
    assert_eq!(
        host.dispose_residue(&launch, "foreign-nonce", &residue, None),
        Err("test Herdr residue disposal is not admitted".into())
    );
    autostart::spawn::demand(&launch);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    assert_eq!(
        runtime.block_on(autostart::spawn::ensure(&launch)),
        autostart::spawn::Ensured::Refused("test_instance_manual_daemon_required")
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    exercise_owner_receipt(instance);
}

#[cfg(test)]
#[cfg(unix)]
fn exercise_owner_receipt(instance: &'static TestInstance) {
    use crate::services::herdr_launch::HerdrLaunchEndpoint;
    use crate::services::session_host::ServerWitness;
    use crate::utils::secret_file::private_directory::PrivateDirectory;
    let directory = PrivateDirectory::open(&instance.root.join("runtime")).unwrap();
    let socket = &instance.herdr.socket;
    assert!(owned_herdr(socket).is_err());
    assert!(owned_herdr(Path::new("/synthetic/release/socket")).is_err());
    let mut value = json!({"schema_version":1,"instance_id":instance.instance_id,
        "endpoint":instance.herdr,"binary_sha256":"a".repeat(64),
        "daemon":{"pid":42,"start_identity":{"platform":"darwin","seconds":1000,"micros":0}},
        "workspaces":[]});
    let publish = |value: &Value| {
        directory
            .write_atomic("herdr-owner.json", &serde_json::to_vec(value).unwrap())
            .unwrap()
    };
    for (pointer, replacement) in [
        ("/schema_version", json!(2)),
        ("/instance_id", json!("foreign")),
        ("/daemon/pid", json!(0)),
        ("/daemon/start_identity/micros", json!(1_000_000)),
        ("/binary_sha256", json!("not-a-hash")),
        (
            "/workspaces",
            json!([{"workspace_id":"w1","pane_id":"w1:p1"},{"workspace_id":"w1","pane_id":"w1:p2"}]),
        ),
    ] {
        let mut foreign = value.clone();
        *foreign.pointer_mut(pointer).unwrap() = replacement;
        publish(&foreign);
        assert!(owned_herdr(socket).is_err(), "{pointer}");
    }
    publish(&value);
    let receipt = owned_herdr(socket).unwrap().unwrap();
    let mut witness = ServerWitness::for_test(42);
    witness.socket = socket.clone();
    assert!(receipt.matches_witness(&witness));
    assert!(!receipt.contains_pane("w1:p1"));
    let endpoint = HerdrLaunchEndpoint {
        execution_node: instance.instance_id.clone(),
        config_key: instance.herdr.endpoint_key.clone(),
        socket_addr: socket.display().to_string(),
        herdr_session: instance.herdr.session.clone(),
    };
    let label = format!("{}-claude-test#{}", instance.tmux.prefix, "a".repeat(32));
    let mut guard = begin_herdr_create(&endpoint, &witness, &label, &instance.root)
        .unwrap()
        .unwrap();
    assert!(begin_herdr_create(&endpoint, &witness, &label, &instance.root).is_err());
    assert!(Command::new("python3").args(["-c", "import fcntl,sys\nf=open(sys.argv[1],'r+b')\ntry: fcntl.flock(f,fcntl.LOCK_EX|fcntl.LOCK_NB)\nexcept BlockingIOError: sys.exit(0)\nsys.exit(1)"])
        .arg(instance.root.join("runtime/herdr-owner.lock"))
        .status().unwrap().success());
    assert!(
        owned_herdr(socket)
            .unwrap()
            .unwrap()
            .matches_witness(&witness)
    );
    guard.record_created("w1", "w1:p1").unwrap();
    assert!(owned_herdr(socket).unwrap().unwrap().contains_pane("w1:p1"));
    assert!(guard.record_created("w1", "w1:p1").is_err());
    assert!(guard.record_child("w1", "w1:p1", "w1:p1").is_err());
    assert!(guard.record_child("w1", "foreign", "w1:p2").is_err());
    assert!(guard.record_child("w2", "w1:p1", "w1:p2").is_err());
    guard.record_child("w1", "w1:p1", "w1:p2").unwrap();
    let receipt = owned_herdr(socket).unwrap().unwrap();
    assert!(receipt.contains_pane("w1:p2") && receipt.contains_pane("w1:p1"));
    assert!(guard.record_child("w1", "w1:p1", "w1:p2").is_err());
    assert!(guard.record_created("w2", "w1:p2").is_err());
    value["binary_sha256"] = json!("b".repeat(64));
    publish(&value);
    assert!(guard.record_created("w2", "w2:p1").is_err());
    assert_eq!(
        read_json(&instance.root.join("runtime/herdr-owner.json")).unwrap(),
        value
    );
    drop(guard);
    let mut first = begin_herdr_create(&endpoint, &witness, &label, &instance.root)
        .unwrap()
        .unwrap();
    std::thread::scope(|scope| {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let (endpoint, witness, label) = (&endpoint, &witness, &label);
        let waiter = scope.spawn(move || {
            entered_tx.send(()).unwrap();
            let mut second = begin_herdr_create(endpoint, witness, label, &instance.root)
                .unwrap()
                .unwrap();
            second.record_created("w4", "w4:p1").unwrap();
            done_tx.send(()).unwrap();
        });
        entered_rx.recv().unwrap();
        assert_eq!(
            done_rx.recv_timeout(std::time::Duration::from_millis(100)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        );
        first.record_created("w3", "w3:p1").unwrap();
        drop(first);
        waiter.join().unwrap();
        done_rx.try_recv().unwrap();
    });
    let receipt = owned_herdr(socket).unwrap().unwrap();
    assert!(receipt.contains_pane("w3:p1") && receipt.contains_pane("w4:p1"));
}

#[test]
fn test_slot_binds_only_its_dedicated_directory_and_admits_by_metadata() {
    use std::os::unix::fs::PermissionsExt;
    let (_temp, root, home) = login_test_support::claude_login_fixture(false);
    let slot = slots::directory(&home, "claude", 2);
    let login = |mode: &str, dir: &std::path::Path| {
        json!({"mode": mode, "account_slot": 2, "login_home": home, "config_dir": dir,
               "cli": home.join(".local/bin/claude")})
    };
    let loads = |value: serde_json::Value| {
        let mut manifest = read_json(&root.join("manifest.json")).unwrap();
        manifest["claude_login"] = value.clone();
        let path = root.join("config/org.yaml");
        let mut org = read_json(&path).unwrap();
        org["provider_auth_profiles"]["test-claude"]["home"] = value["config_dir"].clone();
        std::fs::write(&path, org.to_string()).unwrap();
        let config = read_json(&root.join("config/agentdesk.yaml")).unwrap();
        environment::load_for_test(&root, &manifest, &config).is_ok()
    };
    let data = root.join("home/.adk/profiles/claude/test-claude");
    assert!(loads(login(slots::MODE, &data)));
    assert!(loads(login("default_active", &data)));
    for operating in [
        home.join(".claude"),
        home.join(".claude-swap-backup"),
        slot.clone(),
        slots::directory(&home, "claude", 3),
    ] {
        assert!(!loads(login(slots::MODE, &operating)), "{operating:?}");
    }
    assert!(!loads(login("default_active", &slot)));

    std::fs::create_dir_all(&slot).unwrap();
    std::fs::set_permissions(&slot, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!slots::claude_logged_in(&slot));
    let credentials = slot.join(".credentials.json");
    std::fs::write(&credentials, "SYNTHETIC_SLOT_LOGIN").unwrap();
    std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o200)).unwrap();
    assert!(slots::claude_logged_in(&slot));
    std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!slots::claude_logged_in(&slot));
    codex_slot_declaration_rejects_mismatched_metadata_and_receipt();
}

#[cfg(test)]
fn codex_slot_declaration_rejects_mismatched_metadata_and_receipt() {
    use std::os::unix::fs::PermissionsExt;
    let (_temp, root, host) = login_test_support::claude_login_fixture(false);
    let login_home = slots::directory(&host, "codex", 2);
    let codex_home = root.join("home/.adk/profiles/codex/test-codex");
    let cli = host.join(".local/bin/codex");
    std::fs::write(&cli, "synthetic executable").unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
    for dir in [&login_home, &codex_home] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let auth = dir.join("auth.json");
        std::fs::write(&auth, "synthetic").unwrap();
        std::fs::set_permissions(&auth, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let manifest_path = root.join("manifest.json");
    let receipt_path = root.join("receipt.json");
    let config_path = root.join("config/agentdesk.yaml");
    let mut manifest = read_json(&manifest_path).unwrap();
    let mut receipt = read_json(&receipt_path).unwrap();
    let login = json!({"mode":"test_slot","account_slot":2,
        "login_home":login_home,"codex_home":codex_home,"cli":cli});
    manifest["codex_login"] = login.clone();
    std::fs::write(&manifest_path, manifest.to_string()).unwrap();
    let load = || load_instance_declaration(&manifest_path, &root, &config_path);
    assert!(load().is_err());
    receipt["codex_login"] = login.clone();
    std::fs::write(&receipt_path, receipt.to_string()).unwrap();
    assert!(load().is_ok());
    let release = ".codex/packages/standalone/releases/0.179.0/bin/codex";
    for (path, valid) in [
        (host.join(release), true),
        (host.join("other").join(release), false),
        (host.join(".codex/tmp/codex"), false),
        (host.join(release).with_file_name("codex-wrapper"), false),
        (
            host.join(".codex/packages/standalone/releases/.cache/bin/codex"),
            false,
        ),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::copy(&cli, &path).unwrap();
        manifest["codex_login"]["cli"] = json!(path);
        receipt["codex_login"]["cli"] = json!(path);
        std::fs::write(&manifest_path, manifest.to_string()).unwrap();
        std::fs::write(&receipt_path, receipt.to_string()).unwrap();
        assert_eq!(load().is_ok(), valid, "{path:?}");
    }
    manifest["codex_login"] = login.clone();
    receipt["codex_login"] = login.clone();
    for (field, value) in [
        ("login_home", json!(host.join(".codex"))),
        ("codex_home", json!(login_home)),
        ("account_slot", json!(4)),
    ] {
        manifest["codex_login"][field] = value.clone();
        receipt["codex_login"][field] = value;
        std::fs::write(&manifest_path, manifest.to_string()).unwrap();
        std::fs::write(&receipt_path, receipt.to_string()).unwrap();
        assert!(load().is_err(), "accepted {field}");
        manifest["codex_login"] = login.clone();
        receipt["codex_login"] = login.clone();
    }
    std::fs::write(&manifest_path, manifest.to_string()).unwrap();
    std::fs::write(&receipt_path, receipt.to_string()).unwrap();

    let copy = codex_home.join("auth.json");
    let source = login_home.join("auth.json");
    std::fs::remove_file(&copy).unwrap();
    std::fs::hard_link(&source, &copy).unwrap();
    assert!(load().is_err());
    std::fs::remove_file(&copy).unwrap();
    std::os::unix::fs::symlink(&source, &copy).unwrap();
    assert!(load().is_err());
}
