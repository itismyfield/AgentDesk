use crate::services::skills_manifest_audit::{audit_skill_manifest_agents, manifest_audit_request};

#[cfg(unix)]
fn drop_child_env() {
    for key in ["MallocStackLogging", "MallocStackLoggingNoCompact"] {
        // SAFETY: no other thread exists yet; tests hold the shared env lock.
        unsafe { std::env::remove_var(key) };
    }
}

#[cfg(unix)]
pub(super) fn raise_fd_soft_limit(desired: u64) {
    drop_child_env();
    // SAFETY: getrlimit/setrlimit with a valid resource id and a local rlimit
    // struct; no aliasing or lifetime concerns.
    unsafe {
        let mut lim = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) != 0 {
            eprintln!("  ⚠ getrlimit(RLIMIT_NOFILE) failed; leaving fd limit unchanged");
            return;
        }
        let hard = lim.rlim_max;
        let hard_capped = if hard == libc::RLIM_INFINITY {
            desired as libc::rlim_t
        } else {
            std::cmp::min(desired as libc::rlim_t, hard)
        };
        #[cfg(target_os = "macos")]
        let target = {
            let open_max = libc::sysconf(libc::_SC_OPEN_MAX);
            if open_max > 0 {
                std::cmp::min(hard_capped, open_max as libc::rlim_t)
            } else {
                hard_capped
            }
        };
        #[cfg(not(target_os = "macos"))]
        let target = hard_capped;
        if lim.rlim_cur >= target {
            return;
        }
        let new_lim = libc::rlimit {
            rlim_cur: target,
            rlim_max: hard,
        };
        if libc::setrlimit(libc::RLIMIT_NOFILE, &new_lim) != 0 {
            eprintln!(
                "  ⚠ setrlimit(RLIMIT_NOFILE, {target}) failed; fd limit stays at {}",
                lim.rlim_cur
            );
        } else {
            eprintln!("  ✓ raised RLIMIT_NOFILE soft limit to {target}");
        }
    }
}

#[cfg(not(unix))]
pub(super) fn raise_fd_soft_limit(_desired: u64) {}

pub(super) fn recover_worktree_branch_workspaces() {
    let workspaces: std::collections::HashSet<_> =
        crate::services::channel_roles::config_projection::configured_workspaces()
            .into_iter()
            .collect();
    for ws in &workspaces {
        if !std::path::Path::new(ws).join(".git").exists() {
            continue;
        }
        let git = |args: &[&str]| {
            crate::services::git::GitCommand::new()
                .repo(ws)
                .args(args)
                .run_output()
        };
        let Ok(output) = git(&["branch", "--show-current"]) else {
            continue;
        };
        let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !branch.starts_with("wt/") {
            continue;
        }
        eprintln!(
            "  ⚠ [branch-guard] Workspace {} on worktree branch '{}' — recovering to main",
            ws, branch
        );
        let _ = git(&[
            "stash",
            "--include-untracked",
            "-m",
            "auto-stash before branch-guard recovery",
        ]);
        let _ = git(&["checkout", "main"]);
        let _ = git(&["pull", "--ff-only"]);
        let _ = git(&["worktree", "prune"]);
        eprintln!(
            "  ✓ [branch-guard] Recovered {} to main (was: {})",
            ws, branch
        );
    }
}

pub(super) async fn announce_onboarding_once_http_ready(
    addr: std::net::SocketAddr,
    auth_token: Option<String>,
) {
    let base = if addr.ip().is_unspecified() {
        crate::config::local_api_url(addr.port(), "/")
    } else {
        format!("http://{addr}/")
    };
    let status_url = format!("{base}api/onboarding/status");
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build();
    if let Ok(client) = client {
        for _ in 0..15 {
            tokio::time::sleep(tokio::time::Duration::from_secs(1)).await;
            let mut request = client.get(&status_url);
            if let Some(token) = &auth_token {
                request = request.bearer_auth(token);
            }
            if let Ok(resp) = request.send().await
                && resp.status().is_success()
            {
                println!(
                    "  ▸ continuing in onboarding mode (HTTP only) — 설정 화면 {base} 또는 agentdesk onboarding 명령으로 봇을 설정하세요."
                );
                return;
            }
        }
    }
    eprintln!(
        "  ✗ {status_url} 응답을 확인하지 못했습니다. 서버 로그를 확인하거나 agentdesk onboarding 명령으로 설정하세요."
    );
}

pub(crate) fn spawn_skill_manifest_audit(config: &crate::config::Config, pool: &sqlx::PgPool) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    let config = config.clone();
    let pool = pool.clone();
    spawn_skill_manifest_audit_once(
        &STARTED,
        async move {
            let request = manifest_audit_request(&config, &pool).await;
            tokio::task::spawn_blocking(move || audit_skill_manifest_agents(request))
                .await
                .map_or_else(
                    |error| {
                        Some(format!(
                            "skill manifest audit inspection_unavailable: {error}"
                        ))
                    },
                    |report| report.warning(),
                )
        },
        |message| tracing::warn!("{message}"),
    );
}

fn spawn_skill_manifest_audit_once(
    once: &std::sync::Once,
    inspect: impl std::future::Future<Output = Option<String>> + Send + 'static,
    emit: impl FnOnce(String) + Send + 'static,
) {
    once.call_once(|| {
        tokio::spawn(async move {
            if let Some(message) = inspect.await {
                emit(message);
            }
        });
    });
}

#[cfg(test)]
#[path = "startup_audit_tests.rs"]
mod tests;
