//! Node-local execution, health, hooks and session control shared by all profiles.
//! Configuration and orchestration administration is composed separately.
use super::super::{
    ApiRouter, AppState, agents, agents_crud, agents_input_result, agents_turn_deliver, calendar,
    channel_clear_api, cluster, decision_api, decision_inbox, decisions, dispatched_sessions,
    health_api, monitoring, my_tasks, personal_site, projects, prompt_audit, protected_api_domain,
    provider_cli_api, queue_api, queued_inputs_api, request_actor::DashboardState,
    transcript_rotation, user_session, users,
};
use crate::server::dashboard_reads::{
    Topic, Topics, count_own_writes, seat_own_writes, seated, shared,
};
use axum::{
    Router,
    middleware::{from_fn, from_fn_with_state},
    routing::{delete, get, patch, post, put},
};

const DECISION: Topics = &[Topic::Decision];
const USER: Topics = &[Topic::User];
const CALENDAR: Topics = &[Topic::Calendar];
const MY_TASK: Topics = &[Topic::MyTask];

pub(crate) fn router(state: AppState) -> ApiRouter {
    let driver = dirs::home_dir()
        .unwrap_or_default()
        .join(".local/bin/cua-driver");
    let handoff = super::super::desktop_handoff::router(state.clone(), driver);
    let dashboard = DashboardState::new(state.pg_pool.clone(), state.config.discord.owner_id);
    protected_api_domain(
        Router::new()
            .route("/health/detail", get(health_api::health_detail_handler))
            .route(
                "/doctor/startup/latest",
                get(health_api::startup_doctor_latest_handler),
            )
            .route("/cluster/nodes", get(cluster::list_nodes))
            .route(
                "/cluster/nodes/{id}/probe",
                post(cluster::probe_node_readiness),
            )
            .route("/cluster/gateway/release", post(cluster::release_gateway))
            .route(
                "/cluster/machine-resources/history",
                get(cluster::machine_resource_history),
            )
            .route(
                "/doctor/stale-mailbox/repair",
                post(health_api::stale_mailbox_repair_handler),
            )
            .route(
                "/dispatched-sessions",
                get(dispatched_sessions::list_dispatched_sessions),
            )
            .route(
                "/dispatched-sessions/webhook",
                post(dispatched_sessions::hook_session).delete(dispatched_sessions::delete_session),
            )
            .route(
                "/dispatched-sessions/claude-session-id",
                get(dispatched_sessions::get_claude_session_id),
            )
            .route(
                "/dispatched-sessions/clear-stale-session-id",
                post(dispatched_sessions::clear_stale_session_id),
            )
            .route(
                "/dispatched-sessions/clear-session-id",
                post(dispatched_sessions::clear_session_id_by_key),
            )
            .route(
                "/sessions/{session_key}/force-kill",
                post(dispatched_sessions::force_kill_session),
            )
            .route(
                "/sessions/{session_key}/idle-cleanup",
                post(dispatched_sessions::cleanup_idle_session),
            )
            .route(
                "/sessions/idle-cleanup-candidates",
                post(dispatched_sessions::idle_cleanup_candidates),
            )
            .route(
                "/sessions/{session_key}/reconcile-stale-turn",
                post(dispatched_sessions::reconcile_stale_turn),
            )
            .route(
                "/sessions/{session_key}/resume-previous",
                post(dispatched_sessions::resume_previous_session),
            )
            .route(
                "/sessions/{id}/output",
                get(dispatched_sessions::session_output),
            )
            .route(
                "/channels/{id}/queued-inputs",
                get(queued_inputs_api::list_queued_inputs),
            )
            .route(
                "/channels/{id}/queued-inputs/cancel",
                post(queued_inputs_api::cancel_queued_inputs),
            )
            .route("/automations", get(queued_inputs_api::list_automations))
            .route("/automations/inputs", get(queued_inputs_api::node_inputs))
            .route(
                "/automations/control",
                post(queued_inputs_api::control_automations),
            )
            .route(
                "/channels/{id}/clear",
                post(channel_clear_api::clear_channel),
            )
            .route(
                "/channels/{id}/watcher-state",
                get(queue_api::get_watcher_state),
            )
            .route(
                "/channels/{channel_id}/monitoring",
                post(monitoring::upsert_monitoring),
            )
            .route(
                "/channels/{channel_id}/monitoring/{key}",
                delete(monitoring::remove_monitoring),
            )
            .route("/turns/{channel_id}/cancel", post(queue_api::cancel_turn))
            .route(
                "/provider-cli",
                get(provider_cli_api::get_provider_cli_status),
            )
            .route(
                "/agents/{id}/dispatched-sessions",
                get(agents::agent_dispatched_sessions),
            )
            .route("/agents/{id}/turn", get(agents::agent_turn))
            .route("/agents/{id}/turn/start", post(agents::start_agent_turn))
            .route(
                "/agents/{id}/turn/deliver",
                post(agents_turn_deliver::deliver_turn_input),
            )
            .route("/agents/{id}/turn/stop", post(agents::stop_agent_turn))
            .route("/agents/{id}/transcripts", get(agents::agent_transcripts))
            .route(
                "/agents/{id}/transcripts/live",
                get(agents::agent_live_transcripts),
            )
            .route(
                "/agents/{id}/transcripts/{turn_id}",
                get(agents::agent_transcript_detail),
            )
            .route(
                "/agents/{id}/input-result",
                get(agents_input_result::input_result),
            )
            .route(
                "/agents/{id}/remote-requests",
                post(agents_input_result::remote_request),
            )
            .route("/agents/{id}/timeline", get(agents::agent_timeline))
            .route("/decision", post(decision_api::decide))
            .route("/agents/{id}/prompt-audit", get(prompt_audit::prompt))
            .route("/agents/{id}/anchors", get(prompt_audit::anchors))
            .route(
                "/sessions/{key}/rotation-handoff",
                post(transcript_rotation::submit).get(transcript_rotation::status),
            )
            .route("/sessions", get(agents_crud::list_sessions))
            .route("/internal/node-probe", get(cluster::node_probe))
            .route(
                "/internal/node-probe/readiness",
                post(cluster::probe_local_readiness),
            )
            .merge(decision_routes())
            .merge(decision_inbox_routes().with_state(dashboard.clone()))
            .merge(user_session_routes().with_state(dashboard.clone()))
            .merge(user_routes().with_state(dashboard))
            .merge(herdr_routes()),
        state.clone(),
    )
    .merge(handoff)
    .merge(personal(state.clone()))
    .merge(project_runs(state))
}

