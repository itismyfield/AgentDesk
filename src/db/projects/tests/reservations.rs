use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn planners_and_branches_that_race_start_each_stage_once_pg() {
    let lab = Lab::new().await;
    lab.project("film", "video").await;
    for round in 0..25 {
        let uid = lab
            .add("film", &format!("ep-{round}"), &[])
            .await
            .unwrap()
            .uid;
        let (one, two) = tokio::join!(lab.plan(uid), lab.plan(uid));
        assert_eq!(one.0.reserved.len() + two.0.reserved.len(), 1);
        lab.finish(uid, "story", "", made(scenes())).await;
        lab.finish(uid, "clip", "s01", made(json!({"clip": 1})))
            .await;
        lab.finish(uid, "voice", "s01", made(json!({"voice": 1})))
            .await;
        let clip = lab.start(uid, "clip", "s02").await;
        let voice = lab.start(uid, "voice", "s02").await;
        assert!(lab.open(uid, "join", "").await.is_empty());
        tokio::join!(
            async {
                lab.report(&clip, made(json!({"clip": 2}))).await;
                lab.plan(uid).await
            },
            async {
                lab.report(&voice, made(json!({"voice": 2}))).await;
                lab.plan(uid).await
            }
        );
        let joins = lab.runs(uid).await;
        let joins = joins.iter().filter(|run| run.stage_id == "join");
        assert_eq!(joins.count(), 1);
    }
    lab.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_nodes_never_share_the_last_seat_of_a_resource_pg() {
    let lab = Lab::new().await;
    lab.project("film", "checked").await;
    let mut waiting = Vec::new();
    for id in ["a", "b"] {
        let uid = lab.add("film", id, &[]).await.unwrap().uid;
        lab.finish(uid, "make", "", made(json!({"doc": id}))).await;
        let pass = json!({"status": "ok", "measures": {"score": 9}});
        lab.finish(uid, "check", "", pass).await;
        lab.plan(uid).await;
        waiting.push(lab.open(uid, "ship", "").await[0].id);
    }
    for _ in 0..100 {
        let (one, two) = tokio::join!(lab.take(waiting[0]), lab.take(waiting[1]));
        let mut held = [one.unwrap(), two.unwrap()].concat();
        assert_eq!(held.len(), 1);
        assert!(held[0].resource_held);
        let later = json!({"status": "pending", "started": false, "check_after_s": 0});
        lab.report(&held.remove(0), later).await;
    }
    let held = lab.take(waiting[0]).await.unwrap().remove(0);
    assert!(lab.take(waiting[1]).await.unwrap().is_empty());
    lab.report(&held, made(json!({"done": 1}))).await;
    assert_eq!(lab.take(waiting[1]).await.unwrap().len(), 1);
    lab.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn released_pause_does_not_admit_two_items_into_one_project_seat_pg() {
    let lab = Lab::new().await;
    lab.project("code", "checked").await;
    sqlx::query("UPDATE projects SET max_active_items=1 WHERE id='code'")
        .execute(&lab.pool)
        .await
        .unwrap();
    let a = lab.add("code", "a", &[]).await.unwrap();
    let b = lab.add("code", "b", &[]).await.unwrap();
    let a = lab.plan(a.uid).await.1.remove(0).id;
    let b = lab.plan(b.uid).await.1.remove(0).id;
    let (first, second) = tokio::join!(lab.take(a), lab.take(b));
    let mut accepted = [first.unwrap(), second.unwrap()].concat();
    assert_eq!(accepted.len(), 1);
    let held = accepted.remove(0);
    let next = if held.id == a { b } else { a };
    assert!(lab.take(next).await.unwrap().is_empty());
    assert!(lab.report(&held, made(json!({"doc":1}))).await.0);
    assert_eq!(lab.take(next).await.unwrap().len(), 1);
    lab.close().await;
}

#[tokio::test]
async fn a_pinned_lane_cancellation_does_not_wait_for_a_free_resource_pg() {
    let mut lab = Lab::new().await;
    lab.workspaces
        .get_mut("lab")
        .unwrap()
        .tools
        .get_mut("lane")
        .unwrap()
        .resource = Some("land".to_owned());
    lab.project("cancel", "reviewed").await;
    lab.project("busy", "reviewed").await;
    let first = lab.add("cancel", "a", &[]).await.unwrap().uid;
    let second = lab.add("busy", "b", &[]).await.unwrap().uid;
    lab.finish(first, "make", "", made(json!({"doc": "a"})))
        .await;
    let waiting = lab.start(first, "review", "").await;
    assert!(waiting.resource_held);
    lab.report(
        &waiting,
        json!({"status": "pending", "started": false,
        "check_after_s": 0, "handle": {"session": "original"}}),
    )
    .await;
    lab.finish(second, "make", "", made(json!({"doc": "b"})))
        .await;
    let held = lab.start(second, "review", "").await;
    assert!(held.resource_held);
    assert!(lab.take(waiting.id).await.unwrap().is_empty());
    let unknown = |open: &mut Open| {
        let run = open
            .case
            .runs
            .iter_mut()
            .find(|run| run.id == waiting.id)
            .unwrap();
        run.state = State::Unknown;
        run.evidence["cancel"] = json!(true);
        Ok(())
    };
    change(&lab.pool, &lab.workspaces, first, false, ME, unknown)
        .await
        .unwrap();
    let (_, cancel) = stop(
        &lab.pool,
        &lab.workspaces,
        "cancel",
        StopMode::Immediate,
        ME,
        "시험",
    )
    .await
    .unwrap();
    assert_eq!(cancel, [waiting.id]);
    assert!(
        consume(
            &lab.pool,
            &lab.workspaces,
            &lab.seats,
            waiting.id,
            "other-node"
        )
        .await
        .is_err()
    );
    let polled = lab.take(waiting.id).await.unwrap().remove(0);
    assert_eq!(polled.id, waiting.id);
    assert_eq!(polled.node_id, waiting.node_id);
    assert_eq!(polled.evidence["token"], waiting.evidence["token"]);
    assert_eq!(polled.state, State::Unknown);
    assert!(!polled.resource_held && polled.check_after.is_none());
    assert!(get(&lab.pool, held.id).await.unwrap().resource_held);
    lab.report(&polled, json!({"status": "pending", "check_after_s": 0}))
        .await;
    assert!(get(&lab.pool, waiting.id).await.unwrap().open());
    let next = lab.take(waiting.id).await.unwrap().remove(0);
    assert_eq!(next.id, waiting.id);
    assert!(!next.resource_held);
    assert!(get(&lab.pool, held.id).await.unwrap().resource_held);
    lab.close().await;
}

#[tokio::test]
async fn a_named_resource_is_taken_only_while_it_has_a_limit_pg() {
    let mut lab = Lab::new().await;
    lab.project("code", "batched").await;
    let uid = lab.add("code", "a", &[]).await.unwrap().uid;
    let land = lab.plan(uid).await.1[0].id;
    let seats = std::mem::take(&mut lab.seats);
    assert!(lab.take(land).await.unwrap().is_empty());
    lab.seats = seats;
    assert!(lab.take(land).await.unwrap()[0].resource_held);
    lab.close().await;
}

#[tokio::test]
async fn a_batch_holds_one_seat_until_its_last_run_ends_pg() {
    let lab = Lab::new().await;
    lab.project("code", "batched").await;
    sqlx::query("UPDATE projects SET max_active_items=4 WHERE id='code'")
        .execute(&lab.pool)
        .await
        .unwrap();
    lab.project("rush", "hurried").await;
    let hurried = lab.add("rush", "z", &[]).await.unwrap().uid;
    lab.plan(hurried).await;
    let mut runs = Vec::new();
    for id in ["a", "b", "c", "d", "e"] {
        let uid = lab.add("code", id, &[]).await.unwrap().uid;
        runs.extend(lab.plan(uid).await.1);
    }
    let batch = lab.take(runs[0].id).await.unwrap();
    assert_eq!(batch.len(), 4);
    assert!(batch.iter().all(|run| run.item_uid != hurried));
    assert!(batch.iter().all(|run| run.batch_id == batch[0].batch_id));
    let left = runs
        .iter()
        .find(|run| batch.iter().all(|by| by.id != run.id));
    let left = left.unwrap().id;
    for run in &batch {
        assert!(lab.take(left).await.unwrap().is_empty());
        lab.report(run, made(json!({"pr": 1}))).await;
    }
    assert_eq!(lab.take(left).await.unwrap().len(), 1);
    lab.close().await;
}

#[tokio::test]
async fn a_begun_action_is_followed_while_stopping_without_new_work_in_its_batch_pg() {
    let lab = Lab::new().await;
    let mut runs = Vec::new();
    for id in ["old", "new"] {
        lab.project(id, "batched").await;
        let uid = lab.add(id, id, &[]).await.unwrap().uid;
        runs.extend(lab.plan(uid).await.1);
        if id == "old" {
            let begun = lab.take(runs[0].id).await.unwrap().remove(0);
            let mut report = json!({"status": "pending", "check_after_s": 0, "handle": {"pr": 1}});
            lab.report(&begun, report.clone()).await;
            let begun = lab.take(begun.id).await.unwrap().remove(0);
            report["started"] = json!(false);
            lab.report(&begun, report).await;
            let mode = StopMode::Finish;
            stop(&lab.pool, &lab.workspaces, id, mode, ME, "시험")
                .await
                .unwrap();
        }
    }
    let followed = lab.take(runs[0].id).await.unwrap();
    let followed: Vec<_> = followed.iter().map(|run| run.id).collect();
    assert_eq!(followed, [runs[0].id]);
    assert_eq!(
        get(&lab.pool, runs[1].id).await.unwrap().state,
        State::Reserved
    );
    lab.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stage_has_one_owner_even_while_it_is_switched_pg() {
    let lab = Lab::new().await;
    lab.project("code", "batched").await;
    let (pool, workspaces) = (&lab.pool, &lab.workspaces);
    let grab = |uid| claim(pool, workspaces, uid, ("land", ""), ME);
    let switch = |owner| own(pool, workspaces, "code", ("land", owner), ME, "시험");
    for round in 0..10 {
        let uid = lab
            .add("code", &format!("n{round}"), &[])
            .await
            .unwrap()
            .uid;
        let refused = grab(uid).await.unwrap_err();
        assert_eq!(reason(&refused), "stage_owned_by_server");
        let (switched, planned, claimed) =
            tokio::join!(switch(Owner::Coord), lab.plan(uid), grab(uid));
        switched.unwrap();
        drop((planned, claimed));
        let open = lab.open(uid, "land", "").await;
        assert!(open.iter().all(|run| run.owner == Owner::Coord));
        let run = grab(uid).await.unwrap();
        assert_eq!(grab(uid).await.unwrap().id, run.id);
        assert_eq!(lab.open(uid, "land", "").await.len(), 1);
        assert!(lab.plan(uid).await.0.reserved.is_empty());
        switch(Owner::Server).await.unwrap();
        assert_eq!(
            get(pool, run.id).await.unwrap().outcome,
            Some(Outcome::NotStarted)
        );
    }
    lab.close().await;
}

#[tokio::test]
async fn a_stop_starts_nothing_and_waits_for_what_runs_pg() {
    let lab = Lab::new().await;
    lab.project("film", "video").await;
    let (pool, workspaces) = (&lab.pool, &lab.workspaces);
    let uid = lab.add("film", "ep", &[]).await.unwrap().uid;
    lab.finish(uid, "story", "", made(scenes())).await;
    let running = lab.start(uid, "clip", "s01").await;
    let reserved = lab.open(uid, "voice", "s01").await.remove(0);
    let halt = |mode| stop(pool, workspaces, "film", mode, ME, "시험");
    let (project, cancel) = halt(StopMode::Finish).await.unwrap();
    assert_eq!((project.control, cancel.len()), (Control::Stopping, 0));
    assert_eq!(halt(StopMode::Finish).await.map(|_| ()).is_err(), true);
    assert_eq!(halt(StopMode::Immediate).await.unwrap().1, [running.id]);
    assert_eq!(
        get(pool, reserved.id).await.unwrap().outcome,
        Some(Outcome::NotStarted)
    );
    let refused = lab.take(reserved.id).await.unwrap_err();
    assert_eq!(reason(&refused), "run_not_ready");
    let refused = lab.add("film", "late", &[]).await.unwrap_err();
    assert_eq!(reason(&refused), "project_stopping");
    assert!(lab.plan(uid).await.0.reserved.is_empty());
    lab.report(&running, made(json!({"clip": 1}))).await;
    let project = find(&mut pool.acquire().await.unwrap(), "film")
        .await
        .unwrap();
    assert_eq!(project.control, Control::Stopped);
    resume(pool, "film", ME, "시험").await.unwrap();
    assert_eq!(lab.plan(uid).await.0.reserved.len(), 3);
    lab.close().await;
}

#[tokio::test]
async fn only_the_holder_of_a_run_settles_it_once_pg() {
    let lab = Lab::new().await;
    lab.project("film", "video").await;
    let uid = lab.add("film", "ep", &[]).await.unwrap().uid;
    let run = lab.start(uid, "story", "").await;
    let send = |token| {
        let report = made(scenes());
        let (pool, workspaces) = (&lab.pool, &lab.workspaces);
        async move { submit(pool, workspaces, run.id, token, &report, ME).await }
    };
    for token in [None, Some("other")] {
        assert_eq!(reason(&send(token).await.unwrap_err()), "token_mismatch");
    }
    let token = run.evidence["token"].as_str();
    assert!(send(token).await.unwrap().0);
    assert!(!send(token).await.unwrap().0);
    let shown = get(&lab.pool, run.id).await.unwrap();
    assert_eq!(
        (shown.state, shown.evidence.get("token")),
        (State::Settled, None)
    );
    lab.close().await;
}

#[tokio::test]
async fn run_risk_tier_survives_settlement_pg() {
    let lab = Lab::new().await;
    lab.project("film", "video").await;
    for tier in [Some("risk-low"), Some("risk-mid"), None] {
        let item = tier.unwrap_or("legacy");
        let uid = lab.add("film", item, &[]).await.unwrap().uid;
        let run = lab.start(uid, "story", "").await;
        let mut report = made(scenes());
        if let Some(tier) = tier {
            report["risk_tier"] = json!(tier);
        } else {
            let (pool, spaces) = (&lab.pool, &lab.workspaces);
            let token = run.evidence["token"].as_str();
            let mut invalid = report.clone();
            for bad in [
                json!("medium"),
                json!(1),
                json!(null),
                json!({"risk-low": null}),
            ] {
                invalid["risk_tier"] = bad;
                let refused = submit(pool, spaces, run.id, token, &invalid, ME)
                    .await
                    .unwrap_err();
                assert_eq!(reason(&refused), "malformed");
            }
        }
        assert!(lab.report(&run, report.clone()).await.0);
        let stored = get(&lab.pool, run.id).await.unwrap();
        assert_eq!(stored.outcome, Some(Outcome::Passed));
        assert_eq!(stored.verdict.unwrap().report, report);
    }
    lab.close().await;
}

#[tokio::test]
async fn a_server_batch_leaves_out_what_the_coordinator_holds_pg() {
    let lab = Lab::new().await;
    lab.project("code", "batched").await;
    lab.project("help", "batched").await;
    let (pool, workspaces) = (&lab.pool, &lab.workspaces);
    own(pool, workspaces, "help", ("land", Owner::Coord), ME, "시험")
        .await
        .unwrap();
    let theirs = lab.add("help", "b", &[]).await.unwrap().uid;
    let theirs = claim(pool, workspaces, theirs, ("land", ""), ME).await;
    let theirs = theirs.unwrap().id;
    let ours = lab.add("code", "a", &[]).await.unwrap().uid;
    let ours = lab.plan(ours).await.1.remove(0).id;
    let batch = lab.take(ours).await.unwrap();
    assert_eq!(batch.iter().map(|run| run.id).collect::<Vec<_>>(), [ours]);
    let refused = lab.take(theirs).await.unwrap_err();
    assert_eq!(reason(&refused), "stage_owned_by_coord");
    lab.close().await;
}

#[tokio::test]
async fn a_wait_reported_after_a_stop_closes_instead_of_holding_the_stop_pg() {
    let lab = Lab::new().await;
    lab.project("film", "video").await;
    let (pool, workspaces) = (&lab.pool, &lab.workspaces);
    for (index, mode) in [StopMode::Finish, StopMode::Immediate]
        .into_iter()
        .enumerate()
    {
        let uid = lab
            .add("film", &format!("ep{index}"), &[])
            .await
            .unwrap()
            .uid;
        let running = lab.start(uid, "story", "").await;
        stop(pool, workspaces, "film", mode, ME, "시험")
            .await
            .unwrap();
        let later = json!({"status": "pending", "started": false, "check_after_s": 0});
        lab.report(&running, later).await;
        let closed = get(pool, running.id).await.unwrap().outcome;
        assert_eq!(closed, Some(Outcome::Cancelled));
        resume(pool, "film", ME, "시험").await.unwrap();
    }
    lab.close().await;
}

#[tokio::test]
async fn a_tool_whose_folder_moved_is_not_started_from_an_old_reservation_pg() {
    let mut lab = Lab::new().await;
    lab.project("film", "video").await;
    let uid = lab.add("film", "ep", &[]).await.unwrap().uid;
    let reserved = lab.plan(uid).await.1.remove(0);
    let lab_tools = lab.workspaces.get_mut("lab").unwrap();
    lab_tools.tools_dir = "~/tools/elsewhere".to_owned();
    let refused = lab.take(reserved.id).await.unwrap_err();
    assert_eq!(reason(&refused), "tool_changed");
    lab.close().await;
}

#[tokio::test]
async fn a_reservation_survives_an_added_parameter_choice_pg() {
    let mut lab = Lab::new().await;
    lab.project("docs", "hurried").await;
    let uid = lab.add("docs", "guide", &[]).await.unwrap().uid;
    let reserved = lab.plan(uid).await.1.remove(0);
    let tool = lab
        .workspaces
        .get_mut("lab")
        .unwrap()
        .tools
        .get_mut("batch")
        .unwrap();
    let mut updated = json!(&tool);
    updated["params"]["urgent"] = json!([true, false]);
    *tool = serde_json::from_value(updated).unwrap();
    let taken = lab.take(reserved.id).await.unwrap();
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].id, reserved.id);
    lab.close().await;
}

#[tokio::test]
async fn a_run_taken_just_before_its_withdrawal_goes_on_pg() {
    let lab = Lab::new().await;
    lab.project("film", "video").await;
    let uid = lab.add("film", "ep", &[]).await.unwrap().uid;
    let reserved = lab.plan(uid).await.1.remove(0).id;
    lab.take(reserved).await.unwrap();
    let withdraw = |open: &mut Open| {
        let ended = open.case.end(reserved, Outcome::NotStarted, "등록 변경");
        Ok(ended?)
    };
    let changed = change(&lab.pool, &lab.workspaces, uid, false, ME, withdraw).await;
    assert!(!changed.unwrap().0);
    assert!(lab.plan(uid).await.1.is_empty());
    let run = get(&lab.pool, reserved).await.unwrap();
    assert_eq!((run.state, run.outcome), (State::Consumed, None));
    lab.close().await;
}
