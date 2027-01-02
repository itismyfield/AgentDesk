use super::*;

async fn same_file_items<const N: usize>(lab: &mut Lab, inputs: [Value; N]) -> [Uuid; N] {
    lab.pipelines["code"] = json!({"pipeline":"code","release_after":"merge","stages":[
        {"id":"make","name":"구현","run":{"tool":"write"},"outputs":{"doc":"data"}},
        {"id":"merge","name":"병합","needs":["make"],"run":{"tool":"merge"},"outputs":{"main":"data"}},
        {"id":"ship","name":"배포","needs":["merge"],"run":{"tool":"join"},"outputs":{"done":"data"},"on_fail":"make"}
    ]});
    lab.project("code", "code").await;
    let mut uids = [Uuid::nil(); N];
    for (number, input) in inputs.into_iter().enumerate() {
        let item = json!({"id":format!("issue-{number}"), "title":"구현", "priority":"1",
            "repo":"org/repo", "issue_number":number + 1, "input":input,
            "acceptance":[{"id":"done","text":"된다"}]});
        let item = serde_json::from_value(item).unwrap();
        let item = items::create(&lab.pool, "code", item, ME).await.unwrap();
        uids[number] = item.uid;
    }
    uids
}

#[tokio::test]
async fn a_merged_item_deploys_while_another_edits_the_same_file_pg() {
    let mut lab = Lab::new().await;
    let files = json!({"target_files":["src/a.rs"]});
    let [a, b] = same_file_items(&mut lab, [files.clone(), files]).await;
    lab.finish(a, "make", "", made(json!({"doc":1}))).await;
    lab.finish(a, "merge", "", made(json!({"main":1}))).await;
    lab.start(b, "make", "").await;
    let (plan, runs) = lab.plan(a).await;
    let stages: Vec<_> = runs.iter().map(|run| &*run.stage_id).collect();
    assert_eq!(stages, ["ship"], "{:?}", plan.waiting);
    lab.close().await;
}

#[tokio::test]
async fn deployment_frees_files_until_implementation_restarts_pg() {
    let mut lab = Lab::new().await;
    let files = json!({"target_files":["src/a.rs"]});
    let inputs = [json!({}), files.clone(), files.clone(), files, json!({})];
    let [unlisted, a, b, c, later] = same_file_items(&mut lab, inputs).await;
    lab.start(unlisted, "make", "").await;
    let run = lab.start(a, "make", "").await;
    lab.start(later, "make", "").await;
    assert!(lab.plan(b).await.1.is_empty());
    assert!(lab.report(&run, made(json!({"doc":1}))).await.0);
    lab.finish(a, "merge", "", made(json!({"main":1}))).await;
    let ship = lab.start(a, "ship", "").await;
    assert_eq!(lab.plan(b).await.1.len(), 1);
    lab.finish(b, "make", "", made(json!({"doc":2}))).await;
    let failed =
        json!({"status":"failed","failures":[{"class":"default","reasons":["배포 실패"]}]});
    assert!(lab.report(&ship, failed).await.0);
    lab.start(a, "make", "").await;
    assert!(lab.plan(c).await.1.is_empty());
    lab.close().await;
}

#[tokio::test]
async fn unstarted_review_retry_keeps_the_seat_wait_pg() {
    review_retry(false).await;
}

#[tokio::test]
async fn unstarted_review_retry_keeps_running_ci_pg() {
    review_retry(true).await;
}

async fn review_retry(with_ci: bool) {
    let mut lab = Lab::new().await;
    if with_ci {
        let mut ci = lab.pipelines["checked"]["stages"][1].clone();
        ci["id"] = json!("ci");
        lab.pipelines["reviewed"]["stages"]
            .as_array_mut()
            .unwrap()
            .insert(2, ci);
    }
    lab.project("code", "reviewed").await;
    let uid = lab.add("code", "fix", &[]).await.unwrap().uid;
    lab.finish(uid, "make", "", made(json!({"doc":1}))).await;
    let full = json!({"status":"pending","started":false,"check_after_s":600});
    let unstarted = async |run: &Run| {
        let release = |open: &mut Open| {
            open.case.release(|_| false);
            Ok(())
        };
        change(&lab.pool, &lab.workspaces, uid, false, ME, release)
            .await
            .unwrap();
        lab.report(run, full.clone()).await;
    };
    let first = lab.start(uid, "review", "").await;
    unstarted(&first).await;
    if with_ci {
        let ci = lab.start(uid, "ci", "").await;
        lab.report(&ci, json!({"status":"pending","check_after_s":600}))
            .await;
    }
    assert!(
        lab.plan(uid)
            .await
            .0
            .waiting
            .iter()
            .any(|w| w.reason == crate::domain::pipeline::WaitReason::AgentRunsFull)
    );
    sqlx::query("UPDATE project_items SET stage_entered_at = now() - interval '40 minutes'")
        .execute(&lab.pool)
        .await
        .unwrap();
    let snapshot = async || {
        let mut conn = lab.pool.acquire().await.unwrap();
        let cards = board::items(&mut conn, "code", board::ItemFilter::default(), None, 1)
            .await
            .unwrap();
        let card = json!(cards[0].1);
        let (stage, since): (String, chrono::DateTime<chrono::Utc>) = sqlx::query_as(
            "SELECT board_stage, stage_entered_at FROM project_items WHERE uid = $1",
        )
        .bind(uid)
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        assert_eq!(card["board_stage"], stage);
        assert_eq!(card["stage_entered_at"], json!(since));
        (stage, since, card["phases"].clone())
    };
    let before = snapshot().await;
    let (stage, kind) = if with_ci {
        ("ci", "checking")
    } else {
        ("review", "seat")
    };
    assert_eq!(before.0, stage);
    assert_eq!(before.2.as_array().unwrap().len(), 1);
    assert_eq!(before.2[0]["kind"], kind);
    let retry = async || {
        sqlx::query("UPDATE stage_runs SET check_after = now() WHERE outcome = 'not_started'")
            .execute(&lab.pool)
            .await
            .unwrap();
        lab.plan(uid).await.1.remove(0)
    };
    let reserved = retry().await;
    assert_eq!(reserved.stage_id, "review");
    assert_eq!(snapshot().await, before);
    let taken = lab.take(reserved.id).await.unwrap().remove(0);
    assert_eq!(snapshot().await, before);
    unstarted(&taken).await;
    assert_eq!(
        get(&lab.pool, taken.id).await.unwrap().outcome,
        Some(Outcome::NotStarted)
    );
    assert_eq!(snapshot().await, before);
    let started = lab.take(retry().await.id).await.unwrap().remove(0);
    lab.report(&started, json!({"status":"pending","check_after_s":600}))
        .await;
    let after = snapshot().await;
    assert_eq!(after.0, "review");
    assert!(after.1 > before.1);
    assert_eq!(
        after.2[0],
        json!({"stage":"review","kind":"reviewing","round":1})
    );
    lab.close().await;
}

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
    lab.project("code", "reviewed").await;
    sqlx::query("UPDATE projects SET max_active_items=1 WHERE id='code'")
        .execute(&lab.pool)
        .await
        .unwrap();
    let a = lab.add("code", "a", &[]).await.unwrap();
    let b = lab.add("code", "b", &[]).await.unwrap();
    for uid in [a.uid, b.uid] {
        lab.finish(uid, "make", "", made(json!({"doc":1}))).await;
    }
    let a = lab.plan(a.uid).await.1.remove(0).id;
    let b = lab.plan(b.uid).await.1.remove(0).id;
    let (first, second) = tokio::join!(lab.take(a), lab.take(b));
    let mut accepted = [first.unwrap(), second.unwrap()].concat();
    assert_eq!(accepted.len(), 1);
    let held = accepted.remove(0);
    let next = if held.id == a { b } else { a };
    assert!(lab.take(next).await.unwrap().is_empty());
    let pass = json!({"status":"ok","criteria":[{"id":"done","pass":true,"reason":"확인"}]});
    assert!(lab.report(&held, pass).await.0);
    assert_eq!(lab.take(next).await.unwrap().len(), 1);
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

