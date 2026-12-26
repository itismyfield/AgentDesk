use super::*;
use crate::services::session_host::herdr::external_probe;
use std::path::{Path, PathBuf};

const SID: &str = "82650000-0000-4000-8000-000000000061";

struct Window {
    shell: std::process::Child,
    tool: u32,
}

impl Window {
    fn open(cwd: &Path, envs: &[(&str, &Path)]) -> Self {
        use std::io::{BufRead, BufReader};
        use std::os::unix::fs::PermissionsExt;
        let home = cwd.join("home");
        let config = envs
            .iter()
            .find(|(key, _)| *key == "CLAUDE_CONFIG_DIR")
            .map_or_else(|| home.join(".claude"), |(_, path)| path.to_path_buf());
        let transcript = crate::services::claude_tui::transcript_tail::claude_transcript_path(
            cwd,
            SID,
            Some(&config),
        )
        .unwrap();
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        std::fs::write(&transcript, "{}\n").unwrap();
        let cli = cwd.join("claude");
        if !cli.exists() {
            std::fs::write(&cli, "#!/bin/sh\n/bin/sleep 300 &\necho $!\nwait\n").unwrap();
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut shell = std::process::Command::new(&cli)
            .args(["--session-id", SID])
            .current_dir(cwd)
            .env_clear()
            .env("HOME", &home)
            .envs(envs.iter().copied())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut pid = String::new();
        BufReader::new(shell.stdout.as_mut().unwrap())
            .read_line(&mut pid)
            .unwrap();
        Self {
            shell,
            tool: pid.trim().parse().unwrap(),
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = std::process::Command::new("/bin/kill")
            .arg(self.tool.to_string())
            .status();
        let _ = self.shell.wait();
    }
}

#[tokio::test]
async fn default_claude_login_is_not_pinned_to_a_config_dir() {
    use crate::services::discord::org_schema::overlay_from_tmux_session;
    use crate::services::session_host::{HostKind, thread_host};
    let root = crate::config::TestRuntimeRootGuard::new();
    let _hosts = crate::config::session_hosts::force_for_test(Some("mac-a"), &[]);
    let cwd = root.path().canonicalize().unwrap();
    let named = cwd.join("work-login");
    let channel = 73_369_701_u64;
    let session = ProviderKind::Claude.build_tmux_session_name(&channel.to_string());
    for (envs, pinned) in [
        (vec![], None),
        (vec![("CLAUDE_CONFIG_DIR", named.as_path())], Some(&named)),
    ] {
        let window = Window::open(&cwd, &envs);
        let (_, intent) = external_probe::caller(window.tool, true).unwrap();
        thread_host::begin_switch(channel, HostKind::Rex, Some(intent));
        let overlay = overlay_from_tmux_session(ProviderKind::Claude, &session);
        thread_host::end_switch(channel, false);
        assert_eq!(
            overlay
                .unwrap()
                .env
                .get("CLAUDE_CONFIG_DIR")
                .map(PathBuf::from),
            pinned.cloned()
        );
    }
}

#[tokio::test]
async fn a_released_window_can_be_bound_again_and_a_managed_one_cannot_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{external, test_support};
    use crate::services::discord::external_adopt::{self, AdoptRequest, binding};
    use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
    let root = crate::config::TestRuntimeRootGuard::new();
    let _hosts = crate::config::session_hosts::force_for_test(Some("mac-a"), &[]);
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, thread) = (73_369_711_u64, 733_697_120_000_001_u64);
    let provider = ProviderKind::Claude;
    let (health, shared) = runtime(&pool, provider.clone(), parent, "gateway").await;
    let (cwd, id) = (root.path().canonicalize().unwrap(), thread.to_string());
    let mut owner = test_support::owner(&id);
    owner.owner_node = "mac-a".into();
    owner.discord_token_hash = shared.token_hash.clone();
    let mut tx = pool.begin().await.unwrap();
    let key = format!("claude/{}/mac-a:{id}", owner.discord_token_hash);
    let dir = cwd.to_str().unwrap();
    external::register(&mut tx, &owner, &key, dir, SID, async { Ok(()) })
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    let name = provider.build_tmux_session_name(&id);
    let context =
        PreparedIncarnation::prepare("claude", &name, Some(thread), Some(SID), true).unwrap();
    let window = Window::open(&cwd, &[("AGENTDESK_BINDING_CONTEXT", &context.path)]);
    let bind = async || {
        let request = AdoptRequest {
            pid: Some(window.tool),
            ..Default::default()
        };
        let refused = external_adopt::adopt(health.as_ref(), &pool, request).await;
        refused.unwrap_err().code
    };
    assert_eq!(bind().await, "agentdesk_session");
    binding::request(&pool, &id).await.unwrap().unwrap();
    assert_eq!(bind().await, "agentdesk_session");
    external_adopt::settle_ended(&shared, &pool, &provider).await;
    assert_eq!(bind().await, "parent_not_unique");
    pool.close().await;
}
