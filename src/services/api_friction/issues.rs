use sqlx::PgPool;

use crate::github::{
    CreatedIssue,
    issue_format::{IssueDraft, PreparedIssue},
};
use crate::services::github_issue_creation::{
    GitHubIssueCreateRequest, create_github_issue_with_side_effects,
};

pub(super) const DEFAULT_API_FRICTION_REPO: &str = "itismyfield/AgentDesk";
const API_FRICTION_MIN_REPEAT_COUNT: i64 = 2;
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
            errors.push(format!("{}: {error}", pattern.fingerprint));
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
    let evidence = load_pattern_evidence_pg(pool, &pattern.fingerprint).await?;
    let issue = prepare_issue(pattern, evidence)?;
    let request = GitHubIssueCreateRequest::github_only(
        "api_friction_issue_processing",
        pattern.repo_id.clone(),
        issue.clone(),
        "API-friction issue processing persists issue_url in api_friction_issues and intentionally skips announcement sync",
    );
    let created = create(request).await;
    upsert_issue_row_pg(pool, pattern, issue.title(), issue.body(), created.as_ref()).await?;
    created.map(|_| ())
}

async fn upsert_issue_row_pg(
    pool: &PgPool,
    pattern: &ApiFrictionPattern,
    title: &str,
    body: &str,
    outcome: Result<&CreatedIssue, &String>,
) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO api_friction_issues (
                fingerprint, repo_id, endpoint, friction_type, title, body, issue_number,
                issue_url, event_count, first_event_at, last_event_at, last_error,
                created_at, updated_at
             ) VALUES (
                $1, $2, $3, $4, $5, $6, $7,
                $8, $9, $10::timestamptz, $11::timestamptz, $12,
                NOW(), NOW()
             )
             ON CONFLICT(fingerprint) DO UPDATE SET
                repo_id = excluded.repo_id,
                endpoint = excluded.endpoint,
                friction_type = excluded.friction_type,
                title = excluded.title,
                body = excluded.body,
                issue_number = COALESCE(excluded.issue_number, api_friction_issues.issue_number),
                issue_url = COALESCE(excluded.issue_url, api_friction_issues.issue_url),
                event_count = excluded.event_count,
                first_event_at = excluded.first_event_at,
                last_event_at = excluded.last_event_at,
                last_error = excluded.last_error,
                updated_at = NOW()",
    )
    .bind(&pattern.fingerprint)
    .bind(&pattern.repo_id)
    .bind(&pattern.endpoint)
    .bind(&pattern.friction_type)
    .bind(title)
    .bind(body)
    .bind(outcome.ok().map(|issue| issue.number))
    .bind(outcome.ok().map(|issue| issue.url.as_str()))
    .bind(pattern.event_count)
    .bind(&pattern.first_seen_at)
    .bind(&pattern.last_seen_at)
    .bind(outcome.err())
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(|err| format!("upsert api_friction_issues: {err}"))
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
    task_summary: Option<String>,
}

async fn load_pattern_candidates_pg(pool: &PgPool) -> Result<Vec<ApiFrictionPattern>, String> {
    sqlx::query_as(
        "SELECT p.*, l.endpoint, l.friction_type, l.docs_category, l.summary, l.workaround,
                l.suggested_fix, COALESCE(l.repo_id, $3) AS repo_id, l.task_summary
         FROM (
             SELECT e.fingerprint,
                    COUNT(*)::BIGINT AS event_count,
                    MIN(e.created_at)::TEXT AS first_seen_at,
                    MAX(e.created_at)::TEXT AS last_seen_at
             FROM api_friction_events e
             LEFT JOIN api_friction_issues i ON i.fingerprint = e.fingerprint
             WHERE NULLIF(btrim(i.issue_url), '') IS NULL
             GROUP BY e.fingerprint
             HAVING COUNT(*) >= $1
             ORDER BY event_count DESC, last_seen_at DESC
             LIMIT $2
         ) p
         CROSS JOIN LATERAL (
             SELECT * FROM api_friction_events e
             WHERE e.fingerprint = p.fingerprint
             ORDER BY e.created_at DESC, e.id DESC
             LIMIT 1
         ) l
         ORDER BY p.event_count DESC, p.last_seen_at DESC",
    )
    .bind(API_FRICTION_MIN_REPEAT_COUNT)
    .bind(DEFAULT_PATTERN_LIMIT)
    .bind(DEFAULT_API_FRICTION_REPO)
    .fetch_all(pool)
    .await
    .map_err(|err| format!("query api_friction patterns: {err}"))
}

