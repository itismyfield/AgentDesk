use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sqlx::PgPool;

use super::sub_issues::graphql;
use crate::github::GitHubAdapter;
use crate::utils::github_links::pull_request;

const BATCH: usize = 25;

pub(super) async fn read(
    pool: &PgPool,
    adapter: &dyn GitHubAdapter,
    project: &str,
    muted: &[String],
) -> Result<Value> {
    let mut states = json!({});
    let asked: Vec<(String, String)> = sqlx::query_as(
        "SELECT DISTINCT pr_url, repo FROM project_items
         WHERE project_id = $1 AND eval IS NULL AND pr_url IS NOT NULL AND repo IS NOT NULL
           AND repo <> ALL($2)
           AND (pr_from_stage OR NOT sub_issue) AND pr_state IS DISTINCT FROM 'merged'
           AND NOT (board_stage = '$done' AND pr_state IS NOT DISTINCT FROM 'closed')
         ORDER BY pr_url",
    )
    .bind(project)
    .bind(muted)
    .fetch_all(pool)
    .await?;
    for batch in asked.chunks(BATCH) {
        let names: Vec<_> = (0..batch.len()).map(|n| format!("u{n}")).collect();
        let inputs = names.iter().map(|name| format!("${name}: URI!"));
        let fields = names.iter().map(|name| {
            format!("{name}: resource(url: ${name}) {{ ... on PullRequest {{ url state }} }}")
        });
        let query = format!(
            "query({}) {{ {} }}",
            Vec::from_iter(inputs).join(", "),
            Vec::from_iter(fields).join(" ")
        );
        let urls = batch.iter().map(|(url, _)| url.clone());
        let given: Vec<_> = names.iter().map(String::as_str).zip(urls).collect();
        let answer = graphql(adapter, &query, &given).await?;
        for (name, (url, repo)) in names.iter().zip(batch) {
            let found = answer.get(name).context("missing PR response")?;
            states[url.as_str()] = if found.is_null() {
                Value::Null
            } else {
                let link = found["url"].as_str().and_then(|by| pull_request(by, repo));
                ensure!(link.is_some_and(|(by, _)| by == *url), "unexpected PR URL");
                json!(
                    found["state"]
                        .as_str()
                        .context("missing PR state")?
                        .to_lowercase()
                )
            };
        }
    }
    Ok(states)
}
