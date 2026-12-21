use adk_test_support::test_support::wait::poll_within;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::super::{
    GhIssue, GhPullRequestReference, sync_github_issues_for_repo_pg_with_adapter,
    sync_github_issues_for_repo_pg_with_adapter_and_mainline,
};
use crate::db::campaigns::{
    self, Campaign, CampaignError, CampaignInput, DriftReason, Node, NodeStatus,
    issue_sync::AUTO_COMPLETED_STAGE,
};
use crate::db::test_postgres_db::TestPostgresDb;

const REPO: &str = "Owner/Repo";

fn issue_url(number: i64) -> String {
    format!("https://github.com/owner/repo/issues/{number}")
}

fn pr_url(number: i64) -> String {
    format!("https://github.com/owner/repo/pull/{number}")
}

fn at(minutes: i64) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-10-25T13:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
        + ChronoDuration::minutes(minutes)
}

fn pr_closer(number: i64) -> Value {
    json!({"__typename": "PullRequest", "number": number, "url": pr_url(number), "merged": true})
}

/// A closed issue whose latest ClosedEvent happened `event_offset_secs` after `closedAt`.
fn closed(
    number: i64,
    reason: &str,
    closed_at: DateTime<Utc>,
    closer: Value,
    event_offset_secs: i64,
) -> Value {
    json!({"number": number, "state": "CLOSED", "stateReason": reason,
           "closedAt": closed_at.to_rfc3339(),
           "timelineItems": {"nodes": [{
               "createdAt": (closed_at + ChronoDuration::seconds(event_offset_secs)).to_rfc3339(),
               "actor": {"login": "mistaken-agent"}, "closer": closer}]}})
}

fn reopened(number: i64) -> Value {
    json!({"number": number, "state": "OPEN", "stateReason": "REOPENED", "closedAt": null,
           "timelineItems": {"nodes": []}})
}

/// A row of the `gh issue list` window, with the linked pull requests GitHub reports.
fn listed(
    number: i64,
    state: &str,
    closed_at: Option<DateTime<Utc>>,
    linked_prs: &[i64],
) -> GhIssue {
    GhIssue {
        number,
        state: state.to_owned(),
        title: format!("issue {number}"),
        labels: Vec::new(),
        body: None,
        url: Some(issue_url(number)),
        closed_at: closed_at.map(|t| t.to_rfc3339()),
        closed_by_pull_requests_references: linked_prs
            .iter()
            .map(|pr| GhPullRequestReference {
                number: Some(*pr),
                url: Some(pr_url(*pr)),
            })
            .collect(),
    }
}

/// Stands in for GitHub's GraphQL endpoint: answers the issues a query names from a script.
/// A query that does not ask for the fields the closer evidence needs is refused.
#[derive(Default)]
struct ScriptedGitHub {
    issues: std::sync::Mutex<HashMap<i64, Value>>,
    fail: AtomicBool,
    gate: Option<(Arc<Notify>, Arc<Notify>)>,
}

const REQUIRED_SELECTIONS: &[&str] = &[
    "state",
    "stateReason",
    "closedAt",
    "timelineItems(itemTypes: [CLOSED_EVENT], last: 1)",
    "createdAt",
    "actor { login }",
    "closer {",
    "__typename",
    "... on PullRequest { number url merged }",
    "... on Commit { oid url }",
];

impl ScriptedGitHub {
    fn new(issues: impl IntoIterator<Item = Value>) -> Self {
        let github = Self::default();
        github.script(issues);
        github
    }

    /// Answers stop before returning until `release` is notified; `entered` fires first.
    fn gated(issues: impl IntoIterator<Item = Value>) -> (Arc<Self>, Arc<Notify>, Arc<Notify>) {
        let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let github = Self {
            gate: Some((entered.clone(), release.clone())),
            ..Self::default()
        };
        github.script(issues);
        (Arc::new(github), entered, release)
    }

    fn script(&self, issues: impl IntoIterator<Item = Value>) {
        let mut scripted = self.issues.lock().unwrap();
        for issue in issues {
            scripted.insert(issue["number"].as_i64().unwrap(), issue);
        }
    }

    fn answer(&self, args: &[String]) -> Result<String, String> {
        let query = args
            .iter()
            .find_map(|arg| arg.strip_prefix("query="))
            .ok_or("no query")?;
        if let Some(missing) = REQUIRED_SELECTIONS
            .iter()
            .find(|field| !query.contains(**field))
        {
            return Err(format!("unscripted query without {missing}"));
        }
        if self.fail.load(Ordering::SeqCst) {
            return Err("scripted GitHub outage".into());
        }
        let pattern = regex::Regex::new(r"(i\d+): issue\(number: (\d+)\)").unwrap();
        let scripted = self.issues.lock().unwrap();
        let repository: serde_json::Map<String, Value> = pattern
            .captures_iter(query)
            .map(|c| {
                let number: i64 = c[2].parse().unwrap();
                (
                    c[1].to_owned(),
                    scripted.get(&number).cloned().unwrap_or(Value::Null),
                )
            })
            .collect();
        Ok(json!({"data": {"repository": repository}}).to_string())
    }
}

impl crate::github::GitHubAdapter for ScriptedGitHub {
    fn is_available(&self) -> bool {
        true
    }

    fn run(&self, _args: &[&str]) -> Result<String, String> {
        Err("campaign node sync reads issues through GraphQL only".into())
    }

    fn run_async<'a>(
        &'a self,
        args: Vec<String>,
        _timeout: std::time::Duration,
        _timeout_context: String,
    ) -> crate::github::GitHubFuture<'a, Result<String, String>> {
        Box::pin(async move {
            if let Some((entered, release)) = &self.gate
                && args.iter().any(|arg| arg.starts_with("query="))
            {
                entered.notify_one();
                release.notified().await;
            }
            self.answer(&args)
        })
    }
}

fn node(id: &str, status: &str, stage: &str, issue: Option<i64>) -> Value {
    json!({"id": id, "title": id, "status": status, "stage": stage, "round": 1,
           "issue_url": issue.map(issue_url)})
}

fn blocked(mut node: Value) -> Value {
    node["wait"] = json!({"kind": "human", "ref": "operator merges the window"});
    node["due_at"] = json!("2999-01-01T00:00:00Z");
    node
}

