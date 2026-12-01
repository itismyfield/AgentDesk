use axum::{
    Router,
    routing::{get, post},
};

use super::super::{
    ApiRouter, AppState, agents, agents_crud, agents_setup, cron_api, execution_requirements,
    memory_api, protected_api_domain,
};

// Category: agents

macro_rules! __adk_probe_item_13_1 {
    ($__vis0:vis) => {
$__vis0 fn router(state: AppState) -> ApiRouter {
    protected_api_domain(
        Router::new()
            .route(
                "/agents",
                get(agents_crud::list_agents).post(agents_crud::create_agent),
            )
            .route("/agents/setup", post(agents_setup::setup_agent))
            .route("/agents/diag/{identifier}", get(agents::agent_diag))
            .route(
                "/agents/{id}",
                get(agents_crud::get_agent)
                    .patch(agents_crud::update_agent)
                    .delete(agents_crud::delete_agent),
            )
            .route(
                "/agents/{id}/session-evidence",
                get(super::super::session_evidence::get),
            )
            .route(
                "/agents/{id}/execution-requirements",
                get(execution_requirements::get).put(execution_requirements::put),
            )
            .route(
                "/agents/{id}/execution-node",
                get(execution_requirements::get_node).put(execution_requirements::put_node),
            )
            .route("/agents/{id}/duplicate", post(agents_crud::duplicate_agent))
            .route("/agents/{id}/signal", post(agents::agent_signal))
            .route("/agents/{id}/message", post(agents::agent_message))
            .route("/agents/{id}/handoff", post(agents::agent_handoff))
            .route("/agents/{id}/cron", get(cron_api::agent_cron_jobs))
            .route("/agents/{id}/skills", get(agents::agent_skills))
            .route("/policies", get(agents_crud::list_policies))
            // #1066 /api/memory dual-mode (memento-or-local)
            .route("/memory/recall", post(memory_api::memory_recall))
            .route("/memory/remember", post(memory_api::memory_remember))
            .route("/memory/forget", post(memory_api::memory_forget)),
        state,
    )
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_13_1!(pub(crate));
#[cfg(feature = "test-support")]
__adk_probe_item_13_1!(pub);
