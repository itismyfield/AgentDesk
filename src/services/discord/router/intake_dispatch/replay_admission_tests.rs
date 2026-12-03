use super::replay_admission::*;
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::db::replay_disposition::write::{self, CanonicalInput, WriteError};
use crate::services::discord::replay_policy::live::{RawObservation, Seen};
use crate::services::discord::replay_policy::permit::EffectTarget;
use crate::services::discord::replay_policy::{ReplayDecision, decide_stale};
use sqlx::PgPool;

fn request(key: &str, sources: &[&str]) -> CanonicalInput {
    CanonicalInput {
        request_key: key.into(),
        provider: "claude".into(),
        channel: "chan".into(),
        sources: sources.iter().map(|source| source.to_string()).collect(),
        original_text: format!("original {key}"),
        owner_id: "user".into(),
        agent_id: "agent".into(),
        attachments: serde_json::json!([{ "id": "attachment-1" }]),
        reply_context: Some("reply".into()),
        provenance: "new_input",
    }
}

fn projection(session_key: Option<&str>) -> PreparedEffectProjection {
    PreparedEffectProjection {
        target: EffectTarget::ProviderStart {
            provider: "claude".into(),
            channel: "chan".into(),
        },
        input_hash: "prepared-input".into(),
        binding: serde_json::json!({ "owner": "owner-a" }),
        session_key: session_key.map(str::to_string),
    }
}

fn active(pool: &PgPool) -> ReplayAdmissionContext<'_> {
    ReplayAdmissionContext {
        producers: ProducerMode::Active,
        ..ReplayAdmissionContext::production(pool, "node-a", "incarnation-a")
    }
}

fn admitted(preflight: ReplayPreflight) -> ReplayCandidate {
    match preflight {
        ReplayPreflight::Admit(candidate) => candidate,
        other => panic!("expected admission, got {other:?}"),
    }
}

async fn setup() -> (TestPostgresDb, PgPool) {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate_with_max_connections(4).await;
    (fixture, pool)
}

