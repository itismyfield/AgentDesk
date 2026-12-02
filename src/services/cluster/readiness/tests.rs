use super::*;

fn node() -> Value {
    json!({"status":"online", "capabilities": {
        "intake_poller":{"codex":1_000_000},
        "execution_readiness": ExecutionProbe {
            schema:1, boot_id:"boot-a".into(), observed_at_ms:1_000_000, expires_at_ms:1_120_000,
            os:"windows".into(), arch:"x86_64".into(), runtime_profile:crate::config::RuntimeProfile::Runner,
            release:json!({}), providers:BTreeMap::from([("codex".into(),ProviderEvidence {
                cli_installed:true,
                cli_usable:true,version:Some("1.0".into()),failure:None,
                credential_profiles:BTreeMap::from([("default".into(),true)]),
                authentication_verified:false,quota_verified:false,
            })]), tools:BTreeMap::new(),repositories:BTreeMap::new(),backends:vec!["process".into()],disk_free_bytes:None,
        }
    }})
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
