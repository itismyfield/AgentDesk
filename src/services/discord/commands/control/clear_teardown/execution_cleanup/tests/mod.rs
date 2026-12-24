use super::*;
use crate::services::cluster::intake_router_hook::owner_record::cleanup::tests::Fixture;
use crate::services::session_host;
use crate::services::tui_o::cutover;
use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, PreparedIncarnation};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(crate) fn native(channel: u64) -> serde_json::Value {
    native_for(channel, "claude")
}
fn native_for(channel: u64, provider: &str) -> serde_json::Value {
    let owner = format!("cleanup-fixture-{channel}");
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let root = session_host::current_tmux_owner_marker();
    PreparedIncarnation::create(BindingContext {
        schema: 1,
        provider: provider.into(),
        created_at: chrono::Utc::now(),
        execution_nonce: nonce.clone(),
        tmux_session: owner.clone(),
        channel_id: Some(channel),
        owner_runtime_root: root.clone(),
        host: Some("mac-a".into()),
        expected_native_session_id: None,
        launch_mode: "fresh".into(),
        provider_root: None,
        first_prompt_digest: None,
        source_policy: None,
        resume_start: None,
    })
    .unwrap();
    let marker = session_host::session_temp_path(&owner, "spawn_nonce");
    std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(marker, &nonce).unwrap();
    json!({"host":"process","endpoint":"mac-a","owner":owner,"root":root,"execution_nonce":nonce})
}
#[tokio::test]
async fn owner_cleanup_exact_native_rejects_successor_and_preserves_transition_pin_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_cleanup_exact_native_rejects_successor_and_preserves_transition_pin_pg"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 73369301;
    let binding = native(channel);
    let fx = Fixture::with_native(channel, Some(binding.clone())).await;
    let shared = discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()));
    let row = cleanup::claim(&fx.pool, &fx.row().await)
        .await
        .unwrap()
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let (entered, inside) = tokio::sync::oneshot::channel();
    let (release, released) = tokio::sync::oneshot::channel();
    let task_shared = shared.clone();
    let task_calls = calls.clone();
    let task_row = row.clone();
    let task = tokio::spawn(async move {
        run_with(&task_shared, &task_row, move |_, pin| async move {
            let _pin = pin;
            task_calls.fetch_add(1, Ordering::SeqCst);
            entered.send(()).unwrap();
            released.await.unwrap();
            Response::Ended
        })
        .await
    });
    inside.await.unwrap();
    assert!(
        shared
            .session_transition_locks
            .acquire(ChannelId::new(channel))
            .await
            .is_err(),
        "actual task retains the native pin while its caller is elsewhere"
    );
    drop(task);
    assert!(
        shared
            .session_transition_locks
            .acquire(ChannelId::new(channel))
            .await
            .is_err(),
        "dropping the request handle must not release the end task pin"
    );
    release.send(()).unwrap();
    let next = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        shared
            .session_transition_locks
            .lock(ChannelId::new(channel))
            .lock_owned(),
    )
    .await
    .unwrap();
    drop(next);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    fx.wake().await;
    sqlx::query("UPDATE intake_session_owners SET routing_cleanup_state='retry' WHERE id=$1")
        .bind(row.id)
        .execute(&fx.pool)
        .await
        .unwrap();
    let row = cleanup::claim(&fx.pool, &fx.row().await)
        .await
        .unwrap()
        .unwrap();
    let marker = session_host::session_temp_path(binding["owner"].as_str().unwrap(), "spawn_nonce");
    std::fs::write(marker, "ffffffffffffffffffffffffffffffff").unwrap();
    let count = calls.clone();
    let result = run_with(&shared, &row, move |_, _| async move {
        count.fetch_add(1, Ordering::SeqCst);
        Response::Ended
    })
    .await;
    assert_eq!(result, Response::IdentityChanged);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "old cleanup must never end a new incarnation"
    );
    fx.pool.close().await;
}

#[tokio::test]
async fn owner_cleanup_transient_end_restarts_same_operation_without_new_input_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_cleanup_transient_end_restarts_same_operation_without_new_input_pg"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 73369302;
    let fx = Fixture::with_native(channel, Some(native(channel))).await;
    let mut operation = None;
    let calls = AtomicUsize::new(0);
    for response in [Response::Retry, Response::Ended] {
        fx.wake().await;
        let row = cleanup::claim(&fx.pool, &fx.row().await)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            *operation.get_or_insert(row.routing_cleanup.operation),
            row.routing_cleanup.operation
        );
        let shared = discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()));
        let result = run_with(&shared, &row, |_, pin| async {
            let _pin = pin;
            calls.fetch_add(1, Ordering::SeqCst);
            response
        })
        .await;
        assert_eq!(result, response);
        assert!(cleanup::respond(&fx.pool, &row, result).await.unwrap());
        assert_eq!(
            cleanup::advance(&fx.pool, row.id).await.unwrap(),
            response == Response::Ended
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(fx.row().await.routing_cleanup_state, "ended");
    fx.pool.close().await;
}

