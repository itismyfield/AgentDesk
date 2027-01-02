use std::sync::atomic::Ordering;

use super::world::{SOON, Turn, World, draft, thread};
use super::*;

async fn tick(world: &World) {
    tick_engine(world, Some(world.bots()))
        .tick(&world.site.config)
        .await
        .unwrap();
}

async fn stalled(world: &mut World) -> Turn {
    let server = world.serve(SOON);
    world.add("code", "device", "초안").await;
    let worker = world.turn().await;
    let run = world
        .until(&worker.run(), "run", |r| r["state"] == "started")
        .await;
    drop(server);
    world.sql("UPDATE stage_runs SET started_at = started_at - INTERVAL '11 minutes',
        evidence = jsonb_set(evidence, '{called_at}', to_jsonb(NOW() - INTERVAL '11 minutes')) WHERE id = $1", &run).await;
    tick(world).await;
    worker
}

async fn targets(world: &World) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT target || ' ' || bot FROM message_outbox WHERE reason_code='project_item'",
    )
    .fetch_all(&world.site.pool)
    .await
    .unwrap()
}

fn question() -> Value {
    json!({"status":"needs_decision", "question":"기기 잠금을 풀었나요?", "options":[
        {"key":"go","label":"풀었어요","detail":"기기에서 확인을 이어갑니다."},
        {"key":"stop","label":"그만","ends_item":true,"detail":"확인을 멈춥니다."}
    ]})
}

#[tokio::test]
async fn owner_channel_receives_one_stall_and_forwards_the_workers_question_pg() {
    let mut world = World::open().await;
    world.auto_limit.store(false, Ordering::SeqCst);
    world.channels(json!({"antigravity":"4444"})).await;
    let mut body = draft("code", thread());
    body["project"]["owner_channel_id"] = json!("4444");
    let made = world.site.done("POST", "/projects", body).await;
    assert_eq!(made["project"]["owner_channel_id"], "4444");
    let worker = stalled(&mut world).await;
    tick(&world).await;
    assert_eq!(targets(&world).await, ["channel:4444 antigravity"]);
    let ask = question();
    world.report(&worker, ask.clone()).await;
    let server = world.serve(SOON);
    let owner = world.turn().await;
    assert_eq!(
        (owner.provider.as_str(), owner.parent),
        ("antigravity", 4444)
    );
    let forward = json!({"forward":true});
    world.report(&owner, forward.clone()).await;
    world.report(&owner, forward).await;
    let run = world.question("code", "device").await;
    let request = world.request(&run).await;
    assert_eq!(request.logical_channel_id, "4444");
    assert_eq!(request.context, ask["question"]);
    assert_eq!(request.options.len(), 2);
    for (option, row) in request
        .options
        .iter()
        .zip(ask["options"].as_array().unwrap())
    {
        assert_eq!(json!(option.key), row["key"]);
        assert_eq!(option.label, row["label"]);
        assert_eq!(option.detail, row["detail"]);
    }
    world.decide(&run, Some("go")).await;
    let again = world.turn().await;
    let (status, error) = world.submit(&again, &ask).await;
    assert_eq!(status, 422, "{error}");
    assert_eq!(error["context"]["reason"], "already_answered");
    world.write(&again).await;
    world.status("code", "device", "done").await;
    assert!(world.quiet());
    world.close(server).await;
}

