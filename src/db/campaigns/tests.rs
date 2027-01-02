use super::*;

fn checkpoint(id: String, input: CampaignInput, previous: Option<&Campaign>) -> Campaign {
    checkpoint_with_deploy_plan(id, input, previous, Default::default())
}

fn input() -> CampaignInput {
    serde_json::from_value(serde_json::json!({
        "title": "Session continuity", "status": "active", "round": 2,
        "nodes": [
            {"id": "implement", "title": "Persist checkpoints", "status": "completed",
             "stage": "implement", "round": 2, "evidence": ["Tests passed"],
             "details": "Keep canonical progress across context clears.",
             "acceptance": ["Concurrent updates cannot lose progress"],
             "findings": ["Process-local state cannot survive provider quota termination"],
             "evidence_records": [{"summary": "CAS is fenced", "command": "cargo test campaigns",
                  "result": "passed", "head_sha": "abc123", "references": []}]},
            {"id": "review", "title": "Review checkpoint", "status": "pending",
             "stage": "review", "round": 2, "dependencies": ["implement"],
             "next_action": "Review the persisted CAS evidence and run the concurrent-write test"}
        ]
    }))
    .expect("campaign fixture")
}

#[tokio::test]
async fn postgres_campaign_concurrent_cas_and_reconnect_preserve_canonical_history_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let mut initial = input();
    initial.nodes[0].group = Some("  구현  ".into());
    initial.nodes[1].group = Some(" \n\t ".into());
    let first = create(&pool, "continuity".into(), initial)
        .await
        .expect("create");
    assert_eq!(first.revision, 1);
    assert_eq!(first.nodes[0].input.group.as_deref(), Some("구현"));
    assert_eq!(first.nodes[1].input.group, None);
    assert!(matches!(
        create(&pool, "continuity".into(), input()).await,
        Err(CampaignError::Conflict)
    ));
    let mut left_input = input();
    left_input.nodes[1].session_id = Some("session-left".into());
    left_input.nodes[0].group = Some("  backend  ".into());
    let mut right_input = input();
    right_input.nodes[1].session_id = Some("session-right".into());
    right_input.nodes[0].group = Some("  review  ".into());
    let (left, right) = tokio::join!(
        replace(&pool, "continuity", 1, left_input),
        replace(&pool, "continuity", 1, right_input)
    );
    assert_eq!(usize::from(left.is_ok()) + usize::from(right.is_ok()), 1);
    let (winner, loser) = if left.is_ok() {
        (left, right)
    } else {
        (right, left)
    };
    let winner = winner.expect("one winner");
    assert!(matches!(loser, Err(CampaignError::Conflict)));
    assert_eq!(winner.revision, 2);
    assert!(matches!(
        winner.nodes[0].input.group.as_deref(),
        Some("backend" | "review")
    ));
    let winning_group = winner.nodes[0].input.group.clone();
    let mut invalid = input();
    invalid.nodes[0].dependencies.push("review".into());
    assert!(matches!(
        replace(&pool, "continuity", 2, invalid).await,
        Err(CampaignError::Validation(_))
    ));
    pool.close().await;
    let restarted = fixture.connect_and_migrate().await;
    let restored = get(&restarted, "continuity").await.expect("restore");
    assert_eq!(
        serde_json::to_value(restored).unwrap(),
        serde_json::to_value(winner).unwrap()
    );
    let revisions = history(&restarted, "continuity").await.expect("history");
    assert_eq!(
        revisions.iter().map(|v| v.revision).collect::<Vec<_>>(),
        [2, 1]
    );
    assert_eq!(revisions[0].nodes[0].input.group, winning_group);
    assert_eq!(revisions[1].nodes[0].input.group.as_deref(), Some("구현"));
    let mut cleared_input = input();
    cleared_input.nodes[0].group = Some(" \t ".into());
    let cleared = replace(&restarted, "continuity", 2, cleared_input)
        .await
        .expect("clear group");
    assert_eq!(cleared.nodes[0].input.group, None);
    let revisions = history(&restarted, "continuity")
        .await
        .expect("group history");
    assert_eq!(revisions[0].revision, 3);
    assert_eq!(revisions[1].nodes[0].input.group, winning_group);
    assert_eq!(list(&restarted, 100, 0).await.expect("list").len(), 1);
    restarted.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_campaign_decision_waits_replay_choices_and_expiry_after_reconnect_pg() {
    use crate::db::decisions::{discussion, requests};
    use crate::domain::decision_options::OptionRow;
    use serde_json::json;
    use stale::StaleReason::{Overdue, WaitRejected, WaitSatisfied};

    const CAMPAIGN: &str = "decision-replay";
    const OWNER: u64 = 17;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let sha = "ab".repeat(20);
    let now = Utc::now();
    let options: Vec<OptionRow> = serde_json::from_value(json!([
        {"label": "Hold", "key": "hold"}, {"label": "Proceed", "key": "go"}
    ]))
    .unwrap();
    let mut ids = HashMap::new();
    let mut nodes = Vec::new();
    for node in ["approved", "rejected", "expired", "open"] {
        let wait = requests::CampaignWait {
            campaign_id: CAMPAIGN.into(),
            node_id: node.into(),
            phase: NodePhase::LandingPrep,
            head_sha: sha.clone(),
            attempt: 0,
            approve: "go".into(),
        };
        let ask = requests::NewRequest {
            agent_id: "asker",
            logical_channel_id: 71,
            target_channel_id: 71,
            request_ref: node,
            idempotency_key: node,
            payload_sha256: "payload",
            capability_sha256: "capability",
            title: node,
            context: "",
            images: &[],
            uploads: &[],
            options: &options,
            multiple: false,
            record_only: true,
            blocking: false,
            expires_at: None,
            campaign_wait: Some(&wait),
            recipient: None,
            stage_run_id: None,
            scope: requests::Scope::Forum,
        };
        let mut tx = pool.begin().await.unwrap();
        let requests::Stored::Created(id) = requests::store_once(&mut tx, &ask).await.unwrap()
        else {
            panic!("expected a new request for {node}");
        };
        tx.commit().await.unwrap();
        ids.insert(node, id);
        let due_in = chrono::Duration::days(if node == "expired" { -1 } else { 1 });
        nodes.push(
            json!({"id": node, "title": node, "status": "blocked", "stage": "gate",
            "phase": "landing_prep", "round": 1, "head_sha": sha,
            "due_at": now + due_in, "wait": {"kind": "decision", "ref": id}}),
        );
    }
    let input = serde_json::from_value(json!({"title": "Decision replay", "status": "active",
        "round": 1, "nodes": nodes}))
    .unwrap();
    let initial = create(&pool, CAMPAIGN.into(), input).await.unwrap();
    let judged = stale::judged_waits(&pool, &[initial], Some(OWNER))
        .await
        .unwrap();
    assert!(judged.is_empty());

    for (node, ordinal, post) in [("approved", 2, 81), ("rejected", 1, 82)] {
        let id = ids[node];
        assert!(
            requests::begin_publication(&pool, id, 31, 32, 33, &[])
                .await
                .unwrap()
        );
        let posted = requests::PublicationOutcome::Disabled {
            thread_id: post,
            message_id: post,
        };
        assert!(
            requests::settle_publication(&pool, id, posted)
                .await
                .unwrap()
        );
        let request = requests::load(&pool, id).await.unwrap().unwrap();
        let by = (
            OWNER,
            discussion::Source::Dashboard {
                idempotency_key: None,
            },
        );
        assert!(matches!(
            discussion::admit(&pool, &request, by, Some(&[ordinal]), "choice")
                .await
                .unwrap(),
            discussion::Admission::Recorded(_)
        ));
    }
    pool.close().await;

    let reopened = db.connect_and_migrate().await;
    let restored = get(&reopened, CAMPAIGN).await.unwrap();
    let campaigns = std::slice::from_ref(&restored);
    let replayed = stale::judged_waits(&reopened, campaigns, Some(OWNER))
        .await
        .unwrap();
    assert_eq!(
        replayed[CAMPAIGN],
        HashMap::from([
            ("approved".into(), WaitSatisfied),
            ("rejected".into(), WaitRejected),
        ])
    );
    let expired_node = restored
        .nodes
        .iter()
        .find(|node| node.input.id == "expired")
        .unwrap();
    let expired =
        uuid::Uuid::parse_str(&expired_node.input.wait.as_ref().unwrap().reference).unwrap();
    let mut tx = reopened.begin().await.unwrap();
    assert!(matches!(
        discussion::end_if_decided(&mut tx, expired).await.unwrap(),
        Some(discussion::Ending::Expired)
    ));
    tx.commit().await.unwrap();
    let judged = stale::judged_waits(&reopened, campaigns, Some(OWNER))
        .await
        .unwrap();
    let stale = stale::stale_nodes(&restored, now, &judged);
    let gates = serde_json::to_value(priority::gates(&restored, &stale)).unwrap();
    assert_eq!(gates.as_array().unwrap().len(), 1);
    assert_eq!(gates[0]["node_id"], "open");
    assert_eq!(gates[0]["awaiting_human"], true);
    let reasons: Vec<_> = stale
        .iter()
        .map(|n| (n.node_id.as_str(), n.reasons.clone()))
        .collect();
    assert_eq!(
        reasons,
        [
            ("approved", vec![WaitSatisfied]),
            ("rejected", vec![WaitRejected]),
            ("expired", vec![WaitRejected, Overdue]),
        ]
    );
    let expiry = requests::load(&reopened, expired).await.unwrap().unwrap();
    assert!(expiry.closed_at.is_some() && expiry.selected_options.is_none());
    assert_eq!(expiry.conclusion.as_deref(), Some("기한 만료"));
    reopened.close().await;
    db.drop().await;
}