async fn seed(pool: &sqlx::PgPool, id: &str, status: &str, nodes: Vec<Value>) -> Campaign {
    let input: CampaignInput = serde_json::from_value(json!({
        "title": id, "status": status, "round": 1, "nodes": nodes
    }))
    .expect("campaign fixture");
    campaigns::create(pool, id.into(), input)
        .await
        .expect("create campaign")
}

async fn sync(pool: &sqlx::PgPool, issues: &[GhIssue], github: &ScriptedGitHub) {
    sync_github_issues_for_repo_pg_with_adapter(pool, REPO, issues, github)
        .await
        .expect("github sync");
}

/// Reads the campaign and edits one node the way the coordinator helper does: the whole
/// document read back, one node changed, saved against the revision just read.
async fn put_node(
    pool: &sqlx::PgPool,
    campaign: &str,
    node_id: &str,
    edit: impl FnOnce(&mut Value),
) -> Result<Campaign, CampaignError> {
    let current = campaigns::get(pool, campaign).await?;
    let mut document = serde_json::to_value(&current).unwrap();
    let node = document["nodes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|node| node["id"] == node_id)
        .expect("node to edit");
    edit(node);
    let input: CampaignInput = serde_json::from_value(document).unwrap();
    campaigns::replace(pool, campaign, current.revision, input).await
}

async fn stored(pool: &sqlx::PgPool, campaign: &str, node_id: &str) -> Node {
    campaigns::get(pool, campaign)
        .await
        .unwrap()
        .nodes
        .into_iter()
        .find(|node| node.input.id == node_id)
        .unwrap()
}

fn last_evidence(node: &Node) -> &campaigns::EvidenceRecord {
    node.input.evidence_records.last().expect("evidence record")
}

#[tokio::test]
async fn postgres_closed_issue_completes_or_skips_linked_nodes_with_the_actual_closer_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    // #1's card already finished before the issue closed; the other issues have no card.
    sqlx::query(
        "INSERT INTO kanban_cards (id, title, status, repo_id, github_issue_number)
         VALUES ('card-1', 'card-1', 'done', $1, 1)",
    )
    .bind(REPO)
    .execute(&pool)
    .await
    .unwrap();
    let campaign = seed(
        &pool,
        "close",
        "active",
        vec![
            node("listed-pr", "pending", "implement", Some(1)),
            node("listed-manual", "running", "review", Some(2)),
            blocked(node("window-pr", "blocked", "merge", Some(3))),
            node("window-manual", "failed", "fix", Some(4)),
            node("unconfirmed", "pending", "implement", Some(5)),
            node("unlinked", "pending", "implement", None),
        ],
    )
    .await;
    // The first linked PR of #1 and #2 is an open one that did not close anything.
    let window = [
        listed(1, "CLOSED", Some(at(0)), &[901]),
        listed(2, "CLOSED", Some(at(1)), &[901]),
        listed(5, "CLOSED", Some(at(5)), &[]),
    ];
    let github = ScriptedGitHub::new([
        closed(1, "COMPLETED", at(0), pr_closer(902), 0),
        closed(2, "NOT_PLANNED", at(1), Value::Null, 0),
        closed(3, "COMPLETED", at(3), pr_closer(903), 30),
        closed(4, "DUPLICATE", at(4), Value::Null, -60),
        // The latest closing event is two hours older than closedAt: not this closing.
        closed(5, "COMPLETED", at(5), pr_closer(905), -7200),
    ]);
    sync(&pool, &window, &github).await;

    let after = campaigns::get(&pool, "close").await.unwrap();
    assert_eq!(
        after.revision,
        campaign.revision + 1,
        "one write per campaign per sync"
    );
    let by_id: HashMap<&str, &Node> = after
        .nodes
        .iter()
        .map(|n| (n.input.id.as_str(), n))
        .collect();

    let pr = by_id["listed-pr"];
    assert_eq!(pr.input.status, NodeStatus::Completed);
    assert_eq!(pr.input.stage, AUTO_COMPLETED_STAGE);
    let record = last_evidence(pr);
    assert_eq!(record.references, vec![issue_url(1), pr_url(902)]);
    assert_eq!(record.recorded_at, Some(at(0)));
    assert!(record.summary.contains("by PR #902"), "{}", record.summary);
    let auto = pr.auto_closed_from.as_ref().expect("previous state kept");
    assert_eq!(
        (auto.status, auto.stage.as_str()),
        (NodeStatus::Pending, "implement")
    );
    assert_eq!(auto.updated_at, campaign.nodes[0].updated_at);
    assert_eq!(auto.issue_closed_at, Some(at(0)));

    let manual = by_id["listed-manual"];
    assert_eq!(manual.input.status, NodeStatus::Skipped);
    let record = last_evidence(manual);
    assert_eq!(
        record.references,
        vec![issue_url(2)],
        "a linked PR is not the closer"
    );
    assert!(!record.summary.contains("901"), "{}", record.summary);
    assert!(
        record.summary.contains("@mistaken-agent"),
        "{}",
        record.summary
    );

    let window_pr = by_id["window-pr"];
    assert_eq!(window_pr.input.status, NodeStatus::Completed);
    assert_eq!(
        last_evidence(window_pr).references,
        vec![issue_url(3), pr_url(903)]
    );
    assert_eq!(
        last_evidence(window_pr).recorded_at,
        Some(at(3) + ChronoDuration::seconds(30))
    );
    let window_manual = by_id["window-manual"];
    assert_eq!(window_manual.input.status, NodeStatus::Skipped);
    assert_eq!(last_evidence(window_manual).references, vec![issue_url(4)]);

    let unconfirmed = by_id["unconfirmed"];
    assert_eq!(
        unconfirmed.input.status,
        NodeStatus::Pending,
        "an unmatched closing event waits"
    );
    assert!(unconfirmed.auto_closed_from.is_none());
    assert_eq!(by_id["unlinked"].input.status, NodeStatus::Pending);

    // Next cycle GitHub reports the event of this closing, so the node completes with it.
    github.script([closed(5, "COMPLETED", at(5), pr_closer(905), 0)]);
    sync(&pool, &window, &github).await;
    let unconfirmed = stored(&pool, "close", "unconfirmed").await;
    assert_eq!(unconfirmed.input.status, NodeStatus::Completed);
    assert_eq!(
        last_evidence(&unconfirmed).references,
        vec![issue_url(5), pr_url(905)]
    );

    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_reopened_issue_restores_the_auto_closed_node_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let mut waiting = blocked(node("a", "blocked", "review r2", Some(7)));
    waiting["due_at"] = json!(at(-60));
    seed(&pool, "reopen", "active", vec![waiting]).await;
    let github = ScriptedGitHub::new([closed(7, "COMPLETED", at(0), pr_closer(907), 0)]);
    sync(&pool, &[], &github).await;
    assert_eq!(
        stored(&pool, "reopen", "a").await.input.status,
        NodeStatus::Completed
    );

    put_node(&pool, "reopen", "a", |node| {
        node.as_object_mut().unwrap().remove("auto_closed_from");
        node["due_at"] = Value::Null;
    })
    .await
    .expect("old writer save");
    assert!(
        stored(&pool, "reopen", "a")
            .await
            .auto_closed_from
            .is_some()
    );

    // While GitHub cannot be read the node keeps its state.
    github.script([reopened(7)]);
    github.fail.store(true, Ordering::SeqCst);
    sync(&pool, &[], &github).await;
    let kept = stored(&pool, "reopen", "a").await;
    assert_eq!(kept.input.status, NodeStatus::Completed);
    assert_eq!(kept.input.due_at, None);
    assert!(kept.auto_closed_from.is_some());

    github.fail.store(false, Ordering::SeqCst);
    sync(&pool, &[], &github).await;
    let campaign = campaigns::get(&pool, "reopen").await.unwrap();
    let restored = &campaign.nodes[0];
    assert_eq!(
        (restored.input.status, restored.input.stage.as_str()),
        (NodeStatus::Blocked, "review r2")
    );
    assert_eq!(
        serde_json::to_value(&restored.input.wait).unwrap(),
        json!({"kind": "human", "ref": "operator merges the window"}),
        "the wait survives a save while the node was auto-closed"
    );
    assert!(restored.auto_closed_from.is_none());
    assert_eq!(last_evidence(restored).result.as_deref(), Some("restored"));
    assert_eq!(restored.input.due_at, Some(at(-60)));
    let stale = campaigns::stale::stale_nodes(&campaign, at(5), &HashMap::new());
    assert_eq!(stale[0].reasons, [campaigns::stale::StaleReason::Overdue]);

    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_reopen_keeps_a_hand_changed_node_and_reports_drift_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    seed(
        &pool,
        "hand",
        "active",
        vec![
            node("stage-changed", "running", "review", Some(11)),
            node("status-round-trip", "running", "review", Some(12)),
            node("evidence-only", "running", "review", Some(13)),
        ],
    )
    .await;
    let github = ScriptedGitHub::new([
        closed(11, "COMPLETED", at(0), pr_closer(911), 0),
        closed(12, "COMPLETED", at(0), pr_closer(912), 0),
        closed(13, "COMPLETED", at(0), pr_closer(913), 0),
    ]);
    sync(&pool, &[], &github).await;

    put_node(&pool, "hand", "stage-changed", |node| {
        node["stage"] = json!("완료: 배포 확인")
    })
    .await
    .unwrap();
    // Status away and back to the value the sync wrote; stage untouched throughout.
    put_node(&pool, "hand", "status-round-trip", |node| {
        node["status"] = json!("running")
    })
    .await
    .unwrap();
    put_node(&pool, "hand", "status-round-trip", |node| {
        node["status"] = json!("completed")
    })
    .await
    .unwrap();
    put_node(&pool, "hand", "evidence-only", |node| {
        node["evidence"] = json!(["checked after merge"])
    })
    .await
    .unwrap();

    github.script([reopened(11), reopened(12), reopened(13)]);
    sync(&pool, &[], &github).await;

    for (id, stage) in [
        ("stage-changed", "완료: 배포 확인"),
        ("status-round-trip", AUTO_COMPLETED_STAGE),
    ] {
        let kept = stored(&pool, "hand", id).await;
        assert_eq!(
            (kept.input.status, kept.input.stage.as_str()),
            (NodeStatus::Completed, stage),
            "{id}"
        );
        assert_eq!(
            kept.issue_drift.as_ref().map(|drift| drift.reason),
            Some(DriftReason::ChangedAfterAutoClose),
            "{id}"
        );
    }
    let restored = stored(&pool, "hand", "evidence-only").await;
    assert_eq!(
        (restored.input.status, restored.input.stage.as_str()),
        (NodeStatus::Running, "review")
    );
    assert_eq!(
        restored.input.evidence,
        vec!["checked after merge".to_owned()]
    );

    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_post_merge_hold_keeps_a_node_open_when_its_issue_closes_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let mut held = node("held", "running", "merged", Some(21));
    held["post_merge_hold"] = json!("release deploy, then 24h relay observation");
    let held_campaign = seed(&pool, "held", "active", vec![held]).await;
    seed(
        &pool,
        "stage-text",
        "active",
        vec![node("s", "running", "merged_awaiting_deploy", Some(22))],
    )
    .await;
    let paused = seed(
        &pool,
        "paused",
        "paused",
        vec![node("p", "pending", "implement", Some(23))],
    )
    .await;
    let github = ScriptedGitHub::new([
        closed(21, "COMPLETED", at(0), pr_closer(921), 0),
        closed(22, "COMPLETED", at(0), pr_closer(922), 0),
        closed(23, "COMPLETED", at(0), pr_closer(923), 0),
    ]);
    sync(&pool, &[], &github).await;

    let after = campaigns::get(&pool, "held").await.unwrap();
    assert_eq!(
        after.revision, held_campaign.revision,
        "a held node is not written"
    );
    assert_eq!(after.nodes[0].input.status, NodeStatus::Running);
    assert!(after.nodes[0].auto_closed_from.is_none());
    assert_eq!(
        stored(&pool, "stage-text", "s").await.input.status,
        NodeStatus::Completed,
        "stage text alone does not hold a node"
    );
    let paused_after = campaigns::get(&pool, "paused").await.unwrap();
    assert_eq!(
        paused_after.revision, paused.revision,
        "inactive campaigns are not touched"
    );
    assert_eq!(paused_after.nodes[0].input.status, NodeStatus::Pending);

    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_deploy_check_node_stays_open_when_its_issue_closes_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let mut checking = node("checking", "running", "merged", Some(31));
    checking["phase"] = json!("deploy_check");
    checking["head_sha"] = json!("abc1234");
    checking["checks"] = json!([{"kind": "log", "cmd": "grep relay-ok dcserver.log", "due_h": 24}]);
    let seeded = seed(&pool, "checking", "active", vec![checking]).await;
    let github = ScriptedGitHub::default();
    github.fail.store(true, Ordering::SeqCst);
    let listed_report = sync_github_issues_for_repo_pg_with_adapter(
        &pool,
        REPO,
        &[listed(31, "CLOSED", Some(at(0)), &[931])],
        &github,
    )
    .await
    .unwrap();
    assert_eq!(listed_report, Default::default());

    seed(
        &pool,
        "ordinary",
        "active",
        vec![node("other", "running", "merged", Some(31))],
    )
    .await;
    let github = ScriptedGitHub::new([closed(31, "COMPLETED", at(0), pr_closer(931), 0)]);
    sync(&pool, &[], &github).await;
    assert_eq!(
        stored(&pool, "ordinary", "other").await.input.status,
        NodeStatus::Completed
    );

    let after = campaigns::get(&pool, "checking").await.unwrap();
    assert_eq!(
        after.revision, seeded.revision,
        "a deploy_check node is not written"
    );
    assert_eq!(after.nodes[0].input.status, NodeStatus::Running);
    assert!(after.nodes[0].auto_closed_from.is_none());

    pool.close().await;
    fixture.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_issue_sync_and_a_concurrent_put_keep_every_node_change_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate_with_max_connections(8).await;
    let github = Arc::new(ScriptedGitHub::new([
        closed(31, "COMPLETED", at(0), pr_closer(931), 0),
        closed(32, "COMPLETED", at(0), pr_closer(932), 0),
    ]));

    // A coordinator read the document, then the sync wrote: the stale save is refused,
    // and the reload-and-reapply keeps both changes.
    seed(
        &pool,
        "stale-put",
        "active",
        vec![
            node("a", "running", "review", Some(31)),
            node("b", "pending", "implement", None),
        ],
    )
    .await;
    let read = campaigns::get(&pool, "stale-put").await.unwrap();
    sync(&pool, &[], &github).await;
    let mut stale: CampaignInput =
        serde_json::from_value(serde_json::to_value(&read).unwrap()).unwrap();
    stale.nodes[1].next_action = Some("write the handoff note".into());
    assert!(matches!(
        campaigns::replace(&pool, "stale-put", read.revision, stale).await,
        Err(CampaignError::Conflict)
    ));
    put_node(&pool, "stale-put", "b", |node| {
        node["next_action"] = json!("write the handoff note")
    })
    .await
    .expect("reapplied save");
    let both = campaigns::get(&pool, "stale-put").await.unwrap();
    assert_eq!(both.nodes[0].input.status, NodeStatus::Completed);
    assert!(both.nodes[0].auto_closed_from.is_some());
    assert_eq!(
        both.nodes[1].input.next_action.as_deref(),
        Some("write the handoff note")
    );

    // A save holding the row when the sync arrives: the sync plans on what that save wrote.
    let held = seed(
        &pool,
        "locked-put",
        "active",
        vec![
            node("a", "running", "review", Some(32)),
            node("b", "pending", "implement", None),
        ],
    )
    .await;
    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT document FROM campaigns WHERE id = 'locked-put' FOR UPDATE")
        .execute(&mut *holder)
        .await
        .unwrap();
    let mut saved = held.clone();
    saved.revision += 1;
    saved.nodes[1].input.next_action = Some("saved while the sync waited".into());
    sqlx::query("UPDATE campaigns SET revision = $2, document = $3 WHERE id = $1")
        .bind("locked-put")
        .bind(saved.revision)
        .bind(sqlx::types::Json(&saved))
        .execute(&mut *holder)
        .await
        .unwrap();
    let task = {
        let (pool, github) = (pool.clone(), github.clone());
        tokio::spawn(async move { sync(&pool, &[], &github).await })
    };
    poll_within(
        async || {
            let pool = &pool;
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
         WHERE wait_event_type = 'Lock' AND query LIKE '%FOR UPDATE%')",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            if waiting {
                Ok(())
            } else {
                Err("sync never waited on the row lock".into())
            }
        },
        std::time::Duration::from_secs(10),
        "PostgreSQL lock waiter",
    )
    .await
    .unwrap();
    holder.commit().await.unwrap();
    task.await.unwrap();
    let both = campaigns::get(&pool, "locked-put").await.unwrap();
    assert_eq!(both.revision, saved.revision + 1);
    assert_eq!(both.nodes[0].input.status, NodeStatus::Completed);
    assert_eq!(
        both.nodes[1].input.next_action.as_deref(),
        Some("saved while the sync waited")
    );

    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_a_node_reopened_by_hand_is_not_closed_again_for_the_same_closing_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    seed(
        &pool,
        "again",
        "active",
        vec![node("a", "pending", "implement", Some(41))],
    )
    .await;
    let github = ScriptedGitHub::new([closed(41, "COMPLETED", at(0), pr_closer(941), 0)]);
    sync(&pool, &[], &github).await;
    put_node(&pool, "again", "a", |node| {
        node["status"] = json!("running")
    })
    .await
    .unwrap();

    sync(&pool, &[], &github).await;
    assert_eq!(
        stored(&pool, "again", "a").await.input.status,
        NodeStatus::Running
    );

    // Reopened and closed again between two syncs: a new closing completes it again.
    github.script([closed(41, "COMPLETED", at(90), pr_closer(942), 0)]);
    sync(&pool, &[], &github).await;
    let closed_again = stored(&pool, "again", "a").await;
    assert_eq!(closed_again.input.status, NodeStatus::Completed);
    let auto = closed_again.auto_closed_from.unwrap();
    assert_eq!(
        (auto.status, auto.issue_closed_at),
        (NodeStatus::Running, Some(at(90)))
    );
    assert!(!auto.manually_changed);

    pool.close().await;
    fixture.drop().await;
}

