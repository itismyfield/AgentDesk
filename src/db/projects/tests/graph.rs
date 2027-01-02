use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn items_added_at_once_are_all_kept_and_wait_for_their_predecessor_pg() {
    let lab = Lab::new().await;
    lab.project("code", "batched").await;
    let first = lab.add("code", "first", &[]).await.unwrap();
    let ids: Vec<_> = (0..20).map(|index| format!("n{index:02}")).collect();
    let adds = ids.iter().map(|id| lab.add("code", id, &["first"]));
    for added in futures::future::join_all(adds).await {
        assert_eq!(added.unwrap().status, ItemStatus::Waiting);
    }
    let cycle = json!({"depends_on": ["n00"]}).as_object().unwrap().clone();
    let refused = control::patch(&lab.pool, &lab.workspaces, ("code", "first"), 1, cycle, ME).await;
    assert_eq!(reason(&refused.unwrap_err()), "dependency_cycle");
    assert!(lab.plan(first.uid).await.0.reserved.len() == 1);
    lab.finish(first.uid, "land", "", made(json!({"pr": 1})))
        .await;
    let mut conn = lab.pool.acquire().await.unwrap();
    let all = items::all(&mut conn, "code", None).await.unwrap();
    drop(conn);
    let ready = all.iter().filter(|item| item.status == ItemStatus::Ready);
    assert_eq!((all.len(), ready.count()), (21, 20));
    lab.close().await;
}

#[tokio::test]
async fn a_running_item_moves_whole_or_not_at_all_pg() {
    let lab = Lab::new().await;
    for id in ["from", "to"] {
        lab.project(id, "checked").await;
    }
    let first = lab.add("from", "first", &[]).await.unwrap();
    lab.finish(first.uid, "make", "", made(json!({"doc": 1})))
        .await;
    lab.add("from", "second", &["first"]).await.unwrap();
    lab.add("from", "third", &["second"]).await.unwrap();
    let running = lab.start(first.uid, "check", "").await;
    let revision = lab.view("from", "first").await.item.revision;
    let go = |with: &[&str], dry_run| {
        let wanted = Move {
            to_project: "to".to_owned(),
            with: with.iter().map(|id| id.to_string()).collect(),
            expected_revision: Some(revision),
            reason: "시험".to_owned(),
            dry_run,
            ..Move::default()
        };
        let (pool, workspaces) = (&lab.pool, &lab.workspaces);
        async move { transfer(pool, workspaces, ("from", "first"), &wanted, ME).await }
    };
    let refused = go(&[], false).await.unwrap_err();
    assert_eq!(reason(&refused), "dependency_split");
    assert_eq!(
        refused.context["suggested_with"],
        json!(["second", "third"])
    );
    let halt = StopMode::Finish;
    stop(&lab.pool, &lab.workspaces, "to", halt, ME, "시험")
        .await
        .unwrap();
    let refused = go(&["second", "third"], false).await.unwrap_err();
    assert_eq!(reason(&refused), "target_stopped");
    resume(&lab.pool, "to", ME, "시험").await.unwrap();
    assert!(go(&["second", "third"], true).await.unwrap().dry_run);
    assert_eq!(lab.view("from", "first").await.item.uid, first.uid);
    go(&["second", "third"], false).await.unwrap();
    assert_eq!(lab.view("to", "second").await.depends_on, ["first"]);
    let pass = json!({"status": "ok", "measures": {"score": 9}});
    assert!(lab.report(&running, pass).await.0);
    let moved = lab.view("to", "first").await;
    assert_eq!(moved.item.board_stage, "ship");
    assert_eq!(
        lab.view("to", "second").await.item.status,
        ItemStatus::Ready
    );
    assert_eq!(lab.start(first.uid, "ship", "").await.control_epoch, 3);
    for (project, kind) in [("from", "items_moved_out"), ("to", "items_moved_in")] {
        assert_eq!(lab.events(project, kind).await.len(), 1);
    }
    lab.close().await;
}

