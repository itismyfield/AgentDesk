use adk_runtime::services::tui_task_card::truncate_chars_ascii;
use sqlx::{PgConnection, PgPool};

use crate::domain::tool_summary;
use crate::github::{
    CreatedIssue,
    issue_format::{IssueDraft, PreparedIssue, public_line},
};
use crate::services::github_issue_creation::{
    GitHubIssueCreateRequest, create_github_issue_with_side_effects,
};

pub(super) const DEFAULT_API_FRICTION_REPO: &str = "itismyfield/AgentDesk";
const DEFAULT_PATTERN_LIMIT: i64 = 20;
const MAX_ISSUE_EVIDENCE_ITEMS: i64 = 5;

pub async fn process_api_friction_patterns(pg_pool: Option<&PgPool>) -> Result<(), String> {
    let pool = pg_pool.ok_or(
        "postgres pool is required for API friction processing; sqlite fallback is unavailable",
    )?;
    process_candidates_pg(pool, |request| async move {
        create_github_issue_with_side_effects(Some(pool), request)
            .await
            .map(|result| result.issue)
            .map_err(|error| error.to_string())
    })
    .await
}

async fn process_candidates_pg<F>(
    pool: &PgPool,
    create: impl Fn(GitHubIssueCreateRequest) -> F,
) -> Result<(), String>
where
    F: std::future::Future<Output = Result<CreatedIssue, String>>,
{
    let mut errors = Vec::new();
    for pattern in load_pattern_candidates_pg(pool).await? {
        if let Err(error) = process_pattern_issue_pg(pool, &pattern, &create).await {
            errors.push(error);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join(", "))
    }
}

async fn process_pattern_issue_pg<F>(
    pool: &PgPool,
    pattern: &ApiFrictionPattern,
    create: impl FnOnce(GitHubIssueCreateRequest) -> F,
) -> Result<(), String>
where
    F: std::future::Future<Output = Result<CreatedIssue, String>>,
{
    let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
    let evidence = load_pattern_evidence_pg(&mut tx, &pattern.fingerprint).await?;
    let mut hosts: Vec<String> = sqlx::query_scalar(
        "SELECT hostname FROM worker_nodes WHERE hostname IS NOT NULL UNION SELECT instance_id FROM worker_nodes",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(|error| error.to_string())?;
    hosts.push(adk_runtime::services::platform::hostname_short());
    let issue = prepare_issue(pattern, evidence, &hosts)?;
    if !claim_issue(&mut tx, pattern, &issue).await? {
        return Ok(());
    }
    let request = GitHubIssueCreateRequest::github_only(
        "api_friction_issue_processing",
        pattern.repo_id.clone(),
        issue,
        "API-friction issue processing persists issue_url in api_friction_issues and intentionally skips announcement sync",
    );
    let created = create(request).await;
    sqlx::query(
        "UPDATE api_friction_issues SET issue_number=$2, issue_url=$3, last_error=$4, updated_at=NOW()
         WHERE fingerprint=$1",
    )
    .bind(&pattern.fingerprint)
    .bind(created.as_ref().ok().map(|issue| issue.number))
    .bind(created.as_ref().ok().map(|issue| &issue.url))
    .bind(created.as_ref().err())
    .execute(&mut *tx)
    .await
    .map_err(|error| error.to_string())?;
    tx.commit().await.map_err(|error| error.to_string())?;
    created.map(|_| ())
}

async fn claim_issue(
    conn: &mut PgConnection,
    pattern: &ApiFrictionPattern,
    issue: &PreparedIssue,
) -> Result<bool, String> {
    sqlx::query(
        "INSERT INTO api_friction_issues (
            fingerprint, repo_id, endpoint, friction_type, title, body,
            event_count, first_event_at, last_event_at
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8::timestamptz, $9::timestamptz)
         ON CONFLICT(fingerprint) DO UPDATE SET
            title = EXCLUDED.title, body = EXCLUDED.body,
            event_count = EXCLUDED.event_count, first_event_at = EXCLUDED.first_event_at,
            last_event_at = EXCLUDED.last_event_at
         WHERE NULLIF(btrim(api_friction_issues.issue_url), '') IS NULL",
    )
    .bind(&pattern.fingerprint)
    .bind(&pattern.repo_id)
    .bind(&pattern.endpoint)
    .bind(&pattern.friction_type)
    .bind(issue.title())
    .bind(issue.body())
    .bind(pattern.event_count)
    .bind(&pattern.first_seen_at)
    .bind(&pattern.last_seen_at)
    .execute(conn)
    .await
    .map(|result| result.rows_affected() == 1)
    .map_err(|err| format!("claim api_friction_issues: {err}"))
}

