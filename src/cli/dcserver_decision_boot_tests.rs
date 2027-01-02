use super::*;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const MODE: &str = "ADK_TEST_DECISION_BOOT_MODE";
const TEST: &str = "cli::dcserver::decision_boot::tests::startup_lookup_logs_once_with_fixed_availability_and_sigterm_restore";
static PREVIOUS_SIGTERM: AtomicBool = AtomicBool::new(false);
extern "C" fn previous_sigterm(_: libc::c_int) {
    PREVIOUS_SIGTERM.store(true, Ordering::SeqCst);
}

fn probe_child(mode: &str) {
    if mode == "cancel" || mode == "restore" {
        unsafe {
            libc::signal(libc::SIGTERM, previous_sigterm as *const () as usize);
        }
    }
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_writer(std::io::stdout)
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let boot = runtime.block_on(initialize([None, None]));
    println!("boot={boot}");
    if mode == "restore" {
        unsafe {
            libc::raise(libc::SIGTERM);
        }
    }
    println!("restored={}", PREVIOUS_SIGTERM.load(Ordering::SeqCst));
    if let Some(gate) = decision_gate::installed() {
        let scope = decision_gate::Scope {
            feature: decision_gate::Feature::Api,
        };
        println!("availability={:?}", gate.availability(&scope));
    }
}

fn probe(mode: &str, path: &std::ffi::OsStr) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.env_clear().env(MODE, mode).env("PATH", path).args([
        TEST,
        "--exact",
        "--nocapture",
        "--test-threads=1",
    ]);
    command
}

