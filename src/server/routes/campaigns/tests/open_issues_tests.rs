use super::*;
use crate::github::sync::{GhIssue, sync_github_issues_for_repo_pg_with_adapter};
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

const REPO: &str = "owner/repo";

fn issue_url(repo: &str, number: i64) -> String {
    format!("https://github.com/{repo}/issues/{number}")
}

#[derive(Default)]
struct OpenIssueList(Mutex<Vec<i64>>);

impl crate::github::GitHubAdapter for OpenIssueList {
    fn is_available(&self) -> bool {
        true
    }

    fn run(&self, args: &[&str]) -> Result<String, String> {
        Err(format!("unscripted gh call: {args:?}"))
    }

    fn run_async<'a>(
        &'a self,
        args: Vec<String>,
        _timeout: std::time::Duration,
        _timeout_context: String,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        let numbers = self.0.lock().unwrap().clone();
        Box::pin(async move {
            let open_list = args.windows(2).any(|w| w[0] == "--state" && w[1] == "open");
            let repo = args
                .windows(2)
                .find(|w| w[0] == "--repo")
                .map(|w| w[1].clone());
            let (true, Some(repo)) = (open_list, repo) else {
                return Err(format!("unscripted gh call: {args:?}"));
            };
            let listed: Vec<Value> = numbers
                .iter()
                .map(|&n| json!({"number": n, "title": format!("issue {n}"), "url": issue_url(&repo, n)}))
                .collect();
            Ok(Value::Array(listed).to_string())
        })
    }
}

async fn sync_cycle(pool: &sqlx::PgPool, repo: &str, github: &OpenIssueList, open: Vec<i64>) {
    let listed: Vec<GhIssue> = open
        .iter()
        .map(|&number| GhIssue {
            number,
            state: "OPEN".into(),
            title: format!("issue {number}"),
            labels: Vec::new(),
            body: None,
            url: Some(issue_url(repo, number)),
            closed_at: None,
            closed_by_pull_requests_references: Vec::new(),
        })
        .collect();
    *github.0.lock().unwrap() = open;
    sync_github_issues_for_repo_pg_with_adapter(pool, repo, &listed, github)
        .await
        .expect("github sync");
}

fn linked(id: &str, status: &str, number: i64) -> Value {
    json!({"id": id, "title": id, "status": status, "stage": "work", "round": 1,
           "issue_url": issue_url(REPO, number)})
}

fn waiting_on_issue(id: &str, number: i64) -> Value {
    json!({"id": id, "title": id, "status": "blocked", "stage": "hold", "round": 1,
           "wait": {"kind": "issue", "ref": issue_url(REPO, number)},
           "due_at": "2999-01-01T00:00:00Z"})
}

async fn create(app: &Router, id: &str, nodes: Vec<Value>) {
    let body = json!({"id": id, "title": id, "status": "active", "round": 1, "nodes": nodes});
    let (status, created) = request(app, Method::POST, "/campaigns", Some(body), true).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
}

async fn satisfied_waits(app: &Router) -> Vec<String> {
    let (status, listed) = request(app, Method::GET, "/campaigns", None, true).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let mut ids: Vec<String> = listed["stale"]["nodes"]
        .as_object()
        .into_iter()
        .flat_map(|by_campaign| by_campaign.values())
        .flat_map(|entries| entries.as_array().into_iter().flatten())
        .filter(|entry| {
            entry["reasons"]
                .as_array()
                .is_some_and(|reasons| reasons.contains(&json!("wait_satisfied")))
        })
        .map(|entry| entry["node_id"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn postgres_campaign_stale_lists_open_issues_without_open_node_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(pool.clone());
    create(
        &app,
        "open-issues",
        vec![linked("n1", "running", 1), linked("n2", "completed", 2)],
    )
    .await;
    let github = OpenIssueList::default();
    sync_cycle(&pool, REPO, &github, vec![1, 2, 3]).await;
    sync_cycle(&pool, "elsewhere/unlinked", &github, vec![9]).await;

    let (status, listed) = request(&app, Method::GET, "/campaigns", None, true).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let reported: Vec<Value> = listed["stale"]["open_issues_without_node"]
        .as_array()
        .expect("open issue list")
        .iter()
        .map(|issue| {
            json!([
                issue["repo"],
                issue["number"],
                issue["url"],
                issue["title"],
                issue["finished_nodes"],
                issue["observed_at"].is_string()
            ])
        })
        .collect();
    assert_eq!(
        reported,
        vec![
            json!([REPO, 2, issue_url(REPO, 2), "issue 2", ["n2"], true]),
            json!([REPO, 3, issue_url(REPO, 3), "issue 3", [], true]),
        ]
    );
    assert!(listed["stale"]["open_issues_refreshed_at"][REPO].is_string());

    sync_cycle(&pool, REPO, &github, vec![1]).await;
    let (_, listed) = request(&app, Method::GET, "/campaigns", None, true).await;
    assert_eq!(listed["stale"]["open_issues_without_node"], json!([]));
    let (_, single) = request(&app, Method::GET, "/campaigns/open-issues", None, true).await;
    assert_eq!(single["stale"], json!([]));
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_campaign_stale_issue_wait_satisfied_only_after_complete_refresh_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(pool.clone());
    let github = OpenIssueList::default();
    create(
        &app,
        "before",
        vec![
            waiting_on_issue("closed-later", 5),
            waiting_on_issue("still-open", 6),
        ],
    )
    .await;
    assert_eq!(satisfied_waits(&app).await, Vec::<String>::new());

    sync_cycle(&pool, REPO, &github, vec![6]).await;
    assert_eq!(satisfied_waits(&app).await, ["closed-later"]);

    create(&app, "after", vec![waiting_on_issue("written-after", 5)]).await;
    assert_eq!(satisfied_waits(&app).await, ["closed-later"]);

    sync_cycle(&pool, REPO, &github, (1000..2000).collect()).await;
    assert_eq!(satisfied_waits(&app).await, ["closed-later"]);

    sync_cycle(&pool, REPO, &github, vec![6]).await;
    assert_eq!(
        satisfied_waits(&app).await,
        ["closed-later", "written-after"]
    );
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn postgres_github_open_issues_migration_keys_rows_by_repo_and_number_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let insert = |repo: &'static str, number: i64| {
        sqlx::query(
            "INSERT INTO github_open_issues (repo_id, issue_number, title, url, observed_at) \
             VALUES ($1, $2, 'title', 'url', NOW())",
        )
        .bind(repo)
        .bind(number)
        .execute(&pool)
    };
    insert(REPO, 1).await.expect("first row");
    insert("other/repo", 1)
        .await
        .expect("same number, other repo");
    let duplicate = insert(REPO, 1)
        .await
        .expect_err("duplicate repo and number");
    assert_eq!(
        duplicate
            .as_database_error()
            .and_then(|error| error.code())
            .as_deref(),
        Some("23505")
    );
    pool.close().await;
    fixture.drop().await;
}