#[tokio::test]
async fn a_started_item_keeps_what_it_started_with_until_repinned_pg() {
    let lab = Lab::new().await;
    lab.project("doc", "checked").await;
    let uid = lab.add("doc", "a", &[]).await.unwrap().uid;
    lab.finish(uid, "make", "", made(json!({"doc": 1}))).await;
    let mut edited = lab.pipelines["checked"].clone();
    edited["stages"][1]["pass"][0]["value"] = json!(7);
    pipelines::save(
        &lab.pool,
        "doc",
        (1, false),
        &edited,
        ME,
        "합격선",
        &lab.workspaces,
    )
    .await
    .unwrap();
    let body = json!({"body": "새 본문"}).as_object().unwrap().clone();
    let revision = lab.view("doc", "a").await.item.revision;
    control::patch(&lab.pool, &lab.workspaces, ("doc", "a"), revision, body, ME)
        .await
        .unwrap();
    let old = lab.view("doc", "a").await.item;
    assert_eq!(old.pinned_spec.unwrap().body, "본문");
    let run = lab.start(uid, "check", "").await;
    assert_eq!(Some(run.pipeline_revision_id), old.pipeline_revision_id);
    let plan = repin(
        &lab.pool,
        &lab.workspaces,
        ("doc", "a"),
        None,
        ME,
        "새 기준",
    )
    .await;
    assert_eq!(plan.unwrap().cancel, [run.id]);
    let new = lab.view("doc", "a").await;
    assert_eq!(new.item.pinned_spec.unwrap().body, "새 본문");
    assert_ne!(new.item.pipeline_revision_id, old.pipeline_revision_id);
    let fresh = lab.add("doc", "b", &[]).await.unwrap().uid;
    let started = lab.start(fresh, "make", "").await;
    assert_eq!(
        Some(started.pipeline_revision_id),
        new.item.pipeline_revision_id
    );
    let makes = lab.runs(uid).await;
    let makes = makes.iter().filter(|run| run.stage_id == "make");
    assert_eq!(makes.count(), 1);
    for revision in [2, 3] {
        edited["stages"][1]["pass"][0]["value"] = json!(revision + 10);
        pipelines::save(
            &lab.pool,
            "doc",
            (revision, false),
            &edited,
            ME,
            "갱신",
            &lab.workspaces,
        )
        .await
        .unwrap();
    }
    let drop_rev =
        "DELETE FROM project_pipeline_revisions WHERE project_id = 'doc' AND revision = $1";
    let pruned = sqlx::query(drop_rev)
        .bind(3_i64)
        .execute(&lab.pool)
        .await
        .unwrap();
    assert_eq!(pruned.rows_affected(), 1);
    let protected = sqlx::query(drop_rev)
        .bind(1_i64)
        .execute(&lab.pool)
        .await
        .unwrap_err();
    assert!(
        protected
            .as_database_error()
            .is_some_and(|e| e.is_foreign_key_violation())
    );
    let history = lab.runs(uid).await;
    assert!(
        history
            .iter()
            .any(|r| r.id == run.id && r.pipeline_revision_id == old.pipeline_revision_id.unwrap())
    );
    lab.close().await;
}