/// Runs a sync whose GitHub answer is held back, returning once it has asked.
async fn start_gated_sync(
    pool: &sqlx::PgPool,
    answer: Value,
) -> (tokio::task::JoinHandle<()>, Arc<Notify>) {
    let (github, entered, release) = ScriptedGitHub::gated([answer]);
    let pool = pool.clone();
    let task = tokio::spawn(async move { sync(&pool, &[], &github).await });
    // Without a GitHub read there is nothing to hold back; fail rather than wait forever.
    tokio::time::timeout(std::time::Duration::from_secs(30), entered.notified())
        .await
        .expect("the sync never read the linked issue from GitHub");
    (task, release)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_a_stale_github_observation_does_not_undo_a_newer_write_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate_with_max_connections(8).await;
    seed(
        &pool,
        "stale",
        "active",
        vec![
            node("restored", "running", "review", Some(51)),
            node("reopened-by-hand", "pending", "implement", Some(52)),
            node("running-by-hand", "pending", "implement", Some(53)),
        ],
    )
    .await;
    let closing_51 = closed(51, "COMPLETED", at(0), pr_closer(951), 0);
    sync(&pool, &[], &ScriptedGitHub::new([closing_51.clone()])).await;

    // A read CLOSED, then the issue reopened and B restored the node before A applied.
    let (a, release) = start_gated_sync(&pool, closing_51).await;
    sync(&pool, &[], &ScriptedGitHub::new([reopened(51)])).await;
    release.notify_one();
    a.await.unwrap();
    let restored = stored(&pool, "stale", "restored").await;
    assert_eq!(restored.input.status, NodeStatus::Running);
    assert!(restored.auto_closed_from.is_none());

    // A read OPEN, then the issue closed, B completed the node and a person reopened it.
    // A's old OPEN must not consume the record that keeps the node open for this closing.
    let closing_52 = closed(52, "COMPLETED", at(0), pr_closer(952), 0);
    let (a, release) = start_gated_sync(&pool, reopened(52)).await;
    sync(&pool, &[], &ScriptedGitHub::new([closing_52.clone()])).await;
    put_node(&pool, "stale", "reopened-by-hand", |node| {
        node["status"] = json!("running")
    })
    .await
    .unwrap();
    release.notify_one();
    a.await.unwrap();
    let kept = stored(&pool, "stale", "reopened-by-hand").await;
    assert!(
        kept.auto_closed_from
            .as_ref()
            .is_some_and(|auto| auto.manually_changed)
    );
    sync(&pool, &[], &ScriptedGitHub::new([closing_52])).await;
    assert_eq!(
        stored(&pool, "stale", "reopened-by-hand")
            .await
            .input
            .status,
        NodeStatus::Running
    );

    // A person set the node running; A read the old CLOSED, then B saw the reopen and
    // consumed the record without restoring. That consumption is newer than A's read.
    let closing_53 = closed(53, "COMPLETED", at(0), pr_closer(953), 0);
    sync(&pool, &[], &ScriptedGitHub::new([closing_53.clone()])).await;
    put_node(&pool, "stale", "running-by-hand", |node| {
        node["status"] = json!("running")
    })
    .await
    .unwrap();
    let (a, release) = start_gated_sync(&pool, closing_53).await;
    sync(&pool, &[], &ScriptedGitHub::new([reopened(53)])).await;
    release.notify_one();
    a.await.unwrap();
    let kept = stored(&pool, "stale", "running-by-hand").await;
    assert_eq!(kept.input.status, NodeStatus::Running);
    assert!(kept.auto_closed_from.is_none());

    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_a_stale_closed_list_keeps_the_report_of_a_reopened_node_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    seed(
        &pool,
        "report",
        "active",
        vec![node("a", "running", "review", Some(71))],
    )
    .await;
    let old_window = [listed(71, "CLOSED", Some(at(0)), &[])];
    let github = ScriptedGitHub::new([closed(71, "COMPLETED", at(0), pr_closer(971), 0)]);
    sync(&pool, &old_window, &github).await;
    put_node(&pool, "report", "a", |node| {
        node["status"] = json!("skipped")
    })
    .await
    .unwrap();
    github.script([reopened(71)]);
    sync(&pool, &[], &github).await;
    let reason = |node: &Node| node.issue_drift.as_ref().map(|drift| drift.reason);
    assert_eq!(
        reason(&stored(&pool, "report", "a").await),
        Some(DriftReason::ChangedAfterAutoClose)
    );

    // An older list still shows the closing: without a fresh read it cannot clear the report,
    // and a fresh read finds the issue open.
    sync(&pool, &old_window, &ScriptedGitHub::default()).await;
    sync(&pool, &old_window, &github).await;
    sync(&pool, &[], &github).await;
    let kept = stored(&pool, "report", "a").await;
    assert_eq!(kept.input.status, NodeStatus::Skipped);
    assert_eq!(reason(&kept), Some(DriftReason::ChangedAfterAutoClose));

    // A real new closing, read by number, ends the report.
    github.script([closed(71, "COMPLETED", at(120), pr_closer(972), 0)]);
    sync(&pool, &[listed(71, "CLOSED", Some(at(120)), &[])], &github).await;
    let resolved = stored(&pool, "report", "a").await;
    assert_eq!(resolved.input.status, NodeStatus::Skipped);
    assert_eq!(reason(&resolved), None);

    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_a_failed_campaign_issue_read_is_reported_and_changes_nothing_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    seed(
        &pool,
        "outage",
        "active",
        vec![
            node("closing", "pending", "implement", Some(81)),
            node("auto", "running", "review", Some(82)),
        ],
    )
    .await;
    let github = ScriptedGitHub::new([closed(82, "COMPLETED", at(0), pr_closer(982), 0)]);
    sync(&pool, &[], &github).await;
    let before = campaigns::get(&pool, "outage").await.unwrap();
    assert!(before.nodes[1].auto_closed_from.is_some());

    github.script([
        closed(81, "COMPLETED", at(5), pr_closer(981), 0),
        reopened(82),
    ]);
    github.fail.store(true, Ordering::SeqCst);
    let result = sync_github_issues_for_repo_pg_with_adapter(
        &pool,
        REPO,
        &[listed(81, "CLOSED", Some(at(5)), &[])],
        &github,
    )
    .await
    .expect("sync records the issue read failure");
    assert_eq!(result.fetch_errors, 1);
    assert_eq!(result.changed_nodes, 0);
    assert!(result.failed());
    let after = campaigns::get(&pool, "outage").await.unwrap();
    assert_eq!(after.revision, before.revision);
    assert_eq!(after.nodes[0].input.status, NodeStatus::Pending);
    assert_eq!(
        after.nodes[1].auto_closed_from,
        before.nodes[1].auto_closed_from
    );

    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_every_out_of_window_linked_issue_is_fetched_in_one_sync_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let numbers: Vec<i64> = (1001..=1201).collect();
    seed(
        &pool,
        "wide",
        "active",
        numbers
            .iter()
            .map(|n| node(&format!("n{n}"), "pending", "implement", Some(*n)))
            .collect(),
    )
    .await;
    let github = ScriptedGitHub::new(
        numbers
            .iter()
            .map(|n| closed(*n, "COMPLETED", at(0), pr_closer(n + 5000), 0)),
    );
    sync(&pool, &[], &github).await;
    let after = campaigns::get(&pool, "wide").await.unwrap();
    assert!(
        after
            .nodes
            .iter()
            .all(|node| node.input.status == NodeStatus::Completed),
        "{} of 201 completed",
        after
            .nodes
            .iter()
            .filter(|n| n.input.status == NodeStatus::Completed)
            .count()
    );

    pool.close().await;
    fixture.drop().await;
}