#[tokio::test]
async fn owner_cleanup_codex_and_herdr_refusals_do_not_gain_end_authority_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_cleanup_codex_and_herdr_refusals_do_not_gain_end_authority_pg"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 73369303;
    let binding = native_for(channel, "codex");
    let fx = Fixture::with_native_provider(channel, "codex", Some(binding.clone())).await;
    let mut shared = discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()));
    Arc::get_mut(&mut shared).unwrap().provider = crate::services::provider::ProviderKind::Codex;
    let row = cleanup::claim(&fx.pool, &fx.row().await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        run_with(&shared, &row, |_, pin| async move {
            drop(pin);
            Response::Ended
        })
        .await,
        Response::Ended
    );
    fx.pool.close().await;
    drop(shared);
    drop(fx);
    let channel = 73369304;
    let binding = json!({"host":"herdr","endpoint":"local","owner":"cleanup-hosted-fixture","root":"fixture","execution_nonce":"0123456789abcdef0123456789abcdef"});
    let fx = Fixture::with_native(channel, Some(binding)).await;
    let shared = discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()));
    let row = cleanup::claim(&fx.pool, &fx.row().await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        run_with(&shared, &row, |_, _| async {
            panic!("Herdr must use its existing gated terminate service")
        })
        .await,
        Response::NeedsOperator
    );
    assert!(
        cleanup::respond(&fx.pool, &row, Response::NeedsOperator)
            .await
            .unwrap()
    );
    assert_eq!(fx.row().await.routing_cleanup_state, "needs_operator");
}

#[cfg(unix)]
#[tokio::test]
async fn owner_cleanup_actual_normal_end_retries_and_retires_only_exact_launch_files_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_cleanup_actual_normal_end_retries_and_retires_only_exact_launch_files_pg"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    for (channel, absent) in [(73369305, true), (73369306, false)] {
        let binding = native(channel);
        let owner = binding["owner"].as_str().unwrap();
        let fx = Fixture::with_native(channel, Some(binding.clone())).await;
        let shared = discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()));
        let alive = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        if !absent {
            crate::services::session_backend::insert_process_session(
                owner,
                crate::services::session_backend::SessionHandle::TestProcess {
                    pid: 7_336_906,
                    alive: alive.clone(),
                },
            );
        }
        let row = cleanup::claim(&fx.pool, &fx.row().await)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run(&shared, &row).await, Response::Ended);
        assert_eq!(alive.load(std::sync::atomic::Ordering::SeqCst), absent);
        assert!(
            cleanup::respond(&fx.pool, &row, Response::Ended)
                .await
                .unwrap()
        );
        assert_eq!(
            binding_context::observe_spawn_nonce_marker(owner),
            if absent {
                SpawnNonceMarker::Absent
            } else {
                SpawnNonceMarker::Known(binding["execution_nonce"].as_str().unwrap().to_owned())
            },
            "only source with no process handle is discarded on this pass"
        );
        fx.pool.close().await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn owner_cleanup_normal_end_rechecks_source_at_physical_boundary_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_cleanup_normal_end_rechecks_source_at_physical_boundary_pg"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 73369307;
    let binding = native(channel);
    let owner = binding["owner"].as_str().unwrap();
    let fx = Fixture::with_native(channel, Some(binding.clone())).await;
    let shared = discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()));
    let row = cleanup::claim(&fx.pool, &fx.row().await)
        .await
        .unwrap()
        .unwrap();
    let marker = session_host::session_temp_path(owner, "spawn_nonce");
    let successor = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    std::fs::write(&marker, successor).unwrap();
    let pin = shared
        .session_transition_locks
        .lock(ChannelId::new(channel))
        .lock_owned()
        .await;
    assert_eq!(
        normal_end(&shared, &row, owner, pin).await,
        Response::IdentityChanged
    );
    assert_eq!(std::fs::read_to_string(marker).unwrap(), successor);
    fx.pool.close().await;
}

#[cfg(unix)]
mod herdr_postlude;