#[tokio::test]
async fn a_predecessor_moved_along_stays_attached_in_either_uid_order_pg() {
    let lab = Lab::new().await;
    for (round, uids) in [[1, 2], [12, 11]].into_iter().enumerate() {
        let (from, to) = (format!("src{round}"), format!("dst{round}"));
        lab.project(&from, "batched").await;
        lab.project(&to, "batched").await;
        lab.add(&to, "extra", &[]).await.unwrap();
        for (id, uid) in ["b", "a"].into_iter().zip(uids) {
            let made = lab.add(&from, id, &[]).await.unwrap();
            sqlx::query("UPDATE project_items SET uid = $1 WHERE uid = $2")
                .bind(Uuid::from_u128(uid))
                .bind(made.uid)
                .execute(&lab.pool)
                .await
                .unwrap();
        }
        let needs = json!({"depends_on": ["a"]}).as_object().unwrap().clone();
        let at = (&*from, "b");
        control::patch(&lab.pool, &lab.workspaces, at, 1, needs, ME)
            .await
            .unwrap();
        for dry_run in [true, false] {
            let wanted = Move {
                to_project: to.clone(),
                with: vec!["a".to_owned()],
                depends_on: vec!["extra".to_owned()],
                required_results: Default::default(),
                expected_revision: Some(2),
                reason: "시험".to_owned(),
                dry_run,
            };
            let moved = transfer(&lab.pool, &lab.workspaces, at, &wanted, ME).await;
            assert_eq!(moved.unwrap().items, ["a", "b"]);
        }
        assert_eq!(lab.view(&to, "b").await.depends_on, ["a", "extra"]);
    }
    lab.close().await;
}

#[tokio::test]
async fn a_new_unmet_predecessor_takes_back_a_reservation_but_not_a_running_run_pg() {
    let lab = Lab::new().await;
    lab.project("film", "video").await;
    lab.add("film", "first", &[]).await.unwrap();
    let later = lab.add("film", "later", &[]).await.unwrap().uid;
    let reserved = lab.plan(later).await.1.remove(0);
    let busy = lab.add("film", "busy", &[]).await.unwrap().uid;
    let running = lab.start(busy, "story", "").await;
    for id in ["later", "busy"] {
        let needs = json!({"depends_on": ["first"]})
            .as_object()
            .unwrap()
            .clone();
        let revision = lab.view("film", id).await.item.revision;
        control::patch(
            &lab.pool,
            &lab.workspaces,
            ("film", id),
            revision,
            needs,
            ME,
        )
        .await
        .unwrap();
    }
    let taken = get(&lab.pool, reserved.id).await.unwrap().outcome;
    assert_eq!(taken, Some(Outcome::NotStarted));
    let refused = lab.take(reserved.id).await.unwrap_err();
    assert_eq!(reason(&refused), "run_not_ready");
    let kept = get(&lab.pool, running.id).await.unwrap().state;
    assert_eq!(kept, State::Consumed);
    assert!(lab.plan(later).await.0.reserved.is_empty());
    lab.close().await;
}

fn split_definition() -> Value {
    json!({"pipeline": "split", "release_after": "land", "stages": [
        {"id": "design", "name": "설계", "optional": true, "run": {"tool": "write"},
         "outputs": {"items": "data"}},
        {"id": "implement", "name": "구현", "optional": true, "needs": ["design"],
         "run": {"tool": "write"}, "outputs": {"commit": "data"}},
        {"id": "land", "name": "머지", "optional": true, "needs": ["implement"],
         "run": {"tool": "merge"}, "outputs": {"main": "data"}},
        {"id": "close", "name": "이슈 닫기", "needs": ["land"],
         "run": {"tool": "join"}, "outputs": {"done": "data"}}]})
}

fn part(id: &str, rules: &[u8], needs: &[&str]) -> Value {
    let rules: Vec<_> = rules
        .iter()
        .map(|n| json!({"id": format!("dod-{n}"), "text": format!("기준 {n}")}))
        .collect();
    let results = needs.iter().map(|need| (need.to_string(), json!("결과")));
    json!({"id": id, "title": format!("{id} 일"), "acceptance": rules, "depends_on": needs,
           "required_results": serde_json::Map::from_iter(results),
           "input": {"target_files": [format!("src/{id}.rs")]}})
}

