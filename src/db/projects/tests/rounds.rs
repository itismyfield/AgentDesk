use super::*;

async fn answer(lab: &Lab, run: &Run, key: &str) {
    let chosen = choose(&lab.pool, &lab.workspaces, run.id, key, None, ME).await;
    assert!(chosen.unwrap().0);
}

async fn unstarted(lab: &Lab, run: &Run) {
    let later = json!({"status": "pending", "started": false, "check_after_s": 0});
    lab.report(run, later).await;
}

async fn gone(lab: &Lab, run: &Run, outcome: Outcome) {
    let refused = lab.take(run.id).await.unwrap_err();
    assert_eq!(reason(&refused), "run_not_ready");
    let run = get(&lab.pool, run.id).await.unwrap();
    assert_eq!(run.outcome, Some(outcome));
}

async fn loses_its_place(lab: &Lab, run: &Run, late: bool, change: impl Future<Output = ()>) {
    if !late {
        unstarted(lab, run).await;
    }
    change.await;
    if late {
        unstarted(lab, run).await;
    }
    gone(lab, run, Outcome::NotStarted).await;
}

async fn send_over(lab: &Lab, id: &str) {
    let wanted = Move {
        to_project: "to".to_owned(),
        expected_revision: Some(lab.view("from", id).await.item.revision),
        reason: "시험".to_owned(),
        ..Move::default()
    };
    let moved = transfer(&lab.pool, &lab.workspaces, ("from", id), &wanted, ME).await;
    moved.unwrap();
}

#[tokio::test]
async fn an_accepted_result_that_is_sent_back_keeps_its_approval_on_record_pg() {
    let lab = Lab::new().await;
    lab.project("doc", "checked").await;
    let uid = lab.add("doc", "a", &[]).await.unwrap().uid;
    lab.finish(uid, "make", "", made(json!({"doc": 1}))).await;
    let low = json!({"status": "ok", "measures": {"score": 1}});
    lab.finish(uid, "check", "", low).await;
    let ask = lab.open(uid, "make", "").await.remove(0);
    let options = &ask.input.ask.as_ref().unwrap().options;
    let accept = options[0].key.clone().unwrap();
    answer(&lab, &ask, &accept).await;
    let made = lab.runs(uid).await.remove(0);
    assert_eq!((made.accepted_by, made.revoked_at), (Some(ask.id), None));
    assert!(lab.view("doc", "a").await.item.released_at.is_some());
    let redo = Action::Redo {
        stage: "make".to_owned(),
        key: String::new(),
        reason: "다시".to_owned(),
    };
    act(&lab.pool, &lab.workspaces, ("doc", "a"), &redo, ME)
        .await
        .unwrap();
    let made = lab.runs(uid).await.remove(0);
    assert_eq!(
        (made.accepted_by, made.revoked_at.is_some()),
        (Some(ask.id), true)
    );
    lab.plan(uid).await;
    let open = lab.open(uid, "make", "").await;
    assert_eq!((open.len(), open[0].attempt), (1, 3));
    lab.close().await;
}

#[tokio::test]
async fn a_failed_scene_is_the_only_one_made_again_pg() {
    let lab = Lab::new().await;
    lab.project("film", "video").await;
    let uid = lab.add("film", "ep", &[]).await.unwrap().uid;
    lab.finish(uid, "story", "", made(scenes())).await;
    for key in SCENES {
        lab.finish(uid, "clip", key, made(json!({"clip": key})))
            .await;
    }
    let failed =
        json!({"status": "failed", "failures": [{"class": "default", "reasons": ["잡음"]}]});
    lab.finish(uid, "voice", "s01", failed).await;
    lab.finish(uid, "voice", "s02", made(json!({"voice": 2})))
        .await;
    lab.finish(uid, "voice", "s01", made(json!({"voice": 1})))
        .await;
    lab.finish(uid, "join", "", made(json!({"video": 1}))).await;
    let count = |runs: &[Run], stage| runs.iter().filter(|run| run.stage_id == stage).count();
    let runs = lab.runs(uid).await;
    let counts = ["story", "clip", "voice", "join"].map(|stage| count(&runs, stage));
    assert_eq!(counts, [1, 2, 3, 1]);
    assert_eq!(lab.view("film", "ep").await.item.status, ItemStatus::Done);
    lab.close().await;
}