#[test]
fn startup_lookup_logs_once_with_fixed_availability_and_sigterm_restore() {
    if let Ok(mode) = std::env::var(MODE) {
        probe_child(&mode);
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let executable = dir.path().join("agent-op");
    let marker = dir.path().join("calls");
    let path = std::env::join_paths([
        dir.path(),
        std::path::Path::new("/usr/bin"),
        std::path::Path::new("/bin"),
    ])
    .unwrap();
    let write_stub = |body: &str| {
        std::fs::write(
            &executable,
            format!(
                "#!/bin/sh\ncase \"$2\" in *Fallback*) exit 0;; esac\nprintf x >> '{}'\n{body}\n",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    for (mode, body, expected) in [
        ("lookup", "printf fixture-startup-sentinel", "On"),
        ("lookup", "exit 0", "Off(no_key)"),
        (
            "lookup",
            "echo fixture-startup-sentinel >&2; exit 9",
            "Off(auth_failed)",
        ),
        ("lookup", "exec /bin/sleep 30", "Off(lookup_timeout)"),
        ("restore", "exit 0", "Off(no_key)"),
    ] {
        write_stub(body);
        let output = probe(mode, &path).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!String::from_utf8_lossy(&output.stderr).contains("fixture-startup-sentinel"));
        let output = String::from_utf8(output.stdout).unwrap();
        assert!(!output.contains("fixture-startup-sentinel"));
        assert!(output.contains(expected), "{output}");
        assert!(output.contains("boot=true"), "{output}");
        if expected.starts_with("Off") {
            assert!(output.contains("availability=Err(MissingKey)"), "{output}");
        }
        assert_eq!(
            output.matches("Decision gate availability").count(),
            1,
            "{output}"
        );
        if mode == "restore" {
            assert!(output.contains("restored=true"), "{output}");
        }
    }
    assert_eq!(std::fs::read(&marker).unwrap(), b"xxxxx");
    std::fs::remove_file(&executable).unwrap();
    let missing = probe("lookup", dir.path().as_os_str()).output().unwrap();
    assert!(missing.status.success());
    let output = String::from_utf8(missing.stdout).unwrap();
    assert!(output.contains("Off(no_key)") && output.contains("boot=true"));
    assert_eq!(output.matches("Decision gate availability").count(), 1);
    assert_eq!(std::fs::read(&marker).unwrap(), b"xxxxx");
    let owned_pid = dir.path().join("owned-pid");
    write_stub(&format!(
        "echo $$ > '{}'\nexec /bin/sleep 30",
        owned_pid.display()
    ));
    let mut unrelated = Command::new("/bin/sleep").arg("30").spawn().unwrap();
    let mut child = probe("cancel", &path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(crate::test_support::wait::poll_within(
            async || {
                if owned_pid.exists() {
                    return Ok(());
                }
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "probe exited before lookup started"
                );
                Err("lookup child has not published its pid".into())
            },
            Duration::from_secs(5),
            "lookup child pid",
        ))
        .expect("lookup child must publish its pid");
    let pid: i32 = std::fs::read_to_string(owned_pid)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!String::from_utf8_lossy(&output.stderr).contains("fixture-startup-sentinel"));
    let output = String::from_utf8(output.stdout).unwrap();
    assert!(!output.contains("fixture-startup-sentinel"));
    assert!(output.contains("boot=false"), "{output}");
    assert!(output.contains("restored=true"), "{output}");
    assert_eq!(
        unsafe { libc::kill(pid, 0) },
        -1,
        "lookup child must be reaped before startup returns"
    );
    assert!(
        unrelated.try_wait().unwrap().is_none(),
        "unowned child must survive"
    );
    unrelated.kill().unwrap();
    unrelated.wait().unwrap();
}

#[test]
fn fixture_declaration_accepts_family_allowlist_and_rejects_unlisted_fields() {
    use serde_json::{Value, json};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let yaml_path = root.join("agentdesk.yaml");
    let write_yaml = |value: &Value| {
        std::fs::write(&yaml_path, serde_yaml::to_string(value).unwrap()).unwrap();
    };
    let agent = |id: &str, name: &str, channel: &str| {
        json!({
            "id": id,
            "name": name,
            "provider": "codex",
            "channels": {
                "codex": {
                    "id": channel,
                    "name": id,
                    "workspace": root.join("work"),
                    "prompt_file": root.join("prompt.md"),
                    "runtime": "tui",
                    "model": "gpt-5-codex",
                    "reasoning_effort": "medium"
                }
            }
        })
    };
    let base = json!({
        "server": {"port": 18791, "host": "127.0.0.1"},
        "cluster": {"instance_id": "single-node"},
        "discord": {
            "guild_id": "940487400000009",
            "owner_id": 940_487_400_000_002u64,
            "bots": {
                "provider": {"provider": "claude", "token": "fake-claude"},
                "provider_2": {"provider": "codex", "token": "fake-codex"},
                "command": {"token": "fake-announce"},
                "notify": {"token": "fake-notify"}
            }
        },
        "providers": {"codex": {"runtime": "tui"}},
        "agents": [agent("scenario", "Scenario", "940487400000001")],
        "session_hosts": {"herdr_core": {"default_endpoint": "local", "endpoints": {"local": {
            "execution_node": "single-node",
            "socket_path": root.join("run/hc.sock")
        }}}},
        "github": {"repos": [], "sync_interval_minutes": 0},
        "data": {"dir": root.join("data")},
        "database": {"enabled": true},
        "config_hot_reload": false
    });
    write_yaml(&base);
    assert_eq!(fixture_declaration::validate(root, &yaml_path), Ok(()));

    let mut family = base.clone();
    family["agents"] = json!([
        agent("family-allowed", "Family Allowed", "940487400000001"),
        agent("family-blocked", "Family Blocked", "940487400000011"),
        agent("life-allowed", "Life Allowed", "940487400000012")
    ]);
    family["discord"]["auto_reads_owner_text"] = json!(["family-allowed", "life-allowed"]);
    family["discord"]["bots"]["provider_2"]["auth"] = json!({
        "allowed_user_ids": [940_487_400_000_010u64]
    });
    write_yaml(&family);
    assert_eq!(fixture_declaration::validate(root, &yaml_path), Ok(()));

    for mutate in [
        (|v: &mut Value| {
            v["discord"]["auto_reads_owner_text"] = json!(["undeclared-agent"]);
        }) as fn(&mut Value),
        |v| {
            v["discord"]["auto_reads_owner_text"] = json!(["family-allowed", "family-allowed"]);
        },
        |v| {
            v["discord"]["bots"]["provider_2"]["auth"]["allow_all_users"] = json!(true);
        },
        |v| {
            v["discord"]["bots"]["provider_2"]["auth"]["allowed_user_ids"] = json!([]);
        },
        |v| {
            v["discord"]["bots"]["provider_2"]["auth"]["allowed_user_ids"] = json!([0]);
        },
        |v| {
            v["agents"][1]["channels"]["codex"]["id"] = json!("940487400000001");
        },
        |v| {
            v["agents"][1]["id"] = json!("family-allowed");
        },
        |v| {
            v["agents"][0]["channels"]["codex"]["workspace"] = json!("/tmp/outside");
        },
        |v| {
            v["server"]["host"] = json!("0.0.0.0");
        },
        |v| {
            v["discord"]["bots"]["provider_2"]["token"] = json!("real-token");
        },
        |v| {
            v["projects"] = json!({"pick_order_command": ["/usr/bin/false"]});
        },
    ] {
        let mut tampered = family.clone();
        mutate(&mut tampered);
        write_yaml(&tampered);
        assert_eq!(
            fixture_declaration::validate(root, &yaml_path),
            Err(fixture_declaration::REJECTED),
            "{tampered}"
        );
    }
}

#[test]
fn fixture_declaration_allows_hot_reload_auto_models_and_claude_and_rejects_invalid() {
    use serde_json::{Value, json};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let yaml_path = root.join("agentdesk.yaml");
    let write_yaml = |value: &Value| {
        std::fs::write(&yaml_path, serde_yaml::to_string(value).unwrap()).unwrap();
    };
    let channel = |id: &str, name: &str, model: Option<&str>, effort: Option<&str>| {
        let mut map = serde_json::Map::from_iter([
            ("id".into(), json!(id)),
            ("name".into(), json!(name)),
            ("workspace".into(), json!(root.join("work"))),
            ("prompt_file".into(), json!(root.join("prompt.md"))),
            ("runtime".into(), json!("tui")),
        ]);
        if let Some(model) = model {
            map.insert("model".into(), json!(model));
        }
        if let Some(effort) = effort {
            map.insert("reasoning_effort".into(), json!(effort));
        }
        Value::Object(map)
    };
    let agent = |id: &str,
                 name: &str,
                 provider: &str,
                 channel_id: &str,
                 model: Option<&str>,
                 effort: Option<&str>| {
        json!({
            "id": id,
            "name": name,
            "provider": provider,
            "channels": {
                (provider): channel(channel_id, id, model, effort)
            }
        })
    };
    let base_config = |providers: Value, agents: Value| {
        json!({
            "server": {"port": 18791, "host": "127.0.0.1"},
            "cluster": {"instance_id": "single-node"},
            "discord": {
                "guild_id": "940487400000009",
                "owner_id": 940_487_400_000_002u64,
                "bots": {
                    "provider": {"provider": "claude", "token": "fake-claude"},
                    "provider_2": {"provider": "codex", "token": "fake-codex"},
                    "command": {"token": "fake-announce"},
                    "notify": {"token": "fake-notify"}
                }
            },
            "providers": providers,
            "agents": agents,
            "session_hosts": {"herdr_core": {"default_endpoint": "local", "endpoints": {"local": {
                "execution_node": "single-node",
                "socket_path": root.join("run/hc.sock")
            }}}},
            "github": {"repos": [], "sync_interval_minutes": 0},
            "data": {"dir": root.join("data")},
            "database": {"enabled": true},
            "config_hot_reload": true
        })
    };

    let mut codex_hot = base_config(
        json!({"codex": {"runtime": "tui"}}),
        json!([agent(
            "scenario",
            "Scenario",
            "codex",
            "940487400000001",
            Some("gpt-5-codex"),
            Some("medium")
        )]),
    );
    codex_hot["discord"]["auto_models"] = json!({
        "providers": {
            "codex": {"middle": ["astra"], "highest": ["astra"]}
        },
        "difficulties": {
            "중": {"tier": "middle", "effort": "low"}
        },
        "work_agents": ["scenario"],
        "similar_lead": 10.0
    });
    write_yaml(&codex_hot);
    assert_eq!(fixture_declaration::validate(root, &yaml_path), Ok(()));

    let mut claude_hot = base_config(
        json!({"claude": {"runtime": "tui"}}),
        json!([
            agent(
                "claude-default",
                "Claude Default",
                "claude",
                "940487400000001",
                None,
                None
            ),
            agent(
                "claude-pinned",
                "Claude Pinned",
                "claude",
                "940487400000011",
                Some("haiku"),
                Some("low")
            )
        ]),
    );
    claude_hot["discord"]["bots"]["provider"]["auth"] = json!({
        "allowed_user_ids": [940_487_400_000_010u64]
    });
    claude_hot["discord"]["auto_models"] = json!({
        "providers": {
            "claude": {"middle": ["sonnet"], "highest": ["opus"]}
        }
    });
    write_yaml(&claude_hot);
    assert_eq!(fixture_declaration::validate(root, &yaml_path), Ok(()));

    let mixed = base_config(
        json!({"codex": {"runtime": "tui"}, "claude": {"runtime": "tui"}}),
        json!([
            agent(
                "codex-one",
                "Codex One",
                "codex",
                "940487400000001",
                Some("gpt-5-codex"),
                Some("medium")
            ),
            agent(
                "claude-one",
                "Claude One",
                "claude",
                "940487400000011",
                Some("sonnet[1m]"),
                Some("high")
            )
        ]),
    );
    write_yaml(&mixed);
    assert_eq!(fixture_declaration::validate(root, &yaml_path), Ok(()));

    for mutate in [
        (|v: &mut Value| {
            v["config_hot_reload"] = json!("true");
        }) as fn(&mut Value),
        |v| {
            v["discord"]["auto_models"]["difficulties"]["중"]["effort"] = json!("turbo");
        },
        |v| {
            v["discord"]["auto_models"]["unlisted"] = json!(true);
        },
        |v| {
            v["discord"]["auto_models"]["providers"]["unknown"] = json!({"middle": ["x"]});
        },
        |v| {
            v["discord"]["auto_models"] = Value::Null;
        },
        |v| {
            v["discord"]["bots"]["provider"]["auth"]["allow_all_users"] = json!(true);
        },
        |v| {
            v["discord"]["bots"]["provider"]["auth"]["allowed_user_ids"] = json!([]);
        },
        |v| {
            v["agents"][0]["provider"] = json!("antigravity");
        },
        |v| {
            v["agents"][1]["channels"]["claude"]["model"] = json!("claude/unsafe");
        },
        |v| {
            v["agents"][1]["channels"]["claude"]["reasoning_effort"] = json!("turbo");
        },
        |v| {
            v["providers"] = json!({"codex": {"runtime": "tui"}});
        },
        |v| {
            v["providers"]["claude"]["runtime"] = json!("acp");
        },
        |v| {
            v["discord"]["extra_field"] = json!(1);
        },
        |v| {
            v["agents"][0]["channels"]["claude"]["workspace"] = json!("/tmp/outside");
        },
    ] {
        let mut tampered = claude_hot.clone();
        mutate(&mut tampered);
        write_yaml(&tampered);
        assert_eq!(
            fixture_declaration::validate(root, &yaml_path),
            Err(fixture_declaration::REJECTED),
            "{tampered}"
        );
    }
}