async fn seat(lab: &Lab, run: &Run, action: SeatAction) -> Result<bool> {
    seat_on(lab, run, action, false).await
}

async fn seat_on(lab: &Lab, run: &Run, action: SeatAction, node_strained: bool) -> Result<bool> {
    let request = SeatRequest {
        run: run.id,
        token: run.evidence["token"].as_str().unwrap(),
        resource: "land",
        action,
        node_strained,
    };
    session_seat(&lab.pool, &lab.workspaces, &lab.seats, request, ME).await
}

async fn working_sessions<const N: usize>(lab: &Lab) -> [Run; N] {
    lab.project("code", "reviewed").await;
    sqlx::query("UPDATE projects SET max_active_items=9 WHERE id='code'")
        .execute(&lab.pool)
        .await
        .unwrap();
    let mut runs = Vec::new();
    for number in 0..N {
        let uid = lab
            .add("code", &format!("s{number}"), &[])
            .await
            .unwrap()
            .uid;
        lab.finish(uid, "make", "", made(json!({"doc": number})))
            .await;
        runs.push(lab.start(uid, "review", "").await);
    }
    runs.try_into().unwrap()
}

async fn resource_wait(lab: &Lab, id: &str) -> Option<String> {
    let mut conn = lab.pool.acquire().await.unwrap();
    let only = board::ItemFilter {
        id: Some(id),
        ..board::ItemFilter::default()
    };
    let cards = board::items(&mut conn, "code", only, None, 1)
        .await
        .unwrap();
    let card = json!(cards[0].1);
    (card["pending"]["reason"] == "resource")
        .then(|| card["pending"]["text"].as_str().unwrap().to_owned())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sessions_take_a_resource_in_turn_and_only_their_own_pg() {
    use SeatAction::{Acquire, Release};
    let lab = Lab::new().await;
    let [a, b, c] = working_sessions(&lab).await;
    for _ in 0..20 {
        let (one, two) = tokio::join!(seat(&lab, &a, Acquire), seat(&lab, &b, Acquire));
        assert!(one.unwrap() ^ two.unwrap());
        for run in [&a, &b] {
            assert!(!seat(&lab, run, Release).await.unwrap());
        }
    }
    for _ in 0..2 {
        assert!(seat(&lab, &a, Acquire).await.unwrap());
    }
    assert!(!seat(&lab, &b, Acquire).await.unwrap());
    assert!(!seat(&lab, &c, Acquire).await.unwrap());
    assert!(resource_wait(&lab, "s1").await.unwrap().contains("land"));

    let mut forged = a.clone();
    forged.evidence["token"] = b.evidence["token"].clone();
    let refused = seat(&lab, &forged, Release).await.unwrap_err();
    assert_eq!(reason(&refused), "token_mismatch");
    assert!(!seat(&lab, &b, Release).await.unwrap());
    assert!(!seat(&lab, &b, Acquire).await.unwrap());
    assert!(get(&lab.pool, a.id).await.unwrap().resource_held);

    for _ in 0..2 {
        assert!(!seat(&lab, &a, Release).await.unwrap());
    }
    assert!(!seat(&lab, &b, Acquire).await.unwrap());
    sqlx::query(
        "UPDATE stage_runs SET evidence = jsonb_set(evidence, '{waiting_until}',
             to_jsonb(clock_timestamp())) WHERE id = $1",
    )
    .bind(c.id)
    .execute(&lab.pool)
    .await
    .unwrap();
    assert!(resource_wait(&lab, "s2").await.is_none());
    assert!(seat(&lab, &b, Acquire).await.unwrap());
    assert!(resource_wait(&lab, "s1").await.is_none());

    assert!(seat_on(&lab, &b, Acquire, true).await.unwrap());
    assert!(!seat(&lab, &b, Release).await.unwrap());
    assert!(!seat_on(&lab, &a, Acquire, true).await.unwrap());
    assert!(seat(&lab, &c, Acquire).await.unwrap());
    assert!(!seat(&lab, &b, Acquire).await.unwrap());
    assert!(!seat(&lab, &a, Acquire).await.unwrap());
    assert!(resource_wait(&lab, "s0").await.unwrap().contains("land"));
    assert!(!seat(&lab, &c, Release).await.unwrap());
    assert!(!seat(&lab, &b, Acquire).await.unwrap());
    assert!(seat(&lab, &a, Acquire).await.unwrap());
    assert!(!seat(&lab, &a, Release).await.unwrap());
    assert!(seat(&lab, &b, Acquire).await.unwrap());
    lab.close().await;
}

#[tokio::test]
async fn stage_and_session_seats_share_one_limit_pg() {
    let mut lab = Lab::new().await;
    lab.seats.insert("land".to_owned(), 2);
    let [a, b] = working_sessions(&lab).await;
    lab.project("tools", "batched").await;
    let uid = lab.add("tools", "stage", &[]).await.unwrap().uid;
    let stage = lab.start(uid, "land", "").await;
    assert!(stage.resource_held);
    assert!(seat(&lab, &a, SeatAction::Acquire).await.unwrap());
    assert!(!seat(&lab, &b, SeatAction::Acquire).await.unwrap());
    lab.report(&stage, made(json!({"pr": 1}))).await;
    assert!(seat(&lab, &b, SeatAction::Acquire).await.unwrap());
    let uid = lab.add("tools", "late", &[]).await.unwrap().uid;
    let late = lab.plan(uid).await.1.remove(0);
    assert!(lab.take(late.id).await.unwrap().is_empty());
    seat(&lab, &a, SeatAction::Release).await.unwrap();
    assert_eq!(lab.take(late.id).await.unwrap().len(), 1);
    lab.close().await;
}

#[tokio::test]
async fn a_session_seat_outlives_a_progress_report_and_ends_with_the_run_pg() {
    let lab = Lab::new().await;
    let [done, died, cancelled, next] = working_sessions(&lab).await;
    for run in [&done, &died, &cancelled] {
        assert!(seat(&lab, run, SeatAction::Acquire).await.unwrap());
        for started in [true, false] {
            let rest = json!({"status":"pending","started":started,"check_after_s":600});
            assert!(lab.report(run, rest).await.0);
            assert!(get(&lab.pool, run.id).await.unwrap().resource_held);
            assert!(!seat(&lab, &next, SeatAction::Acquire).await.unwrap());
        }
        if run.id == done.id {
            let pass =
                json!({"status":"ok","criteria":[{"id":"done","pass":true,"reason":"확인"}]});
            assert!(lab.report(run, pass).await.0);
        } else {
            let outcome = match run.id == died.id {
                true => Outcome::Errored,
                false => Outcome::Cancelled,
            };
            let end = |open: &mut Open| Ok(open.case.end(run.id, outcome, "끝남")?);
            change(&lab.pool, &lab.workspaces, run.item_uid, false, ME, end)
                .await
                .unwrap();
        }
        assert!(!get(&lab.pool, run.id).await.unwrap().resource_held);
        assert!(seat(&lab, &next, SeatAction::Acquire).await.unwrap());
        seat(&lab, &next, SeatAction::Release).await.unwrap();
        let refused = seat(&lab, run, SeatAction::Acquire).await.unwrap_err();
        assert_eq!(reason(&refused), "run_not_ready");
    }
    lab.close().await;
}

