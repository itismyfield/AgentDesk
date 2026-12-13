//! A turn that cannot claim keeps the route it resolved with its queued item, so the replay's
//! claim publishes that route; a claim's route replaces whatever the channel held.
use super::*;
use crate::services::turn_orchestrator::QueuedRoute;

fn deps<'a>(shared: &'a Arc<SharedData>, http: &'a Arc<serenity::http::Http>) -> IntakeDeps<'a> {
    IntakeDeps {
        http,
        cache: None,
        ctx_for_chained_dispatch: None,
        shared,
        token: "",
    }
}

/// Keeps queued admission local, with no cluster routing, as the queued intake tests do.
fn local_admission() -> crate::config::TestEnvVarGuard {
    let root = std::path::PathBuf::from(std::env::var_os("AGENTDESK_ROOT_DIR").unwrap());
    let config = crate::runtime_layout::config_file_path(&root);
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "server: {}\ndata: {dir: data}\n").unwrap();
    crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_CONFIG", &config)
}

fn hold_effect(
    channel: ChannelId,
) -> (
    tokio::sync::oneshot::Receiver<std::thread::ThreadId>,
    std::sync::mpsc::Sender<()>,
) {
    super::super::super::super::hold_input_effect_for_tests(channel.get())
}

/// Whether the held effect starts within the wait.
async fn starts(at: tokio::sync::oneshot::Receiver<std::thread::ThreadId>, wait: Duration) -> bool {
    matches!(tokio::time::timeout(wait, at).await, Ok(Ok(_)))
}

/// A follow-up the parent's thread guard queued while the thread ran; only a kick starts it.
async fn held_on_parent(shared: &Arc<SharedData>, ids: &Ids) {
    let message = MessageId::new(ids.thread.get() + 70);
    let held = build_race_requeued_intervention(
        UserId::new(7),
        message,
        "parent follow-up",
        false,
        None,
        false,
        false,
        Vec::new(),
    );
    let persistence =
        crate::services::discord::queue_persistence_context(shared, &shared.provider, ids.parent);
    (shared.mailbox(ids.parent))
        .replace_queue(vec![held], persistence)
        .await;
}

fn queued_routes(
    snapshot: &crate::services::turn_orchestrator::ChannelMailboxSnapshot,
) -> Vec<Option<QueuedRoute>> {
    snapshot
        .intervention_queue
        .iter()
        .map(Intervention::queued_route)
        .collect()
}

