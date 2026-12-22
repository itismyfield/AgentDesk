use axum::{
    Router,
    routing::{get, post},
};

use super::super::{
    ApiRouter, AppState, agent_telemetry, agents, agents_crud, agents_setup,
    execution_requirements, memory_api, protected_api_domain,
};

// Category: agents

pub(crate) fn router(state: AppState) -> ApiRouter {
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
                "/agents/{id}/execution-node",
                get(execution_requirements::get_node).put(execution_requirements::put_node),
            )
            .route("/agents/{id}/duplicate", post(agents_crud::duplicate_agent))
            .route("/agents/{id}/message", post(agents::agent_message))
            .route("/agents/{id}/handoff", post(agents::agent_handoff))
            .route("/agents/{id}/skills", get(agents::agent_skills))
            .route("/agents/{id}/time-split", get(agent_telemetry::time_split))
            .route(
                "/agents/{id}/tool-activity",
                get(agent_telemetry::tool_activity),
            )
            // #1066 /api/memory dual-mode (memento-or-local)
            .route("/memory/recall", post(memory_api::memory_recall))
            .route("/memory/remember", post(memory_api::memory_remember)),
        state,
    )
}