#[tokio::test]
async fn one_triage_stands_beside_a_stuck_run_and_asks_people_once_pg() {
    let lab = Lab::new().await;
    lab.project("code", "batched").await;
    let uid = lab.add("code", "a", &[]).await.unwrap().uid;
    let stuck = lab.start(uid, "land", "").await;
    lab.report(&stuck, json!({"status": "exception", "reason": "모름"}))
        .await;
    lab.plan(uid).await;
    lab.plan(uid).await;
    let open = lab.open(uid, "land", "").await;
    assert_eq!(open.len(), 2);
    assert_eq!(open[1].target_run_id, Some(stuck.id));
    for (kind, target) in [("work", None), ("triage", Some(stuck.id))] {
        let forced = sqlx::query(
            "INSERT INTO stage_runs (id, item_uid, pipeline_revision_id, stage_id, attempt, kind,
                 target_run_id, owner, input_digest, input, executor, control_epoch, state)
             SELECT $1, item_uid, pipeline_revision_id, stage_id, 99, $2, $3, owner, 'x', input,
                 executor, control_epoch, 'reserved' FROM stage_runs WHERE id = $4",
        );
        let forced = forced
            .bind(Uuid::new_v4())
            .bind(kind)
            .bind(target)
            .bind(stuck.id);
        let refused = forced.execute(&lab.pool).await.unwrap_err();
        assert!(refused.as_database_error().unwrap().is_unique_violation());
    }
    answer(&lab, &open[1], "retry").await;
    assert_eq!(lab.plan(uid).await.0.cancel, [stuck.id]);
    lab.close().await;
}

#[tokio::test]
async fn a_paid_stage_starts_only_under_a_confirmed_cap_pg() {
    let lab = Lab::new().await;
    lab.project("art", "paid").await;
    let first = lab.add("art", "a", &[]).await.unwrap().uid;
    assert_eq!(lab.plan(first).await.1[0].stage_id, "$budget");
    assert!(lab.open(first, "paint", "").await.is_empty());
    let ask = lab.open(first, "$budget", "").await.remove(0);
    answer(&lab, &ask, "project").await;
    let project = find(&mut lab.pool.acquire().await.unwrap(), "art").await;
    assert_eq!(project.unwrap().paid_cap_usd, Some(10.0));
    let second = lab.add("art", "b", &[]).await.unwrap().uid;
    for uid in [first, second] {
        let runs = lab.plan(uid).await.1;
        assert_eq!((runs.len(), runs[0].estimate_usd), (1, Some(2.0)));
    }
    let run = lab.start(first, "paint", "").await;
    lab.report(&run, made(json!({"image": 1}))).await;
    assert_eq!(lab.view("art", "a").await.spent_usd, 2.0);
    lab.close().await;
}

#[tokio::test]
async fn review_budget_pg() {
    let lab = Lab::new().await;
    for id in ["from", "to"] {
        lab.project(id, "paid").await;
    }
    for (id, choice, next) in [("all", "project", "$budget"), ("one", "item", "paint")] {
        let uid = lab.add("from", id, &[]).await.unwrap().uid;
        let asked = lab.plan(uid).await.1.remove(0);
        send_over(&lab, id).await;
        answer(&lab, &asked, choice).await;
        let project = find(&mut lab.pool.acquire().await.unwrap(), "to").await;
        assert_eq!(project.unwrap().paid_cap_usd, None);
        lab.plan(uid).await;
        let mut runs = lab.runs(uid).await;
        runs.retain(Run::open);
        assert_eq!((runs.len(), &*runs[0].stage_id), (1, next));
    }
    let other = lab.add("to", "other", &[]).await.unwrap().uid;
    assert_eq!(lab.plan(other).await.1[0].stage_id, "$budget");
    lab.close().await;
}

