use serde::{Deserialize, Serialize};

use crate::domain::host_observation::HostKind;
use crate::services::session_host::registry::{self, CoreEngineUsability, OnboardingEngine};

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct OnboardingEnginesResponse {
    pub engines: Vec<OnboardingEngine>,
    pub selected: Option<&'static str>,
    pub ask: bool,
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

pub fn status() -> OnboardingEnginesResponse {
    let saved = crate::config::runtime_root().and_then(|root| {
        super::init::load_onboarding_config(&super::init::onboarding_config_path(&root)).ok()
    });
    let current = saved
        .as_ref()
        .and_then(crate::config::session_hosts::onboarding_default);
    select(registry::onboarding_engines(), current)
}

fn select(engines: Vec<OnboardingEngine>, current: Option<HostKind>) -> OnboardingEnginesResponse {
    let usable: Vec<_> = engines
        .iter()
        .filter(|engine| engine.usability == CoreEngineUsability::Usable)
        .map(|engine| engine.engine)
        .collect();
    let selected = [current, Some(HostKind::HerdrCore)]
        .into_iter()
        .flatten()
        .map(HostKind::label)
        .find(|engine| usable.contains(engine))
        .or_else(|| usable.first().copied());
    OnboardingEnginesResponse {
        ask: usable.len() > 1,
        selected,
        engines,
    }
}

pub fn install(engine: &str) -> OnboardingEngineInstallResponse {
    OnboardingEngineInstallResponse {
        error: registry::install_engine(engine).err(),
    }
}