const ANNOUNCEMENT_TEST_REPO: &str = "itismyfield/agentdesk-announcement-test";

fn closed_announcement_issue(number: i64, title: &str, pr: Option<(i64, &str)>) -> GhIssue {
    GhIssue {
        number,
        state: "CLOSED".to_string(),
        title: title.to_string(),
        labels: Vec::new(),
        body: None,
        url: Some(format!(
            "https://github.com/{ANNOUNCEMENT_TEST_REPO}/issues/{number}"
        )),
        closed_at: Some(Utc::now().to_rfc3339()),
        closed_by_pull_requests_references: pr
            .into_iter()
            .map(|(pr_number, pr_url)| GhPullRequestReference {
                number: Some(pr_number),
                url: Some(pr_url.to_string()),
            })
            .collect(),
    }
}

fn create_temp_git_repo_with_issue_commits(issue_numbers: &[i64]) -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().expect("create temp git repo dir");
    let run_git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    };

    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.name", "AgentDesk Test"]);
    run_git(&["config", "user.email", "test@agentdesk.local"]);

    for issue_number in issue_numbers {
        let subject = format!("feat: resolve issue #{issue_number}");
        run_git(&["commit", "--allow-empty", "-m", &subject]);
    }
    dir
}

async fn seed_github_repo(pool: &sqlx::PgPool, repo: &str) {
    sqlx::query(
        "INSERT INTO github_repos (id, display_name, sync_enabled)
         VALUES ($1, $1, TRUE)
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(repo)
    .execute(pool)
    .await
    .expect("seed github_repos row");
}

async fn seed_open_announcement(
    pool: &sqlx::PgPool,
    repo: &str,
    issue_number: i64,
    title: &str,
    channel_id: &str,
    message_id: &str,
) {
    sqlx::query(
        "INSERT INTO issue_announcements (
            repo, issue_number, issue_url, title, channel_id, message_id, created_at, updated_at
         )
         VALUES ($1, $2, $3, $4, $5, $6, NOW(), NOW())",
    )
    .bind(repo)
    .bind(issue_number)
    .bind(format!("https://github.com/{repo}/issues/{issue_number}"))
    .bind(title)
    .bind(channel_id)
    .bind(message_id)
    .execute(pool)
    .await
    .expect("seed open issue announcement");
}

