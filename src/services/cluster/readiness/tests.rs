use super::*;

pub struct ScopedExecutionProbe(Option<ExecutionProbe>);

impl ScopedExecutionProbe {
    pub fn pending() -> Self {
        Self(SNAPSHOT.write().unwrap().take())
    }

    pub fn install(providers: &[(&str, bool)]) -> Self {
        let now = chrono::Utc::now().timestamp_millis();
        let probe = ExecutionProbe {
            schema: 1,
            boot_id: boot_id(),
            observed_at_ms: now,
            expires_at_ms: now + PROBE_TTL_MS,
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            runtime_profile: crate::config::RuntimeProfile::Full,
            release: json!({}),
            providers: providers
                .iter()
                .map(|(provider, credentials)| {
                    (
                        provider.to_string(),
                        ProviderEvidence {
                            cli_installed: true,
                            cli_usable: true,
                            version: Some("1.0".into()),
                            failure: None,
                            credential_profiles: BTreeMap::from([("default".into(), *credentials)]),
                            authentication_verified: false,
                            quota_verified: false,
                        },
                    )
                })
                .collect(),
            tools: BTreeMap::new(),
            repositories: BTreeMap::new(),
            backends: vec![],
            disk_free_bytes: None,
        };
        Self(SNAPSHOT.write().unwrap().replace(probe))
    }
}

impl Drop for ScopedExecutionProbe {
    fn drop(&mut self) {
        *SNAPSHOT.write().unwrap() = self.0.take();
    }
}

