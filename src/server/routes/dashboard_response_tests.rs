use std::collections::BTreeMap;
use std::path::Path;
use ts_rs::{Config, TS, TypeVisitor};

use super::{agents_crud, campaigns::dashboard_response as campaigns, health_api, release_notes, routines::handlers};
use crate::services::{dispatched_sessions::DispatchedSessionListResponse, routines::execution_mode::ExecutionProjection};

struct Bindings {
    config: Config,
    types: BTreeMap<String, String>,
}

impl TypeVisitor for Bindings {
    fn visit<T: TS + 'static + ?Sized>(&mut self) {
        if T::output_path().is_none() {
            return;
        }
        let name = T::ident(&self.config);
        let declaration = T::decl(&self.config);
        if let Some(previous) = self.types.insert(name, declaration.clone()) {
            assert_eq!(previous, declaration);
        } else {
            T::visit_dependencies(self);
        }
    }
}

impl Bindings {
    fn optional_flatten<T: TS + 'static, U: TS + 'static>(&mut self) {
        self.visit::<U>();
        let declaration = self.types.get_mut(&T::ident(&self.config)).unwrap();
        *declaration = format!("{} & Partial<{}>;", declaration.trim_end_matches(';'), U::ident(&self.config));
    }
}

#[test]
fn dashboard_response_types_match_rust() {
    use agents_crud::dashboard_response::{AgentListResponse, SessionListItem, SessionListResponse, SessionRestartGate};
    let mut bindings = Bindings {
        config: Config::default().with_large_int("number"),
        types: BTreeMap::new(),
    };
    bindings.visit::<super::onboarding::JoinInstructions>();
    bindings.visit::<crate::services::onboarding::OnboardingConnectionStatus>();
    bindings.visit::<super::auth::DashboardSession>();
    bindings.visit::<super::auth::DashboardSocketTicket>();
    bindings.visit::<crate::services::settings::SettingsDocument>();
    bindings.visit::<crate::services::settings::SettingsOkResponse>();
    bindings.visit::<crate::services::settings::SettingsConfigEntriesResponse>();
    bindings.visit::<crate::services::settings::SettingsConfigPatchResponse>();
    bindings.visit::<crate::services::settings::RuntimeConfigResponse>();
    bindings.visit::<crate::services::operator_connectors::OptionalConnectorsResponse>();
    bindings.visit::<crate::db::prompt_manifests::PromptManifestStorageStats>();
    bindings.visit::<AgentListResponse>();
    bindings.visit::<agents_crud::AgentResponse>();
    bindings.visit::<agents_crud::AgentUpdateResponse>();
    bindings.visit::<agents_crud::AgentDeleteResponse>();
    bindings.visit::<SessionListResponse>();
    bindings.visit::<DispatchedSessionListResponse>();
    bindings.visit::<campaigns::CampaignListResponse>();
    bindings.visit::<campaigns::CampaignDigestListResponse>();
    bindings.visit::<campaigns::CampaignDetailResponse<'static>>();
    bindings.visit::<health_api::dashboard_response::PublicHealthResponse>();
    bindings.visit::<handlers::RoutineListResponse>();
    bindings.visit::<handlers::RoutineMetricsResponse>();
    bindings.visit::<handlers::RoutineRunsResponse>();
    bindings.visit::<handlers::RoutineRunArchive>();
    bindings.visit::<handlers::RoutineLifecycleResult>();
    bindings.visit::<release_notes::ReleaseNoteList>();
    bindings.visit::<release_notes::ReleaseNote>();
    bindings.optional_flatten::<SessionListItem, SessionRestartGate>();
    bindings.optional_flatten::<handlers::RoutineListItem, ExecutionProjection>();
    let docs = regex::Regex::new(r"(?s)\n/\*\*.*?\*/\s*").unwrap();
    let generated: String = bindings.types.values().map(|decl| format!("export {}\n", docs.replace_all(decl, ""))).collect();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("dashboard/src/api/generated/dashboardResponses.ts");
    if std::env::var_os("WRITE_DASHBOARD_TYPES").is_some() {
        std::fs::write(path, generated).unwrap();
    } else {
        assert!(std::fs::read_to_string(path).is_ok_and(|file| file == generated),
            "Run WRITE_DASHBOARD_TYPES=1 cargo test -p agentdesk --lib dashboard_response_types_match_rust");
    }
}