async fn a_predecessor_added_to_a_waiting_run(late: bool) {
    let lab = Lab::new().await;
    lab.project("code", "batched").await;
    let first = lab.add("code", "first", &[]).await.unwrap().uid;
    let uid = lab.add("code", "a", &[]).await.unwrap().uid;
    let run = lab.start(uid, "land", "").await;
    let needs = json!({"depends_on": ["first"]});
    let needs = needs.as_object().unwrap().clone();
    let patch = async {
        let revision = lab.view("code", "a").await.item.revision;
        control::patch(
            &lab.pool,
            &lab.workspaces,
            ("code", "a"),
            revision,
            needs,
            ME,
        )
        .await
        .unwrap();
    };
    loses_its_place(&lab, &run, late, patch).await;
    assert!(lab.plan(uid).await.1.is_empty());
    lab.finish(first, "land", "", made(json!({"pr": 1}))).await;
    assert_eq!(lab.plan(uid).await.1.len(), 1);
    lab.close().await;
}

#[tokio::test]
async fn review_dependency_pg() {
    a_predecessor_added_to_a_waiting_run(false).await;
}

#[tokio::test]
async fn review_dependency_late_pg() {
    a_predecessor_added_to_a_waiting_run(true).await;
}

#[tokio::test]
async fn review_cancel_pg() {
    let lab = Lab::new().await;
    lab.project("code", "batched").await;
    let why = || "시험".to_owned();
    let cancel = Action::Cancel { reason: why() };
    let reopen = Action::Reopen { reason: why() };
    let turn = |id, action| act(&lab.pool, &lab.workspaces, ("code", id), action, ME);
    let busy = lab.add("code", "busy", &[]).await.unwrap().uid;
    let run = lab.start(busy, "land", "").await;
    turn("busy", &cancel).await.unwrap();
    lab.report(&run, json!({"status": "pending", "check_after_s": 0}))
        .await;
    assert_eq!(lab.take(run.id).await.unwrap()[0].id, run.id);
    lab.report(&run, made(json!({"pr": 1}))).await;

    let uid = lab.add("code", "a", &[]).await.unwrap().uid;
    let run = lab.start(uid, "land", "").await;
    turn("a", &cancel).await.unwrap();
    unstarted(&lab, &run).await;
    gone(&lab, &run, Outcome::Cancelled).await;
    assert!(lab.plan(uid).await.1.is_empty());
    turn("a", &reopen).await.unwrap();
    assert_eq!(lab.plan(uid).await.1.len(), 1);
    lab.close().await;
}

async fn a_waiting_paid_run_sent_over(late: bool) {
    let lab = Lab::new().await;
    for id in ["from", "to"] {
        lab.project(id, "paid").await;
    }
    let uid = lab.add("from", "a", &[]).await.unwrap().uid;
    let asked = lab.plan(uid).await.1.remove(0);
    answer(&lab, &asked, "project").await;
    let run = lab.start(uid, "paint", "").await;
    loses_its_place(&lab, &run, late, send_over(&lab, "a")).await;
    lab.plan(uid).await;
    assert!(lab.open(uid, "paint", "").await.is_empty());
    let asked = lab.open(uid, "$budget", "").await.remove(0);
    answer(&lab, &asked, "project").await;
    assert_eq!(lab.plan(uid).await.1[0].stage_id, "paint");
    lab.close().await;
}

#[tokio::test]
async fn review_budget_deferred_pg() {
    a_waiting_paid_run_sent_over(false).await;
}

#[tokio::test]
async fn review_budget_deferred_late_pg() {
    a_waiting_paid_run_sent_over(true).await;
}

#[tokio::test]
async fn pending_agent_names_the_user_and_keeps_the_wait_clock_pg() {
    let lab = Lab::new().await;
    lab.project("code", "reviewed").await;
    let uid = lab.add("code", "fix", &[]).await.unwrap().uid;
    lab.finish(uid, "make", "", made(json!({"doc": 1}))).await;
    let review = lab.start(uid, "review", "").await;
    let pending = async |reason: &str| {
        let report = json!({"status":"pending","reason":reason,"check_after_s":600});
        assert!(lab.report(&review, report).await.0);
        let mut conn = lab.pool.acquire().await.unwrap();
        let cards = board::items(&mut conn, "code", board::ItemFilter::default(), None, 1)
            .await
            .unwrap();
        json!(cards[0].1)
    };
    let testing = pending("시험 결과 대기").await;
    assert_eq!(testing["phases"][0]["kind"], "result");
    let user = pending("사용자 답변 대기").await;
    assert_eq!(user["phases"][0]["kind"], "user_reply");
    assert_eq!(user["pending"]["text"], "사용자의 답변을 기다려요");
    assert_ne!(testing["stage_entered_at"], user["stage_entered_at"]);
    let again = pending("사용자의 답을 기다리는 중입니다").await;
    assert_eq!(again["stage_entered_at"], user["stage_entered_at"]);
    assert_eq!(
        pending("사용자 답변 완료, 시험 결과 대기").await["phases"][0]["kind"],
        "result"
    );
    lab.close().await;
}

