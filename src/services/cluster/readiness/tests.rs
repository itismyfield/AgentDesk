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
    assert_eq!(command.get_program(), "/usr/bin/security");
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        ["find-generic-password", "-s", "Claude Code-credentials"]
    );
    // The host's own shell: Windows has no `/bin/sh` to report an exit status.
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
