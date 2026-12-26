use serde::{Deserialize, Serialize};

use crate::domain::host_observation::HostKind;
use crate::services::session_host::registry::{self, CoreEngineUsability, EngineInstall};

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct OnboardingEngine {
    pub engine: &'static str,
    pub note: &'static str,
    pub state: &'static str,
    pub error: Option<String>,
    pub install_command: Option<&'static str>,
    pub install_page: Option<&'static str>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct OnboardingEnginesResponse {
    pub engines: Vec<OnboardingEngine>,
    pub selected: Option<&'static str>,
    pub ask: bool,
}

#[derive(Debug, Deserialize)]
pub struct InstallEngineBody {
    pub engine: String,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct OnboardingEngineInstallResponse {
    pub ok: bool,
    pub error: Option<String>,
}

pub fn engine_status() -> OnboardingEnginesResponse {
    let saved = crate::config::runtime_root().and_then(|root| {
        super::init::load_onboarding_config(&super::init::onboarding_config_path(&root)).ok()
    });
    let current = saved
        .as_ref()
        .and_then(crate::config::session_hosts::onboarding_default);
    let found = registry::onboarding_engines();
    let selected = registry::preselected_engine(&found, current).map(HostKind::label);
    let usable = found
        .iter()
        .filter(|engine| engine.1 == CoreEngineUsability::Usable);
    let ask = usable.count() > 1;
    let engines = found
        .into_iter()
        .map(|(kind, state, note, install)| {
            let (state, error) = match state {
                CoreEngineUsability::Absent => ("absent", None),
                CoreEngineUsability::Usable => ("usable", None),
                CoreEngineUsability::Unanswered(error) => ("unanswered", Some(error)),
            };
            let (install_command, install_page) = match install {
                EngineInstall::Run(command) => (Some(command), None),
                EngineInstall::Open(page) => (None, Some(page)),
            };
            OnboardingEngine {
                engine: kind.label(),
                note,
                state,
                error,
                install_command,
                install_page,
            }
        })
        .collect();
    OnboardingEnginesResponse {
        engines,
        selected,
        ask,
    }
}

pub fn install(body: &InstallEngineBody) -> OnboardingEngineInstallResponse {
    let installed = HostKind::from_label(&body.engine)
        .ok_or_else(|| format!("unknown engine {:?}", body.engine))
        .and_then(registry::install_engine);
    OnboardingEngineInstallResponse {
        ok: installed.is_ok(),
        error: installed.err(),
    }
}