pub(crate) fn personal(state: AppState) -> ApiRouter {
    let site = personal_site::Site::from(&state);
    let shared = |topics| {
        from_fn_with_state(
            (site.dashboard.clone(), topics),
            personal_site::shared_per_owner,
        )
    };
    let routes = Router::new()
        .route(
            "/calendar/entries",
            get(calendar::list)
                .post(calendar::create)
                .layer(shared(CALENDAR)),
        )
        .route(
            "/calendar/entries/{id}",
            patch(calendar::patch).delete(calendar::delete),
        )
        .route(
            "/my-tasks",
            get(my_tasks::list)
                .post(my_tasks::create)
                .layer(shared(MY_TASK)),
        )
        .route(
            "/my-tasks/{task_id}",
            patch(my_tasks::update).delete(my_tasks::remove),
        )
        .route_layer(from_fn(count_own_writes))
        .route_layer(from_fn(seat_own_writes));
    protected_api_domain(routes.with_state(site), state)
}

pub(crate) fn project_runs(state: AppState) -> ApiRouter {
    let routes = Router::new()
        .route("/project-runs", get(projects::runs::list))
        .route("/project-runs/{run}", get(projects::runs::get))
        .route("/project-runs/{run}/result", post(projects::runs::submit))
        .route("/project-artifacts", put(projects::artifacts::put))
        .route("/project-artifacts/{hash}", get(projects::artifacts::get))
        .route(
            "/projects/{id}/items/{item}/ask",
            post(projects::items::ask),
        )
        .route_layer(from_fn(count_own_writes));
    protected_api_domain(routes.with_state(projects::Site::from(&state)), state)
}

fn decision_routes() -> ApiRouter {
    Router::new()
        .route(
            "/decisions",
            post(decisions::ask).layer(axum::extract::DefaultBodyLimit::max(12 << 20)),
        )
        .route("/decisions/{id}", get(decisions::show))
        .route("/decisions/{id}/reply", post(decisions::reply))
        .route("/decisions/{id}/close", post(decisions::close))
        .route_layer(from_fn(count_own_writes))
}

fn decision_inbox_routes() -> Router<DashboardState> {
    Router::new()
        .route(
            "/decision-inbox",
            get(decision_inbox::list).layer(from_fn_with_state(DECISION, shared)),
        )
        .route(
            "/decision-inbox/{request_id}",
            get(decision_inbox::detail).layer(from_fn_with_state(DECISION, shared)),
        )
        .route(
            "/decision-inbox/{request_id}/selection",
            post(decision_inbox::select),
        )
        .route(
            "/decision-inbox/{request_id}/opinions",
            post(decision_inbox::opine),
        )
        .route_layer(from_fn(count_own_writes))
        .route_layer(from_fn(seat_own_writes))
}

fn user_routes() -> Router<DashboardState> {
    Router::new()
        .route(
            "/users",
            get(users::list)
                .post(users::create)
                .layer(from_fn_with_state(USER, shared)),
        )
        .route("/users/{user_id}", patch(users::update))
        .route_layer(from_fn(count_own_writes))
        .route_layer(from_fn(seat_own_writes))
}

fn user_session_routes() -> Router<DashboardState> {
    Router::new()
        .route(
            "/user-session",
            get(user_session::show)
                .post(user_session::issue)
                .delete(user_session::revoke),
        )
        .route(
            "/user-session/pairings",
            post(user_session::open_pairing).layer(from_fn(count_own_writes)),
        )
        .route(
            "/user-session/pairings/{pairing_id}",
            get(user_session::pairing),
        )
        .route_layer(from_fn(seated))
}

/// Herdr hosting exists only on unix; elsewhere `/herdr/terminate` answers 404.
fn herdr_routes() -> ApiRouter {
    let routes = Router::new();
    #[cfg(unix)]
    let routes = routes
        .route(
            "/herdr/terminate",
            post(super::super::herdr_terminate::terminate),
        )
        .route(
            "/sessions/adopt-external",
            post(super::super::herdr_terminate::adopt).get(super::super::herdr_terminate::list),
        )
        .route(
            "/sessions/adopt-external/{thread_id}",
            delete(super::super::herdr_terminate::unbind),
        );
    routes
}
