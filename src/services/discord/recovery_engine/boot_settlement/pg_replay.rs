use crate::db::replay_disposition::{hold_notice::NoticeRouting, write};

pub(super) fn spawn_pg_only(pool: Option<&sqlx::PgPool>, provider: &str) {
    let Some(pool) = pool.cloned() else {
        return;
    };
    let provider = provider.to_owned();
    crate::services::discord::task_supervisor::spawn_observed(
        "replay_pg_only_notice",
        async move {
            resume_pg_only(Some(&pool), &provider).await;
        },
    );
}

async fn resume_pg_only(pool: Option<&sqlx::PgPool>, provider: &str) {
    let Some(pool) = pool else {
        return;
    };
    if pool.is_closed() {
        return;
    }
    let mut cursor = 0_i64;
    loop {
        #[cfg(any(test, feature = "test-support"))]
        crate::services::discord::replay_policy::activation::record_read(&format!(
            "scan:{provider}:{}",
            pool.connect_options().get_database().unwrap_or_default()
        ));
        let page: Result<Vec<(i64, String)>, _> = sqlx::query_as(
            "SELECT id, channel_id FROM intake_outbox WHERE id>$1
               AND lower(btrim(provider))=lower(btrim($2))
               AND replay_disposition = 'withheld'
               AND replay_preserved -> 'stale_replay_notice' IS NULL
             ORDER BY id LIMIT 64",
        )
        .bind(cursor)
        .bind(provider)
        .fetch_all(pool)
        .await;
        let page = match page {
            Ok(page) => page,
            Err(error) => {
                tracing::warn!(%error, "PG-only replay notice scan unverified");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                continue;
            }
        };
        if page.is_empty() {
            return;
        }
        for (id, channel) in page {
            cursor = id;
            if let Err(error) = write::recover_hold_notice(
                pool,
                id,
                provider,
                &channel,
                None,
                None,
                NoticeRouting {
                    bot: "notify",
                    session_key: None,
                },
            )
            .await
            {
                tracing::warn!(receipt=id, %error, "PG-only replay hold not acknowledged");
            }
        }
    }
}
