//! Intake publishes a turn's route only after its mailbox claim, so a policy close's late tail can
//! neither take a successor's resolved route nor run while that successor holds the channel.
use super::*;
use std::time::Duration;

#[path = "route_queue_tests.rs"]
mod queue;

/// Runs `test` in a child spawned under the env lock, so no other test's variables leak into it.
fn child(test: &str) -> bool {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    crate::services::discord::admin_host_guard::tests::api_child(test)
}

struct Ids {
    thread: ChannelId,
    parent: ChannelId,
    alt: ChannelId,
}

impl Ids {
    fn new(base: u64) -> Self {
        Self {
            thread: ChannelId::new(base),
            parent: ChannelId::new(base + 1),
            alt: ChannelId::new(base + 2),
        }
    }

    fn route(&self, shared: &SharedData) -> (Option<ChannelId>, Option<ChannelId>) {
        let dispatch = &shared.dispatch;
        (
            dispatch.thread_parents.get(&self.parent).map(|t| *t),
            dispatch.role_overrides.get(&self.thread).map(|r| *r),
        )
    }
}

/// The test's one shared data, so a re-ask needs nothing but its intent.
static SHARED: std::sync::Mutex<Option<Arc<SharedData>>> = std::sync::Mutex::new(None);

/// The real runtime C runs in: a mocked Discord and card API, both channels mapped, and the alt
/// channel's role on the counter-model provider.
async fn runtime(
    ids: &Ids,
    workspace: &std::path::Path,
) -> (Arc<SharedData>, impl Sized, Arc<serenity::http::Http>) {
    let (thread, alt) = (ids.thread, ids.alt);
    let dispatch_workspace = workspace.display().to_string();
    let api = crate::services::discord::admin_host_guard::tests::Recorder::start_with(Arc::new(
        move |_, path| {
            if path == "/api/internal/card-thread" {
                Some(serde_json::json!({
                    "active_thread_id": thread.to_string(),
                    "dispatch_type": "review",
                    "discord_channel_alt": alt.to_string(),
                    "dispatch_context":
                        serde_json::json!({"worktree_path": dispatch_workspace}).to_string()
                }))
            } else if path.ends_with(&format!("/channels/{thread}")) {
                let name = "route-claim";
                Some(serde_json::json!({"id": thread.to_string(), "type": 0, "name": name, "position": 0}))
            } else {
                None
            }
        },
    ))
    .await;
    crate::services::discord::internal_api::init(api.port, None);
    let mut shared = crate::services::discord::make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().api_port = api.port;
    for channel in [ids.thread, ids.parent] {
        crate::services::discord::host_defer_gate::tests::map_channel(&shared, channel, "").await;
        let mut core = shared.core.lock().await;
        let session = core.sessions.get_mut(&channel).unwrap();
        session.channel_name = None;
        session.current_path = Some(workspace.display().to_string());
        session.session_id = Some("route-claim-existing".into());
    }
    crate::services::discord::agentdesk_config::write_bindings_for_test(
        &crate::config::runtime_root().unwrap(),
        serde_json::json!([{"id": "route-claim-reviewer", "name": "Reviewer", "provider": "codex",
            "channels": {"codex": {"id": alt.to_string(), "prompt_file": "", "model": "gpt-6-luna"},
                         "claude": {"id": thread.to_string(), "model": "haiku", "reasoning_effort": "low"}}}]),
    );
    *SHARED.lock().unwrap() = Some(shared.clone());
    let http = api.http.clone();
    (shared, api, http)
}

/// C, a counter-model review dispatch from the parent into the thread, through the real intake.
async fn intake(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    ids: &Ids,
) -> Result<(), Error> {
    let message = MessageId::new(ids.thread.get() + 60);
    let request = super::super::IntakeRequest {
        intake_outbox_id: None,
        channel_id: ids.parent,
        user_msg_id: message,
        source_message_ids: vec![message],
        busy_followup_retry_user_msg_id: message,
        request_owner: UserId::new(7),
        request_owner_name: "owner".into(),
        user_text: "DISPATCH:route-claim-review - review".into(),
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        merge_consecutive: false,
        reply_context: None,
        has_reply_boundary: false,
        dm_hint: Some(false),
        turn_kind: TurnKind::Foreground,
        preserve_on_cancel: false,
    };
    let run = super::super::execute_intake_turn_core(http, shared, "", request, Vec::new());
    tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .unwrap()
        .map(|_| ())
}

fn opened() {
    let boot = serde_json::from_value(serde_json::json!({"server": {}, "agents": []})).unwrap();
    crate::services::tui_o::channel_policy::install(&boot).unwrap();
}
