use super::super::{
    ApiRouter, AppState, agents, agents_crud, agents_input_result, agents_turn_deliver,
    api_friction, calendar, channel_clear_api, cluster, decision_api, decision_inbox, decisions,
    dispatched_sessions, health_api, local_api_domain, mobile, my_tasks, personal_site, projects,
    prompt_audit, protected_api_domain, provider_cli_api, public_api_domain, queue_api,
    queued_inputs_api, request_actor::DashboardState, user_session, users,
};

use crate::server::dashboard_reads::{
    Topic, Topics, count_own_writes, seat_own_writes, seated, shared,
};
use axum::{
    Router,
    middleware::{from_fn, from_fn_with_state},
    routing::{MethodRouter, delete, get, patch, post, put},
};

const USER: Topics = &[Topic::User];
const CALENDAR: Topics = &[Topic::Calendar];
const MY_TASK: Topics = &[Topic::MyTask];

pub(crate) fn router(state: AppState) -> ApiRouter {
    let driver =
        crate::services::platform::binary_resolver::desktop_driver_path().unwrap_or_default();
    let handoff = super::super::desktop_handoff::router(state.clone(), driver);
    let dashboard = DashboardState::new(state.pg_pool.clone(), state.config.discord.owner_id);
    let phone = mobile::Mobile::new(
        dashboard.clone(),
        state.config.mobile.clone(),
        state.health_registry.clone(),
    );
    protected_api_domain(
        Router::new()
            .route(
                "/internal/approved-input",
                post(agents_turn_deliver::card::receive),
            )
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
                "/sessions/{session_key}/resume-previous",
                post(dispatched_sessions::resume_previous_session),
            )
            .route(
                "/channels/{id}/queued-inputs",
                get(queued_inputs_api::list_queued_inputs),
            )
            .route(
                "/channels/{id}/queued-inputs/cancel",
                post(queued_inputs_api::cancel_queued_inputs),
            )
            .route("/friction", post(api_friction::report))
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
            .route("/channels/{id}/mode", post(channel_clear_api::thread_mode))
            .route(
                "/channels/{id}/settings",
                get(channel_clear_api::get_settings).post(channel_clear_api::channel_settings),
            )
            .route(
                "/channels/{id}/watcher-state",
                get(queue_api::get_watcher_state),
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
            .route("/transcripts", get(agents::search_transcripts))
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
            .route("/sessions", get(agents_crud::list_sessions))
            .route("/internal/node-probe", get(cluster::node_probe))
            .route(
                "/internal/node-probe/readiness",
                post(cluster::probe_local_readiness),
            )
            .merge(decision_routes())
            .merge(
                decision_inbox_routes(state.health_registry.clone()).with_state(dashboard.clone()),
            )
            .merge(user_session_routes().with_state(dashboard.clone()))
            .merge(user_routes().with_state(dashboard.clone()))
            .merge(mobile_owner_routes().with_state(dashboard))
            .merge(local_api_domain(
                mobile_relay_routes().with_state(phone.clone()),
                state.clone(),
            ))
            .merge(hosted_routes()),
        state.clone(),
    )
    .merge(handoff)
    .merge(public_api_domain(mobile_device_routes().with_state(phone)))
    .merge(personal(state.clone()))
    .merge(project_runs(state))
}

pub(in crate::server::routes) fn device_routes(
    access: crate::config::MobileAccess,
    dashboard: DashboardState,
    ticket: MethodRouter<AppState>,
    socket: MethodRouter<AppState>,
) -> Vec<(&'static str, MethodRouter<AppState>)> {
    let mut routes = Vec::new();
    if access >= crate::config::MobileAccess::Read {
        routes.extend(device_reads(ticket, socket));
    }
    if access >= crate::config::MobileAccess::Talk {
        routes.extend(device_talks());
    }
    if access >= crate::config::MobileAccess::Manage {
        routes.extend(device_manages(dashboard));
    }
    routes
}