#[derive(Clone, Debug, sqlx::FromRow)]
struct ApiFrictionPattern {
    fingerprint: String,
    endpoint: String,
    friction_type: String,
    docs_category: Option<String>,
    summary: String,
    workaround: Option<String>,
    suggested_fix: Option<String>,
    repo_id: String,
    event_count: i64,
    first_seen_at: String,
    last_seen_at: String,
}

async fn load_pattern_candidates_pg(pool: &PgPool) -> Result<Vec<ApiFrictionPattern>, String> {
    sqlx::query_as(
        "SELECT p.*, l.endpoint, l.friction_type, l.docs_category, l.summary, l.workaround,
                l.suggested_fix, $2::text AS repo_id
         FROM (
             SELECT e.fingerprint,
                    COUNT(*)::BIGINT AS event_count,
                    MIN(e.created_at)::TEXT AS first_seen_at,
                    MAX(e.created_at)::TEXT AS last_seen_at
             FROM api_friction_events e
             LEFT JOIN api_friction_issues i ON i.fingerprint = e.fingerprint
             WHERE NULLIF(btrim(i.issue_url), '') IS NULL
             GROUP BY e.fingerprint
             ORDER BY event_count DESC, last_seen_at DESC
             LIMIT $1
         ) p
         CROSS JOIN LATERAL (
             SELECT * FROM api_friction_events e
             WHERE e.fingerprint = p.fingerprint
             ORDER BY e.created_at DESC, e.id DESC
             LIMIT 1
         ) l
         ORDER BY p.event_count DESC, p.last_seen_at DESC",
    )
    .bind(DEFAULT_PATTERN_LIMIT)
    .bind(DEFAULT_API_FRICTION_REPO)
    .fetch_all(pool)
    .await
    .map_err(|err| format!("query api_friction patterns: {err}"))
}

fn prepare_issue(
    pattern: &ApiFrictionPattern,
    evidence: Vec<PatternEvidence>,
    hosts: &[String],
) -> Result<PreparedIssue, String> {
    let fix = pattern.suggested_fix.as_deref().unwrap_or("").trim();
    let fix = (!fix.is_empty()).then_some(fix);
    let mut lines = vec![
        format!("- Endpoint/Surface: `{}`", pattern.endpoint),
        format!("- Friction type: `{}`", pattern.friction_type),
        format!("- Reports: {}", pattern.event_count),
        format!("- Summary: {}", pattern.summary),
    ];
    if let Some(docs_category) = pattern.docs_category.as_deref() {
        lines.push(format!("- Docs category: `{docs_category}`"));
    }
    for (label, value) in [
        ("Workaround", pattern.workaround.as_deref()),
        ("Proposed improvement", fix),
    ] {
        lines.push(format!("- {label}: {}", value.unwrap_or("not provided")));
    }
    lines.extend([String::new(), "## Evidence".to_string()]);

    if evidence.is_empty() {
        lines.push("- No card-linked evidence was captured.".to_string());
    }
    for item in evidence {
        let source = match (item.repo_id, item.issue_number, item.card_id) {
            (Some(repo), Some(number), _) => format!("{repo}#{number}"),
            (Some(repo), None, _) => repo,
            (None, _, Some(card)) => format!("card {card}"),
            _ => "runtime observation".into(),
        };
        lines.push(format!("- {source}: {}", item.summary));
    }

    let names = hosts
        .iter()
        .filter(|name| !name.trim().is_empty())
        .map(|name| regex::escape(name))
        .collect::<Vec<_>>();
    let hosts = (!names.is_empty())
        .then(|| regex::Regex::new(&format!("(?i){}", names.join("|"))))
        .transpose()
        .map_err(|e| e.to_string())?;
    let public = |line: &str| public_text(line, hosts.as_ref());
    let lines = lines.iter().map(|line| public(line)).collect();
    let plain = public_line(public(&pattern.summary));
    let title = tool_summary::safe_section(&plain).ok_or("공개할 수 없는 신고 제목입니다.")?;
    let markdown =
        |line: &str| tool_summary::text(line, 239).ok_or("공개할 수 없는 신고 문장입니다.");
    let summary = markdown(&plain)?;
    let fix = fix.map(public);
    let change = if let Some(text) = &fix {
        markdown(&public_line(text.clone()))?
    } else {
        let subject = truncate_chars_ascii(&summary, 60);
        format!("‘{subject}’ 상황을 다시 시도해도 막히지 않는다.")
    };
    let kind = match pattern.friction_type.replace(['_', ' '], "-").as_str() {
        "docs" | "missing-docs" | "misleading-docs" | "docs-bypass" => "API 안내",
        "missing-field" | "missing-response-field" | "missing-response-value" => "API 응답 값 누락",
        _ => "API 사용",
    };
    IssueDraft {
        title: truncate_chars_ascii(&title, 237),
        summary: Some(summary),
        background: format!("{kind} 관련 신고가 {}건 들어왔다.", pattern.event_count),
        dod_summaries: [(1, truncate_chars_ascii(&change, 91))].into(),
        dod: vec![fix.unwrap_or_else(|| change.clone())],
        content: vec![change],
        details: vec![("조사 기록", lines)],
        ..Default::default()
    }
    .prepare()
    .map_err(|errors| errors.join(", "))
}