fn prepare_issue(
    pattern: &ApiFrictionPattern,
    evidence: Vec<PatternEvidence>,
) -> Result<PreparedIssue, String> {
    let mut lines = vec![
        format!("- Endpoint/Surface: `{}`", pattern.endpoint),
        format!("- Friction type: `{}`", pattern.friction_type),
        format!("- Repeated count: {}", pattern.event_count),
    ];
    if let Some(docs_category) = pattern.docs_category.as_deref() {
        lines.push(format!("- Docs category: `{docs_category}`"));
    }
    if let Some(task_summary) = pattern.task_summary.as_deref() {
        lines.push(format!("- Latest task: {}", task_summary));
    }

    lines.extend([
        String::new(),
        "## Friction Pattern".to_string(),
        format!("- Summary: {}", pattern.summary),
        format!(
            "- Workaround: {}",
            pattern.workaround.as_deref().unwrap_or("not provided")
        ),
        format!(
            "- Proposed improvement: {}",
            pattern
                .suggested_fix
                .as_deref()
                .unwrap_or("Provide a clearer single API path or docs entry")
        ),
        String::new(),
        "## Evidence".to_string(),
    ]);

    if evidence.is_empty() {
        lines.push("- No card-linked evidence was captured.".to_string());
    } else {
        for item in evidence {
            let mut parts = Vec::new();
            match (&item.repo_id, item.issue_number, &item.card_id) {
                (Some(repo_id), Some(number), _) => parts.push(format!("{repo_id}#{number}")),
                (Some(repo_id), None, _) => parts.push(repo_id.clone()),
                (None, _, Some(card_id)) => parts.push(format!("card {card_id}")),
                (None, _, None) => {}
            }
            if parts.is_empty() {
                parts.push("runtime observation".to_string());
            }
            lines.push(format!("- {}: {}", parts.join(", "), item.summary));
        }
    }

    IssueDraft {
        title: "API 사용 방법을 한 번에 찾을 수 있게 한다".into(),
        summary: Some("반복해서 막힌 작업의 요청 방법과 예시를 안내한다.".into()),
        background: format!(
            "같은 API 사용 문제가 {}회 발생해 우회 방법을 찾아야 했다.",
            pattern.event_count
        ),
        content: vec!["공식 안내에서 필요한 요청과 응답 예시를 함께 보여 준다.".into()],
        dod: vec![
            "기록된 사례를 공식 안내대로 다시 실행하면 우회 없이 작업을 마칠 수 있다.".into(),
        ],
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

async fn load_pattern_evidence_pg(
    pool: &PgPool,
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
    .fetch_all(pool)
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
            task_summary: Some("latest task".to_string()),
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
    fn issue_body_fallback_copy_stays_stable_without_evidence() {
        let mut pattern = pattern();
        pattern.docs_category = None;
        pattern.task_summary = None;
        pattern.workaround = None;
        pattern.suggested_fix = None;

        let issue = prepare_issue(&pattern, Vec::new()).unwrap();
        let (visible, body) = issue.body().split_once("<details>").unwrap();
        assert!(visible.contains("## 완료 기준"));
        assert!(!visible.contains(&pattern.endpoint));
        assert!(body.contains(&pattern.endpoint));

        assert!(body.contains("- Workaround: not provided"));
        assert!(
            body.contains(
                "- Proposed improvement: Provide a clearer single API path or docs entry"
            ),
            "{body}"
        );
        assert!(body.contains("- No card-linked evidence was captured."));
        assert!(visible.contains("공식 안내"));
    }

    #[test]
    fn issue_body_evidence_formatting_stays_stable() {
        let issue = prepare_issue(
            &pattern(),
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
        )
        .unwrap();
        let (_, body) = issue.body().split_once("<details>").unwrap();

        assert!(body.contains("- Docs category: `kanban`"));
        assert!(body.contains("- Latest task: latest task"));
        assert!(body.contains("- itismyfield/AgentDesk#1835: repo issue evidence"));
        assert!(body.contains("- card card-1: card evidence"));
        assert!(body.contains("- runtime observation: runtime evidence"));
    }
}