/// Promotes the thread's queued C through the real kickoff and checks that its claim publishes the
/// queued route, that it runs once on the role channel's provider, and that its end kicks the parent.
async fn replay_runs_once_and_kicks_the_parent(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    ids: &Ids,
) {
    held_on_parent(shared, ids).await;
    let (at, release) = hold_effect(ids.thread);
    let steps = async {
        assert!(starts(at, Duration::from_secs(15)).await, "C replays");
        assert_eq!(ids.route(shared), (Some(ids.thread), Some(ids.alt)));
        let codex = crate::services::discord::inflight::load_inflight_state(
            &ProviderKind::Codex,
            ids.thread.get(),
        );
        assert!(codex.is_some(), "C runs on the role channel's provider");
        let kicked = || {
            shared
                .restart
                .deferred_hook_channels
                .contains_key(&ids.parent)
        };
        assert!(!kicked(), "the parent stays held while C runs");
        release.send(()).unwrap();
        let wait = tokio::time::timeout(Duration::from_secs(15), async {
            while !kicked() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        assert!(
            wait.await.is_ok(),
            "C's end releases its parent edge and kicks the parent"
        );
    };
    let deps = deps(shared, http);
    let kick =
        crate::services::discord::kickoff_idle_queue_channel(&deps, &shared.provider, ids.thread);
    let (_, ()) = tokio::join!(kick, steps);
    let snapshot = crate::services::discord::mailbox_snapshot(shared, ids.thread).await;
    assert!(snapshot.intervention_queue.is_empty(), "C left the queue");
    let (again, _release) = hold_effect(ids.thread);
    let kick =
        crate::services::discord::kickoff_idle_queue_channel(&deps, &shared.provider, ids.thread);
    assert!(!kick.await.started);
    assert!(!starts(again, Duration::from_secs(1)).await, "C runs once");
    *super::super::super::provider_dispatch::INPUT_EFFECT_PROBE
        .lock()
        .unwrap() = None;
}

fn c_route(ids: &Ids) -> QueuedRoute {
    QueuedRoute {
        target: ids.thread,
        parent: Some(ids.parent),
        role: Some(ids.alt),
    }
}

/// C resolves the parent edge and role, then loses the thread's claim to another input: its queued
/// item keeps that route through a busy restore, and the replay's claim publishes it.
#[tokio::test]
async fn s2f_lost_claim_replays_its_resolved_route() {
    if !child(concat!(
        "services::discord::router::message_handler::intake_turn::adk_thread::route_claim_tests::",
        "queue::s2f_lost_claim_replays_its_resolved_route"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _config = local_admission();
    opened();
    let ids = Ids::new(6_342_121);
    let workspace = tempfile::tempdir().unwrap();
    let (shared, _api, http) = runtime(&ids, workspace.path()).await;
    {
        let _control =
            crate::services::discord::e2e_control::TestControlGuard::set(true, [ids.thread.get()]);
        intake(&shared, &http, &ids)
            .await
            .expect("E2E conflict handled locally");
        assert_eq!(ids.route(&shared), (None, None));
    }
    let (resolved, resume) = super::super::hold_route(ids.thread);
    let winner = Arc::new(CancelToken::new());
    let steps = async {
        resolved.await.unwrap();
        assert!(
            crate::services::discord::mailbox_try_start_turn_kinded(
                &shared,
                ids.thread,
                winner.clone(),
                UserId::new(8),
                MessageId::new(ids.thread.get() + 50),
                crate::services::turn_orchestrator::ActiveTurnKind::UserOrAgent
            )
            .await
        );
        resume.send(()).unwrap();
    };
    let (returned, ()) = tokio::join!(intake(&shared, &http, &ids), steps);
    returned.expect("C's intake returns");
    let snapshot = crate::services::discord::mailbox_snapshot(&shared, ids.thread).await;
    assert_eq!(queued_routes(&snapshot), [Some(c_route(&ids))]);
    assert_eq!(
        ids.route(&shared),
        (None, None),
        "nothing is published without a claim"
    );
    crate::services::discord::mailbox_finish_turn(&shared, &shared.provider, ids.thread).await;

    // The replay meets a busy transition after it dequeued: the restore hands back its route.
    let (resolved, resume) = super::super::hold_route(ids.thread);
    let deps = deps(&shared, &http);
    let kick =
        crate::services::discord::kickoff_idle_queue_channel(&deps, &shared.provider, ids.thread);
    let busy = async {
        resolved.await.unwrap();
        let held = shared
            .session_transition_locks
            .lock(ids.thread)
            .lock_owned()
            .await;
        resume.send(()).unwrap();
        held
    };
    let (outcome, held) = tokio::join!(kick, busy);
    assert!(!outcome.started);
    let snapshot = crate::services::discord::mailbox_snapshot(&shared, ids.thread).await;
    assert_eq!(queued_routes(&snapshot), [Some(c_route(&ids))]);
    assert!(
        shared
            .restart
            .deferred_hook_channels
            .contains_key(&ids.thread),
        "the restore ran"
    );
    assert_eq!(ids.route(&shared), (None, None));
    drop(held);

    replay_runs_once_and_kicks_the_parent(&shared, &http, &ids).await;
    shared.mailboxes.remove_fixture_for_test(ids.thread);
    shared.mailboxes.remove_fixture_for_test(ids.parent);
}

#[tokio::test]
async fn e2e_role_conflict_settles_only_its_front_and_restores_original_input() {
    use crate::services::discord::{
        self,
        queue_io::{input_admission::Admission, input_ingress},
    };

    if !child(concat!(
        "services::discord::router::message_handler::intake_turn::adk_thread::route_claim_tests::",
        "queue::e2e_role_conflict_settles_only_its_front_and_restores_original_input"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _config = local_admission();
    let _generation =
        discord::runtime_store::allocate_and_publish_process_generation_for_tests(true);
    opened();
    let mut ids = Ids::new(6_342_221);
    ids.parent = ids.alt;
    let channel = ids.parent;
    let workspace = tempfile::tempdir().unwrap();
    let (shared, _api, http) = runtime(&ids, workspace.path()).await;
    let _control = discord::e2e_control::TestControlGuard::set(true, [ids.thread.get()]);
    let _rest = discord::shared_state::test_rest::install(http);
    shared
        .http
        .cached_bot_token
        .set("route-fixture".into())
        .unwrap();
    let mailbox = shared.mailbox(channel);
    let persistence = discord::queue_persistence_context(&shared, &shared.provider, channel);
    mailbox
        .v2_ensure_channel(&persistence, channel)
        .await
        .unwrap();
    let first = channel.get() + 80;
    for (id, text, uploads) in [
        (
            first,
            "DISPATCH:route-claim-review - review",
            vec!["queued".into()],
        ),
        (first + 1, "/goal pause", Vec::new()),
    ] {
        let entry = build_race_requeued_intervention(
            UserId::new(7),
            MessageId::new(id),
            text,
            false,
            None,
            false,
            false,
            uploads,
        );
        let original = input_ingress::original(&shared.provider, channel, None, &entry).unwrap();
        assert!(matches!(
            original.admit(&mailbox).await,
            Admission::Accepted(_)
        ));
    }
    {
        let mut core = shared.core.lock().await;
        let session = core.sessions.get_mut(&channel).unwrap();
        session.pending_uploads = vec!["taken".into()];
        session.cleared = true;
    }
    for expected in [first, first + 1] {
        let front = mailbox
            .v2_request(|slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                let front = owner.front().ok_or("no front")?;
                assert!(owner.grant_front(&front)?);
                Ok(front)
            })
            .await
            .unwrap();
        assert_eq!(front.1.message_id, expected);
        if expected == first {
            assert_eq!(front.1.pending_uploads, ["queued"]);
        }
        let start =
            discord::router::message_handler::start_idle_for_test(shared.clone(), channel, front);
        let run = async {
            if expected == first {
                let (resolved, resume) = super::super::hold_route(ids.thread);
                let late = async {
                    resolved.await.unwrap();
                    let mut core = shared.core.lock().await;
                    let session = core.sessions.get_mut(&channel).unwrap();
                    assert!(session.pending_uploads.is_empty());
                    assert!(!session.cleared);
                    session.pending_uploads.push("late".into());
                    resume.send(()).unwrap();
                };
                tokio::join!(start, late).0
            } else {
                start.await
            }
        };
        tokio::time::timeout(Duration::from_secs(20), run)
            .await
            .unwrap()
            .unwrap();
        let core = shared.core.lock().await;
        assert_eq!(core.sessions[&channel].pending_uploads, ["taken", "late"]);
        assert!(core.sessions[&channel].cleared);
        assert!(core.sessions[&ids.thread].pending_uploads.is_empty());
        assert_eq!(ids.route(&shared), (None, None));
    }
    assert!(
        mailbox
            .v2_request(|slot| Ok(slot.as_ref().unwrap().front().is_none()))
            .await
            .unwrap()
    );
    shared.mailboxes.remove_fixture_for_test(ids.thread);
    shared.mailboxes.remove_fixture_for_test(channel);
}