#[derive(Clone, Debug, sqlx::FromRow)]
struct PatternEvidence {
    repo_id: Option<String>,
    issue_number: Option<i64>,
    card_id: Option<String>,
    summary: String,
}

fn public_text(line: &str, hosts: Option<&regex::Regex>) -> String {
    use regex::Regex;
    use std::sync::LazyLock;
    static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)[0-9]{15,}|(?:host(?:name)?|machine|node|컴퓨터|호스트)[ =:]+[a-z0-9._-]+|(?:desktop|laptop)-[a-z0-9-]+|[a-z0-9.-]+[.](?:local|internal|lan)\b").unwrap()
    });
    let line = crate::utils::redact::redact_known_secrets(line);
    let line = tool_summary::redact_token_prefixes(&line);
    let line = crate::domain::tool_text::redact_sensitive_for_placeholder(&line);
    let safe = PRIVATE.replace_all(&line, "***");
    match hosts {
        Some(hosts) => hosts.replace_all(&safe, "***").into_owned(),
        None => safe.into_owned(),
    }
}

async fn load_pattern_evidence_pg(
    conn: &mut PgConnection,
    fingerprint: &str,
) -> Result<Vec<PatternEvidence>, String> {
    sqlx::query_as(
        "SELECT repo_id, github_issue_number::BIGINT AS issue_number, card_id, summary
         FROM api_friction_events
         WHERE fingerprint = $1
         ORDER BY created_at DESC, id DESC
         LIMIT $2",
    )
    .bind(fingerprint)
    .bind(MAX_ISSUE_EVIDENCE_ITEMS)
    .fetch_all(conn)
    .await
    .map_err(|err| format!("query api_friction evidence: {err}"))
}

#[cfg(test)]
mod retention_pg_tests {
    use super::*;