#[tokio::test]
async fn postgres_campaign_revision_history_stays_bounded_by_retention_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    create(&pool, "bounded".into(), input())
        .await
        .expect("create");
    let writes = REVISION_RETENTION + 5;
    for revision in 1..=writes {
        let mut next = input();
        next.nodes[1].next_action = Some(format!("write {revision}"));
        replace(&pool, "bounded", revision, next)
            .await
            .expect("replace");
    }
    let stored: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM campaign_revisions WHERE campaign_id = $1")
            .bind("bounded")
            .fetch_one(&pool)
            .await
            .expect("stored revision count");
    assert_eq!(stored, REVISION_RETENTION);
    assert_eq!(REVISION_RETENTION, 10);
    let retained = history(&pool, "bounded").await.expect("history");
    assert_eq!(retained.len(), usize::try_from(REVISION_RETENTION).unwrap());
    let newest = writes + 1;
    let oldest_kept = newest - REVISION_RETENTION + 1;
    assert_eq!(retained.first().expect("newest").revision, newest);
    assert_eq!(retained.last().expect("oldest kept").revision, oldest_kept);

    assert_eq!(get(&pool, "bounded").await.expect("live").revision, newest);
    pool.close().await;
    fixture.drop().await;
}

#[test]
fn legacy_node_documents_load_without_glance_fields_and_keep_their_time() {
    let mut first = checkpoint("glance".into(), input(), None);
    let old = Utc::now() - chrono::Duration::days(1);
    first.nodes[1].updated_at = old;
    let mut document = serde_json::to_value(&first).unwrap();
    for node in document["nodes"].as_array_mut().unwrap() {
        let node = node.as_object_mut().unwrap();
        node.remove("summary");
        node.remove("benefit");
    }
    let restored: Campaign = serde_json::from_value(document).unwrap();
    assert!(
        restored
            .nodes
            .iter()
            .all(|node| node.input.summary.is_none() && node.input.benefit.is_none())
    );
    let serialized = serde_json::to_value(&restored).unwrap();
    assert!(
        serialized["nodes"][1]["summary"].is_null() && serialized["nodes"][1]["benefit"].is_null()
    );

    let unchanged = checkpoint("glance".into(), input(), Some(&restored));
    assert_eq!(unchanged.nodes[1].updated_at, old);
    let mut next = input();
    next.nodes[1].summary = Some("Resume work without rereading logs".into());
    next.nodes[1].benefit = Some("No lost progress after a restart".into());
    let described = checkpoint("glance".into(), next, Some(&restored));
    assert!(described.nodes[1].updated_at > old);
    let round_trip: Campaign =
        serde_json::from_value(serde_json::to_value(&described).unwrap()).unwrap();
    assert_eq!(
        round_trip.nodes[1].input.benefit.as_deref(),
        Some("No lost progress after a restart")
    );
}

