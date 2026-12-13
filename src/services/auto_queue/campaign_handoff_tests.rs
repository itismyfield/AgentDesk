use crate::db::campaigns::{self, Campaign, CampaignInput, NodeStatus};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::engine::PolicyEngine;
use crate::services::auto_queue::route::campaign_handoff::HandoffReport;
use crate::services::auto_queue::route::hand_off_ready_nodes_pg;
use crate::test_support::wait::poll_within;

const REPO: &str = "Owner/Repo";

fn issue(number: i64) -> String {
    format!("https://github.com/owner/repo/issues/{number}")
}

async fn seed_card(pool: &sqlx::PgPool, number: i64, status: &str, agent: Option<&str>) {
    sqlx::query(
        "INSERT INTO kanban_cards (id, title, status, assigned_agent_id, repo_id, github_issue_number)
         VALUES ($1, $1, $2, $3, $4, $5)",
    )
    .bind(format!("card-{number}"))
    .bind(status)
    .bind(agent)
    .bind(REPO)
    .bind(number)
    .execute(pool)
    .await
    .expect("seed campaign node card");
}

/// a(#1) -> b(#2); c has no issue, d's card has no agent, e's issue has no card.
async fn seed(pool: &sqlx::PgPool) -> Campaign {
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ('agent-x', 'Agent X', 'claude', '9100')",
    )
    .execute(pool)
    .await
    .expect("seed agent");
    seed_card(pool, 1, "backlog", Some("agent-x")).await;
    seed_card(pool, 2, "backlog", Some("agent-x")).await;
    seed_card(pool, 4, "ready", None).await;
    let node = |id: &str, issue_url: Option<String>, deps: &[&str]| {
        serde_json::json!({"id": id, "title": id, "status": "pending", "stage": "implement",
                           "round": 1, "issue_url": issue_url, "dependencies": deps})
    };
    let input: CampaignInput = serde_json::from_value(serde_json::json!({
        "title": "Handoff", "status": "active", "round": 1,
        "nodes": [node("a", Some(issue(1)), &[]), node("b", Some(issue(2)), &["a"]),
                  node("c", None, &[]), node("d", Some(issue(4)), &[]),
                  node("e", Some(issue(5)), &[])]
    }))
    .expect("campaign fixture");
    campaigns::create(pool, "handoff".into(), input)
        .await
        .expect("create campaign")
}

fn engine(pool: &sqlx::PgPool) -> PolicyEngine {
    PolicyEngine::new_with_pg(
        &crate::config::Config::default(),
        Some(pool.clone()),
        crate::services::discord::health::slot_row_host_refusal,
    )
    .expect("test engine")
}

async fn handoff(pool: &sqlx::PgPool, engine: &PolicyEngine, campaign: &Campaign) -> HandoffReport {
    hand_off_ready_nodes_pg(pool, engine, campaign)
        .await
        .expect("campaign handoff")
}

fn queued_nodes(report: &HandoffReport) -> Vec<&str> {
    report.queued.iter().map(|q| q.node_id.as_str()).collect()
}