    async fn exec(pool: &PgPool, sql: &str) {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_string()))
            .execute(pool)
            .await
            .unwrap_or_else(|err| panic!("fixture `{sql}`: {err}"));
    }

    async fn issue_url_of(pool: &PgPool, fingerprint: &str) -> Option<String> {
        sqlx::query_scalar("SELECT issue_url FROM api_friction_issues WHERE fingerprint = $1")
            .bind(fingerprint)
            .fetch_optional(pool)
            .await
            .unwrap()
            .flatten()
    }

    #[tokio::test]
    async fn first_report_publishes_once_across_replay_and_concurrent_workers_pg() {
        use super::super::{
            ApiFrictionRecordContext, ApiFrictionReport, store_api_friction_report,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "friction_first",
            "one issue",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        let report = serde_json::from_value::<ApiFrictionReport>(serde_json::json!({
            "endpoint": "GET /api/sessions", "friction_type":"missing_endpoint",
            "summary": "채널 123456789012345678 host=privatepc sample@example.invalid ghp_examplefixture",
            "suggested_fix": format!("목록(채널, 프로바이더) host=fixpc ghp_fixfixture\n- [ ] @someone {}", "내용".repeat(120)),
        }))
        .unwrap()
        .validate()
        .unwrap();
        let calls = AtomicUsize::new(0);
        let create = |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async {
                Ok(CreatedIssue {
                    number: 42,
                    url: "url-42".into(),
                })
            }
        };
        for provider in ["claude", "codex", "antigravity"] {
            let context = ApiFrictionRecordContext {
                channel_id: 42,
                agent_id: "fixture",
                session_key: None,
                provider,
                turn_id: provider,
            };
            for _ in 0..2 {
                store_api_friction_report(&pool, &context, &report)
                    .await
                    .unwrap();
            }
            if provider == "claude" {
                assert!(
                    process_candidates_pg(&pool, |_| async { Err("offline".into()) })
                        .await
                        .is_err()
                );
            }
            let (a, b) = tokio::join!(
                process_candidates_pg(&pool, create),
                process_candidates_pg(&pool, create)
            );
            a.unwrap();
            b.unwrap();
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        }
        let providers: Vec<String> =
            sqlx::query_scalar("SELECT provider FROM api_friction_events ORDER BY provider")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(providers, ["antigravity", "claude", "codex"]);
        let store =
            crate::services::routines::store::RoutineStore::new_with_timezone_and_checkpoint_limit(
                std::sync::Arc::new(pool.clone()),
                "UTC",
                4096,
            );
        let observations = store
            .fetch_recent_run_observations(None, 50, 65536)
            .await
            .unwrap();
        let repeated = observations
            .iter()
            .find(|item| item["source"] == "api_friction")
            .unwrap();
        assert_eq!(repeated["occurrences"], 3);
        let (title, body): (String, String) =
            sqlx::query_as("SELECT title, body FROM api_friction_issues WHERE issue_url='url-42'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(title.starts_with("채널 ***"));
        assert!(!title.contains('\\'));
        assert!(body.starts_with(r"채널 \*\*\*"));
        assert_eq!(body.lines().next().unwrap().replace('\\', ""), title);
        assert!(body.contains("목록(채널, 프로바이더)"));
        assert!(body.contains("### 기준 1 원문"));
        let visible = body.split_once("<details>").unwrap().0;
        assert_eq!(visible.matches("- [ ]").count(), 1);
        assert!(!visible.contains("@someone"));
        for private in [
            "123456789012345678",
            "privatepc",
            "example.invalid",
            "ghp_examplefixture",
            "fixpc",
            "ghp_fixfixture",
        ] {
            assert!(!title.contains(private) && !body.contains(private));
        }
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn migration_links_only_historical_reports_to_the_tracking_issue_pg() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "friction_existing",
            "historical reports",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        exec(&pool, "INSERT INTO api_friction_events(id,fingerprint,endpoint,friction_type,summary,payload_json,created_at)
            SELECT name,name,'/api','docs','example','{}',stamp::timestamptz FROM
            (VALUES ('old','2026-12-19'),('new','2026-12-31')) AS data(name,stamp)").await;
        exec(
            &pool,
            include_str!("../../../migrations/postgres/20261230203000_reported_api_friction.sql"),
        )
        .await;
        assert!(
            issue_url_of(&pool, "old")
                .await
                .unwrap()
                .ends_with("/12963")
        );
        let pending = load_pattern_candidates_pg(&pool).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].fingerprint, "new");
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn issued_patterns_do_not_starve_new_reports_pg() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "friction_batch",
            "pending issues",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        exec(&pool, "INSERT INTO api_friction_issues (fingerprint, repo_id, endpoint, friction_type, title, body, issue_url)
            SELECT 'old-'||n,'r','/x','t','t','b','url-'||n FROM generate_series(1,20) n;
            INSERT INTO api_friction_events(id, fingerprint, endpoint, friction_type, summary, payload_json, created_at)
            SELECT 'ev-'||n||'-'||i, CASE n WHEN 21 THEN 'bad' WHEN 22 THEN 'new' ELSE 'old-'||n END,
                   '/test','docs-bypass','missing documentation','{}',now()
            FROM generate_series(1,22) n, generate_series(1,4) i WHERE n<=20 OR i<=24-n;
            ALTER TABLE api_friction_issues ADD CONSTRAINT fail_one CHECK (fingerprint <> 'bad')").await;
        let error = process_candidates_pg(&pool, |_| async {
            Ok(CreatedIssue {
                number: 42,
                url: "url-42".into(),
            })
        })
        .await
        .unwrap_err();
        assert!(error.contains("fail_one"), "{error}");
        assert_eq!(issue_url_of(&pool, "new").await.as_deref(), Some("url-42"));
        assert_eq!(issue_url_of(&pool, "old-1").await.as_deref(), Some("url-1"));
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retention_keeps_the_issue_of_a_recurring_friction() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_api_friction_issue_retention",
            "api friction issue retention",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        exec(
            &pool,
            "INSERT INTO api_friction_issues (fingerprint, repo_id, endpoint, friction_type, title,
                 body, issue_url, last_event_at, updated_at, created_at) VALUES
             ('fp-gone', 'r', '/x', 't', 't', 'b', 'u-gone',
                 NOW() - INTERVAL '400 days', NOW() - INTERVAL '400 days', NOW() - INTERVAL '400 days'),
             ('fp-updated-only', 'r', '/x', 't', 't', 'b', 'u-upd',
                 NULL, NOW() - INTERVAL '400 days', NOW() - INTERVAL '10 days'),
             ('fp-recurring', 'r', '/x', 't', 't', 'b', 'u-recurring',
                 NOW() - INTERVAL '400 days', NOW() - INTERVAL '400 days', NOW() - INTERVAL '400 days'),
             ('fp-recent', 'r', '/x', 't', 't', 'b', 'u-recent',
                 NOW() - INTERVAL '100 days', NOW() - INTERVAL '100 days', NOW() - INTERVAL '100 days'),
             ('fp-last-event-new', 'r', '/x', 't', 't', 'b', 'u-new',
                 NOW() - INTERVAL '10 days', NOW() - INTERVAL '400 days', NOW() - INTERVAL '400 days'),
             ('fp-no-time', 'r', '/x', 't', 't', 'b', 'u-none', NULL, NULL, NULL);
             INSERT INTO api_friction_events (id, fingerprint, endpoint, friction_type, summary,
                 payload_json, created_at) VALUES
             ('e1', 'fp-recurring', '/x', 't', 's', '{}'::jsonb, NOW() - INTERVAL '3 days'),
             ('e2', 'fp-recurring', '/x', 't', 's', '{}'::jsonb, NOW() - INTERVAL '2 days')",
        )
        .await;
        let before = issue_url_of(&pool, "fp-recurring").await;
        assert_eq!(before.as_deref(), Some("u-recurring"));

        let report = crate::services::maintenance::jobs::db_retention::db_retention_job(&pool)
            .await
            .expect("retention pass");
        assert_eq!(
            issue_url_of(&pool, "fp-recurring").await,
            before,
            "the recurring friction's pattern still sees its issue"
        );
        for (round, id) in [(1, "e3"), (2, "e4")] {
            exec(
                &pool,
                &format!(
                    "INSERT INTO api_friction_events (id, fingerprint, endpoint, friction_type,
                         summary, payload_json) VALUES ('{id}', 'fp-recurring', '/x', 't', 's',
                         '{{}}'::jsonb)"
                ),
            )
            .await;
            assert_eq!(issue_url_of(&pool, "fp-recurring").await, before);
            assert!(
                !load_pattern_candidates_pg(&pool)
                    .await
                    .unwrap()
                    .iter()
                    .any(|p| p.fingerprint == "fp-recurring"),
                "pass {round}"
            );
        }
        let left: Vec<String> =
            sqlx::query_scalar("SELECT fingerprint FROM api_friction_issues ORDER BY 1")
                .fetch_all(&pool)
                .await
                .expect("issues left");
        assert_eq!(
            left,
            [
                "fp-last-event-new",
                "fp-no-time",
                "fp-recent",
                "fp-recurring"
            ]
            .map(String::from),
            "only year-old issues with no event left go"
        );
        assert!(
            report
                .summary()
                .contains(&"api_friction_issues:delete=2".to_string()),
            "the pass actually deleted the two eligible issues"
        );

        pool.close().await;
        db.drop().await;
    }
}