async fn retake(lab: &Lab, id: Uuid) -> Run {
    sqlx::query("UPDATE stage_runs SET check_after = clock_timestamp() WHERE id = $1")
        .bind(id)
        .execute(&lab.pool)
        .await
        .unwrap();
    lab.take(id).await.unwrap().remove(0)
}

#[tokio::test]
async fn an_agent_that_puts_its_work_off_is_not_overdue_while_it_waits_pg() {
    let mut lab = Lab::new().await;
    lab.pipelines["reviewed"]["stages"][1]["timeout_min"] = json!(1);
    lab.project("code", "reviewed").await;
    let uid = lab.add("code", "deferred", &[]).await.unwrap().uid;
    lab.finish(uid, "make", "", made(json!({"doc":1}))).await;
    let review = lab.start(uid, "review", "").await;
    let wait = json!({"status":"pending","check_after_s":120});
    assert!(lab.report(&review, wait.clone()).await.0);
    let first = get(&lab.pool, review.id).await.unwrap();
    assert_eq!(first.state, State::Started);
    assert!(first.deadline_at > first.check_after);
    assert_eq!(
        first.deadline_at.unwrap() - review.deadline_at.unwrap(),
        chrono::Duration::seconds(120)
    );

    assert!(lab.report(&review, wait.clone()).await.0);
    let second = get(&lab.pool, review.id).await.unwrap();
    assert_eq!(
        second.deadline_at.unwrap() - first.deadline_at.unwrap(),
        second.check_after.unwrap() - first.check_after.unwrap()
    );

    let again = retake(&lab, review.id).await;
    assert_eq!(again.deadline_at, second.deadline_at);
    sqlx::query("UPDATE stage_runs SET evidence = evidence || '{\"cancel\":true}' WHERE id = $1")
        .bind(review.id)
        .execute(&lab.pool)
        .await
        .unwrap();
    assert!(lab.report(&again, wait).await.0);
    let stopping = get(&lab.pool, review.id).await.unwrap();
    assert!(stopping.check_after.is_some());
    assert_eq!(stopping.deadline_at, second.deadline_at);
    lab.close().await;
}