#[derive(Debug, Clone, Copy)]
struct AnnouncementTableScanStats {
    scans: i64,
    updates: i64,
}

async fn issue_announcements_table_stats(pool: &sqlx::PgPool) -> AnnouncementTableScanStats {
    use sqlx::Row;

    sqlx::query("SELECT pg_stat_force_next_flush()")
        .execute(pool)
        .await
        .expect("flush pg stats");
    let row = sqlx::query(
        "SELECT COALESCE(seq_scan, 0) + COALESCE(idx_scan, 0) AS scans,
                COALESCE(n_tup_upd, 0) AS updates
         FROM pg_stat_user_tables
         WHERE relname = 'issue_announcements'",
    )
    .fetch_one(pool)
    .await
    .expect("read pg_stat_user_tables for issue_announcements");
    AnnouncementTableScanStats {
        scans: row.try_get("scans").expect("read scans"),
        updates: row.try_get("updates").expect("read updates"),
    }
}

struct MockDiscordHarness {
    edits: Arc<std::sync::Mutex<Vec<(String, String, Value)>>>,
    server: tokio::task::JoinHandle<()>,
    _root_dir: tempfile::TempDir,
    _api_env: crate::config::TestEnvVarGuard,
    _root_env: crate::config::TestEnvVarGuard,
    _env_lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
}