#[cfg(test)]
mod tests {
    use super::super::build_fingerprint;
    use super::*;

    fn pattern() -> ApiFrictionPattern {
        ApiFrictionPattern {
            fingerprint: "api-docs-kanban::docs-bypass".to_string(),
            endpoint: "/api/docs/kanban".to_string(),
            friction_type: "docs-bypass".to_string(),
            docs_category: Some("kanban".to_string()),
            summary: "missing kanban docs".to_string(),
            workaround: Some("read source".to_string()),
            suggested_fix: Some("document the endpoint".to_string()),
            repo_id: "itismyfield/AgentDesk".to_string(),
            event_count: 3,
            first_seen_at: "2026-05-07 00:00:00+00".to_string(),
            last_seen_at: "2026-05-07 00:03:00+00".to_string(),
        }
    }

    #[test]
    fn api_friction_fingerprint_preserves_normalization() {
        let sample = pattern();
        for (endpoint, friction_type, expected) in [
            (
                sample.endpoint.as_str(),
                sample.friction_type.as_str(),
                sample.fingerprint.as_str(),
            ),
            (
                "//API__v2///Cards/",
                " Docs::BYPASS!!",
                "api-v2-cards::docs-bypass",
            ),
            ("A한글B9", "Érrör_42", "a-b9::rr-r-42"),
            ("", "Timeout", "::timeout"),
            ("/API", "", "api::"),
            ("", "", "::"),
            ("///", "한글!", "::"),
        ] {
            assert_eq!(
                build_fingerprint(endpoint, friction_type),
                expected,
                "{endpoint:?}, {friction_type:?}"
            );
        }
    }

