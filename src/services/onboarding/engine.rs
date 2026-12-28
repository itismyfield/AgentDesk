use serde::{Deserialize, Serialize};

use crate::services::session_host::registry::{self, CoreEngineUsability, OnboardingEngine};

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct OnboardingEnginesResponse {
    pub engines: Vec<OnboardingEngine>,
    pub selected: Option<&'static str>,
    pub step: EngineStep,
    pub programs: Vec<super::dependencies::OnboardingProgram>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineStep {
    Chosen,
    Ask,
    Recheck,
    Install,
    NotRequired,
}

#[derive(Deserialize)]
pub struct InstallEngineBody {
    pub engine: String,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct OnboardingEngineInstallResponse {
    pub error: Option<String>,
}

pub(super) fn status(saved: &crate::config::Config) -> OnboardingEnginesResponse {
    let current = crate::config::session_hosts::onboarding_default(saved);
    let cores = crate::config::session_hosts::BootSessionHosts::from_config(saved)
        .map(|hosts| hosts.local_cores())
        .unwrap_or_default();
    select(registry::onboarding_engines(&cores), current)
}

fn select(
    engines: Vec<OnboardingEngine>,
    current: Option<&'static str>,
) -> OnboardingEnginesResponse {
    let usable: Vec<_> = engines
        .iter()
        .filter(|engine| engine.usability == CoreEngineUsability::Usable)
        .map(|engine| engine.engine)
        .collect();
    let selected = current
        .filter(|engine| usable.contains(engine))
        .or_else(|| usable.first().copied());
    let installed = engines
        .iter()
        .any(|e| e.usability != CoreEngineUsability::Absent);
    let step = match usable.len() {
        0 if engines.is_empty() => EngineStep::NotRequired,
        0 if installed => EngineStep::Recheck,
        0 => EngineStep::Install,
        1 => EngineStep::Chosen,
        _ => EngineStep::Ask,
    };
    OnboardingEnginesResponse {
        step,
        selected,
        engines,
        programs: Vec::new(),
    }
}

pub fn require_ready(
    found: &OnboardingEnginesResponse,
    selected: Option<&str>,
) -> Result<Option<&'static str>, String> {
    if found.step == EngineStep::NotRequired {
        return Ok(None);
    }
    let chosen = selected.or(found.selected);
    if let Some(engine) = found
        .engines
        .iter()
        .find(|e| Some(e.engine) == chosen && e.usability == CoreEngineUsability::Usable)
    {
        return Ok(Some(engine.engine));
    }
    let instructions = found
        .engines
        .iter()
        .map(|e| super::dependencies::install_hint(e.install))
        .collect::<Vec<_>>()
        .join(" / ");
    Err(format!(
        "쓸 수 있는 터미널 엔진 하나가 필요합니다. {instructions}"
    ))
}

pub fn install(engine: &str) -> OnboardingEngineInstallResponse {
    OnboardingEngineInstallResponse {
        error: super::dependencies::install(engine)
            .unwrap_or_else(|| registry::install_engine(engine))
            .err(),
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn onboarding_uses_the_configured_socket_even_when_another_engine_answers() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _hc = root.set_value("HC_SOCKET", "/tmp/ambient-core.sock");
        let mut config = crate::config::Config::default();
        config.cluster.instance_id = Some("here".into());
        config.session_hosts.herdr_core.endpoints.insert(
            "local".into(),
            crate::config::session_hosts::CoreConfig {
                execution_node: "here".into(),
                socket_path: "/tmp/configured-core.sock".into(),
            },
        );
        let path = super::super::onboarding_config_path(root.path());
        crate::config::save_to_path(&path, &config).unwrap();
        for (name, body) in [
            ("hc", r#"test "$HC_SOCKET" = /tmp/configured-core.sock"#),
            ("rex", "exit 0"),
        ] {
            let path = root.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            registry::use_core_binary_for_test(path.clone(), path);
        }
        assert_eq!(super::super::engine_status().selected, Some("hc"));
    }

    #[test]
    fn a_platform_without_any_supported_engine_does_not_require_one() {
        let found = select(Vec::new(), None);
        assert!(require_ready(&found, None).is_ok());
        assert_eq!(serde_json::to_value(found).unwrap()["step"], "not_required");
    }

    #[test]
    fn found_engines_decide_the_next_step_and_the_preselected_default() {
        const OK: Option<&str> = Some("exit 0");
        const BAD: Option<&str> = Some("printf 'socket refused\\n' >&2; exit 3");
        let rex = Some("rex");
        for (hc, other, current, step, selected) in [
            (OK, None, None, EngineStep::Chosen, Some("hc")),
            (None, OK, None, EngineStep::Chosen, Some("rex")),
            (BAD, OK, None, EngineStep::Chosen, Some("rex")),
            (OK, OK, None, EngineStep::Ask, Some("hc")),
            (OK, OK, rex, EngineStep::Ask, Some("rex")),
            (None, None, None, EngineStep::Install, None),
            (BAD, None, None, EngineStep::Recheck, None),
        ] {
            let root = crate::config::TestRuntimeRootGuard::new();
            for (name, body) in [("hc", hc), ("rex", other)] {
                let Some(body) = body else { continue };
                let path = root.path().join(name);
                std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
                registry::use_core_binary_for_test(path.clone(), path);
            }
            let found = select(registry::onboarding_engines(&[]), current);
            assert_eq!((found.step, found.selected), (step, selected));
            assert_eq!(require_ready(&found, None).ok(), selected.map(Some));
            assert!(require_ready(&found, Some("not-an-engine")).is_err());
            let shown = serde_json::to_value(&found.engines).unwrap();
            if hc == BAD {
                assert_eq!(shown[0]["usability"]["state"], "unanswered");
                assert_eq!(shown[0]["usability"]["error"], "socket refused\n");
            }
        }
        assert!(install("unknown").error.is_some());
    }

    #[tokio::test]
    async fn required_postgres_and_program_catalog_keep_optional_programs_optional() {
        use super::super::dependencies::{ProgramState, postgres_program, postgres_ready, program};
        assert!(!postgres_ready(None).await);
        let postgres = postgres_program(false);
        assert!(postgres.required);
        assert_eq!(postgres.state, ProgramState::Unavailable);
        for name in ["gh", "cua-driver", "ego-browser", "tailscale"] {
            let row = program(name).unwrap();
            assert!(!row.required && !row.note.is_empty());
        }
        for provider in crate::services::provider::registry::provider_registry() {
            assert!(super::super::dependencies::catalog_entry(provider.id).is_some());
        }
        for host in registry::hosted_kinds() {
            assert!(super::super::dependencies::catalog_entry(host.label()).is_some());
        }
        assert!(program("agent-op").is_none());
        assert!(install("agent-op").error.is_some());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn github_cli_status_does_not_confuse_installation_with_login() {
        use super::super::dependencies::{ProgramState, optional_state};
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("gh");
        let _path = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_GH_PATH",
            &cli,
        );
        for (scenario, reply, expected) in [
            (
                "logged in before gh 2.103",
                r#"case " $* " in *" --no-refresh "*) echo 'unknown flag: --no-refresh' >&2; exit 1 ;; esac
exit 0"#,
                ProgramState::Ready,
            ),
            (
                "active account can refresh, inactive account is invalid",
                r#"case " $* " in *" --no-refresh "*) echo 'HTTP 401' >&2; exit 1 ;; esac
case "$1" in api) exit 0 ;; *) exit 1 ;; esac"#,
                ProgramState::Ready,
            ),
            ("not logged in", "exit 4", ProgramState::LoginRequired),
            (
                "only an enterprise host is logged in",
                r#"case " $* " in *" rate_limit "*) exit 0 ;; esac
echo 'gh: Requires authentication (HTTP 401)' >&2; exit 1"#,
                ProgramState::LoginRequired,
            ),
            (
                "invalid credentials",
                "echo 'gh: Bad credentials (HTTP 401)' >&2; exit 1",
                ProgramState::LoginRequired,
            ),
            (
                "network failure",
                "echo 'network unreachable' >&2; exit 1",
                ProgramState::Unavailable,
            ),
            ("unknown error", "exit 1", ProgramState::Unavailable),
            ("cancelled", "exit 2", ProgramState::Unavailable),
        ] {
            let script = format!(
                r#"#!/bin/sh
case "$1" in --version) exit 0 ;; esac
case " $* " in *" --hostname github.com "*) ;; *) exit 1 ;; esac
{reply}
"#
            );
            std::fs::write(&cli, script).unwrap();
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(optional_state("gh").await, expected, "{scenario}");
        }
    }
}
