use super::*;

struct RoutineThread {
    rig: Rig,
    _hosts: Option<crate::config::session_hosts::ForcedSessionHosts>,
    _rest: crate::services::discord::shared_state::test_rest::Guard,
}

async fn routine_thread(id: u64, herdr_parent: bool, run: Option<&str>) -> RoutineThread {
    let make = crate::services::discord::make_shared_data_for_tests_with_storage;
    let rig = Rig::new_on(make, id, false, false).await;
    rig.shared.core.lock().await.sessions.remove(&rig.channel);
    let parent = id + 1_000;
    let hosts = herdr_parent.then(|| {
        crate::config::session_hosts::force_for_test(Some("test-node"), &[(parent, "test-node")])
    });
    unname(&rig, parent);
    let routine = ProviderKind::Claude.build_tmux_session_name(&format!("routine-probe-{id}"));
    rig.history(&routine);
    ended_markers(&routine);
    let canonical = ProviderKind::Claude.build_tmux_session_name(&format!("s1e-cc-t{id}"));
    let key = seed_legacy(&rig, &canonical).await;
    let pool = rig.shared.pg_pool.as_ref().unwrap();
    sqlx::query("UPDATE sessions SET status = 'idle' WHERE session_key = $1")
        .bind(&key)
        .execute(pool)
        .await
        .unwrap();
    if let Some(status) = run {
        sqlx::query("INSERT INTO routines (id, script_ref, name) VALUES ('r', 'r.js', 'r')")
            .execute(pool)
            .await
            .unwrap();
        let thread = id.to_string();
        sqlx::query("INSERT INTO routine_runs (id, routine_id, status, action, turn_id, result_json) VALUES ('run', 'r', $1, 'agent', $2, $3)")
            .bind(status)
            .bind(format!("discord:{id}:1"))
            .bind(serde_json::json!({
                "channel_id": thread, "discord_thread_id": thread,
                "parent_channel_id": parent.to_string(), "execution_mode": "process",
            }))
            .execute(pool)
            .await
            .unwrap();
    }
    let (_, rest) = thread_rest(id, parent).await;
    RoutineThread {
        rig,
        _hosts: hosts,
        _rest: rest,
    }
}

#[tokio::test(flavor = "current_thread")]
async fn restarted_routine_thread_with_only_history_and_idle_canonical_row_drains_pg() {
    let provider = ProviderKind::Claude;
    let mut results = Vec::new();
    for (id, herdr_parent, run) in [
        (71_340_500, true, Some("succeeded")),
        (71_340_501, false, None),
    ] {
        let thread = routine_thread(id, herdr_parent, run).await;
        let rig = &thread.rig;
        let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
        let boot = tick(rig).await;
        let (reason, taken) = settle_and_take(rig, herdr_parent).await;
        let notice = NoticeProbe::new(id);
        let now = tokio::time::Instant::now();
        let grace = std::time::Duration::from_secs(61);
        notice
            .tick(
                reading_now(&rig.shared, &provider, rig.channel).await,
                now - grace,
            )
            .await;
        notice
            .tick(reading_now(&rig.shared, &provider, rig.channel).await, now)
            .await;
        results.push((
            herdr_parent,
            (boot.activity, boot.reason),
            (reason, taken, notice.notice_count()),
        ));
    }
    let drained = (Activity::Idle, "no_session");
    let settled = ("no_session", true, 0);
    assert_eq!(
        results,
        [(true, drained, settled), (false, drained, settled)]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn restarted_routine_thread_stays_unresolved_while_its_run_is_running_pg() {
    let id = 71_340_510;
    let thread = routine_thread(id, true, Some("running")).await;
    let rig = &thread.rig;
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
    let running = tick(rig).await;
    sqlx::query(
        "UPDATE routine_runs SET status = 'succeeded', finished_at = NOW() WHERE id = 'run'",
    )
    .execute(rig.shared.pg_pool.as_ref().unwrap())
    .await
    .unwrap();
    let finished = tick(rig).await;
    assert_eq!(
        (
            (running.activity, running.reason),
            (finished.activity, finished.reason)
        ),
        (
            (Activity::Unknown, "session_identity_unresolved"),
            (Activity::Idle, "no_session")
        )
    );
}
