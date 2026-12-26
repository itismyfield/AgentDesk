use super::*;
use waiting::{Condition, Hold};

const AT: (&str, &str) = ("code", "issue");
const BODY: &str = "설계\n완료 기준 2개 중 0개 끝남\n## DoD\n- [ ] 저장\n- [ ] 복구";

async fn issue(reviewer: &str) -> (Lab, Uuid) {
    let mut lab = Lab::new().await;
    let tools = &mut lab.workspaces.get_mut("lab").unwrap().tools;
    tools.get_mut("lane").unwrap().lane = vec!["claude".into(), reviewer.into()];
    let pipeline = &mut lab.pipelines["reviewed"];
    pipeline["roles"]["judge"][0]["provider"] = json!(reviewer);
    pipeline["roles"]["author"] = json!([{"lane":"lane","provider":"claude"}]);
    pipeline["stages"][0]["run"] = json!({"agent":"author","brief":"설계하고 구현한다"});
    lab.project("code", "reviewed").await;
    let input = json!({
        "id":"issue", "title":"저장", "body":BODY, "priority":"1",
        "repo":"org/repo", "issue_number":7438,
        "acceptance":[{"id":"dod-1","text":"저장"},{"id":"dod-2","text":"복구"}]
    });
    let item = items::create(
        &lab.pool,
        "code",
        serde_json::from_value(input).unwrap(),
        ME,
    )
    .await
    .unwrap();
    (lab, item.uid)
}

async fn edit(lab: &Lab, changes: Value) -> Item {
    let revision = lab.view("code", "issue").await.item.revision;
    let changes = changes.as_object().unwrap().clone();
    control::patch(&lab.pool, &lab.workspaces, AT, revision, changes, ME)
        .await
        .unwrap()
}

#[tokio::test]
async fn claude_finishes_design_before_the_new_body_is_pinned_pg() {
    let (lab, uid) = issue("codex").await;
    let design = lab.start(uid, "make", "").await;
    let edited = edit(&lab, json!({"body": BODY.replace("설계", "백업도 설계")})).await;
    let (plan, runs) = lab.plan(uid).await;
    assert!(plan.cancel.is_empty() && runs.is_empty());
    assert!(lab.report(&design, made(json!({"doc":1}))).await.0);
    assert!(
        get(&lab.pool, design.id)
            .await
            .unwrap()
            .ended(Outcome::Passed)
    );
    assert!(lab.events("code", "item_repinned").await.is_empty());
    let next = lab.plan(uid).await.1.remove(0);
    assert_eq!(
        lab.view("code", "issue").await.item.pinned_spec,
        Some(edited.spec)
    );
    assert_eq!(next.stage_id, "make");
    assert_ne!(design.input_digest, next.input_digest);
    assert_eq!(lab.events("code", "item_repinned").await.len(), 1);
    lab.close().await;
}

#[tokio::test]
async fn codex_reviews_the_implementation_for_the_new_criterion_pg() {
    let (lab, uid) = issue("codex").await;
    lab.add("code", "later", &["issue"]).await.unwrap();
    lab.finish(uid, "make", "", made(json!({"doc":1}))).await;
    let hold = async |wanted| {
        let revision = lab.view("code", "issue").await.item.revision;
        control::hold(&lab.pool, &lab.workspaces, AT, revision, wanted, ME)
            .await
            .unwrap();
    };
    hold(Some(Hold {
        reason: "blocked".into(),
        text: "내일 시작".into(),
        condition: Some(Condition::After {
            at: chrono::Utc::now() + chrono::Duration::days(1),
        }),
    }))
    .await;
    let edited = edit(
        &lab,
        json!({"acceptance":[{"id":"dod-1","text":"암호화 저장"},{"id":"dod-2","text":"복구"}]}),
    )
    .await;
    assert!(lab.plan(uid).await.1.is_empty());
    assert!(
        lab.view("code", "issue")
            .await
            .item
            .hold_condition
            .is_some()
    );
    assert!(lab.events("code", "item_repinned").await.is_empty());
    hold(None).await;
    let next = lab.plan(uid).await.1.remove(0);
    assert_eq!(next.stage_id, "make");
    let implementation = lab.start(uid, "make", "").await;
    assert_eq!(
        lab.view("code", "issue").await.item.pinned_spec,
        Some(edited.spec.clone())
    );
    lab.report(&implementation, made(json!({"doc":2}))).await;
    let review = lab.start(uid, "review", "").await;
    assert_eq!(review.input.refs[0].run_id, implementation.id);
    assert_eq!(
        lab.view("code", "issue").await.item.pinned_spec,
        Some(edited.spec)
    );
    assert_eq!(
        lab.view("code", "later").await.item.status,
        ItemStatus::Waiting
    );
    assert_eq!(lab.events("code", "item_repinned").await.len(), 1);
    lab.close().await;
}

#[tokio::test]
async fn agy_keeps_the_pin_for_progress_but_not_a_changed_sentence_pg() {
    let (lab, uid) = issue("agy").await;
    lab.finish(uid, "make", "", made(json!({"doc":1}))).await;
    let progress = BODY
        .replace("완료 기준 2개 중 0", "진행 2개 중 1")
        .replace("[ ] 저장", "[x] 저장");
    edit(
        &lab,
        json!({"body":progress, "acceptance":[{"id":"dod-2","text":"복구"}]}),
    )
    .await;
    let review = lab.start(uid, "review", "").await;
    assert_eq!(
        lab.view("code", "issue")
            .await
            .item
            .pinned_spec
            .unwrap()
            .body,
        BODY
    );
    assert!(lab.events("code", "item_repinned").await.is_empty());
    let edited = edit(&lab, json!({"body":progress.replace("저장","백업 저장")})).await;
    assert!(lab.plan(uid).await.0.cancel.is_empty());
    let marks = ["dod-1", "dod-2"].map(|id| json!({"id":id,"pass":true,"reason":"확인"}));
    assert!(
        lab.report(&review, json!({"status":"ok","criteria":marks}))
            .await
            .0
    );
    assert!(
        get(&lab.pool, review.id)
            .await
            .unwrap()
            .ended(Outcome::Passed)
    );
    assert_eq!(lab.plan(uid).await.1[0].stage_id, "make");
    assert_eq!(
        lab.view("code", "issue").await.item.pinned_spec,
        Some(edited.spec)
    );
    assert_eq!(lab.events("code", "item_repinned").await.len(), 1);
    lab.close().await;
}
