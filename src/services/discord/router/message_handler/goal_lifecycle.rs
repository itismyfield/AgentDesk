use super::*;
use crate::db::session_transcripts::{
    RecentContextBoundary, RecentContextBoundaryKind, record_recent_context_boundary,
};
use crate::services::discord::previous_provider_session::{self, Selection};

pub(super) async fn record_fresh_session_context_boundary(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    selection: Selection<'_>,
) -> anyhow::Result<RecentContextBoundary> {
    let previous_session =
        previous_provider_session::for_channel(shared, provider, channel_id, selection)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(
                    channel_id = channel_id.get(),
                    provider = provider.as_str(),
                    %error,
                    "could not capture previous provider session at a fresh-session boundary"
                );
                None
            });
    let boundary = RecentContextBoundary {
        kind: RecentContextBoundaryKind::ContextSevered,
        previous_session,
    };
    record_recent_context_boundary(
        shared.pg_pool.as_ref(),
        &channel_id.get().to_string(),
        &boundary,
    )
    .await?;
    Ok(boundary)
}

pub(super) async fn clear_codex_goal_start_provider_session(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    adk_session_key: Option<&str>,
    session_id: &mut Option<String>,
    memento_context_loaded: &mut bool,
    session_strategy_reason: &mut &'static str,
) {
    let session_id_to_clear = session_id.clone();
    {
        let mut data = shared.core.lock().await;
        if let Some(session) = data.sessions.get_mut(&channel_id) {
            session.clear_provider_session();
        }
    }

    if let Some(key) = adk_session_key {
        super::super::super::adk_session::clear_provider_session_id(key, shared.api_port).await;
    }
    if let Some(ref stale_session_id) = session_id_to_clear {
        let _ = super::super::super::internal_api::clear_stale_session_id(stale_session_id).await;
    }

    *session_id = None;
    *memento_context_loaded = false;
    *session_strategy_reason = "codex_goal_start_fresh_session";
}

#[cfg(test)]
mod fresh_session_boundary_pg_tests {
    use super::*;
    use crate::db::test_postgres_db::TestPostgresDb;

    async fn boundary_generation(pool: &sqlx::PgPool, channel: ChannelId) -> Option<i64> {
        sqlx::query_scalar(
            "SELECT clear_generation::BIGINT FROM channel_session_clear_boundaries WHERE channel_id = $1",
        )
        .bind(channel.get().to_string())
        .fetch_optional(pool)
        .await
        .unwrap()
    }

    /// `/goal fresh` clears the provider session only after this boundary is durable, so a write
    /// that does not land must come back as an error the caller stops on.
    #[tokio::test]
    async fn fresh_session_boundary_reports_a_write_that_did_not_land_pg() {
        use crate::db::session_transcripts::{PersistSessionTranscript, persist_turn_db};
        use crate::services::discord::prompt_builder::DispatchProfile;
        use crate::services::observability::turn_lifecycle::TurnEvent;

        let channel = ChannelId::new(5_100_000_001);
        let storeless = crate::services::discord::make_shared_data_for_tests();
        assert!(
            record_fresh_session_context_boundary(
                &storeless,
                &ProviderKind::Codex,
                channel,
                Selection::default()
            )
            .await
            .is_err(),
            "without PostgreSQL there is no durable boundary"
        );

        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        for statement in [
            "CREATE FUNCTION reject_fresh_boundary() RETURNS trigger AS $$
             BEGIN RAISE EXCEPTION 'injected fresh boundary failure'; END; $$ LANGUAGE plpgsql",
            "CREATE TRIGGER reject_fresh_boundary BEFORE INSERT OR UPDATE
             ON channel_session_clear_boundaries
             FOR EACH ROW EXECUTE FUNCTION reject_fresh_boundary()",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }
        let error = record_fresh_session_context_boundary(
            &shared,
            &ProviderKind::Codex,
            channel,
            Selection::default(),
        )
        .await
        .expect_err("a rejected boundary write cannot report success");
        assert!(
            format!("{error:#}").contains("injected fresh boundary failure"),
            "{error:#}"
        );
        assert_eq!(boundary_generation(&pool, channel).await, None);

        sqlx::query("DROP TRIGGER reject_fresh_boundary ON channel_session_clear_boundaries")
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            persist_turn_db(
                Some(&pool),
                PersistSessionTranscript {
                    turn_id: "before-fresh-goal",
                    session_key: None,
                    channel_id: Some(&channel.get().to_string()),
                    agent_id: None,
                    provider: Some("codex"),
                    dispatch_id: None,
                    user_message: "question before fresh goal",
                    assistant_message: "answer before fresh goal",
                    events: &[],
                    duration_ms: None,
                    turn_started_at_millis: None,
                },
            )
            .await
            .unwrap()
        );
        record_fresh_session_context_boundary(
            &shared,
            &ProviderKind::Codex,
            channel,
            Selection {
                session_id: Some("old-goal-session"),
                ..Default::default()
            },
        )
        .await
        .expect("the boundary lands once the store accepts it");
        assert_eq!(boundary_generation(&pool, channel).await, Some(1));
        let recent = crate::services::discord::load_channel_recent_context(
            Some(&pool),
            channel,
            None,
            true,
            false,
            false,
            DispatchProfile::Full,
            None,
            Option::<&()>::None,
        )
        .await
        .unwrap();
        assert!(
            recent
                .rendered_context
                .contains("question before fresh goal")
        );
        assert!(recent.rendered_context.contains("old-goal-session"));
        let count = super::super::turn_context::panel_history_count(Some(&recent), None);
        let event = super::super::super::turn_start::planned_session_strategy_event(
            false,
            None,
            "goal_fresh_provider_session",
            count,
        );
        let Some(TurnEvent::SessionFresh(details)) = event else {
            panic!("fresh goal must produce a fresh session panel event");
        };
        let panel = &shared.ui.placeholder_live_events;
        assert!(panel.set_session_panel_lifecycle_event(
            channel,
            None,
            "session_fresh",
            &serde_json::to_value(details).unwrap(),
        ));
        let line = panel
            .claim_session_banner_line(channel, &ProviderKind::Codex)
            .unwrap();
        assert!(line.contains("(최근 대화 1개를 읽어들였습니다)"));
        pool.close().await;
        db.drop().await;
    }
}