#[tokio::test]
async fn postgres_live_status_reads_the_issue_card_without_touching_the_ledger_pg() {
    use crate::db::{agent_read, test_postgres_db::relation_scans};
    use sqlx::Row;

    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate_with_max_connections(1).await;
    for statement in [
        "INSERT INTO agents(id,name) VALUES ('agent-1','One')",
        "INSERT INTO kanban_cards (id, title, status, repo_id, github_issue_number)
         VALUES ('card-7', 'Seven', 'in_progress', 'Owner/Repo', 7)",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    let mut document = input();
    document.nodes[0].issue_url = Some("https://github.com/owner/repo/issues/7".into());
    document.nodes[1].issue_url = Some("https://github.com/owner/repo/issues/8".into());
    let campaign = create(&pool, "live".into(), document).await.unwrap();
    let tables = ["task_dispatches", "auto_queue_entries"];
    for populated in [false, true] {
        if populated {
            for statement in [
                "INSERT INTO task_dispatches (id, kanban_card_id, to_agent_id, dispatch_type, status, created_at)
                 VALUES ('d-new', 'card-7', 'agent-1', 'review', 'dispatched', NOW())",
                "UPDATE kanban_cards SET latest_dispatch_id = 'd-new' WHERE id = 'card-7'",
                "INSERT INTO auto_queue_runs (id, repo, agent_id, status)
                 VALUES ('run-1', 'Owner/Repo', 'agent-1', 'active')",
                "INSERT INTO auto_queue_entries (id, run_id, kanban_card_id, status)
                 VALUES ('entry-1', 'run-1', 'card-7', 'dispatched')",
                "INSERT INTO sessions (session_key, status, active_dispatch_id, last_heartbeat)
                 VALUES ('session-7', 'turn_active', 'd-new', NOW())",
            ] {
                sqlx::query(statement).execute(&pool).await.unwrap();
            }
        }
        let before = relation_scans(&pool, tables).await;
        let live = live_status(&pool, std::slice::from_ref(&campaign))
            .await
            .unwrap();
        let rows = agent_read::list_agent_rows(&pool).await.unwrap();
        let detail = agent_read::load_agent_row(&pool, "agent-1")
            .await
            .unwrap()
            .unwrap();
        let after = relation_scans(&pool, tables).await;
        assert_eq!(
            after, before,
            "{tables:?} scanned with populated={populated}"
        );
        assert_eq!(rows.len(), 1);
        for row in [&rows[0], &detail] {
            assert_eq!(row.get::<Option<String>, _>("current_task"), None);
        }
        let nodes = &live["live"];
        assert_eq!(nodes.len(), 1, "issue 8 has no card");
        assert_eq!(
            nodes["implement"],
            NodeLiveStatus {
                card_id: "card-7".into(),
                card_status: "in_progress".into(),
                dispatch_id: None,
                dispatch_type: None,
                dispatch_status: None,
                session_status: None,
                session_seen_at: None,
                working_dispatch_id: None,
                working_dispatch_type: None,
                working_session_id: None,
                working_session_status: None,
                working_session_seen_at: None,
                running: false,
                queue_status: None,
            }
        );
    }
    assert_eq!(
        get(&pool, "live").await.unwrap().revision,
        campaign.revision
    );
    pool.close().await;
    fixture.drop().await;
}

#[test]
fn land_prune_keeps_referenced_recent_unfinished_and_non_land_nodes() {
    assert_prune_keeps_protected_nodes("land");
}

fn assert_prune_keeps_protected_nodes(prefix: &str) {
    use serde_json::json;
    let now = Utc::now();
    let cutoff = now - chrono::Duration::hours(24);
    let mut ledger = checkpoint("prune".into(), input(), None);
    let node = ledger.nodes[0].clone();
    ledger.nodes = ["dep","wait","restore","deploy","boundary",
        "recent","running","blocked","issue-done","gone","skipped","owner"]
        .into_iter().map(|key| {
            let mut n = node.clone();
            n.input.id = match key {
                "issue-done" | "owner" => key.into(),
                _ => format!("{prefix}-{key}"),
            };
            n.updated_at = cutoff - chrono::Duration::seconds(1);
            n.input.status = match key {
                "running" => NodeStatus::Running,
                "blocked" | "owner" => NodeStatus::Blocked,
                "skipped" => NodeStatus::Skipped,
                _ => NodeStatus::Completed,
            };
            match key {
                "boundary" => n.updated_at = cutoff,
                "recent" => n.updated_at = now,
                "deploy" => n.deploy_verification = Some(serde_json::from_value(json!({
                    "attempt_id": uuid::Uuid::new_v4(),"stage":"repair","merge_sha":"a".repeat(40),
                    "deploy_target":"local","targets":["local"],"armed_at":cutoff,
                    "deployment_deadline":now,"checks":[]
                })).unwrap()),
                "owner" => {
                    n.input.dependencies = vec![format!("{prefix}-dep")];
                    n.input.wait = Some(NodeWait{kind:WaitKind::Node,reference:format!("{prefix}-wait")});
                    n.auto_closed_from = Some(serde_json::from_value(json!({
                        "status":"blocked","stage":"hold","updated_at":cutoff,"to_status":"completed",
                        "to_stage":"end","issue_url":"https://github.com/org/repo/issues/1","synced_at":cutoff,
                        "wait":{"kind":"node","ref":format!("{prefix}-restore")}
                    })).unwrap());
                }
                _ => {}
            }
            n
        }).collect();
    for status in [
        CampaignStatus::Planned,
        CampaignStatus::Paused,
        CampaignStatus::Completed,
        CampaignStatus::Cancelled,
    ] {
        ledger.status = status;
        assert!(ledger.prune_land_nodes(now).is_empty());
        assert_eq!(ledger.nodes.len(), 12);
    }
    ledger.status = CampaignStatus::Active;
    let [gone, skipped] = ["gone", "skipped"].map(|key| format!("{prefix}-{key}"));
    let summaries = ledger.prune_land_nodes(now);
    assert_eq!(
        summaries
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [&gone, &skipped]
    );
    assert_eq!(ledger.nodes.len(), 10);
    assert!(
        ledger
            .nodes
            .iter()
            .all(|n| n.input.id != gone && n.input.id != skipped)
    );
}

#[tokio::test]
async fn postgres_idle_campaign_land_prune_advances_history_only_once_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for (id, node, status) in [
        ("active", "land-old", CampaignStatus::Active),
        ("active-dc", "dc-old", CampaignStatus::Active),
        ("paused", "land-old", CampaignStatus::Paused),
        ("completed", "dc-old", CampaignStatus::Completed),
    ] {
        let mut input = input();
        input.status = status;
        input.nodes.truncate(1);
        input.nodes[0].id = node.into();
        create(&pool, id.into(), input).await.unwrap();
    }
    sqlx::query("UPDATE campaigns SET document = jsonb_set(document, '{nodes,0,updated_at}', to_jsonb('2001-01-01T00:00:00Z'::text))")
        .execute(&pool).await.unwrap();
    for _ in 0..2 {
        land_prune::sweep(&pool).await.unwrap();
    }
    for (id, revision, nodes) in [
        ("active", 2, 0),
        ("active-dc", 2, 0),
        ("paused", 1, 1),
        ("completed", 1, 1),
    ] {
        let c = get(&pool, id).await.unwrap();
        assert_eq!((c.revision, c.nodes.len()), (revision, nodes));
        assert_eq!(history(&pool, id).await.unwrap().len() as i64, revision);
    }
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM observability_events WHERE event_type = 'campaign_land_nodes_pruned'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(events, 2);
    pool.close().await;
    db.drop().await;
}