fn install_test_discord_http_port() {
    adk_runtime::services::discord_http::install(
        |_conn, _intent, _summary| {
            Box::pin(async {
                crate::domain::outbound::DeliveryResult::Skip {
                    reason: "unused in announcement sync tests".to_string(),
                }
            })
        },
        |conn, channel_id, message_id, content| {
            Box::pin(async move {
                let url = adk_runtime::services::discord_http::discord_api_url(
                    &conn.discord_api_base,
                    &format!("channels/{channel_id}/messages/{message_id}"),
                );
                let resp = conn
                    .client
                    .patch(&url)
                    .header("Authorization", format!("Bot {}", conn.token))
                    .json(&json!({ "content": content }))
                    .send()
                    .await
                    .map_err(|error| {
                        crate::domain::outbound::port::DispatchMessagePostError::new(
                            crate::domain::outbound::port::DispatchMessagePostErrorKind::Other,
                            error.to_string(),
                        )
                    })?;
                if !resp.status().is_success() {
                    return Err(
                        crate::domain::outbound::port::DispatchMessagePostError::new(
                            crate::domain::outbound::port::DispatchMessagePostErrorKind::Other,
                            format!("mock discord returned HTTP {}", resp.status()),
                        ),
                    );
                }
                Ok(message_id.to_string())
            })
        },
    );
}

