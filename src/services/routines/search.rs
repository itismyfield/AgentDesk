use sqlx::PgPool;

use crate::db::search::{SearchRow, search_rows};

pub(crate) async fn search_routines(
    pool: &PgPool,
    term: &str,
) -> Result<Vec<SearchRow>, sqlx::Error> {
    search_rows(
        pool,
        term,
        "SELECT id, name AS title, status, NULL::text AS alternate_title,
                NULL::text AS repo, NULL::bigint AS number
         FROM routines",
    )
    .await
}