#[tokio::test]
async fn owner_thread_survives_restart_and_rejects_another_agent_pg() {
    let mut world = World::open().await;
    let mut site = super::super::Site::from(&world.site.state);
    let bots = world.bots();
    site.bots = Some(bots.clone());
    let target = bots.input_target("claude", 4242, true).await.unwrap();
    let owner = target.open_thread(4242, "담당 대화").await.unwrap();
    let other = target.open_thread(4343, "다른 대화").await.unwrap();
    let app = Router::new()
        .route("/projects", axum::routing::post(super::super::create))
        .route("/projects/{id}", axum::routing::patch(super::super::patch))
        .with_state(site);
    let original = std::mem::replace(&mut world.site.app, app);
    let mut body = draft("code", thread());
    body["project"]["wake_owner"] = json!(true);
    body["project"]["owner_channel_id"] = json!("4343");
    world
        .site
        .send("POST", "/projects", body.clone())
        .await
        .refused(400, "owner_channel_invalid");
    body["project"]["owner_channel_id"] = Value::Null;
    let made = world.site.done("POST", "/projects", body).await;
    let path = "/projects/code";
    let patch = json!({"expected_revision": made["project"]["revision"], "owner_channel_id":owner.to_string()});
    let updated = world.site.done("PATCH", path, patch).await;
    for change in [
        json!({"decision_agent":"loose"}),
        json!({"owner_channel_id":other.to_string()}),
        json!({"owner_channel_id":"99999"}),
    ] {
        let mut patch = change;
        patch["expected_revision"] = updated["project"]["revision"].clone();
        world
            .site
            .send("PATCH", path, patch)
            .await
            .refused(400, "owner_channel_invalid");
    }
    world.site.app = original;
    let worker = stalled(&mut world).await;
    let wake = world.turn().await;
    assert_eq!((wake.channel, wake.parent), (owner, 4242));
    assert!(wake.origin.starts_with("project-wake:"));
    world.leave(&wake).await;
    sqlx::query(
        "UPDATE turns SET terminal_confirmed_at = terminal_confirmed_at - INTERVAL '11 minutes'",
    )
    .execute(&world.site.pool)
    .await
    .unwrap();
    tick(&world).await;
    tick(&world).await;
    assert_eq!(targets(&world).await, [format!("channel:{owner} claude")]);
    assert!(world.quiet());
    let saved = world.site.get(path).await;
    assert_eq!(saved["project"]["owner_channel_id"], owner.to_string());
    world.auto_limit.store(false, Ordering::SeqCst);
    world.report(&worker, question()).await;
    let server = world.serve(SOON);
    let review = world.turn().await;
    assert_eq!((review.parent, review.channel), (4242, owner));
    let clear = json!({"expected_revision":saved["project"]["revision"],"owner_channel_id":null});
    let cleared = world.site.done("PATCH", path, clear).await;
    assert!(cleared["project"]["owner_channel_id"].is_null());
    let current = world.turn().await;
    assert_eq!(
        (current.provider.as_str(), current.parent),
        ("claude", 4242)
    );
    assert_ne!(current.channel, owner);
    assert_eq!(world.submit(&review, &json!({"choice":"go"})).await.0, 409);
    world.report(&current, json!({"choice":"go"})).await;
    world.close(server).await;
}

#[tokio::test]
async fn one_codex_unlock_decision_resumes_both_items_on_the_same_device_pg() {
    let mut world = World::with(|config| {
        config["projects"]["resources"]["ipad-mini"] = json!(1);
        config["projects"]["max_agent_runs"] = json!(4);
    })
    .await;
    world.auto_limit.store(false, Ordering::SeqCst);
    world.channels(json!({"codex":"4444"})).await;
    world
        .shaped(
            "code",
            json!({"agent":"lab-agent", "provider":"codex"}),
            |body| {
                body["project"]["owner_channel_id"] = json!("4444");
                body["pipeline"]["stages"][0]["resource"] = json!("ipad-mini");
            },
        )
        .await;
    let server = world.serve(SOON);
    world.add("code", "first", "초안").await;
    let first = world.turn().await;
    world.report(&first, question()).await;
    let review = world.turn().await;
    assert_eq!(
        (review.provider.as_str(), review.parent),
        ("codex", first.parent)
    );
    assert!(review.origin.starts_with("project-limit:"));
    let titles: Vec<_> = world
        .discord
        .successful_requests_for(first.parent)
        .into_iter()
        .filter_map(|post| {
            let (_, body) = post.split_once("/threads ")?;
            let row: Value = serde_json::from_str(body).unwrap();
            Some(row["name"].as_str().unwrap().to_owned())
        })
        .collect();
    assert_eq!(titles.len(), 2, "{titles:?}");
    assert_ne!(titles[0], titles[1]);
    assert!(titles[1].starts_with("[판단] "));
    world.add("code", "second", "초안").await;
    let second = world.turn().await;
    let mut ask = question();
    ask["owner_device"] = json!(true);
    ask["question"] = json!("이제 기기를 써도 될까요?");
    world.report(&second, ask).await;
    world.status("code", "second", "needs_decision").await;
    drop(server);
    tick(&world).await;
    assert!(world.quiet());
    world.report(&review, json!({"choice":"go"})).await;
    let server = world.serve(SOON);
    for _ in 0..2 {
        let resumed = world.turn().await;
        assert!(resumed.origin.starts_with("project-run:"));
        world.write(&resumed).await;
    }
    for id in ["first", "second"] {
        world.status("code", id, "done").await;
    }
    assert!(world.quiet());
    world.close(server).await;
}