async fn entry_for(pool: &sqlx::PgPool, card_id: &str) -> Option<(String, String, i64)> {
    sqlx::query_as(
        "SELECT run_id, status, COALESCE(thread_group, 0)::BIGINT FROM auto_queue_entries
         WHERE kanban_card_id = $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(card_id)
    .fetch_optional(pool)
    .await
    .expect("load entry")
}

#[tokio::test]
async fn postgres_campaign_hands_off_only_nodes_whose_dependencies_are_done_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let engine = engine(&pool);
    let campaign = seed(&pool).await;

    let first = handoff(&pool, &engine, &campaign).await;
    assert_eq!(queued_nodes(&first), ["a"]);
    let waiting: Vec<_> = first
        .waiting
        .iter()
        .map(|w| (w.node_id.as_str(), w.reason))
        .collect();
    assert_eq!(
        waiting,
        [
            ("c", "no_issue_card"),
            ("d", "no_assigned_agent"),
            ("e", "no_issue_card")
        ]
    );
    let (run_id, entry_status, group) = entry_for(&pool, "card-1").await.expect("a queued");
    assert_eq!((entry_status.as_str(), group), ("pending", 0));
    let run: (String, String, String, Option<String>, String) = sqlx::query_as(
        "SELECT r.status, r.ai_model, r.review_mode, r.agent_id, c.status
         FROM auto_queue_runs r, kanban_cards c WHERE r.id = $1 AND c.id = 'card-1'",
    )
    .bind(&run_id)
    .fetch_one(&pool)
    .await
    .expect("campaign run");
    let expected = ("active", "campaign", "disabled", Some("agent-x"), "ready");
    assert_eq!(
        (
            run.0.as_str(),
            run.1.as_str(),
            run.2.as_str(),
            run.3.as_deref(),
            run.4.as_str()
        ),
        expected,
        "a campaign run without phase gates, and the backlog card prepared like generate does"
    );

    let again = handoff(&pool, &engine, &campaign).await;
    assert!(again.queued.is_empty(), "a queued node is not queued twice");

    sqlx::query(
        "WITH card AS (UPDATE kanban_cards SET status = 'done' WHERE id = 'card-1')
         UPDATE auto_queue_entries SET status = 'done' WHERE kanban_card_id = 'card-1'",
    )
    .execute(&pool)
    .await
    .expect("finish card-1 and its entry");
    let mut held = campaign.clone();
    held.nodes[0].input.status = NodeStatus::Failed;
    let held_report = handoff(&pool, &engine, &held).await;
    assert!(
        held_report.queued.is_empty(),
        "a person's failed verdict outranks the finished card"
    );
    let next = handoff(&pool, &engine, &campaign).await;
    assert_eq!(
        queued_nodes(&next),
        ["b"],
        "a finished card satisfies its dependents"
    );
    let (b_run, _, b_group) = entry_for(&pool, "card-2").await.expect("b queued");
    assert_eq!(
        (b_run.as_str(), b_group),
        (run_id.as_str(), 1),
        "joins the live run in a new lane"
    );

    sqlx::query("UPDATE auto_queue_entries SET status = 'failed' WHERE kanban_card_id = 'card-2'")
        .execute(&pool)
        .await
        .expect("fail b");
    let stopped = handoff(&pool, &engine, &campaign).await;
    assert!(stopped.queued.is_empty());
    assert!(
        stopped
            .waiting
            .iter()
            .any(|w| w.node_id == "b" && w.reason == "previous_attempt_stopped"),
        "a stopped attempt waits for a person instead of looping"
    );

    pool.close().await;
    fixture.drop().await;
}

async fn lock_waiter_sample(pool: &sqlx::PgPool, query_like: &str) -> Result<(), String> {
    let waiting: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                        WHERE datname = current_database() AND wait_event_type = 'Lock'
                          AND query LIKE $1)",
    )
    .bind(query_like)
    .fetch_one(pool)
    .await
    .expect("inspect lock waits");
    if waiting {
        Ok(())
    } else {
        Err(format!("handoff never waited on {query_like}"))
    }
}

fn spawn_handoff(
    pool: &sqlx::PgPool,
    engine: &PolicyEngine,
    campaign: &Campaign,
) -> tokio::task::JoinHandle<HandoffReport> {
    let (pool, engine, campaign) = (pool.clone(), engine.clone(), campaign.clone());
    tokio::spawn(async move { handoff(&pool, &engine, &campaign).await })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_campaign_handoff_drops_nodes_when_a_newer_save_lands_first_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate_with_max_connections(8).await;
    let engine = engine(&pool);
    let campaign = seed(&pool).await;
    let mut holder = pool.begin().await.expect("begin handoff-lock holder");
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('campaign-handoff'))")
        .execute(&mut *holder)
        .await
        .expect("hold handoff lock");

    let task = spawn_handoff(&pool, &engine, &campaign);
    poll_within(
        async || lock_waiter_sample(&pool, "%campaign-handoff%").await,
        std::time::Duration::from_secs(10),
        "PostgreSQL lock waiter",
    )
    .await
    .unwrap();
    let mut paused = serde_json::to_value(&campaign).expect("encode");
    paused["status"] = serde_json::json!("paused");
    let paused: CampaignInput = serde_json::from_value(paused).expect("decode");
    campaigns::replace(&pool, &campaign.id, campaign.revision, paused)
        .await
        .expect("pause while the handoff waits");
    holder.commit().await.expect("release handoff lock");
    let report = task.await.expect("handoff task");

    assert!(
        report.queued.is_empty(),
        "a pause saved first holds back new work"
    );
    assert!(
        report
            .waiting
            .iter()
            .any(|w| w.node_id == "a" && w.reason == "campaign_changed")
    );
    assert!(entry_for(&pool, "card-1").await.is_none());

    pool.close().await;
    fixture.drop().await;
}

