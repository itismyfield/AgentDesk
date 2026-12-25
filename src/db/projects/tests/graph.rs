use super::*;

#[tokio::test]
async fn a_dependency_in_another_project_is_refused_with_the_way_out_pg() {
    let lab = Lab::new().await;
    lab.project("audio", "video").await;
    lab.project("movie", "video").await;
    let story = lab.add("movie", "storyboard", &[]).await.unwrap();
    let sound = lab.add("audio", "sound", &[]).await.unwrap();
    let needs = json!({"depends_on": ["storyboard"]});
    let needs = needs.as_object().unwrap().clone();
    let refused =
        control::patch(&lab.pool, &lab.workspaces, ("audio", "sound"), 1, needs, ME).await;
    let refused = refused.unwrap_err();
    assert_eq!(refused.cause, Cause::Invalid);
    assert_eq!(
        json!(refused.context),
        json!({
            "reason": "dependency_in_other_project", "item": "sound",
            "dependency": {
                "project_id": "movie", "item_id": "storyboard", "title": "storyboard"},
            "move": {
                "method": "POST", "path": "/api/projects/audio/items/sound/move",
                "body": {"to_project": "movie", "with": [], "dry_run": true}},
        })
    );
    let refused = lab.add("audio", "new", &["storyboard"]).await.unwrap_err();
    assert_eq!(
        refused.context["create"]["path"],
        "/api/projects/movie/items"
    );
    let refused = lab.add("audio", "new", &["nowhere"]).await.unwrap_err();
    assert_eq!(reason(&refused), "dependency_not_found");
    let forced = sqlx::query("INSERT INTO project_item_deps VALUES ('audio', $1, $2)");
    let forced = forced
        .bind(sound.uid)
        .bind(story.uid)
        .execute(&lab.pool)
        .await;
    let code = forced.unwrap_err();
    let code = code
        .as_database_error()
        .unwrap()
        .code()
        .unwrap()
        .into_owned();
    assert_eq!(code, "23503");
    lab.close().await;
}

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
async fn an_item_leaves_ended_followers_behind_and_both_histories_say_so_pg() {
    let lab = Lab::new().await;
    for id in ["from", "to"] {
        lab.project(id, "batched").await;
    }
    let first = lab.add("from", "first", &[]).await.unwrap();
    let second = lab.add("from", "second", &["first"]).await.unwrap();
    for uid in [first.uid, second.uid] {
        lab.finish(uid, "land", "", made(json!({"pr": 1}))).await;
    }
    let wanted = Move {
        to_project: "to".to_owned(),
        expected_revision: Some(lab.view("from", "first").await.item.revision),
        reason: "시험".to_owned(),
        ..Move::default()
    };
    let at = ("from", "first");
    let moved = transfer(&lab.pool, &lab.workspaces, at, &wanted, ME).await;
    let edge = ("second".to_owned(), "first".to_owned());
    assert_eq!(moved.unwrap().detached, [edge]);
    for (project, kind) in [("from", "items_moved_out"), ("to", "items_moved_in")] {
        let events = lab.events(project, kind).await;
        assert_eq!(events[0]["detached"], json!([["second", "first"]]));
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
    pipelines::save(&lab.pool, "doc", (1, false), &edited, ME, "합격선")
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
        pipelines::save(&lab.pool, "doc", (revision, false), &edited, ME, "갱신")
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
