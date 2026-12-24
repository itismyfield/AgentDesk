use anyhow::Result;
use sqlx::PgPool;

use super::sub_issues::graphql;
use crate::github::GitHubAdapter;
use crate::utils::github_links::pull_request;

const BATCH: usize = 25;

pub(super) async fn refresh(
    pool: &PgPool,
    adapter: &dyn GitHubAdapter,
    project: &str,
) -> Result<()> {
    let asked: Vec<(String, String)> = sqlx::query_as(
        "SELECT DISTINCT pr_url, repo FROM project_items
         WHERE project_id = $1 AND eval IS NULL AND pr_url IS NOT NULL AND repo IS NOT NULL
           AND (pr_from_stage OR NOT sub_issue) AND pr_state IS DISTINCT FROM 'merged'
           AND NOT (board_stage = '$done' AND pr_state IS NOT DISTINCT FROM 'closed')
         ORDER BY pr_url",
    )
    .bind(project)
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
        let read = names.iter().zip(batch).filter_map(|(name, (url, repo))| {
            let found = &answer[name];
            pull_request(found["url"].as_str()?, repo)?;
            Some((url.clone(), found["state"].as_str()?.to_lowercase()))
        });
        let (urls, states): (Vec<_>, Vec<_>) = read.unzip();
        sqlx::query(
            "UPDATE project_items i SET pr_state = n.state, revision = i.revision + 1
             FROM UNNEST($2::TEXT[], $3::TEXT[]) AS n(url, state)
             WHERE i.project_id = $1 AND i.pr_url = n.url AND i.pr_state IS DISTINCT FROM n.state",
        )
        .bind(project)
        .bind(urls)
        .bind(states)
        .execute(pool)
        .await?;
    }
    Ok(())
}