impl MockDiscordHarness {
    async fn start() -> Self {
        use axum::extract::{Path as AxumPath, State};
        use axum::routing::patch;
        use axum::{Json, Router};

        install_test_discord_http_port();
        let env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();

        let root_dir = tempfile::TempDir::new().expect("create mock agentdesk root");
        let _ = crate::runtime_layout::ensure_credential_layout(root_dir.path());
        let token_path = crate::runtime_layout::credential_token_path(
            root_dir.path(),
            crate::domain::bot_role::UtilityBotRole::Notify.alias(),
        );
        std::fs::create_dir_all(token_path.parent().expect("token parent dir"))
            .expect("create credential dir");
        std::fs::write(&token_path, "test-notify-token").expect("write notify token");

        let edits = Arc::new(std::sync::Mutex::new(Vec::<(String, String, Value)>::new()));
        let app = Router::new()
            .route(
                "/api/v10/channels/{channel_id}/messages/{message_id}",
                patch(
                    |State(edits): State<Arc<std::sync::Mutex<Vec<(String, String, Value)>>>>,
                     AxumPath((channel_id, message_id)): AxumPath<(String, String)>,
                     Json(payload): Json<Value>| async move {
                        edits.lock().expect("edits lock").push((
                            channel_id,
                            message_id.clone(),
                            payload,
                        ));
                        Json(json!({ "id": message_id }))
                    },
                ),
            )
            .with_state(Arc::clone(&edits));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock discord server");
        let base = format!("http://{}", listener.local_addr().expect("mock addr"));
        let api_env = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_DISCORD_API_BASE_URL",
            std::ffi::OsStr::new(&base),
        );
        let root_env = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root_dir.path().as_os_str(),
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve mock discord");
        });

        Self {
            edits,
            server,
            _root_dir: root_dir,
            _api_env: api_env,
            _root_env: root_env,
            _env_lock: env_lock,
        }
    }

    fn captured_edits(&self) -> Vec<(String, String, Value)> {
        self.edits.lock().expect("edits lock").clone()
    }
}

impl Drop for MockDiscordHarness {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[tokio::test]
async fn zero_open_announcements_skips_git_scan_and_runs_single_select() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(1).await;
    seed_github_repo(&pool, ANNOUNCEMENT_TEST_REPO).await;

    // Seed a real temporary git repo with 120 historical #<number> commits.
    let commit_issues: Vec<i64> = (1..=120).collect();
    let repo_dir = create_temp_git_repo_with_issue_commits(&commit_issues);
    let repo_dir_str = repo_dir.path().to_str().expect("utf8 path").to_string();
    let scanned_if_run = crate::services::git::git_mainline_issue_numbers(&repo_dir_str)
        .expect("direct git scan should succeed");
    assert_eq!(scanned_if_run.len(), 120);

    let closed_issues: Vec<GhIssue> = (1..=25)
        .map(|n| closed_announcement_issue(n, &format!("Historical closed #{n}"), None))
        .collect();

    let scanner_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let scanner_calls_clone = Arc::clone(&scanner_calls);
    let before = issue_announcements_table_stats(&pool).await;

    sync_github_issues_for_repo_pg_with_adapter_and_mainline(
        &pool,
        ANNOUNCEMENT_TEST_REPO,
        &closed_issues,
        &ScriptedGitHub::default(),
        move |_| {
            scanner_calls_clone.fetch_add(1, Ordering::SeqCst);
            crate::services::git::git_mainline_issue_numbers(&repo_dir_str)
                .expect("git mainline scan")
        },
    )
    .await
    .expect("sync should succeed");

    let after = issue_announcements_table_stats(&pool).await;
    let scan_delta = after.scans - before.scans;
    let update_delta = after.updates - before.updates;

    assert_eq!(
        scanner_calls.load(Ordering::SeqCst),
        0,
        "git_mainline_issue_numbers must be skipped when zero open announcements exist"
    );
    assert_eq!(update_delta, 0, "no announcement rows should be updated");
    assert!(
        scan_delta <= 1,
        "expected at most 1 SELECT against issue_announcements, got {scan_delta}"
    );
    assert_eq!(scan_delta, 1, "expected exactly 1 batch SELECT");