#[test]
fn claude_login_presence_is_metadata_only_and_fails_closed() {
    use crate::config::test_instance::environment::{
        claude_login_metadata_command, metadata_command_present,
    };
    let command = claude_login_metadata_command();
    #[cfg(unix)]
    {
        let command = command.unwrap();
        let user = crate::utils::home_path::effective_login_user().unwrap();
        assert_eq!(command.get_program(), "/usr/bin/security");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [
                "find-generic-password",
                "-s",
                "Claude Code-credentials",
                "-a",
                user.as_str()
            ]
        );
        for login_present in [true, false] {
            let mut fake = std::process::Command::new("/bin/sh");
            fake.args(["-c", r#"
                selected=unknown
                while [ "$#" -gt 0 ]; do
                    if [ "$1" = -a ]; then shift; selected="$1"; fi
                    shift
                done
                if [ "$selected" = unknown ] && [ "$selected" != "$EXPECTED_LOGIN" ]; then exit 0; fi
                test "$selected" = "$EXPECTED_LOGIN" && test "$LOGIN_PRESENT" = yes
            "#, "fake-security"])
                .args(command.get_args())
                .env_clear()
                .env("EXPECTED_LOGIN", &user)
                .env("LOGIN_PRESENT", if login_present { "yes" } else { "no" });
            assert_eq!(metadata_command_present(&mut fake), login_present);
        }
    }
    #[cfg(not(unix))]
    assert!(command.is_none());
    let (shell, flag) = if cfg!(windows) {
        ("cmd", "/C")
    } else {
        ("/bin/sh", "-c")
    };
    assert!(metadata_command_present(
        std::process::Command::new(shell).args([flag, "exit 0"])
    ));
    assert!(!metadata_command_present(
        std::process::Command::new(shell).args([flag, "exit 1"])
    ));
    assert!(!metadata_command_present(&mut std::process::Command::new(
        "/unavailable/metadata-probe"
    )));
}

#[test]
fn only_notification_workers_have_the_slow_sweep_readiness_window() {
    let now = 1_000_000;
    let mut node = json!({
        "status": "online",
        "capabilities": { "intake_poller": { "claude": now - POLLER_TTL_MS - 1 } }
    });
    let poller_stale = |node: &Value| {
        evaluate(node, "claude", Some("default"), now)
            .reasons
            .iter()
            .any(|reason| reason == "intake_poller_stale")
    };
    assert!(poller_stale(&node));
    node["capabilities"][NOTIFIED_POLLER] = json!(true);
    assert!(!poller_stale(&node));
    node["capabilities"]["intake_poller"]["claude"] = json!(now - NOTIFIED_POLLER_TTL_MS - 1);
    assert!(poller_stale(&node));
}

#[test]
fn parallel_collect_isolates_slow_provider_without_misclassifying_healthy_providers() {
    assert_eq!(
        [
            platform::binary_resolver::VERSION_PROBE_TIMEOUT,
            KEYCHAIN_CAPTURE_TIMEOUT,
            AUX_PROBE_TIMEOUT,
            PROVIDER_PROBE_TIMEOUT,
            COLLECTION_LIMIT,
            PROBE_INTERVAL,
            Duration::from_millis(PROBE_TTL_MS as u64),
        ],
        [4, 4, 6, 8, 10, 30, 120].map(Duration::from_secs)
    );
    let budgets = ProbeBudgets {
        collection: Duration::from_millis(300),
        provider: Duration::from_millis(260),
        auxiliary: Duration::from_millis(100),
    };
    let run = |stall_claude: bool| {
        collect_with(
            &Config::default(),
            std::time::Instant::now(),
            budgets,
            move |kind| {
                if !stall_claude {
                    std::thread::sleep(Duration::from_millis(180));
                } else if *kind == ProviderKind::Claude {
                    std::thread::sleep(Duration::from_millis(500));
                }
                Ok(ProviderEvidence {
                    cli_installed: true,
                    cli_usable: true,
                    version: Some("1.0.0".into()),
                    failure: None,
                    credential_profiles: BTreeMap::from([("default".into(), true)]),
                    authentication_verified: false,
                    quota_verified: false,
                })
            },
        )
        .expect("slow probes must not discard the snapshot")
    };
    let providers = ["claude", "codex", "antigravity"];
    for stall_claude in [false, true] {
        let probe = run(stall_claude);
        let now = probe.observed_at_ms;
        ProviderObservation::from_probe(&probe)
            .verify(now, None)
            .unwrap();
        let pollers = providers
            .map(|id| (id, now))
            .into_iter()
            .collect::<BTreeMap<_, _>>();
        let node = json!({"status":"online", "capabilities":{
            "execution_readiness":probe, "intake_poller":pollers
        }});
        for id in providers {
            let report = evaluate(&node, id, Some("default"), now);
            if stall_claude && id == "claude" {
                assert_eq!(report.reasons, ["provider_probe_timeout"]);
                assert!(
                    !ProviderObservation::from_probe(&probe)
                        .providers
                        .contains_key(id)
                );
            } else {
                assert!(report.eligible, "{id}: {:?}", report.reasons);
            }
        }
    }
    assert!(matches!(
        collect_with(&Config::default(), Instant::now(), budgets, |_| Err(
            ProbeError::Timeout
        )),
        Err(ProbeError::Timeout)
    ));
}

#[test]
fn gateway_distinguishes_provider_and_keychain_timeouts_and_keeps_file_profiles() {
    let claude = &ProviderKind::Claude;
    assert_eq!(
        gateway_probe_reasons(Err(ProbeError::Timeout), claude, "default"),
        ["provider_probe_timeout"]
    );
    let evidence = provider_evidence(
        true,
        Some("Claude 1.2.3".into()),
        None,
        Err(()),
        |present| BTreeMap::from([("default".into(), present), ("file".into(), true)]),
    );
    assert!(evidence.cli_installed && evidence.cli_usable);
    assert_eq!(evidence.version.as_deref(), Some("1.2.3"));
    assert_eq!(
        gateway_probe_reasons(Ok(evidence.clone()), claude, "default"),
        ["provider_credential_probe_timeout"]
    );
    assert!(gateway_probe_reasons(Ok(evidence), claude, "file").is_empty());
}

#[test]
fn undetectable_agy_credentials_do_not_hold_the_node() {
    let probe = collect_with(
        &Config::default(),
        Instant::now(),
        ProbeBudgets {
            collection: Duration::from_secs(10),
            provider: Duration::from_secs(8),
            auxiliary: Duration::from_millis(100),
        },
        |_| {
            Ok(ProviderEvidence {
                cli_installed: true,
                cli_usable: true,
                credential_profiles: BTreeMap::from([("default".into(), false)]),
                ..ProviderEvidence::default()
            })
        },
    )
    .unwrap();
    let now = probe.observed_at_ms;
    let node = json!({"status": "online", "capabilities": {
        "execution_readiness": probe,
        "intake_poller": {"antigravity": now, "claude": now}
    }});
    let agy = evaluate(&node, "antigravity", Some("default"), now);
    assert!(agy.eligible, "{:?}", agy.reasons);
    assert_eq!(
        evaluate(&node, "claude", Some("default"), now).reasons,
        ["provider_credentials_missing"]
    );
}