fn device_reads(
    ticket: MethodRouter<AppState>,
    socket: MethodRouter<AppState>,
) -> [(&'static str, MethodRouter<AppState>); 7] {
    [
        ("/api/agents", get(agents_crud::list_agents)),
        ("/api/agents/{id}/turn", get(agents::agent_turn)),
        (
            "/api/agents/{id}/transcripts",
            get(agents::agent_transcripts),
        ),
        (
            "/api/agents/{id}/transcripts/live",
            get(agents::agent_live_transcripts),
        ),
        (
            "/api/agents/{id}/transcripts/{turn_id}",
            get(agents::agent_transcript_detail),
        ),
        ("/api/auth/ws-ticket", ticket),
        (mobile::SOCKET, socket),
    ]
}

fn device_talks() -> [(&'static str, MethodRouter<AppState>); 5] {
    [
        (
            "/api/agents/{id}/turn/deliver",
            post(agents_turn_deliver::deliver_turn_input),
        ),
        ("/api/agents/{id}/turn/stop", post(agents::stop_agent_turn)),
        (
            "/api/channels/{id}/clear",
            post(channel_clear_api::clear_channel),
        ),
        (
            "/api/channels/{id}/queued-inputs",
            get(queued_inputs_api::list_queued_inputs),
        ),
        (
            "/api/channels/{id}/queued-inputs/cancel",
            post(queued_inputs_api::cancel_queued_inputs),
        ),
    ]
}

fn device_manages(dashboard: DashboardState) -> [(&'static str, MethodRouter<AppState>); 7] {
    [
        (
            "/api/channels/{id}/settings",
            get(channel_clear_api::get_settings).post(channel_clear_api::channel_settings),
        ),
        (
            "/api/decision-inbox",
            get(decision_inbox::list).with_state(dashboard.clone()),
        ),
        (
            "/api/decision-inbox/{request_id}",
            get(decision_inbox::detail).with_state(dashboard.clone()),
        ),
        (
            "/api/decision-inbox/{request_id}/selection",
            post(decision_inbox::select).with_state(dashboard.clone()),
        ),
        (
            "/api/decision-inbox/{request_id}/opinions",
            post(decision_inbox::opine).with_state(dashboard),
        ),
        ("/api/automations", get(queued_inputs_api::list_automations)),
        (
            "/api/automations/control",
            post(queued_inputs_api::control_automations),
        ),
    ]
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
        .route("/project-timeline", get(projects::runs::timeline))
        .route("/project-runs", get(projects::runs::list))
        .route("/project-runs/{run}", get(projects::runs::get))
        .route("/project-runs/{run}/receipt", get(projects::runs::receipt))
        .route("/project-worktree-dir", get(projects::worktree_dir))
        .route("/project-runs/{run}/result", post(projects::runs::submit))
        .route(
            "/project-runs/session/resource",
            post(projects::runs::session_resource),
        )
        .route(
            "/project-runs/{run}/resource",
            post(projects::runs::resource),
        )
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
        .route("/decisions/{id}/result", post(decisions::result))
        .route_layer(from_fn(count_own_writes))
}

fn decision_inbox_routes(
    registry: Option<std::sync::Arc<crate::services::chat::status::HealthRegistry>>,
) -> Router<DashboardState> {
    Router::new()
        .route(
            "/decision-inbox",
            get(decision_inbox::list).layer(from_fn(seated)),
        )
        .route(
            "/decision-inbox/{request_id}",
            get(decision_inbox::detail).layer(from_fn(seated)),
        )
        .route(
            "/decision-inbox/{request_id}/images/{index}",
            get(decision_inbox::image)
                .layer(axum::Extension(registry))
                .layer(from_fn(seated)),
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
        .route("/user-session/home-start", post(user_session::start_card))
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

fn mobile_device_routes() -> Router<mobile::Mobile> {
    Router::new()
        .route("/mobile/v2/pairings", post(mobile::open_pairing))
        .route(
            "/mobile/v2/pairings/{pairing_id}/claim",
            post(mobile::claim_pairing),
        )
        .route(
            "/mobile/v2/device",
            get(mobile::own_device).delete(mobile::revoke_own_device),
        )
        .route("/mobile/v2/cards/sync", post(mobile::cards::sync))
        .route(
            "/mobile/v2/cards/{card_id}/press",
            post(mobile::cards::press),
        )
        .route(
            "/mobile/v2/cards/{card_id}/assets/{index}",
            get(mobile::cards::asset),
        )
}

fn mobile_relay_routes() -> Router<mobile::Mobile> {
    Router::new()
        .route(
            "/mobile/v2/bridge/keys/{key_thumbprint}",
            get(mobile::relay_key),
        )
        .route(
            "/mobile/v2/bridge/keys/{key_thumbprint}/revoke",
            post(mobile::relay_revoke),
        )
        .route(
            "/mobile/v2/bridge/revocations",
            get(mobile::relay_revocations),
        )
}

fn mobile_owner_routes() -> Router<DashboardState> {
    Router::new()
        .route("/mobile/v2/devices", get(mobile::list_devices))
        .route(
            "/mobile/v2/devices/{device_id}",
            delete(mobile::revoke_device),
        )
        .route_layer(from_fn(seated))
}

fn hosted_routes() -> ApiRouter {
    let routes = Router::new();
    #[cfg(unix)]
    let routes = routes
        .route(
            "/hosted/terminate",
            post(super::super::session_termination::terminate),
        )
        .route(
            "/sessions/adopt-external",
            post(super::super::session_termination::adopt)
                .get(super::super::session_termination::list),
        )
        .route(
            "/sessions/adopt-external/{thread_id}",
            delete(super::super::session_termination::unbind),
        );
    routes
}