    #[test]
    fn unknown_friction_without_a_fix_uses_the_public_summary() {
        let mut pattern = pattern();
        pattern.docs_category = None;
        pattern.friction_type = "unknown".into();
        pattern.summary = format!(
            "## 작업이 멈춤\r\n- [x] @someone `GET /api/github/issues/create` WorkerOne {}",
            "확인".repeat(180)
        );
        pattern.workaround = None;
        pattern.suggested_fix = Some(" \n ".into());

        let issue = prepare_issue(&pattern, Vec::new(), &["workerone".into()]).unwrap();
        let (visible, body) = issue.body().split_once("<details>").unwrap();
        assert!(issue.title().chars().count() <= 240);
        assert!(issue.title().contains("작업이 멈춤"));
        assert!(!issue.title().contains(['\\', '\n', '\r']));
        assert!(!issue.title().contains("@someone"));
        assert!(!issue.title().contains("github/issues"));
        assert!(!issue.title().contains("WorkerOne"));
        assert!(visible.lines().next().unwrap().contains("작업이 멈춤"));
        assert!(!issue.body().contains("WorkerOne"));
        assert!(!visible.contains("안내"));
        assert!(!visible.contains("@someone"));
        assert!(!visible.contains("- [x]"));
        let criterion = visible.split_once("## 완료 기준\n- [ ] ").unwrap().1.trim();
        assert!(criterion.contains("작업이 멈춤") && criterion.ends_with("막히지 않는다."));
        assert!(body.contains(&pattern.endpoint));
        assert!(!body.contains("Provide a clearer"));
    }