impl Lab {
    async fn splitting(rules: u8) -> (Self, Uuid) {
        let mut lab = Self::new().await;
        lab.pipelines["split"] = split_definition();
        lab.project("code", "split").await;
        let rules: Vec<_> = (1..=rules)
            .map(|n| json!({"id": format!("dod-{n}"), "text": format!("기준 {n}")}))
            .collect();
        let big = json!({"id": "big", "title": "큰 일", "priority": "1", "acceptance": rules,
                         "repo": "owner/repo", "issue_number": 7});
        let big = serde_json::from_value(big).unwrap();
        let big = items::create(&lab.pool, "code", big, ME).await.unwrap();
        (lab, big.uid)
    }

    async fn names(&self) -> Vec<(String, ItemStatus)> {
        let mut conn = self.pool.acquire().await.unwrap();
        let all = items::all(&mut conn, "code", None).await.unwrap();
        let mut all: Vec<_> = all.into_iter().map(|by| (by.id, by.status)).collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_split_is_made_once_however_often_it_is_reported_or_planned_pg() {
    let (lab, big) = Lab::splitting(2).await;
    let run = lab.start(big, "design", "").await;
    let report = made(json!({"items": [part("a", &[1], &[]), part("b", &[2], &["a"])]}));
    assert!(lab.report(&run, report.clone()).await.0);
    assert!(!lab.report(&run, report).await.0);
    assert_eq!(lab.names().await.len(), 1);
    futures::future::join_all((0..4).map(|_| lab.plan(big))).await;
    for _ in 0..2 {
        assert!(lab.plan(big).await.0.reserved.is_empty());
    }
    let kept = [
        ("big".to_owned(), ItemStatus::Running),
        ("big-a".to_owned(), ItemStatus::Ready),
        ("big-b".to_owned(), ItemStatus::Waiting),
    ];
    assert_eq!(lab.names().await, kept);
    lab.close().await;
}

#[tokio::test]
async fn a_split_that_cannot_be_made_leaves_no_item_and_designs_again_pg() {
    let (lab, big) = Lab::splitting(2).await;
    let list = json!({"items": [part("a", &[1], &[]), part("b", &[2], &["a"])]});
    lab.finish(big, "design", "", made(list.clone())).await;
    lab.add("code", "big-b", &[]).await.unwrap();
    let (plan, runs) = lab.plan(big).await;
    assert_eq!(plan.reserved.len(), 1);
    assert!(runs[0].at("design", ""));
    let names = lab.names().await;
    assert_eq!(
        names.iter().map(|by| &*by.0).collect::<Vec<_>>(),
        ["big", "big-b"]
    );
    let failed = lab.runs(big).await.remove(0);
    assert_eq!(failed.outcome, Some(Outcome::Rejected));
    let why = &failed.failures.unwrap()[0].reasons[0];
    assert!(
        why.contains("b 일감이 이미 있어요. 다른 id를 쓰세요."),
        "{why}"
    );
    lab.close().await;
}

#[tokio::test]
async fn an_empty_split_goes_on_to_build_in_the_same_item_pg() {
    let (lab, big) = Lab::splitting(2).await;
    lab.finish(big, "design", "", made(json!({"items": []})))
        .await;
    let (_, runs) = lab.plan(big).await;
    assert!(runs[0].at("implement", ""));
    assert_eq!(lab.names().await.len(), 1);
    lab.close().await;
}

#[tokio::test]
async fn a_second_split_asks_only_for_what_is_left_and_revives_a_cancelled_item_pg() {
    let (lab, big) = Lab::splitting(3).await;
    let list =
        json!({"items": [part("a", &[1], &[]), part("b", &[2], &["a"]), part("c", &[3], &[])]});
    lab.finish(big, "design", "", made(list)).await;
    lab.plan(big).await;
    let uid = async |id: &str| lab.view("code", id).await.item.uid;
    let (a, b, c) = (uid("big-a").await, uid("big-b").await, uid("big-c").await);
    let build = async |item: Uuid| {
        for (stage, output) in [("implement", "commit"), ("land", "main"), ("close", "done")] {
            lab.finish(item, stage, "", made(json!({output: 1}))).await;
        }
    };
    build(c).await;
    let stop = Action::Cancel {
        reason: "그만".to_owned(),
    };
    act(&lab.pool, &lab.workspaces, ("code", "big-a"), &stop, ME)
        .await
        .unwrap();
    for _ in 0..2 {
        lab.plan(big).await;
    }
    let asked = lab.runs(big).await;
    let asked: Vec<_> = asked
        .iter()
        .filter(|run| run.kind == crate::domain::pipeline::Kind::Ask)
        .collect();
    assert_eq!(asked.len(), 1);
    runs::choose(&lab.pool, &lab.workspaces, asked[0].id, "go", None, ME)
        .await
        .unwrap();
    assert!(
        lab.runs(big)
            .await
            .iter()
            .all(|run| run.kind != crate::domain::pipeline::Kind::Work || run.stage_id != "close")
    );
    let design = lab.start(big, "design", "").await;
    let told = lab
        .runs(big)
        .await
        .into_iter()
        .filter_map(|run| run.failures);
    let told: Vec<_> = told.flatten().flat_map(|by| by.reasons).collect();
    assert!(
        told.iter().any(|why| why.contains(
            "남은 완료 기준: dod-1
"
        )),
        "{told:?}"
    );
    let offer = async |items: Value| {
        let token = design.evidence["token"].as_str();
        let token = runs::Submission::Token(token);
        let (pool, spaces, list) = (&lab.pool, &lab.workspaces, made(json!({"items": items})));
        submit(
            pool,
            spaces,
            design.id,
            token,
            &list,
            ME,
            (clean_review, async |_, _| None),
        )
        .await
    };
    let refused = offer(json!([part("d", &[3], &[])])).await.unwrap_err();
    assert_eq!(reason(&refused), "items_invalid");
    let text = &refused.message;
    assert!(
        text.contains("이슈의 완료 기준 dod-1를 맡은 일감이 없어요."),
        "{text}"
    );
    assert!(
        text.contains("완료 기준 dod-3를 c, d가 같이 맡았어요."),
        "{text}"
    );
    assert!(
        text.contains("b 일감이 취소한 a 일감을 기다려요."),
        "{text}"
    );
    let taken = offer(json!([part("a", &[1], &[]), part("c", &[], &[])])).await;
    let text = taken.unwrap_err().message;
    assert!(
        text.contains("c 일감이 이미 있어요. 다른 id를 쓰세요."),
        "{text}"
    );
    let mut fresh = part("a", &[1], &[]);
    fresh["title"] = json!("다시 맡긴 일");
    assert!(offer(json!([fresh])).await.unwrap().0);
    lab.plan(big).await;
    let back = lab.view("code", "big-a").await;
    assert_eq!((back.item.uid, &*back.item.title), (a, "다시 맡긴 일"));
    assert!(!matches!(
        back.item.status,
        ItemStatus::Cancelled | ItemStatus::Draft
    ));
    assert_eq!(
        lab.view("code", "big").await.depends_on,
        ["big-a", "big-b", "big-c"]
    );
    assert_eq!(
        lab.view("code", "big-b").await.item.status,
        ItemStatus::Waiting
    );
    build(a).await;
    build(b).await;
    lab.finish(big, "close", "", made(json!({"done": 1}))).await;
    assert_eq!(lab.view("code", "big").await.item.status, ItemStatus::Done);
    lab.close().await;
}

#[tokio::test]
async fn cancelling_a_split_item_cancels_only_its_unfinished_items_pg() {
    let (lab, big) = Lab::splitting(3).await;
    let list =
        json!({"items": [part("a", &[1], &[]), part("b", &[2], &["a"]), part("c", &[3], &[])]});
    lab.finish(big, "design", "", made(list)).await;
    lab.plan(big).await;
    let done = lab.view("code", "big-c").await.item.uid;
    for (stage, output) in [("implement", "commit"), ("land", "main"), ("close", "done")] {
        lab.finish(done, stage, "", made(json!({output: 1}))).await;
    }
    let busy = lab.view("code", "big-a").await.item.uid;
    lab.start(busy, "implement", "").await;
    let action = Action::Cancel {
        reason: "안 해요".to_owned(),
    };
    act(&lab.pool, &lab.workspaces, ("code", "big"), &action, ME)
        .await
        .unwrap();
    let kept = [
        ("big".to_owned(), ItemStatus::Cancelled),
        ("big-a".to_owned(), ItemStatus::Cancelled),
        ("big-b".to_owned(), ItemStatus::Cancelled),
        ("big-c".to_owned(), ItemStatus::Done),
    ];
    assert_eq!(lab.names().await, kept);
    lab.close().await;
}

impl Lab {
    async fn resplitting(&self, big: Uuid, list: Value, stopped: &[&str]) -> Run {
        self.finish(big, "design", "", made(json!({"items": list})))
            .await;
        self.plan(big).await;
        let stop = Action::Cancel {
            reason: "그만".to_owned(),
        };
        for id in stopped {
            act(&self.pool, &self.workspaces, ("code", id), &stop, ME)
                .await
                .unwrap();
        }
        self.plan(big).await;
        let asked = self.runs(big).await;
        let asked = asked
            .iter()
            .find(|run| run.kind == crate::domain::pipeline::Kind::Ask)
            .unwrap();
        choose(&self.pool, &self.workspaces, asked.id, "go", None, ME)
            .await
            .unwrap();
        self.start(big, "design", "").await
    }

    async fn offer(&self, design: &Run, items: Value) -> Result<(bool, Plan)> {
        let token = runs::Submission::Token(design.evidence["token"].as_str());
        let list = made(json!({"items": items}));
        submit(
            &self.pool,
            &self.workspaces,
            design.id,
            token,
            &list,
            ME,
            (clean_review, async |_, paths| Some(paths)),
        )
        .await
    }
}

fn creating(mut part: Value, files: &[&str]) -> Value {
    part["input"]["target_files"] = json!(files);
    part["input"]["new_files"] = json!(files);
    part
}

#[tokio::test]
async fn a_second_split_can_wait_for_an_item_that_is_still_going_pg() {
    let (lab, big) = Lab::splitting(3).await;
    let a = creating(part("a", &[1], &[]), &["src/new.rs"]);
    let b = creating(part("b", &[2], &["a"]), &["src/b.rs"]);
    let c = creating(part("c", &[3], &["b"]), &["src/c.rs"]);
    let design = lab.resplitting(big, json!([a, b, c]), &["big-b"]).await;
    let looped = creating(part("b", &[2], &["c"]), &["src/b.rs"]);
    let refused = lab.offer(&design, json!([looped])).await.unwrap_err();
    let text = &refused.message;
    assert!(text.contains("앞선 일감이 서로를 기다려요."), "{text}");
    let mut again = part("b", &[2], &["a"]);
    again["input"]["target_files"] = json!(["src/new.rs", "src/gone.rs"]);
    let refused = lab.offer(&design, json!([again])).await.unwrap_err();
    let text = &refused.message;
    assert!(
        text.contains("b 일감의 src/gone.rs가 main에 없어요."),
        "{text}"
    );
    assert!(!text.contains("src/new.rs"), "{text}");
    again["input"]["target_files"] = json!(["src/new.rs"]);
    assert!(lab.offer(&design, json!([again])).await.unwrap().0);
    lab.plan(big).await;
    let back = lab.view("code", "big-b").await;
    assert_eq!(back.depends_on, ["big-a"]);
    assert_eq!(back.item.status, ItemStatus::Waiting);
    assert_eq!(
        lab.view("code", "big").await.depends_on,
        ["big-a", "big-b", "big-c"]
    );
    let first = lab.view("code", "big-a").await.item.uid;
    for (stage, output) in [("implement", "commit"), ("land", "main")] {
        lab.finish(first, stage, "", made(json!({output: 1}))).await;
    }
    let back = lab.view("code", "big-b").await;
    assert_eq!(back.item.status, ItemStatus::Ready);
    lab.close().await;
}

#[tokio::test]
async fn a_second_split_can_turn_the_order_of_cancelled_items_around_pg() {
    let (lab, big) = Lab::splitting(3).await;
    let list = json!([
        part("a", &[1], &[]),
        part("b", &[2], &["a"]),
        part("c", &[3], &["b"])
    ]);
    let design = lab.resplitting(big, list, &["big-a", "big-b"]).await;
    let turned = json!([
        creating(part("a", &[1], &["c"]), &["src/a.rs"]),
        creating(part("b", &[2], &[]), &["src/b.rs"])
    ]);
    assert!(lab.offer(&design, turned).await.unwrap().0);
    lab.plan(big).await;
    for (id, needs) in [
        ("big-a", &["big-c"][..]),
        ("big-b", &[]),
        ("big-c", &["big-b"]),
    ] {
        assert_eq!(lab.view("code", id).await.depends_on, needs, "{id}");
    }
    let next = lab.view("code", "big-b").await;
    assert_eq!(next.item.status, ItemStatus::Ready);
    lab.close().await;
}

#[tokio::test]
async fn only_the_split_parent_decides_a_lost_predecessor_pg() {
    let (lab, big) = Lab::splitting(2).await;
    let parts = json!([part("a", &[1], &[]), part("b", &[2], &["a"])]);
    lab.finish(big, "design", "", made(json!({"items": parts})))
        .await;
    lab.plan(big).await;
    let b = lab.view("code", "big-b").await.item.uid;
    let stop = Action::Cancel {
        reason: "취소".to_owned(),
    };
    act(&lab.pool, &lab.workspaces, ("code", "big-a"), &stop, ME)
        .await
        .unwrap();
    lab.plan(big).await;
    lab.plan(b).await;
    let asks = lab.runs(b).await;
    let asking = |run: &&Run| run.open() && run.evidence["hold_review"].is_object();
    let extra = asks.iter().find(asking);
    if let Some(run) = extra {
        choose(&lab.pool, &lab.workspaces, run.id, "go", None, ME)
            .await
            .unwrap();
    }
    assert_eq!(lab.view("code", "big-b").await.depends_on, ["big-a"]);
    assert!(extra.is_none());
    assert!(lab.plan(b).await.0.reserved.is_empty());
    assert_eq!(lab.runs(big).await.iter().filter(asking).count(), 1);
    lab.close().await;
}

#[tokio::test]
async fn a_split_item_still_asks_about_a_lost_item_outside_the_split_pg() {
    let (lab, big) = Lab::splitting(2).await;
    let parts = json!([part("a", &[1], &[]), part("b", &[2], &["a"])]);
    lab.finish(big, "design", "", made(json!({"items": parts})))
        .await;
    lab.plan(big).await;
    lab.add("code", "other", &[]).await.unwrap();
    let b = lab.view("code", "big-b").await.item;
    let mut conn = lab.pool.acquire().await.unwrap();
    let needs = ["big-a".to_owned(), "other".to_owned()];
    items::depend(&mut conn, &b, true, &needs).await.unwrap();
    drop(conn);
    let stop = Action::Cancel {
        reason: "취소".to_owned(),
    };
    for id in ["big-a", "other"] {
        act(&lab.pool, &lab.workspaces, ("code", id), &stop, ME)
            .await
            .unwrap();
    }
    lab.plan(b.uid).await;
    let asks = lab.runs(b.uid).await;
    let asked = asks.iter().find(|run| run.open()).unwrap();
    choose(&lab.pool, &lab.workspaces, asked.id, "go", None, ME)
        .await
        .unwrap();
    assert_eq!(lab.view("code", "big-b").await.depends_on, ["big-a"]);
    lab.close().await;
}

async fn shared(lab: &Lab, revision: i64) -> pipelines::Draft {
    let mut source = lab.pipelines["checked"].clone();
    source["stages"][1] = json!({"use": {
        "project": "base", "revision": revision, "name": "검사 묶음", "stages": ["check"],
        "bind": {"make": "make"}}});
    let mut conn = lab.pool.acquire().await.unwrap();
    let draft = pipelines::expand(&mut conn, ("doc", "u_owner"), &source, Vec::new()).await;
    draft.unwrap()
}

#[tokio::test]
async fn a_raised_shared_stage_reaches_a_running_item_only_through_a_repin_pg() {
    let lab = Lab::new().await;
    lab.project("base", "checked").await;
    let input = ProjectInput {
        id: "doc".to_owned(),
        name: "doc".to_owned(),
        workspace_id: "lab".to_owned(),
        status: ProjectStatus::Active,
        ..ProjectInput::default()
    };
    let first = shared(&lab, 1).await;
    create(&lab.pool, &input, None, first, ME, &lab.workspaces)
        .await
        .unwrap();
    let uid = lab.add("doc", "a", &[]).await.unwrap().uid;
    lab.finish(uid, "make", "", made(json!({"doc": 1}))).await;
    let run = lab.start(uid, "check", "").await;
    let mut edited = lab.pipelines["checked"].clone();
    edited["stages"][1]["pass"][0]["value"] = json!(7);
    let spaces = &lab.workspaces;
    pipelines::save(&lab.pool, "base", (1, false), &edited, ME, "합격선", spaces)
        .await
        .unwrap();
    let raised = shared(&lab, 2).await;
    pipelines::save(&lab.pool, "doc", (1, false), raised, ME, "올림", spaces)
        .await
        .unwrap();
    let kept = lab.view("doc", "a").await.item.pipeline_revision_id;
    assert_eq!(kept, Some(run.pipeline_revision_id));
    assert!(lab.plan(uid).await.0.cancel.is_empty());
    let plan = repin(&lab.pool, spaces, ("doc", "a"), None, ME, "새 판").await;
    assert_eq!(plan.unwrap().cancel, [run.id]);
    let late = json!({"status": "ok", "measures": {"score": 6}});
    lab.report(&run, late).await;
    let again = lab.start(uid, "check", "").await;
    assert_ne!(again.pipeline_revision_id, run.pipeline_revision_id);
    let runs = lab.runs(uid).await;
    let count = |stage: &str| runs.iter().filter(|run| run.stage_id == stage).count();
    assert_eq!((count("make"), count("check")), (1, 2));
    lab.close().await;
}

#[tokio::test]
async fn a_definition_without_shared_stages_is_stored_exactly_as_written_pg() {
    let lab = Lab::new().await;
    lab.project("doc", "checked").await;
    let text = include_str!("../../../../tests/fixtures/pipeline/code.yaml");
    let mut source: Value = serde_yaml::from_str(text).unwrap();
    source["stages"][2]["run"]["candidates"] =
        json!([{"agent": "project-agentdesk", "provider": "codex"}]);
    let mut conn = lab.pool.acquire().await.unwrap();
    let draft = pipelines::expand(&mut conn, ("doc", "u_owner"), &source, Vec::new());
    let draft = draft.await.unwrap();
    pipelines::save(
        &lab.pool,
        "doc",
        (1, false),
        draft,
        ME,
        "그대로",
        &lab.workspaces,
    )
    .await
    .unwrap();
    let stored = pipelines::get(&mut conn, "doc", 2).await.unwrap();
    assert_eq!(stored.definition.to_string(), source.to_string());
    assert!(stored.uses.is_none());
    drop(conn);
    lab.close().await;
}
