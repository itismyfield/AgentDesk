//! Shared ranking for the small projections owned by each search source.

use sqlx::{AssertSqlSafe, PgPool};

pub const KIND_LIMIT: usize = 10;

#[derive(sqlx::FromRow)]
pub struct SearchRow {
    pub id: String,
    pub title: String,
    pub status: Option<String>,
    pub repo: Option<String>,
    pub number: Option<i64>,
    pub rank: i32,
}

/// The projection is static SQL supplied by the owner. The search term is bound
/// separately and matched literally, including SQL wildcard characters.
pub async fn search_rows(
    pool: &PgPool,
    term: &str,
    projection: &'static str,
) -> Result<Vec<SearchRow>, sqlx::Error> {
    let sql = format!(
        "SELECT item.id, item.title, item.status, item.repo, item.number,
                CASE
                    WHEN q = lower(item.id) OR q IN (item.number::text, '#' || item.number)
                        THEN 0
                    WHEN hit.first_position = 1 THEN 1
                    ELSE 2
                END AS rank
         FROM ({projection}) item
         CROSS JOIN (SELECT lower($1::text) AS q) term
         CROSS JOIN LATERAL (
             SELECT LEAST(
                 NULLIF(strpos(lower(item.id), q), 0),
                 NULLIF(strpos(lower(item.title), q), 0),
                 NULLIF(strpos(lower(item.alternate_title), q), 0),
                 NULLIF(strpos(lower(item.repo), q), 0),
                 NULLIF(strpos(item.number::text, q), 0),
                 NULLIF(strpos('#' || item.number, q), 0)
             ) AS first_position
         ) hit
         WHERE hit.first_position IS NOT NULL
         ORDER BY rank, item.id
         LIMIT $2"
    );
    sqlx::query_as(AssertSqlSafe(sql))
        .bind(term)
        .bind(KIND_LIMIT as i64)
        .fetch_all(pool)
        .await
}