    #[test]
    fn distinct_reports_publish_their_own_titles_summaries_and_criteria() {
        let docs = pattern();
        let endpoint = "GET /api/sessions";
        let friction_type = "missing_response_field";
        let fields = ApiFrictionPattern {
            fingerprint: build_fingerprint(endpoint, friction_type),
            endpoint: endpoint.into(),
            friction_type: friction_type.into(),
            summary: "세션 목록에 현재 모델이 보이지 않는다".into(),
            suggested_fix: Some("세션 응답에 현재 모델을 포함한다.".into()),
            docs_category: None,
            ..pattern()
        };
        let docs_issue = prepare_issue(
            &docs,
            vec![
                PatternEvidence {
                    repo_id: Some("itismyfield/AgentDesk".to_string()),
                    issue_number: Some(1835),
                    card_id: Some("card-ignored-when-repo-present".to_string()),
                    summary: "repo issue evidence".to_string(),
                },
                PatternEvidence {
                    repo_id: None,
                    issue_number: None,
                    card_id: Some("card-1".to_string()),
                    summary: "card evidence".to_string(),
                },
                PatternEvidence {
                    repo_id: None,
                    issue_number: None,
                    card_id: None,
                    summary: "runtime evidence".to_string(),
                },
            ],
            &[],
        )
        .unwrap();
        let fields_issue = prepare_issue(&fields, vec![], &[]).unwrap();
        for (report, issue) in [(&docs, &docs_issue), (&fields, &fields_issue)] {
            let visible = issue.body().split_once("<details>").unwrap().0;
            assert_eq!(issue.title(), report.summary);
            assert_eq!(visible.lines().next(), Some(report.summary.as_str()));
            assert_eq!(
                visible.split_once("## 완료 기준\n- [ ] ").unwrap().1.trim(),
                report.suggested_fix.as_deref().unwrap()
            );
        }
        assert!(fields_issue.body().contains("API 응답 값 누락"));
        assert!(!fields_issue.body().contains("안내"));
        let (visible, body) = docs_issue.body().split_once("<details>").unwrap();

        assert!(visible.contains("API 안내"));
        assert!(body.contains("- Docs category: `kanban`"));
        assert!(body.contains("- itismyfield/AgentDesk#1835: repo issue evidence"));
        assert!(body.contains("- card card-1: card evidence"));
        assert!(body.contains("- runtime observation: runtime evidence"));

        let mut report = docs;
        report.summary = "세션 `current_model` (claude↔codex) 값이 없다".into();
        report.suggested_fix =
            Some("Kanban GET 카드 조회 엔드포인트를 /api/docs/kanban에 게시하세요.".into());
        let issue = prepare_issue(&report, vec![], &[]).unwrap();
        let (visible, details) = issue.body().split_once("<details>").unwrap();
        assert_eq!(issue.title(), report.summary);
        assert!(visible.starts_with(r"세션 \`current\_model\` \(claude↔codex\) 값이 없다"));
        let criterion = visible.split_once("## 완료 기준\n- [ ] ").unwrap().1.trim();
        assert!(criterion.starts_with("Kanban GET 카드 조회 엔드포인트를"));
        assert!(criterion.ends_with("게시하세요."));
        assert!(!visible.contains("docs/kanban"));
        assert!(details.contains(report.suggested_fix.as_deref().unwrap()));

        for (summary, hidden) in [
            (
                "provider 전환 시 agentdesk.yaml 파일을 직접 고쳐야 한다",
                "agentdesk.yaml",
            ),
            (
                "GET /api/agents returns error when id is missing",
                " error ",
            ),
            (
                "GET /api/docs/kanban 응답에 필드 설명이 없다",
                "docs/kanban",
            ),
            ("src/services/discord/ 변경 확인 필요", "src/services"),
            ("abcdeff 변경 후 1234567건 누락", "abcdeff"),
        ] {
            report.summary = summary.into();
            let issue = prepare_issue(&report, vec![], &[]).unwrap();
            let (visible, details) = issue.body().split_once("<details>").unwrap();
            assert!(!issue.title().contains(hidden) && !visible.contains(hidden));
            assert!(details.contains(summary));
        }
        report.summary = "provider 전환 API가 없어 agentdesk.yaml을 직접 고쳐야 한다".into();
        assert!(prepare_issue(&report, vec![], &[]).is_ok());
    }
}
