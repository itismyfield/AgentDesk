use std::collections::BTreeMap;
use std::path::Path;
use ts_rs::{Config, TS, TypeVisitor};

use super::{
    agents_crud, campaigns::dashboard_response as campaigns, health_api, release_notes,
    routines::handlers,
};
use crate::services::{
    dispatched_sessions::DispatchedSessionListResponse,
    routines::execution_mode::ExecutionProjection,
};

struct Bindings {
    config: Config,
    responses: Vec<String>,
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
    fn response<T: TS + 'static>(&mut self) {
        self.visit::<T>();
        self.responses.push(T::ident(&self.config));
    }

    fn optional_flatten<T: TS + 'static, U: TS + 'static>(&mut self) {
        self.visit::<U>();
        let declaration = self.types.get_mut(&T::ident(&self.config)).unwrap();
        *declaration = format!(
            "{} & Partial<{}>;",
            declaration.trim_end_matches(';'),
            U::ident(&self.config)
        );
    }
}

#[test]
fn dashboard_response_types_match_rust() {
    use agents_crud::dashboard_response::{
        AgentListResponse, SessionListItem, SessionListResponse, SessionRestartGate,
    };
    let mut bindings = Bindings {
        responses: Vec::new(),
        config: Config::default().with_large_int("number"),
        types: BTreeMap::new(),
    };
    bindings.response::<super::onboarding::JoinInstructions>();
    bindings.response::<crate::services::onboarding::OnboardingConnectionStatus>();
    bindings.response::<super::auth::DashboardSession>();
    bindings.response::<super::auth::DashboardSocketTicket>();
    bindings.response::<crate::services::settings::SettingsDocument>();
    bindings.response::<crate::services::settings::SettingsOkResponse>();
    bindings.response::<crate::services::settings::SettingsConfigEntriesResponse>();
    bindings.response::<crate::services::settings::SettingsConfigPatchResponse>();
    bindings.response::<crate::services::settings::RuntimeConfigResponse>();
    bindings.response::<crate::services::operator_connectors::OptionalConnectorsResponse>();
    bindings.response::<crate::db::prompt_manifests::PromptManifestStorageStats>();
    bindings.visit::<crate::services::discord::health::DiscordHealthSnapshot>();
    bindings.response::<super::skills_api::SkillCatalogResponse>();
    bindings.response::<super::skills_api::SkillRankingResponse>();
    bindings.response::<crate::server::dto::agents::AgentSkillsResponse>();
    bindings.response::<AgentListResponse>();
    bindings.response::<agents_crud::AgentResponse>();
    bindings.response::<agents_crud::AgentUpdateResponse>();
    bindings.response::<agents_crud::AgentDeleteResponse>();
    bindings.response::<SessionListResponse>();
    bindings.response::<DispatchedSessionListResponse>();
    bindings.response::<campaigns::CampaignListResponse>();
    bindings.response::<campaigns::CampaignDigestListResponse>();
    bindings.response::<campaigns::CampaignDetailResponse<'static>>();
    bindings.response::<health_api::dashboard_response::PublicHealthResponse>();
    bindings.response::<handlers::RoutineListResponse>();
    bindings.response::<handlers::RoutineMetricsResponse>();
    bindings.response::<handlers::RoutineRunsResponse>();
    bindings.response::<handlers::RoutineRunArchive>();
    bindings.response::<handlers::RoutineLifecycleResult>();
    bindings.response::<release_notes::ReleaseNoteList>();
    bindings.response::<release_notes::ReleaseNote>();
    bindings.optional_flatten::<SessionListItem, SessionRestartGate>();
    bindings.optional_flatten::<handlers::RoutineListItem, ExecutionProjection>();
    let docs = regex::Regex::new(r"(?s)\n/\*\*.*?\*/\s*").unwrap();
    let mut generated: String = bindings
        .types
        .values()
        .map(|decl| format!("export {}\n", docs.replace_all(decl, "")))
        .collect();
    let omitted = super::campaigns::SUMMARY_OMITTED_NODE_FIELDS
        .map(|field| format!("{field:?}"))
        .join(" | ");
    generated.push_str(&format!("export type SummaryOmissions = {omitted};\n"));
    generated.push_str("export type CampaignSummaryNode = Omit<Node, SummaryOmissions> & Partial<Pick<Node, SummaryOmissions>>;\n");
    generated.push_str("export type CampaignSummaryList = Omit<CampaignListResponse, 'campaigns'> & { campaigns: Array<Omit<Campaign, 'nodes'> & { nodes: CampaignSummaryNode[], nodes_partial: true }> };\n");
    generated.push_str("export type DashboardHealthDetail = Pick<PublicHealthResponse, 'db' | 'dashboard' | 'startup_degraded_reasons'> & Pick<DiscordHealthSnapshot, 'status' | 'version' | 'deferred_hooks' | 'queue_depth' | 'watcher_count' | 'recovery_duration' | 'degraded_reasons'> & Partial<Pick<DiscordHealthSnapshot, 'uptime_secs' | 'global_active' | 'global_finalizing' | 'providers'>>;\n");
    bindings
        .responses
        .extend(["CampaignSummaryList".into(), "DashboardHealthDetail".into()]);
    generated.push_str("\nexport interface DashboardResponses {\n");
    for name in bindings.responses {
        generated.push_str(&format!("  {name}: {name};\n"));
    }
    generated.push_str("}\n");
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("dashboard/src/api/generated/dashboardResponses.ts");
    if std::env::var_os("WRITE_DASHBOARD_TYPES").is_some() {
        std::fs::write(path, generated).unwrap();
    } else {
        assert!(
            std::fs::read_to_string(path).is_ok_and(|file| file == generated),
            "Run WRITE_DASHBOARD_TYPES=1 cargo test -p agentdesk --lib dashboard_response_types_match_rust"
        );
    }
}