/// Generate commits an unstarted queue while the handoff waits to create a run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_campaign_handoff_waits_behind_a_queue_generated_meanwhile_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate_with_max_connections(8).await;
    let engine = engine(&pool);
    let campaign = seed(&pool).await;
    let mut holder = pool.begin().await.expect("begin run-creation holder");
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('aq_run_create'))")
        .execute(&mut *holder)
        .await
        .expect("hold run creation");

    let task = spawn_handoff(&pool, &engine, &campaign);
    poll_within(
        async || lock_waiter_sample(&pool, "%aq_run_create%").await,
        std::time::Duration::from_secs(10),
        "PostgreSQL lock waiter",
    )
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO auto_queue_runs (id, repo, agent_id, status) VALUES ('preview', $1, 'agent-x', 'generated')",
    )
    .bind(REPO)
    .execute(&mut *holder)
    .await
    .expect("generate a queue");
    holder.commit().await.expect("commit generated queue");
    let report = task.await.expect("handoff task");

    assert!(
        report.queued.is_empty(),
        "no run starts beside an unstarted queue"
    );
    let a = report
        .waiting
        .iter()
        .find(|w| w.node_id == "a")
        .expect("a waits");
    assert_eq!(
        (a.reason, a.detail.as_deref()),
        ("queue_not_started", Some("preview"))
    );
    let runs: Vec<String> = sqlx::query_scalar("SELECT id FROM auto_queue_runs")
        .fetch_all(&pool)
        .await
        .expect("list runs");
    assert_eq!(runs, ["preview"]);

    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_campaign_handoff_waits_for_deploy_commit_before_following_a_done_card_pg() {
    use crate::db::campaigns::deploy_checks::{
        self, CheckReceipt, HostEvidence, HostRollout, Observation, Probe, Rollout, Targets,
        Verdict,
    };
    use chrono::{Duration, Utc};
    use serde_json::json;
    use std::collections::{BTreeMap, BTreeSet};
    use uuid::Uuid;

    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let engine = engine(&pool);
    let campaign = seed(&pool).await;
    let sha = "a".repeat(40);
    let mut input = serde_json::to_value(&campaign).unwrap();
    input["nodes"][0]["phase"] = json!("deploy_check");
    input["nodes"][0]["status"] = json!("blocked");
    input["nodes"][0]["head_sha"] = json!(sha);
    input["nodes"][0]["wait"] = json!({"kind":"deploy","ref":sha});
    input["nodes"][0]["due_at"] = json!(Utc::now() + Duration::hours(1));
    input["nodes"][0]["deploy_target"] = json!("front");
    input["nodes"][0]["checks"] =
        json!([{"kind":"api","probe":"health_detail","cmd":"display only","due_h":1}]);
    let armed = campaigns::replace_with_deploy_targets(
        &pool,
        &campaign.id,
        campaign.revision,
        serde_json::from_value(input).unwrap(),
        &Targets {
            local: Some("front".into()),
            configured: BTreeSet::new(),
        },
    )
    .await
    .unwrap();
    sqlx::query("UPDATE kanban_cards SET status = 'done' WHERE id = 'card-1'")
        .execute(&pool)
        .await
        .unwrap();
    let run = Uuid::new_v4();
    let boot = Uuid::new_v4().to_string();
    let digest = "d".repeat(64);
    let started_at = armed.nodes[0]
        .deploy_verification
        .as_ref()
        .unwrap()
        .armed_at;
    let rollout = Rollout {
        rollout_id: run,
        release_sha: sha.clone(),
        deploy_target: "front".into(),
        started_at,
        hosts: BTreeMap::from([(
            "front".into(),
            HostRollout {
                previous_boot: Uuid::new_v4().to_string(),
                boot: boot.clone(),
                binary_digest: digest.clone(),
                checks: BTreeMap::new(),
            },
        )]),
    };
    let observed = Observation {
        rollout,
        verified_at: Utc::now(),
        hosts: BTreeMap::from([(
            "front".into(),
            HostEvidence {
                boot,
                binary_digest: digest,
                boot_started_at_ms: started_at.timestamp_millis() + 1,
            },
        )]),
    };
    deploy_checks::observe(
        &pool,
        &armed.id,
        armed.revision,
        observed,
        &BTreeSet::from([sha]),
        Utc::now(),
    )
    .await
    .unwrap();
    let running = campaigns::get(&pool, &armed.id).await.unwrap();
    assert_eq!(running.nodes[0].input.status, NodeStatus::Running);
    assert!(handoff(&pool, &engine, &running).await.queued.is_empty());
    assert!(entry_for(&pool, "card-2").await.is_none());
    let claim = deploy_checks::claim(&pool, &armed.id, Utc::now())
        .await
        .unwrap()
        .unwrap();
    let committed = deploy_checks::settle(
        &pool,
        &claim,
        BTreeMap::from([(
            Probe::HealthDetail,
            CheckReceipt {
                verdict: Verdict::Passed,
                evidence_ref: format!("rollout:{run}"),
            },
        )]),
        Utc::now(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(committed.nodes[0].input.status, NodeStatus::Completed);
    let handed = handoff(&pool, &engine, &committed).await;
    assert_eq!(queued_nodes(&handed), ["b"]);
    assert!(handoff(&pool, &engine, &committed).await.queued.is_empty());
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM auto_queue_entries WHERE kanban_card_id = 'card-2'"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        1
    );
    pool.close().await;
    fixture.drop().await;
}