#[tokio::test]
async fn review_history_explains_failed_checks_and_replaced_inputs_pg() {
    let lab = Lab::new().await;
    lab.project("code", "reviewed").await;
    let uid = lab.add("code", "fix", &[]).await.unwrap().uid;
    let marks =
        |pass| json!({"status":"ok","criteria":[{"id":"done","pass":pass,"reason":"시간 초기화"}]});
    lab.finish(uid, "make", "", made(json!({"doc": 1}))).await;
    let idle = lab.start(uid, "review", "").await;
    unstarted(&lab, &idle).await;
    lab.finish(uid, "review", "", marks(false)).await;
    lab.finish(uid, "make", "", made(json!({"doc": 2}))).await;
    lab.finish(uid, "review", "", marks(true)).await;
    let conflict =
        json!({"status":"failed","failures":[{"class":"conflict","reasons":["main과 충돌"]}]});
    lab.finish(uid, "merge", "", conflict).await;
    lab.finish(uid, "make", "", made(json!({"doc": 3}))).await;
    lab.finish(uid, "review", "", marks(true)).await;
    let item = lab.view("code", "fix").await;
    let review = item
        .stages
        .iter()
        .find(|stage| stage.id == "review")
        .unwrap();
    assert_eq!(review.attempt, 3);
    assert_eq!(review.state, "passed");
    assert_eq!(review.retry_reasons, ["done: 시간 초기화", "main과 충돌"]);
    lab.close().await;
}

#[tokio::test]
async fn a_judge_answers_for_what_it_let_through_pg() {
    let lab = Lab::new().await;
    lab.project("code", "reviewed").await;
    let marks = |pass: bool| json!({"status": "ok", "criteria": [{"id": "done", "pass": pass, "reason": "근거"}]});
    let conflict =
        json!({"status": "failed", "failures": [{"class": "conflict", "reasons": ["충돌"]}]});
    let redo = async |id: &str| {
        let (stage, key, reason) = ("make".to_owned(), String::new(), "다시 열림".to_owned());
        let redo = Action::Redo { stage, key, reason };
        let redone = act(&lab.pool, &lab.workspaces, ("code", id), &redo, ME).await;
        redone.unwrap();
    };
    let uid = lab.add("code", "a", &[]).await.unwrap().uid;
    for (round, verified) in [None, Some(false), Some(true), Some(true)]
        .into_iter()
        .enumerate()
    {
        lab.finish(uid, "make", "", made(json!({"doc": round})))
            .await;
        lab.finish(uid, "review", "", marks(true)).await;
        let Some(pass) = verified else {
            lab.finish(uid, "merge", "", conflict.clone()).await;
            continue;
        };
        lab.finish(uid, "merge", "", made(json!({"main": round})))
            .await;
        lab.finish(uid, "verify", "", marks(pass)).await;
        if pass {
            assert_eq!(lab.view("code", "a").await.item.status, ItemStatus::Done);
            redo("a").await;
        }
    }
    let uid = lab.add("code", "b", &[]).await.unwrap().uid;
    lab.finish(uid, "make", "", made(json!({"doc": 1}))).await;
    lab.finish(uid, "review", "", marks(true)).await;
    redo("b").await;
    let report = json!(evals::report(&lab.pool, "code").await.unwrap());
    assert_eq!(
        report["overruled"],
        json!([
            {"stage": "review", "accepted": 0, "redone": 1, "missed": 1},
            {"stage": "verify", "accepted": 0, "redone": 1, "missed": 0},
        ])
    );
    lab.close().await;
}