    let last_synced_at: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT last_synced_at FROM github_repos WHERE id = $1")
            .bind(ANNOUNCEMENT_TEST_REPO)
            .fetch_one(&pool)
            .await
            .expect("query last_synced_at");
    assert!(
        last_synced_at.is_some(),
        "github_repos.last_synced_at must still be updated"
    );

    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn completes_closed_and_mainline_announcements_without_querying_non_announced_commits() {
    use sqlx::Row;

    let harness = MockDiscordHarness::start().await;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(1).await;
    seed_github_repo(&pool, ANNOUNCEMENT_TEST_REPO).await;

    // Seed two open announcements:
    // - #201 will match a closed GhIssue with a linked PR
    // - #202 is only referenced in mainline git commits (not in fetched GhIssues)
    seed_open_announcement(
        &pool,
        ANNOUNCEMENT_TEST_REPO,
        201,
        "Closed with PR",
        "7001",
        "9001",
    )
    .await;
    seed_open_announcement(
        &pool,
        ANNOUNCEMENT_TEST_REPO,
        202,
        "Mainline merged only",
        "7001",
        "9002",
    )
    .await;

    // Seed a temp git repo with 120 non-announced commits plus #201 and #202.
    let mut commit_issues: Vec<i64> = (1001..=1120).collect();
    commit_issues.push(201);
    commit_issues.push(202);
    let repo_dir = create_temp_git_repo_with_issue_commits(&commit_issues);
    let repo_dir_str = repo_dir.path().to_str().expect("utf8 path").to_string();

    let pr_url = format!("https://github.com/{ANNOUNCEMENT_TEST_REPO}/pull/501");
    let closed_issues = vec![
        closed_announcement_issue(201, "Closed with PR", Some((501, &pr_url))),
        closed_announcement_issue(999, "Unannounced closed issue", None),
    ];

    let scanner_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let scanner_calls_clone = Arc::clone(&scanner_calls);
    let before = issue_announcements_table_stats(&pool).await;

    sync_github_issues_for_repo_pg_with_adapter_and_mainline(
        &pool,
        ANNOUNCEMENT_TEST_REPO,
        &closed_issues,
        &ScriptedGitHub::default(),
        move |_| {
            scanner_calls_clone.fetch_add(1, Ordering::SeqCst);
            crate::services::git::git_mainline_issue_numbers(&repo_dir_str)
                .expect("git mainline scan")
        },
    )
    .await
    .expect("sync should succeed");

    let after = issue_announcements_table_stats(&pool).await;
    let scan_delta = after.scans - before.scans;
    let update_delta = after.updates - before.updates;
    let select_scans = scan_delta - update_delta;

    assert_eq!(
        scanner_calls.load(Ordering::SeqCst),
        1,
        "git_mainline_issue_numbers should run once when an open announcement remains"
    );
    assert_eq!(update_delta, 2, "both open announcements should be updated");
    assert_eq!(
        select_scans, 1,
        "expected exactly 1 SELECT (batch preload) and 0 queries for non-announced commits; total_scans={scan_delta}, updates={update_delta}"
    );

    let row_201 = sqlx::query(
        "SELECT completed_at, completion_kind, completion_pr_number, completion_pr_url
         FROM issue_announcements
         WHERE repo = $1 AND issue_number = 201",
    )
    .bind(ANNOUNCEMENT_TEST_REPO)
    .fetch_one(&pool)
    .await
    .expect("fetch #201");
    assert!(
        row_201
            .try_get::<Option<DateTime<Utc>>, _>("completed_at")
            .unwrap()
            .is_some()
    );
    assert_eq!(
        row_201
            .try_get::<Option<String>, _>("completion_kind")
            .unwrap()
            .as_deref(),
        Some("merged")
    );
    assert_eq!(
        row_201
            .try_get::<Option<i64>, _>("completion_pr_number")
            .unwrap(),
        Some(501)
    );
    assert_eq!(
        row_201
            .try_get::<Option<String>, _>("completion_pr_url")
            .unwrap()
            .as_deref(),
        Some(pr_url.as_str())
    );

    let row_202 = sqlx::query(
        "SELECT completed_at, completion_kind, completion_pr_number, completion_pr_url
         FROM issue_announcements
         WHERE repo = $1 AND issue_number = 202",
    )
    .bind(ANNOUNCEMENT_TEST_REPO)
    .fetch_one(&pool)
    .await
    .expect("fetch #202");
    assert!(
        row_202
            .try_get::<Option<DateTime<Utc>>, _>("completed_at")
            .unwrap()
            .is_some()
    );
    assert_eq!(
        row_202
            .try_get::<Option<String>, _>("completion_kind")
            .unwrap()
            .as_deref(),
        Some("merged")
    );
    assert_eq!(
        row_202
            .try_get::<Option<i64>, _>("completion_pr_number")
            .unwrap(),
        None
    );
    assert_eq!(
        row_202
            .try_get::<Option<String>, _>("completion_pr_url")
            .unwrap(),
        None
    );

    let edits = harness.captured_edits();
    assert_eq!(edits.len(), 2, "expected exactly 2 Discord edit calls");
    assert_eq!(edits[0].1, "9001");
    assert_eq!(edits[1].1, "9002");

    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn all_open_announcements_closed_by_github_skips_git_scan() {
    use sqlx::Row;

    let harness = MockDiscordHarness::start().await;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_github_repo(&pool, ANNOUNCEMENT_TEST_REPO).await;

    seed_open_announcement(
        &pool,
        ANNOUNCEMENT_TEST_REPO,
        301,
        "Closed without PR",
        "7001",
        "9003",
    )
    .await;

    let scanner_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let scanner_calls_clone = Arc::clone(&scanner_calls);
    let closed_issues = vec![closed_announcement_issue(301, "Closed without PR", None)];

    sync_github_issues_for_repo_pg_with_adapter_and_mainline(
        &pool,
        ANNOUNCEMENT_TEST_REPO,
        &closed_issues,
        &ScriptedGitHub::default(),
        move |_| {
            scanner_calls_clone.fetch_add(1, Ordering::SeqCst);
            vec![301]
        },
    )
    .await
    .expect("sync should succeed");

    assert_eq!(
        scanner_calls.load(Ordering::SeqCst),
        0,
        "git_mainline_issue_numbers must be skipped when all open announcements matched closed GitHub issues"
    );

    let row_301 = sqlx::query(
        "SELECT completed_at, completion_kind, completion_pr_number, completion_pr_url
         FROM issue_announcements
         WHERE repo = $1 AND issue_number = 301",
    )
    .bind(ANNOUNCEMENT_TEST_REPO)
    .fetch_one(&pool)
    .await
    .expect("fetch #301");
    assert!(
        row_301
            .try_get::<Option<DateTime<Utc>>, _>("completed_at")
            .unwrap()
            .is_some()
    );
    assert_eq!(
        row_301
            .try_get::<Option<String>, _>("completion_kind")
            .unwrap()
            .as_deref(),
        Some("closed")
    );
    assert_eq!(
        row_301
            .try_get::<Option<i64>, _>("completion_pr_number")
            .unwrap(),
        None
    );
    assert_eq!(
        row_301
            .try_get::<Option<String>, _>("completion_pr_url")
            .unwrap(),
        None
    );
    assert_eq!(harness.captured_edits().len(), 1);

    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn single_issue_complete_issue_announcement_pg_still_works() {
    use crate::services::issue_announcements::{
        IssueCompletionEvent, IssueCompletionKind, complete_issue_announcement_pg,
    };

    let harness = MockDiscordHarness::start().await;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;

    // Miss returns Ok(false).
    let missed = complete_issue_announcement_pg(
        &pool,
        IssueCompletionEvent {
            repo: ANNOUNCEMENT_TEST_REPO.to_string(),
            issue_number: 404,
            title: Some("Missing".to_string()),
            kind: IssueCompletionKind::Closed,
            pr_number: None,
            pr_url: None,
        },
    )
    .await
    .expect("miss should not error");
    assert!(!missed);

    // Hit returns Ok(true) and completes the row.
    seed_open_announcement(
        &pool,
        ANNOUNCEMENT_TEST_REPO,
        405,
        "Single issue completion",
        "7001",
        "9005",
    )
    .await;
    let completed = complete_issue_announcement_pg(
        &pool,
        IssueCompletionEvent {
            repo: ANNOUNCEMENT_TEST_REPO.to_string(),
            issue_number: 405,
            title: Some("Single issue completion".to_string()),
            kind: IssueCompletionKind::Closed,
            pr_number: None,
            pr_url: None,
        },
    )
    .await
    .expect("hit should succeed");
    assert!(completed);
    assert_eq!(harness.captured_edits().len(), 1);

    pool.close().await;
    db.drop().await;
}