#[tokio::test(flavor = "current_thread")]
async fn prepare_commits_the_receipt_before_the_permit_and_never_reissues_pg() {
    let (fixture, pool) = setup().await;
    let ctx = active(&pool);
    let input = request("once", &["o1", "o2"]);
    let first = admitted(preflight_source(&ctx, &input).await);
    let second = admitted(preflight_source(&ctx, &input).await);
    let stale_candidate = admitted(preflight_source(&ctx, &input).await);
    let permit = prepare_effect_start(&ctx, &input, first, projection(None), None)
        .await
        .expect("first preparation starts");
    let id = permit.attempt().receipt_id();
    let (disposition, text, sources, attachments, preserved): (
        String,
        String,
        Vec<String>,
        serde_json::Value,
        serde_json::Value,
    ) = sqlx::query_as(
        "SELECT replay_disposition, user_text, replay_source_message_ids, attachment_refs,
                replay_preserved FROM intake_outbox WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        disposition, "started_unclassified",
        "committed before the permit exists"
    );
    assert_eq!(
        (text.as_str(), sources),
        ("original once", input.sources.clone())
    );
    assert_eq!(attachments, input.attachments);
    assert_eq!(preserved["projection"]["input_hash"], "prepared-input");
    assert!(matches!(
        prepare_effect_start(&ctx, &input, second, projection(None), None).await,
        Err(StartRefusal::Protected(protected)) if protected == id
    ));
    assert!(matches!(
        preflight_source(&ctx, &input).await,
        ReplayPreflight::ConsumeProtected(_)
    ));
    sqlx::query("UPDATE intake_outbox SET replay_disposition = 'classified_normal' WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        preflight_source(&ctx, &input).await,
        ReplayPreflight::ConsumeProtected(_)
    ));
    assert!(
        matches!(
            prepare_effect_start(&ctx, &input, stale_candidate, projection(None), None).await,
            Err(StartRefusal::AlreadyClassified(classified)) if classified == id
        ),
        "a completed key is consumed and a stale preparation cannot issue another start"
    );

    sqlx::raw_sql(
        "CREATE FUNCTION lose_commit() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'commit acknowledgement lost'; END $$;
         CREATE CONSTRAINT TRIGGER lose_start_commit AFTER UPDATE ON intake_outbox
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
             WHEN (NEW.replay_disposition = 'started_unclassified')
             EXECUTE FUNCTION lose_commit();",
    )
    .execute(&pool)
    .await
    .unwrap();
    let lost = request("lost-ack", &["l1"]);
    let candidate = admitted(preflight_source(&ctx, &lost).await);
    let late = admitted(preflight_source(&ctx, &lost).await);
    let outcome = prepare_effect_start(&ctx, &lost, candidate, projection(None), None).await;
    assert!(
        matches!(&outcome, Err(StartRefusal::Write(WriteError::AckUnknown(error)))
            if error.to_string().contains("commit acknowledgement lost")),
        "{outcome:?}"
    );
    sqlx::raw_sql(
        "DROP TRIGGER lose_start_commit ON intake_outbox;
         UPDATE intake_outbox SET replay_disposition = 'started_unclassified',
                replay_owner_incarnation = 'incarnation-a',
                replay_preserved = replay_preserved || jsonb_build_object('projection',
                    jsonb_build_object('nonce', replay_episode_nonce))
          WHERE replay_request_key = 'lost-ack';",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        matches!(
            prepare_effect_start(&ctx, &lost, late, projection(None), None).await,
            Err(StartRefusal::Protected(_))
        ),
        "a start whose commit did land is never started again"
    );
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn p5_missing_start_scope_is_refused_pg() {
    let (db, pool) = setup().await;
    let ctx = active(&pool);
    let input = request("p5-missing", &["p5-missing"]);
    let candidate = admitted(preflight_source(&ctx, &input).await);
    let permit = prepare_effect_start(&ctx, &input, candidate, projection(None), None)
        .await
        .unwrap();
    assert!(!permit.matches_start_scope("legacy-prompt", "owned_direct"));
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn p5_off_completed_key_is_consumed_pg() {
    let (db, pool) = setup().await;
    let ctx = active(&pool);
    let input = request("p5-complete", &["p5-complete"]);
    let candidate = admitted(preflight_source(&ctx, &input).await);
    let permit = prepare_effect_start(&ctx, &input, candidate, projection(None), None)
        .await
        .unwrap();
    let attempt = permit
        .consume(&projection(None).target, "prepared-input", |a| a)
        .unwrap();
    let mut seen = RawObservation::for_attempt(&attempt);
    for fact in [
        Seen::StdoutEof,
        Seen::Exited { waited: true },
        Seen::StderrDrained,
        Seen::Terminal(crate::services::discord::replay_policy::live::TerminalKind::Done),
    ] {
        seen.record(fact);
    }
    write::classify_normal(&pool, &attempt, &seen.terminal_evidence_for_test().unwrap())
        .await
        .unwrap();
    let off = ReplayAdmissionContext::production(&pool, "new-node", "new-incarnation");
    assert!(matches!(
        preflight_source(&off, &input).await,
        ReplayPreflight::ConsumeProtected(_)
    ));
    assert!(matches!(
        preflight_source(&off, &request("new", &["new"])).await,
        ReplayPreflight::LegacyUnprotected
    ));
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn p5_off_exact_continuation_drains_only_its_existing_budget_pg() {
    let (db, pool) = setup().await;
    let input = request("off-drain", &["off-drain"]);
    let ctx = active(&pool);
    let candidate = admitted(preflight_source(&ctx, &input).await);
    let permit = prepare_effect_start(&ctx, &input, candidate, projection(None), None)
        .await
        .unwrap();
    let attempt = permit
        .consume(&projection(None).target, "prepared-input", |a| a)
        .unwrap();
    let id = attempt.receipt_id();
    let nonce = attempt.nonce().to_owned();
    let mut observation = RawObservation::for_attempt(&attempt);
    for fact in [
        Seen::StdoutEof,
        Seen::Exited { waited: true },
        Seen::StderrDrained,
    ] {
        observation.record(fact);
    }
    let ReplayDecision::AllowStartupRetry(retry) =
        decide_stale(&pool, Some(attempt), &observation, None).await
    else {
        panic!("no effect proof");
    };
    sqlx::query("INSERT INTO sessions (session_key,channel_id,provider,status,current_replay_receipt_id,replay_episode_nonce,claude_session_id) VALUES ('p5-drain','chan','claude','turn_active',$1,$2,'old')").bind(id).bind(nonce).execute(&pool).await.unwrap();
    let off = ReplayAdmissionContext::production(&pool, "off-node", "incarnation-a").for_scope(
        "chan",
        "claude",
        "legacy-prompt",
        "owned_direct",
        true,
    );
    let mut next = projection(Some("p5-drain"));
    next.input_hash = input_hash("prepared-input");
    next.binding =
        serde_json::json!({"driver_scope":"legacy-prompt","runtime_scope":"owned_direct"});
    let start = admit_start(&off, &input, next, Some(retry)).await.unwrap();
    assert_eq!(start.receipt_id(), Some(id));
    let token = crate::services::provider::CancelToken::new();
    start
        .spend(&projection(None).target, "prepared-input", &token)
        .unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM intake_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    let _live = token
        .replay_attempt()
        .expect("a spent exact retry remains protected even off");
    pool.close().await;
    db.drop().await;
}
