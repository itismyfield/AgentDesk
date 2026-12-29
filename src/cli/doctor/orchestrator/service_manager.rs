use super::{Check, CheckGroup, CheckTemplate};
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
use crate::cli::dcserver;

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
const READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

#[cfg(target_os = "macos")]
pub(super) fn restart() -> Option<Result<String, String>> {
    let label = dcserver::current_dcserver_launchd_label();
    dcserver::is_launchd_job_loaded(&label).then(|| {
        dcserver::restart_launchd_dcserver_and_verify(&label, READY_TIMEOUT)
            .map(|()| format!("launchd kickstart succeeded for {label}"))
            .map_err(|e| format!("launchd kickstart failed for {label}: {e}"))
    })
}

#[cfg(target_os = "linux")]
pub(super) fn restart() -> Option<Result<String, String>> {
    (dcserver::is_systemd_service_enabled() || dcserver::is_systemd_service_active()).then(|| {
        dcserver::restart_systemd_dcserver_and_verify(READY_TIMEOUT)
            .map(|()| "systemd --user restart succeeded for agentdesk-dcserver".to_string())
            .map_err(|e| format!("systemd --user restart failed: {e}"))
    })
}

#[cfg(target_os = "windows")]
pub(super) fn restart() -> Option<Result<String, String>> {
    dcserver::is_windows_service_installed().then(|| {
        dcserver::restart_windows_dcserver_and_verify(READY_TIMEOUT)
            .map(|()| "Windows service restart succeeded for AgentDeskDcserver".to_string())
            .map_err(|e| format!("Windows service restart failed: {e}"))
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub(super) fn restart() -> Option<Result<String, String>> {
    None
}

#[cfg(target_os = "macos")]
pub(super) fn check_service_manager() -> Check {
    let tmpl = CheckTemplate::new("service_manager", CheckGroup::Core, "Service Manager");
    let label = dcserver::current_dcserver_launchd_label();
    if dcserver::is_launchd_job_loaded(&label) {
        tmpl.ok(format!("launchd — {label} loaded"))
            .with_expected_actual("launchd job loaded", format!("{label} loaded"))
    } else {
        let fallback_session = dcserver::current_dcserver_tmux_fallback_session();
        if dcserver::is_tmux_fallback_session_loaded(&fallback_session) {
            return tmpl
                .ok(format!("tmux fallback — {fallback_session} active"))
                .with_expected_actual(
                    "launchd job loaded or tmux fallback active",
                    format!("{fallback_session} active"),
                );
        }

        tmpl.warn(
            format!("launchd — {label} not loaded"),
            "launchd로 운영 중이면 plist 로드 상태를 확인하세요. 수동 실행 환경이면 무시해도 됩니다.",
        )
        .with_expected_actual(
            "launchd job loaded or tmux fallback active",
            format!("{label} not loaded; {fallback_session} inactive"),
        )
        .with_next_steps(vec![
            format!(
                "launchctl print {}/{label}",
                dcserver::current_launchd_domain().unwrap_or_else(|| "gui/$(id -u)".to_string())
            ),
            format!("tmux has-session -t ={fallback_session}:"),
            "agentdesk doctor --fix".to_string(),
        ])
    }
}

#[cfg(target_os = "linux")]
pub(super) fn check_service_manager() -> Check {
    let tmpl = CheckTemplate::new("service_manager", CheckGroup::Core, "Service Manager");
    let active = dcserver::is_systemd_service_active();
    let enabled = dcserver::is_systemd_service_enabled();
    if active {
        tmpl.ok("systemd --user — agentdesk-dcserver active")
            .with_expected_actual("systemd user service active", "systemd user service active")
    } else if enabled {
        tmpl.warn(
            "systemd --user — agentdesk-dcserver enabled but inactive",
            "check the status with `systemctl --user status agentdesk-dcserver` or try restarting with `agentdesk doctor --fix --allow-restart`.",
        )
        .with_expected_actual("systemd user service active", "systemd user service enabled but inactive")
        .with_next_steps(vec![
            "systemctl --user status agentdesk-dcserver".to_string(),
            "agentdesk doctor --fix --allow-restart".to_string(),
        ])
    } else {
        tmpl.warn(
            "systemd --user — agentdesk-dcserver not enabled",
            "서비스로 운영할 계획이면 systemd user service 등록 여부를 확인하세요.",
        )
        .with_expected_actual(
            "systemd user service enabled",
            "systemd user service not enabled",
        )
        .with_next_steps(vec![
            "systemctl --user status agentdesk-dcserver".to_string(),
        ])
    }
}

#[cfg(target_os = "windows")]
pub(super) fn check_service_manager() -> Check {
    let tmpl = CheckTemplate::new("service_manager", CheckGroup::Core, "Service Manager");
    let installed = dcserver::is_windows_service_installed();
    let running = dcserver::is_windows_service_running();
    if running {
        tmpl.ok("Windows service — AgentDeskDcserver running")
            .with_expected_actual("Windows service running", "Windows service running")
    } else if installed {
        tmpl.warn(
            "Windows service — AgentDeskDcserver installed but not running",
            "check the status with `sc query AgentDeskDcserver` or try restarting with `agentdesk doctor --fix --allow-restart`.",
        )
        .with_expected_actual("Windows service running", "Windows service installed but not running")
        .with_next_steps(vec![
            "sc query AgentDeskDcserver".to_string(),
            "agentdesk doctor --fix --allow-restart".to_string(),
        ])
    } else {
        tmpl.warn(
            "Windows service — AgentDeskDcserver not installed",
            "check whether the deployment is a Windows service or a manual execution.",
        )
        .with_expected_actual("Windows service installed", "Windows service not installed")
        .with_next_steps(vec!["sc query AgentDeskDcserver".to_string()])
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub(super) fn check_service_manager() -> Check {
    CheckTemplate::new("service_manager", CheckGroup::Core, "Service Manager").ok("N/A")
}