#[tokio::test]
async fn an_unstarted_tool_wait_moves_its_deadline_but_a_begun_tool_keeps_it_pg() {
    let mut lab = Lab::new().await;
    lab.pipelines["video"]["stages"][0]["timeout_min"] = json!(1);
    lab.project("film", "video").await;
    let uid = lab.add("film", "deferred", &[]).await.unwrap().uid;
    let first = lab.start(uid, "story", "").await;
    let deadline = first.deadline_at.unwrap();
    let moved = Some(deadline + chrono::Duration::seconds(120));
    let wait = json!({"status":"pending","started":false,"check_after_s":120});
    let refused = submit(
        &lab.pool,
        &lab.workspaces,
        first.id,
        runs::Submission::Token(None),
        &wait,
        ME,
        (clean_review, async |_, _| None),
    )
    .await
    .unwrap_err();
    assert_eq!(reason(&refused), "token_mismatch");
    assert_eq!(
        get(&lab.pool, first.id).await.unwrap().deadline_at,
        Some(deadline)
    );

    assert!(lab.report(&first, wait.clone()).await.0);
    let deferred = get(&lab.pool, first.id).await.unwrap();
    assert_eq!(deferred.state, State::Consumed);
    assert!(deferred.started_at.is_none());
    assert!(deferred.check_after.unwrap() > deadline);
    assert_eq!(deferred.deadline_at, moved);
    assert!(!deferred.flagged());

    let again = retake(&lab, first.id).await;
    assert!(again.evidence["token"] == first.evidence["token"]);
    assert!(again.started_at.is_none() && again.check_after.is_none());
    assert_eq!(again.deadline_at, moved);

    let pending = json!({"status":"pending","check_after_s":120});
    assert!(lab.report(&again, pending).await.0);
    let begun = retake(&lab, first.id).await;
    assert_eq!(begun.state, State::Started);
    assert!(begun.started_at.is_some());
    assert_eq!(begun.deadline_at, moved);
    assert!(lab.report(&begun, wait.clone()).await.0);
    let still = get(&lab.pool, first.id).await.unwrap();
    assert_eq!(still.deadline_at, moved);
    assert_eq!(still.started_at, begun.started_at);

    let uid = lab.add("film", "handled", &[]).await.unwrap().uid;
    let handled = lab.start(uid, "story", "").await;
    let mut with_handle = wait;
    with_handle["handle"] = json!({"task":1});
    assert!(lab.report(&handled, with_handle).await.0);
    assert_eq!(
        get(&lab.pool, handled.id).await.unwrap().deadline_at,
        handled
            .deadline_at
            .map(|at| at + chrono::Duration::seconds(120))
    );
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
        async move {
            submit(
                pool,
                workspaces,
                run.id,
                runs::Submission::Token(token),
                &report,
                ME,
                (clean_review, async |_, _| None),
            )
            .await
        }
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

async fn request_for_owner_device(lab: &Lab, id: &str) -> (Uuid, Uuid) {
    use crate::db::decisions::requests::{
        NewRequest, PublicationOutcome, begin_publication, create_on_tx, settle_publication,
    };
    let question = lab
        .add("code", &format!("{id}-question"), &[])
        .await
        .unwrap();
    let asked: runs::Asked = serde_json::from_value(json!({
        "stage":"make","question":"기기를 연결한 뒤 진행할까요?",
        "options":[{"key":"go","label":"진행"},{"key":"stop","label":"중단"}]
    }))
    .unwrap();
    let options = asked.options.clone();
    let run = runs::ask(&lab.pool, &lab.workspaces, question.uid, asked, ME)
        .await
        .unwrap();
    let mut tx = lab.pool.begin().await.unwrap();
    let request_id = create_on_tx(
        &mut tx,
        &NewRequest {
            agent_id: "fixture-agent",
            record_only: true,
            logical_channel_id: 1,
            target_channel_id: 2,
            request_ref: id,
            idempotency_key: id,
            payload_sha256: "fixture",
            capability_sha256: "fixture",
            title: "기기를 연결해 주세요.",
            options: &options,
            stage_run_id: Some(run.id),
            ..NewRequest::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
    tx.commit().await.unwrap();
    assert!(
        begin_publication(&lab.pool, request_id, 10, 11, 12, &[])
            .await
            .unwrap()
    );
    assert!(
        settle_publication(
            &lab.pool,
            request_id,
            PublicationOutcome::Disabled {
                thread_id: (request_id.as_u128() as u64).max(1),
                message_id: 14
            }
        )
        .await
        .unwrap()
    );
    (request_id, run.id)
}

async fn select_owner_device(lab: &Lab, request_id: Uuid, run: Uuid) {
    use crate::db::decisions::{
        discussion::{Admission, Source, admit},
        requests,
    };
    let row = requests::load(&lab.pool, request_id)
        .await
        .unwrap()
        .unwrap();
    let source = Source::Dashboard {
        idempotency_key: None,
    };
    let recorded = admit(&lab.pool, &row, (1, source), Some(&[1]), "진행")
        .await
        .unwrap();
    assert!(matches!(recorded, Admission::Recorded(_)));
    assert!(
        runs::choose(&lab.pool, &lab.workspaces, run, "go", None, ME)
            .await
            .unwrap()
            .0
    );
}

async fn hold_for_owner_device(lab: &Lab, id: &str, needs: &[&str]) -> Uuid {
    let item = lab.add("code", id, needs).await.unwrap();
    let (request_id, run) = request_for_owner_device(lab, id).await;
    let hold = serde_json::from_value(json!({
        "reason": "blocked", "text": "소유자 기기 연결",
        "condition": {"kind": "decision", "request_id":request_id, "option":"go", "owner_device":true}
    })).unwrap();
    control::hold(
        &lab.pool,
        &lab.workspaces,
        ("code", id),
        item.revision,
        Some(hold),
        ME,
    )
    .await
    .unwrap();
    select_owner_device(lab, request_id, run).await;
    item.uid
}

async fn connect_device(lab: &Lab, member: Option<&str>, presser: u64, session_hash: &str) {
    use crate::db::user_sessions as device;
    const OWNER: u64 = 81;
    let browser = device::Secret::generate();
    let button = device::Secret::generate();
    let device::Opened::Created(pair) = device::open_pairing(
        &lab.pool,
        OWNER,
        member,
        None,
        &browser.hash,
        "fixture browser",
    )
    .await
    .unwrap() else {
        panic!("fixture pairing was not opened");
    };
    let claimed = device::claim_dm(
        &lab.pool,
        device::PairingFor::Browser,
        pair.pairing_id,
        1,
        &button.hash,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(claimed.pairing_id, pair.pairing_id);
    assert_eq!(
        device::may_press(
            &lab.pool,
            device::PairingFor::Browser,
            &button.hash,
            OWNER,
            presser
        )
        .await
        .unwrap(),
        Some(true)
    );
    assert!(matches!(
        device::press(
            &lab.pool,
            device::PairingFor::Browser,
            &button.hash,
            presser,
            true
        )
        .await
        .unwrap(),
        device::Press::Decided
    ));
    let device::Redemption::Issued(user) = device::redeem(
        &lab.pool,
        (pair.pairing_id, &browser.hash),
        OWNER,
        (session_hash, false),
    )
    .await
    .unwrap() else {
        panic!("approved fixture pairing was not redeemed");
    };
    assert_eq!(user.role, if member.is_none() { "owner" } else { "member" });
}

#[tokio::test]
async fn owner_device_redemption_wakes_the_planner_and_releases_the_hold_once_pg() {
    use crate::db::postgres::connect_test_pool_with_max_connections;
    use crate::db::user_sessions as device;
    use std::time::Duration;
    let lab = Lab::new().await;
    lab.project("code", "checked").await;
    let uid = hold_for_owner_device(&lab, "waiting", &[]).await;
    let single = connect_test_pool_with_max_connections(&lab.db.database_url, "planner", 1)
        .await
        .unwrap();
    let opened = runs::live(&single, &lab.workspaces).await.unwrap();
    single.close().await;
    assert!(opened.iter().any(|open| open.item.uid == uid));
    assert!(lab.plan(uid).await.1.is_empty());
    assert!(
        lab.view("code", "waiting")
            .await
            .item
            .hold_condition
            .is_some()
    );
    let hash = device::hash("fixture-owner-device");
    let mut listener = sqlx::postgres::PgListener::connect_with(&lab.pool)
        .await
        .unwrap();
    listener.listen("adk_project_engine").await.unwrap();
    tokio::join!(
        async {
            connect_device(&lab, None, 81, &hash).await;
            sqlx::query("SELECT pg_notify('adk_project_engine', 'fixture-boundary')")
                .execute(&lab.pool)
                .await
                .unwrap();
        },
        async {
            let notice = tokio::time::timeout(Duration::from_secs(6), listener.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(notice.payload(), "");
            assert_eq!(
                device::session(&lab.pool, &hash)
                    .await
                    .unwrap()
                    .unwrap()
                    .role,
                "owner"
            );
            let end = tokio::time::timeout(Duration::from_secs(6), listener.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(end.payload(), "fixture-boundary", "one wake per redemption");
        }
    );
    drop(listener);
    let (_, reserved) = lab.plan(uid).await;
    assert_eq!(reserved.len(), 1);
    assert_eq!(reserved[0].stage_id, "make");
    assert!(
        lab.view("code", "waiting")
            .await
            .item
            .hold_condition
            .is_none()
    );
    assert!(lab.plan(uid).await.1.is_empty());
    let released: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM project_events WHERE item_uid=$1 AND kind='item_waiting'
         AND payload->'to'='null'::jsonb",
    )
    .bind(uid)
    .fetch_one(&lab.pool)
    .await
    .unwrap();
    assert_eq!(released, 1);
    let already = hold_for_owner_device(&lab, "already-connected", &[]).await;
    assert_eq!(lab.plan(already).await.1.len(), 1);
    lab.close().await;
}

#[tokio::test]
async fn a_linked_human_wait_needs_selection_time_and_device_pg() {
    let lab = Lab::new().await;
    lab.project("code", "checked").await;
    let item = lab.add("code", "held", &[]).await.unwrap();
    let (request_id, run) = request_for_owner_device(&lab, "held").await;
    let stage = |at: &str| {
        serde_json::from_value(json!({
        "reason":"blocked","text":"기기 연결과 사용자 승인 대기",
        "condition":{"kind":"decision","request_id":request_id,"option":"go","owner_device":true,"after":at}
    })).unwrap()
    };
    let past = stage("2000-01-01T00:00:00Z");
    control::hold(
        &lab.pool,
        &lab.workspaces,
        ("code", "held"),
        item.revision,
        Some(past),
        ME,
    )
    .await
    .unwrap();
    connect_device(
        &lab,
        None,
        81,
        &crate::db::user_sessions::hash("fixture-owner"),
    )
    .await;
    let (plan, reserved) = lab.plan(item.uid).await;
    assert!(reserved.is_empty());
    assert!(plan.waiting.iter().any(|wait| wait.reason
        == crate::domain::pipeline::WaitReason::HoldCondition
        && wait.until.is_none()));
    assert!(plan.waiting.iter().all(|wait| wait.until.is_none()));
    let revision = lab.view("code", "held").await.item.revision;
    control::hold(
        &lab.pool,
        &lab.workspaces,
        ("code", "held"),
        revision,
        Some(stage("2099-01-01T00:00:00Z")),
        ME,
    )
    .await
    .unwrap();
    select_owner_device(&lab, request_id, run).await;
    assert!(lab.plan(item.uid).await.1.is_empty());
    let revision = lab.view("code", "held").await.item.revision;
    control::hold(
        &lab.pool,
        &lab.workspaces,
        ("code", "held"),
        revision,
        Some(stage("2000-01-01T00:00:00Z")),
        ME,
    )
    .await
    .unwrap();
    assert_eq!(lab.plan(item.uid).await.1.len(), 1);
    assert!(lab.plan(item.uid).await.1.is_empty());
    lab.close().await;
}

#[tokio::test]
async fn owner_device_hold_ignores_member_expired_and_revoked_sessions_pg() {
    use crate::db::{dashboard_users, user_sessions as device};
    let lab = Lab::new().await;
    lab.project("code", "checked").await;
    let uid = hold_for_owner_device(&lab, "waiting", &[]).await;
    let member = dashboard_users::add_member(&lab.pool, "fixture member", "#123456", 82)
        .await
        .unwrap()
        .unwrap();
    let member_hash = device::hash("fixture-member-device");
    connect_device(&lab, Some(&member.id), 82, &member_hash).await;
    assert_eq!(
        device::session(&lab.pool, &member_hash)
            .await
            .unwrap()
            .unwrap()
            .role,
        "member"
    );
    assert!(lab.plan(uid).await.1.is_empty());
    let expired = device::hash("fixture-expired-device");
    connect_device(&lab, None, 81, &expired).await;
    sqlx::query(
        "UPDATE user_sessions SET expires_at = NOW() - INTERVAL '1 second' WHERE token_hash=$1",
    )
    .bind(&expired)
    .execute(&lab.pool)
    .await
    .unwrap();
    assert!(
        device::session(&lab.pool, &expired)
            .await
            .unwrap()
            .is_none()
    );
    assert!(lab.plan(uid).await.1.is_empty());
    let revoked = device::hash("fixture-revoked-device");
    connect_device(&lab, None, 81, &revoked).await;
    device::revoke(&lab.pool, &revoked).await.unwrap();
    assert!(
        device::session(&lab.pool, &revoked)
            .await
            .unwrap()
            .is_none()
    );
    assert!(lab.plan(uid).await.1.is_empty());
    assert!(lab.runs(uid).await.is_empty());
    assert!(
        lab.view("code", "waiting")
            .await
            .item
            .hold_condition
            .is_some()
    );
    assert!(
        serde_json::from_value::<crate::domain::pipeline::Condition>(
            json!({"kind":"owner_device","id":1})
        )
        .is_err()
    );
    lab.close().await;
}

async fn repairs() -> Lab {
    repairs_designed_as("data").await
}

async fn repairs_designed_as(output: &str) -> Lab {
    let mut lab = Lab::new().await;
    let tools = &mut lab.workspaces.get_mut("lab").unwrap().tools;
    let deploy = tools["join"].clone();
    tools.insert("deploy_release".to_owned(), deploy);
    lab.pipelines["code"] = json!({"pipeline":"code","release_after":"merge","roles":{
        "designer":[{"agent":"lab-agent","provider":"claude"}],
        "implementer":[{"agent":"lab-agent","provider":"claude"}],
        "reviewer":[{"agent":"lab-agent","provider":"codex"}]
    },"stages":[
        {"id":"design","name":"설계","run":{"agent":"designer","brief":"설계한다"},"outputs":{"doc":output}},
        {"id":"design_review","name":"설계 리뷰","judges":"design","run":{"agent":"reviewer","brief":"읽는다"},"criteria":"acceptance"},
        {"id":"implement","name":"구현","needs":["design"],"run":{"agent":"implementer","brief":"고친다"},"outputs":{"commit":"commit"}},
        {"id":"merge","name":"병합","needs":["implement"],"run":{"tool":"merge"},"outputs":{"main":"data"}},
        {"id":"deploy","name":"배포","needs":["merge"],"run":{"tool":"deploy_release"},"outputs":{"rollout":"data"}},
        {"id":"verify","name":"검증","judges":"deploy","needs":["merge"],"run":{"tool":"check"},
         "pass":[{"measure":"score","op":">=","value":5}],"on_fail":"implement"}
    ]});
    lab.project("code", "code").await;
    lab
}

async fn repair(lab: &Lab, id: &str, text: &str) -> Uuid {
    let item = json!({"id":id,"title":"수리","priority":"1","repo":"org/repo","issue_number":7,
        "acceptance":[{"id":"done","text":text}]});
    let item = serde_json::from_value(item).unwrap();
    let item = items::create(&lab.pool, "code", item, ME).await.unwrap();
    item.uid
}

async fn design(lab: &Lab, uid: Uuid, doc: u32) {
    let doc = match lab.pipelines["code"]["stages"][0]["outputs"]["doc"].as_str() {
        Some("commit") => json!(format!("{:040x}", 0xd0c0 + doc)),
        _ => json!(doc),
    };
    lab.finish(uid, "design", "", made(json!({"doc":doc})))
        .await;
    let marks = json!([{"id":"done","pass":true,"reason":"확인"}]);
    let report = json!({"status":"ok","criteria":marks});
    lab.finish(uid, "design_review", "", report).await;
}

async fn ship(lab: &Lab, uid: Uuid, round: u32, score: u32) {
    let commit = made(json!({"commit":format!("{round:040x}")}));
    lab.finish(uid, "implement", "", commit).await;
    lab.finish(uid, "merge", "", made(json!({"main":round})))
        .await;
    lab.finish(uid, "deploy", "", made(json!({"rollout":round})))
        .await;
    let checked = json!({"status":"ok","measures":{"score":score}});
    lab.finish(uid, "verify", "", checked).await;
}

async fn held(lab: &Lab, uid: Uuid) -> Vec<Value> {
    let (plan, runs) = lab.plan(uid).await;
    assert!(runs.is_empty(), "{runs:?}");
    plan.waiting.iter().map(|w| json!(w.reason)).collect()
}

#[tokio::test]
async fn a_judge_is_evaluated_on_an_already_deployed_criterion_pg() {
    let lab = repairs().await;
    let first = repair(&lab, "first", "저장").await;
    design(&lab, first, 1).await;
    ship(&lab, first, 1, 9).await;
    let asked: evals::EvalInput = serde_json::from_value(json!({
        "stage":"design_review",
        "candidate":{"agent":"lab-agent","provider":"codex"},
        "samples":[{"item":{"title":"수리","repo":"org/repo","issue_number":7,
            "acceptance":[{"id":"done","text":"저장"}]},
            "reports":{"design":made(json!({"doc":1}))},"expected":"fail"}]
    }))
    .unwrap();
    let batch = evals::create(&lab.pool, &lab.workspaces, "code", asked, ME)
        .await
        .unwrap();
    let uid: Uuid = sqlx::query_scalar("SELECT uid FROM project_items WHERE eval->>'batch' = $1")
        .bind(batch.to_string())
        .fetch_one(&lab.pool)
        .await
        .unwrap();
    let seat = Seat {
        only: Some(("design_review", "")),
        seat: true,
        load: &|_, _, _| Ok(0),
        ..NO_SEAT
    };
    let (plan, runs) = runs::plan(&lab.pool, &lab.workspaces, uid, seat, ME)
        .await
        .unwrap();
    assert!(plan.waiting.is_empty(), "{:?}", plan.waiting);
    assert_eq!(runs[0].stage_id, "design_review");
    lab.close().await;
}

#[tokio::test]
async fn repeat_reason_precedes_the_first_design_pg() {
    let lab = repairs().await;
    let first = repair(&lab, "first", "저장").await;
    design(&lab, first, 1).await;
    ship(&lab, first, 1, 9).await;
    let again = repair(&lab, "again", "저장").await;
    assert_eq!(held(&lab, again).await, [json!("repeat_reason")]);
    lab.close().await;
}

#[tokio::test]
async fn answering_a_question_does_not_start_a_repeat_fix_pg() {
    let lab = repairs().await;
    let first = repair(&lab, "first", "저장").await;
    design(&lab, first, 1).await;
    ship(&lab, first, 1, 9).await;
    let again = repair(&lab, "again", "저장").await;
    assert_eq!(held(&lab, again).await, [json!("repeat_reason")]);
    let asked: runs::Asked = serde_json::from_value(json!({
        "stage":"design", "question":"선행 작업이 끝났나요?",
        "options":[{"key":"go","label":"진행"},{"key":"stop","label":"중단"}]
    }))
    .unwrap();
    let ask = runs::ask(&lab.pool, &lab.workspaces, again, asked, ME)
        .await
        .unwrap();
    assert!(
        runs::choose(&lab.pool, &lab.workspaces, ask.id, "go", None, ME)
            .await
            .unwrap()
            .0
    );
    assert_eq!(held(&lab, again).await, [json!("repeat_reason")]);
    explain_failure(&lab).await;
    design(&lab, again, 2).await;
    lab.start(again, "implement", "").await;
    lab.close().await;
}

#[tokio::test]
async fn changing_to_a_deployed_criterion_after_design_requires_a_reason_pg() {
    let lab = repairs().await;
    let first = repair(&lab, "first", "저장").await;
    design(&lab, first, 1).await;
    ship(&lab, first, 1, 9).await;
    let again = repair(&lab, "again", "복구").await;
    design(&lab, again, 2).await;
    let revision = lab.view("code", "again").await.item.revision;
    let change = json!({"acceptance":[{"id":"done","text":"저장"}]});
    control::patch(
        &lab.pool,
        &lab.workspaces,
        ("code", "again"),
        revision,
        change.as_object().unwrap().clone(),
        ME,
    )
    .await
    .unwrap();
    assert_eq!(held(&lab, again).await, [json!("repeat_reason")]);
    lab.close().await;
}

async fn explain_failure(lab: &Lab) {
    let revision = lab.view("code", "again").await.item.revision;
    let why = json!({"input":{"repeat_reason":"다시 켠 뒤의 처리를 빠뜨렸다"}});
    let why = why.as_object().unwrap().clone();
    let at = ("code", "again");
    control::patch(&lab.pool, &lab.workspaces, at, revision, why, ME)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_second_item_for_a_deployed_criterion_starts_after_saying_why_the_first_fix_failed_pg() {
    let lab = repairs().await;
    let first = repair(&lab, "first", "알림이 온다").await;
    design(&lab, first, 1).await;
    ship(&lab, first, 1, 9).await;
    let other = repair(&lab, "other", "소리가 난다").await;
    design(&lab, other, 2).await;
    lab.start(other, "implement", "").await;
    let again = repair(&lab, "again", "알림이  온다").await;
    assert_eq!(held(&lab, again).await, [json!("repeat_reason")]);
    explain_failure(&lab).await;
    design(&lab, again, 3).await;
    lab.start(again, "implement", "").await;
    lab.close().await;
}

#[tokio::test]
async fn a_twice_deployed_fix_is_not_implemented_again_without_a_newly_reviewed_design_pg() {
    for output in ["data", "commit"] {
        let lab = repairs_designed_as(output).await;
        let uid = repair(&lab, "fix", "알림이 온다").await;
        design(&lab, uid, 1).await;
        ship(&lab, uid, 1, 1).await;
        ship(&lab, uid, 2, 1).await;
        assert_eq!(held(&lab, uid).await, [json!("repeat_design")]);
        let redo = Action::Redo {
            stage: "design".to_owned(),
            key: String::new(),
            reason: "두 번 못 막았다".to_owned(),
        };
        let at = ("code", "fix");
        act(&lab.pool, &lab.workspaces, at, &redo, ME)
            .await
            .unwrap();
        design(&lab, uid, 2).await;
        lab.start(uid, "implement", "").await;
        lab.close().await;
    }
}

#[tokio::test]
async fn review_of_another_criterion_cannot_unlock_a_fix_pg() {
    let lab = repairs().await;
    let a = repair(&lab, "save", "저장").await;
    design(&lab, a, 1).await;
    ship(&lab, a, 1, 1).await;
    ship(&lab, a, 2, 1).await;
    assert_eq!(held(&lab, a).await, [json!("repeat_design")]);
    let b = repair(&lab, "restore", "복구").await;
    design(&lab, b, 2).await;
    assert_eq!(held(&lab, a).await, [json!("repeat_design")]);
    lab.close().await;
}

#[tokio::test]
async fn after_two_deployments_a_new_item_needs_a_reason_before_design_pg() {
    let lab = repairs().await;
    let a = repair(&lab, "first", "저장").await;
    design(&lab, a, 1).await;
    ship(&lab, a, 1, 1).await;
    ship(&lab, a, 2, 9).await;
    let b = repair(&lab, "again", "저장").await;
    assert_eq!(held(&lab, b).await, [json!("repeat_reason")]);
    explain_failure(&lab).await;
    design(&lab, b, 2).await;
    lab.start(b, "implement", "").await;
    lab.close().await;
}

#[tokio::test]
async fn separate_criteria_do_not_add_up_to_two_fixes_pg() {
    let mut lab = repairs().await;
    for (id, text, n) in [("save", "저장", 1), ("restore", "복구", 2)] {
        let uid = repair(&lab, id, text).await;
        design(&lab, uid, n).await;
        ship(&lab, uid, n, 9).await;
    }
    lab.pipelines["direct"] = json!({
        "pipeline":"direct",
        "roles":{"implementer":[{"agent":"lab-agent","provider":"claude"}]},
        "stages":[{"id":"implement","name":"구현",
            "run":{"agent":"implementer","brief":"고친다"},
            "outputs":{"commit":"commit"}}]
    });
    lab.project("direct", "direct").await;
    let data = json!({"id":"both","title":"수리","priority":"1",
        "repo":"org/repo","issue_number":7,
        "acceptance":[{"id":"a","text":"저장"},{"id":"b","text":"복구"}],
        "input":{"repeat_reason":"두 고침에서 재시작 뒤의 처리를 빠뜨렸다"}});
    let input = serde_json::from_value(data).unwrap();
    let both = items::create(&lab.pool, "direct", input, ME).await.unwrap();
    lab.start(both.uid, "implement", "").await;
    lab.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_issue_wait_releases_only_on_completion_and_survives_restart_pg() {
    use crate::domain::pipeline::Kind;

    let mut lab = Lab::new().await;
    sqlx::query("INSERT INTO github_repos(id,sync_enabled) VALUES
        ('Other/Repo',true),('other/disabled',false),('other/bad/path',true),('local/project',true)")
        .execute(&lab.pool).await.unwrap();
    for (mode, offset) in [("create", 0_i64), ("hold", 100_i64)] {
        sqlx::query(
            "INSERT INTO github_open_issues(repo_id,issue_number,title,url,observed_at)
            VALUES('other/repo',$1::bigint+1,'Upstream task','https://example.test/issue',now())",
        )
        .bind(offset)
        .execute(&lab.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO github_issue_states(repo_id,issue_number,state,state_reason,observed_at)
            SELECT repo,$1::bigint+n,state,reason,now() FROM (VALUES
                ('other/repo',2,'OPEN',NULL),
                ('other/repo',3,'CLOSED','COMPLETED'),
                ('other/repo',4,'CLOSED',NULL),
                ('other/repo',5,'CLOSED','NOT_PLANNED'),
                ('other/disabled',1,'CLOSED','COMPLETED'),
                ('other/unconnected',1,'CLOSED','COMPLETED'),
                ('other/bad/path',1,'CLOSED','COMPLETED')
            ) AS issues(repo,n,state,reason)",
        )
        .bind(offset)
        .execute(&lab.pool)
        .await
        .unwrap();
        for (case, repo, number, expected) in [
            ("completes", "Other/Repo", offset + 1, "completed_later"),
            ("abandoned", "other/repo", offset + 2, "abandoned_later"),
            ("completed", "other/repo", offset + 3, "ready"),
            ("old-completed", "other/repo", offset + 4, "ready"),
            ("not-planned", "other/repo", offset + 5, "invalid"),
            ("unknown", "other/repo", offset + 99, "invalid"),
            ("disabled", "other/disabled", offset + 1, "invalid"),
            ("unconnected", "other/unconnected", offset + 1, "invalid"),
            ("malformed", "other/bad/path", offset + 1, "invalid"),
            ("zero", "other/repo", 0, "invalid"),
        ] {
            let project = format!("{mode}-{case}");
            create(
                &lab.pool,
                &ProjectInput {
                    id: project.clone(),
                    name: project.clone(),
                    workspace_id: "lab".into(),
                    repo: Some("local/project".into()),
                    status: ProjectStatus::Active,
                    ..ProjectInput::default()
                },
                None,
                &lab.pipelines["reviewed"],
                ME,
                &lab.workspaces,
            )
            .await
            .unwrap();
            let condition = json!({"kind":"issue_closed","repo":repo,"issue_number":number});
            let waiting =
                json!({"reason":"blocked","text":"Upstream changes needed","condition":condition});
            let result = if mode == "create" {
                let input = serde_json::from_value(
                    json!({"id":"target","title":"Local work","priority":"1",
                    "acceptance":[{"id":"done","text":"된다"}],"waiting":waiting}),
                )
                .unwrap();
                items::create(&lab.pool, &project, input, ME).await
            } else {
                let item = lab.add(&project, "target", &[]).await.unwrap();
                let hold = serde_json::from_value(waiting.clone()).unwrap();
                match control::hold(
                    &lab.pool,
                    &lab.workspaces,
                    (&project, "target"),
                    item.revision,
                    Some(hold),
                    ME,
                )
                .await
                {
                    Ok(()) => Ok(lab.view(&project, "target").await.item),
                    Err(error) => Err(error),
                }
            };
            if expected == "invalid" {
                assert_eq!(
                    reason(&result.unwrap_err()),
                    "waiting_condition_invalid",
                    "{project}"
                );
                let mut conn = lab.pool.acquire().await.unwrap();
                let cards =
                    board::items(&mut conn, &project, board::ItemFilter::default(), None, 10)
                        .await
                        .unwrap();
                if mode == "create" {
                    assert!(cards.is_empty(), "{project}");
                } else {
                    assert_eq!(cards.len(), 1);
                    assert!(json!(cards[0].1)["waiting"].is_null(), "{project}");
                }
                continue;
            }
            let item = result.unwrap();
            assert_eq!(item.repo.as_deref(), Some("local/project"));
            if expected == "ready" {
                assert!(item.hold_condition.is_none(), "{project}");
            } else {
                assert!(item.hold_condition.is_some(), "{project}");
                let label = format!("{repo}#{number}");
                assert!(lab.plan(item.uid).await.1.is_empty(), "{project}");
                assert!(lab.runs(item.uid).await.is_empty(), "{project}");
                {
                    let mut conn = lab.pool.acquire().await.unwrap();
                    let cards =
                        board::items(&mut conn, &project, board::ItemFilter::default(), None, 10)
                            .await
                            .unwrap();
                    let card = json!(cards[0].1);
                    let text = card["waiting"]["text"].as_str().unwrap();
                    assert!(
                        text.to_lowercase().contains(&label.to_lowercase()),
                        "{project}: {text}"
                    );
                    assert_eq!(card["waiting"]["condition"], condition);
                    assert_eq!(card["phases"][0]["kind"], "needs");
                }
                lab.pool.close().await;
                lab.pool = lab.db.connect_and_migrate_with_max_connections(8).await;
                let closed = if expected == "completed_later" {
                    "COMPLETED"
                } else {
                    "NOT_PLANNED"
                };
                let mut tx = lab.pool.begin().await.unwrap();
                sqlx::query(
                    "DELETE FROM github_open_issues WHERE repo_id='other/repo' AND issue_number=$1",
                )
                .bind(number)
                .execute(&mut *tx)
                .await
                .unwrap();
                sqlx::query("INSERT INTO github_issue_states(repo_id,issue_number,state,state_reason,observed_at)
                    VALUES('other/repo',$1,'CLOSED',$2,now()) ON CONFLICT(repo_id,issue_number)
                    DO UPDATE SET state=EXCLUDED.state,state_reason=EXCLUDED.state_reason,observed_at=EXCLUDED.observed_at")
                    .bind(number).bind(closed).execute(&mut *tx).await.unwrap();
                tx.commit().await.unwrap();
                lab.pool.close().await;
                lab.pool = lab.db.connect_and_migrate_with_max_connections(8).await;
            }
            let (first, second) = tokio::join!(lab.plan(item.uid), lab.plan(item.uid));
            let runs = lab.runs(item.uid).await;
            if expected == "abandoned_later" {
                assert_eq!(runs.len(), 1, "{project}");
                assert_eq!(runs[0].kind, Kind::Ask);
                let ask = runs[0].input.ask.as_ref().unwrap();
                assert!(ask.question.contains("계획에서 빠지며 닫혔어요"));
                assert!(ask.question.contains(&format!("{repo}#{number}")));
            } else {
                assert_eq!(first.1.len() + second.1.len(), 1, "{project}");
                assert_eq!(runs.len(), 1, "{project}");
                assert_eq!(runs[0].kind, Kind::Work);
                assert_eq!(runs[0].stage_id, "make");
                let (one, two) = tokio::join!(lab.take(runs[0].id), lab.take(runs[0].id));
                let mut consumed = 0;
                for result in [one, two] {
                    match result {
                        Ok(runs) => consumed += runs.len(),
                        Err(error) => assert_eq!(reason(&error), "run_not_ready", "{project}"),
                    }
                }
                assert_eq!(consumed, 1, "{project}");
            }
            assert!(
                lab.view(&project, "target")
                    .await
                    .item
                    .hold_condition
                    .is_none(),
                "{project}"
            );
            assert!(lab.plan(item.uid).await.1.is_empty(), "{project}");
            assert_eq!(lab.runs(item.uid).await.len(), 1, "{project}");
        }
    }
    lab.close().await;
}

async fn add_priority_item(pool: &PgPool, project: &str, id: &str, priority: &str) -> Uuid {
    let input: ItemInput = serde_json::from_value(json!({
        "id": id,
        "title": id,
        "body": "본문",
        "priority": priority,
        "acceptance": [{"id": "done", "text": "된다"}],
    }))
    .unwrap();
    items::create(pool, project, input, ME).await.unwrap().uid
}

#[tokio::test]
async fn overdue_tool_rechecks_take_turns_without_starvation_pg() {
    let mut lab = Lab::new().await;
    lab.pipelines["single"] = json!({
        "pipeline": "single",
        "stages": [{"id": "check", "name": "확인", "run": {"tool": "join"}, "outputs": {"done": "data"}}]
    });
    lab.project("code", "single").await;
    sqlx::query("UPDATE projects SET max_active_items = 9 WHERE id = 'code'")
        .execute(&lab.pool)
        .await
        .unwrap();

    let p1_a = add_priority_item(&lab.pool, "code", "p1-a", "1").await;
    let p1_b = add_priority_item(&lab.pool, "code", "p1-b", "1").await;
    let p0 = add_priority_item(&lab.pool, "code", "p0", "0").await;

    let r_p1_a = lab.plan(p1_a).await.1.remove(0);
    let r_p1_b = lab.plan(p1_b).await.1.remove(0);
    let r_p0 = lab.plan(p0).await.1.remove(0);

    let first_order: Vec<Uuid> = runs::callable(&lab.pool, "node")
        .await
        .unwrap()
        .into_iter()
        .map(|(run, _)| run.id)
        .collect();
    assert_eq!(first_order, [r_p0.id, r_p1_a.id, r_p1_b.id]);

    let pending = json!({"status": "pending", "started": false, "check_after_s": 0});
    for id in [r_p0.id, r_p1_a.id, r_p1_b.id] {
        let taken = lab.take(id).await.unwrap().remove(0);
        lab.report(&taken, pending.clone()).await;
    }

    for (id, mins) in [(r_p1_a.id, 3_i32), (r_p1_b.id, 2_i32), (r_p0.id, 1_i32)] {
        sqlx::query(
            "UPDATE stage_runs
             SET check_after = clock_timestamp() - make_interval(mins => $2)
             WHERE id = $1",
        )
        .bind(id)
        .bind(mins)
        .execute(&lab.pool)
        .await
        .unwrap();
    }

    let mut seen = Vec::new();
    for _ in 0..3 {
        let ready = runs::callable(&lab.pool, "node").await.unwrap();
        let mut chosen = None;
        for (run, _) in &ready {
            if let Some(taken) = lab.take(run.id).await.unwrap().into_iter().next() {
                chosen = Some(taken);
                break;
            }
        }
        let held = chosen.expect("one run takes the single seat");
        for (other, _) in &ready {
            if other.id != held.id {
                assert!(lab.take(other.id).await.unwrap().is_empty());
            }
        }
        seen.push(held.id);
        lab.report(&held, pending.clone()).await;
    }
    assert_eq!(seen, [r_p1_a.id, r_p1_b.id, r_p0.id]);

    let new_p1 = add_priority_item(&lab.pool, "code", "new-p1", "1").await;
    let new_p0 = add_priority_item(&lab.pool, "code", "new-p0", "0").await;
    let r_new_p1 = lab.plan(new_p1).await.1.remove(0);
    let r_new_p0 = lab.plan(new_p0).await.1.remove(0);

    let mut mixed = Vec::new();
    for _ in 0..5 {
        let (run, _) = runs::callable(&lab.pool, "node").await.unwrap().remove(0);
        let held = lab.take(run.id).await.unwrap().remove(0);
        mixed.push(held.id);
        let report = if held.id == r_new_p0.id || held.id == r_new_p1.id {
            made(json!({"done": 1}))
        } else {
            pending.clone()
        };
        lab.report(&held, report).await;
    }
    assert_eq!(
        mixed,
        [r_p1_a.id, r_p1_b.id, r_p0.id, r_new_p0.id, r_new_p1.id]
    );

    sqlx::query(
        "UPDATE stage_runs
         SET reserved_at = clock_timestamp() - interval '10 minutes',
             check_after = clock_timestamp() - interval '10 seconds'
         WHERE id = $1",
    )
    .bind(r_p0.id)
    .execute(&lab.pool)
    .await
    .unwrap();
    let waiter = add_priority_item(&lab.pool, "code", "waiter", "1").await;
    let r_waiter = lab.plan(waiter).await.1.remove(0);
    sqlx::query(
        "UPDATE stage_runs
         SET reserved_at = clock_timestamp() - interval '30 seconds'
         WHERE id = $1",
    )
    .bind(r_waiter.id)
    .execute(&lab.pool)
    .await
    .unwrap();
    session_seat::keep_stage_place(&lab.pool, r_waiter.id)
        .await
        .unwrap();
    assert!(lab.take(r_p0.id).await.unwrap().is_empty());
    let held_waiter = lab.take(r_waiter.id).await.unwrap().remove(0);
    lab.report(&held_waiter, made(json!({"done": 1}))).await;

    sqlx::query(
        "UPDATE stage_runs
         SET check_after = clock_timestamp() - interval '20 seconds'
         WHERE id = $1",
    )
    .bind(r_p1_a.id)
    .execute(&lab.pool)
    .await
    .unwrap();
    session_seat::keep_stage_place(&lab.pool, r_p1_a.id)
        .await
        .unwrap();
    let late = add_priority_item(&lab.pool, "code", "late", "0").await;
    let r_late = lab.plan(late).await.1.remove(0);
    assert!(lab.take(r_late.id).await.unwrap().is_empty());
    let held_p1_a = lab.take(r_p1_a.id).await.unwrap().remove(0);
    assert!(held_p1_a.evidence["waiting_until"].is_null());
    lab.report(&held_p1_a, made(json!({"done": 1}))).await;
    let held_late = lab.take(r_late.id).await.unwrap().remove(0);
    lab.report(&held_late, made(json!({"done": 1}))).await;

    for id in [r_p0.id, r_p1_b.id] {
        let held = lab.take(id).await.unwrap().remove(0);
        lab.report(&held, made(json!({"done": 1}))).await;
    }

    lab.workspaces
        .get_mut("lab")
        .unwrap()
        .tools
        .get_mut("batch")
        .unwrap()
        .batch_max = Some(2);
    lab.project("batched", "batched").await;
    sqlx::query("UPDATE projects SET max_active_items = 9 WHERE id = 'batched'")
        .execute(&lab.pool)
        .await
        .unwrap();
    let later = json!({"status": "pending", "started": false, "check_after_s": 600});
    let mut b_ids = Vec::new();
    for (id, priority) in [("bp0", "0"), ("bp1-a", "1"), ("bp1-b", "1")] {
        let uid = add_priority_item(&lab.pool, "batched", id, priority).await;
        let run = lab.plan(uid).await.1.remove(0);
        let taken = lab.take(run.id).await.unwrap().remove(0);
        lab.report(&taken, later.clone()).await;
        b_ids.push(run.id);
    }
    let [b_p0, b_p1_a, b_p1_b] = [b_ids[0], b_ids[1], b_ids[2]];
    for (id, mins) in [(b_p1_a, 3_i32), (b_p1_b, 2_i32), (b_p0, 1_i32)] {
        sqlx::query(
            "UPDATE stage_runs
             SET check_after = clock_timestamp() - make_interval(mins => $2)
             WHERE id = $1",
        )
        .bind(id)
        .bind(mins)
        .execute(&lab.pool)
        .await
        .unwrap();
    }
    let batch = lab.take(b_p1_a).await.unwrap();
    let picked: std::collections::BTreeSet<Uuid> = batch.iter().map(|run| run.id).collect();
    assert_eq!(picked, std::collections::BTreeSet::from([b_p1_a, b_p1_b]));
    lab.close().await;
}
