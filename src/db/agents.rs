use anyhow::Result;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

use crate::domain::provider::ProviderKind;

mod auto_channel;
mod channel_common;
pub(crate) use auto_channel::clear_auto_assignment;
use auto_channel::manual_channel_mode;
pub use auto_channel::{
    AutoPick, AutoPlan, ChannelAssignment, ConversationRoute, auto_channel_assignment,
    auto_channel_mode, auto_channel_status, prepare_auto_channel, set_auto_channel_mode,
};
pub use channel_common::{
    AgentChannelBindings, CHANNEL_AGENTS_SQL, channel_clear_floor, channel_history_floor,
    channel_owners_on, channel_snapshot, channel_switchable, load_agent_channel_bindings_on,
    load_agent_channel_bindings_pg, load_all_agent_channel_bindings_pg,
    resolve_agent_channel_for_provider_pg,
};
pub(crate) use channel_common::{agent_ai_join, discord_floor_at};
use channel_common::{
    bound_provider, channel_provider, choose_channel_ai, fixed_channel_provider,
    open_channel_session,
};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct AgentChannelColumns {
    pub id: Option<String>,
    pub alt: Option<String>,
    pub cc: Option<String>,
    pub cdx: Option<String>,
}

pub struct AgentDefinition<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub name_ko: Option<&'a str>,
    pub provider: &'a str,
    pub avatar_emoji: Option<&'a str>,
    pub channels: AgentChannelColumns,
    pub provider_channels: serde_json::Value,
    pub preferred_intake_node_labels: Option<serde_json::Value>,
}

pub async fn begin_definition_edit_pg(
    pool: &PgPool,
) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('agent_definition'))")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

pub enum DefinitionWrite<'a> {
    Create,
    Refresh,
    SetProvider,
    Onboard {
        description: Option<&'a str>,
        system_prompt: Option<&'a str>,
    },
}

pub async fn upsert_agent_from_config_pg(
    connection: &mut PgConnection,
    agent: &AgentDefinition<'_>,
    write: DefinitionWrite<'_>,
) -> Result<bool, String> {
    let (description, prompt) = match write {
        DefinitionWrite::Onboard {
            description,
            system_prompt,
        } => (description, system_prompt),
        _ => (None, None),
    };
    let prior = if matches!(write, DefinitionWrite::Create) {
        None
    } else {
        load_agent_channel_bindings_on(&mut *connection, agent.id)
            .await
            .map_err(|e| e.to_string())?
    };
    let written = sqlx::query(
        "INSERT INTO agents (
            id, name, name_ko, provider, avatar_emoji,
            discord_channel_id, discord_channel_alt, discord_channel_cc, discord_channel_cdx,
            preferred_intake_node_labels, provider_channels, description, system_prompt
         )
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, COALESCE($10, '[]'::JSONB), $11, $12, $13)
         ON CONFLICT (id) DO UPDATE
         SET name = EXCLUDED.name,
             name_ko = EXCLUDED.name_ko,
             provider = EXCLUDED.provider,
             avatar_emoji = EXCLUDED.avatar_emoji,
             discord_channel_id = EXCLUDED.discord_channel_id,
             discord_channel_alt = EXCLUDED.discord_channel_alt,
             discord_channel_cc = EXCLUDED.discord_channel_cc,
             discord_channel_cdx = EXCLUDED.discord_channel_cdx,
             provider_channels = EXCLUDED.provider_channels,
             preferred_intake_node_labels =
                 COALESCE($10, agents.preferred_intake_node_labels),
             description = COALESCE(EXCLUDED.description, agents.description),
             system_prompt = COALESCE(EXCLUDED.system_prompt, agents.system_prompt),
             updated_at = CASE WHEN $14 THEN NOW() ELSE agents.updated_at END
         WHERE NOT $15",
    )
    .bind(agent.id)
    .bind(agent.name)
    .bind(agent.name_ko)
    .bind(agent.provider)
    .bind(agent.avatar_emoji)
    .bind(&agent.channels.id)
    .bind(&agent.channels.alt)
    .bind(&agent.channels.cc)
    .bind(&agent.channels.cdx)
    .bind(&agent.preferred_intake_node_labels)
    .bind(&agent.provider_channels)
    .bind(description)
    .bind(prompt)
    .bind(matches!(write, DefinitionWrite::Onboard { .. }))
    .bind(matches!(write, DefinitionWrite::Create))
    .execute(&mut *connection)
    .await
    .map(|result| result.rows_affected() == 1)
    .map_err(|error| format!("upsert postgres agent {}: {error}", agent.id))?;
    if written
        && let Some(before) = prior
        && let Some(old) = before
            .configured_provider_kind()
            .filter(ProviderKind::is_supported)
        && let Some(target) =
            ProviderKind::from_str(agent.provider).filter(ProviderKind::is_supported)
        && (old != target || matches!(write, DefinitionWrite::SetProvider))
        && let Some(channel) = before.switchable_channel()
        && let Ok(id) = channel.parse::<u64>()
        && id > 0
        && let Some(after) = load_agent_channel_bindings_on(&mut *connection, agent.id)
            .await
            .map_err(|e| e.to_string())?
        && after.switchable_channel() == Some(channel)
    {
        change_channel_default(connection, id, old, target)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(written)
}

async fn change_channel_default(
    db: &mut PgConnection,
    id: u64,
    old: ProviderKind,
    target: ProviderKind,
) -> Result<()> {
    let key = id.to_string();
    let address = Setting("channel_ai", &key);
    let saved = address.lock_preference(db).await?;
    let mut state: Value = serde_json::from_str(saved.as_deref().unwrap_or("{}"))?;
    let selected = selection_from(&state)?;
    let current = selected.as_ref().map_or(&old, |s| &s.0);
    if current != &target {
        choose_channel_ai(&mut state, current, &target);
        if selected
            .as_ref()
            .and_then(|(_, previous)| previous.as_ref())
            == Some(&target)
        {
            state["previous"] = current.as_str().into();
        }
        clear_auto_assignment(&mut state);
        address.put(&mut *db, &state.to_string(), true).await?;
        wake_switch_receiver(db, id).await?;
    }
    Ok(())
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct AgentPatch {
    pub sprite_number: Option<i64>,
    pub status: Option<String>,
    pub description: Option<String>,
    pub system_prompt: Option<String>,
}

pub async fn patch_agent_pg(
    connection: &mut PgConnection,
    id: &str,
    patch: &AgentPatch,
) -> Result<bool, sqlx::Error> {
    let updated = sqlx::query(
        "UPDATE agents SET
             sprite_number = COALESCE($2::BIGINT, sprite_number),
             status = COALESCE($3, status),
             description = COALESCE($4, description),
             system_prompt = COALESCE($5, system_prompt),
             updated_at = NOW()
          WHERE id = $1",
    )
    .bind(id)
    .bind(patch.sprite_number)
    .bind(&patch.status)
    .bind(&patch.description)
    .bind(&patch.system_prompt)
    .execute(connection)
    .await?;
    Ok(updated.rows_affected() > 0)
}

pub(crate) async fn set_execution_node_pg(
    pool: &PgPool,
    id: &str,
    node_id: Option<&str>,
) -> Result<bool, sqlx::Error> {
    sqlx::query("UPDATE agents SET default_execution_node_id=$2, updated_at=NOW() WHERE id=$1")
        .bind(id)
        .bind(node_id)
        .execute(pool)
        .await
        .map(|result| result.rows_affected() > 0)
}

pub async fn delete_agent_row_pg(
    connection: &mut PgConnection,
    id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query("DELETE FROM agents WHERE id = $1")
        .bind(id)
        .execute(connection)
        .await
        .map(|result| result.rows_affected() > 0)
}

#[cfg(test)]
mod tests {
    use super::channel_common::preserve_stored_floor;
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn only_a_first_input_floor_can_move_back_to_a_clear_request() {
        let mut state = serde_json::json!({"floor": 200});
        assert_eq!(preserve_stored_floor(&state, 100), 200);
        for (input, expected) in [
            (false.into(), 200),
            (true.into(), 100),
            (250_u64.into(), 200),
        ] {
            state["floor_from_input"] = input;
            assert_eq!(preserve_stored_floor(&state, 100), expected);
        }
    }

    #[test]
    fn provider_channels_refuse_ambiguous_owners_and_retired_keys() {
        let mut bindings = AgentChannelBindings {
            discord_channel_cc: Some("101".into()),
            provider_channels: BTreeMap::from([
                ("antigravity".into(), " 103 ".into()),
                ("gemini".into(), "104".into()),
                ("codex".into(), " ".into()),
            ]),
            ..Default::default()
        };
        let agy = ProviderKind::Antigravity;
        assert_eq!(bindings.all_channels(), ["101", "103"]);
        assert_eq!(
            bindings.provider_specific_channel(&agy).as_deref(),
            Some("103")
        );
        assert_eq!(
            bindings
                .channel_for_provider(Some("antigravity"))
                .as_deref(),
            Some("103")
        );
        assert_eq!(bindings.provider_for_channel(|c| c == "103"), Some(agy));
        bindings
            .provider_channels
            .insert("codex".into(), "103".into());
        assert_eq!(bindings.provider_for_channel(|c| c == "103"), None);
        bindings.discord_channel_cc = Some("103".into());
        bindings.provider_channels.remove("codex");
        assert_eq!(bindings.provider_for_channel(|c| c == "103"), None);
    }

    #[tokio::test]
    async fn channel_switch_scope_follows_live_agent_list_pg() -> Result<()> {
        use ProviderKind::{Claude, Codex};
        let _guard = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        insert_agent_channels_for_tests(&pool, "test-left", Some("111"), None).await;
        insert_agent_channels_for_tests(&pool, "test-right", Some("112"), None).await;
        let publish = |name: &str| {
            let mut config = crate::config::Config::default();
            config.discord.channel_ai_switch =
                serde_json::from_value(serde_json::json!([name])).unwrap();
            crate::config_live_reload::install(config);
        };
        publish("test-left");
        channel_ai(&pool, 111, 111, &Claude, Some(&Codex)).await?;
        finish_switch(&pool, 111, &Claude, &Codex).await?;
        assert_eq!(channel_ai(&pool, 111, 111, &Claude, None).await?, Codex);
        assert_eq!(channel_ai(&pool, 211, 111, &Claude, None).await?, Codex);
        assert!(
            channel_ai(&pool, 112, 112, &Claude, Some(&Codex))
                .await
                .is_err()
        );
        assert_eq!(channel_ai(&pool, 112, 112, &Codex, None).await?, Claude);
        publish("test-unknown");
        for channel in [111, 211] {
            assert_eq!(channel_ai(&pool, channel, 111, &Codex, None).await?, Claude);
        }
        pool.close().await;
        db.drop().await;
        Ok(())
    }

    #[tokio::test]
    async fn only_one_bound_channel_can_switch_and_retain_an_ai_pg() -> Result<()> {
        use ProviderKind::{Claude, Codex};
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        insert_agent_channels_for_tests(&pool, "pair", Some("101"), Some("102")).await;
        insert_agent_channels_for_tests(&pool, "solo", Some("103"), None).await;
        for (channel, expected, other) in [(101, Claude, Codex), (102, Codex, Claude)] {
            assert_eq!(
                channel_ai(&pool, channel, channel, &other, None).await?,
                expected
            );
            assert!(
                channel_ai(&pool, channel, channel, &expected, Some(&other))
                    .await
                    .is_err()
            );
            assert!(
                channel_ai(&pool, channel + 100, channel, &expected, Some(&other))
                    .await
                    .is_err()
            );
        }
        channel_ai(&pool, 103, 103, &Claude, Some(&Codex)).await?;
        let pending = load_agent_channel_bindings_pg(&pool, "solo")
            .await?
            .unwrap();
        assert_eq!(pending.previous, Some(Claude));
        assert_eq!(pending.selected, Some(Codex));
        finish_switch(&pool, 103, &Claude, &Codex).await?;
        let bound = load_agent_channel_bindings_pg(&pool, "solo")
            .await?
            .unwrap();
        assert_eq!(bound.previous, None);
        assert_eq!(bound.provider.as_deref(), Some("claude"));
        assert_eq!(bound.discord_channel_cc.as_deref(), Some("103"));
        assert_eq!(
            bound.configured_provider_for_channel(|id| id == "103"),
            Some(Claude)
        );
        assert_eq!(bound.bound_parent_channel(&Claude).as_deref(), Some("103"));
        assert_eq!(bound.resolved_primary_provider_kind(), Some(Codex));
        assert_eq!(bound.provider_for_channel(|c| c == "103"), Some(Codex));
        assert_eq!(bound.primary_channel().as_deref(), Some("103"));
        let all = load_all_agent_channel_bindings_pg(&pool).await?;
        assert_eq!(all["solo"], bound);
        assert_eq!(
            all["pair"].provider_for_channel(|c| c == "101"),
            Some(Claude)
        );
        assert_eq!(channel_owners_on(&pool, 103).await?, [bound]);
        let listed = crate::db::agent_read::load_agent_row(&pool, "solo")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            sqlx::Row::try_get::<String, _>(&listed, "provider")?,
            "claude"
        );
        assert_eq!(
            sqlx::Row::try_get::<String, _>(&listed, "cli_provider")?,
            "codex"
        );
        let status =
            crate::db::dispatched_sessions::load_agent_status_payload_pg(&pool, "solo", "absent")
                .await
                .unwrap()
                .unwrap();
        assert_eq!(status["cli_provider"], "codex");
        assert_eq!(channel_ai(&pool, 103, 103, &Claude, None).await?, Codex);
        assert_eq!(channel_ai(&pool, 203, 103, &Claude, None).await?, Codex);
        channel_ai(&pool, 103, 103, &Codex, Some(&Claude)).await?;
        finish_switch(&pool, 103, &Codex, &Claude).await?;
        assert_eq!(channel_ai(&pool, 103, 103, &Claude, None).await?, Claude);
        assert_eq!(
            load_agent_channel_bindings_pg(&pool, "solo")
                .await?
                .unwrap()
                .resolved_primary_provider_kind(),
            Some(Claude)
        );
        insert_agent_channels_for_tests(&pool, "shared", Some("101"), None).await;
        assert_eq!(channel_ai(&pool, 101, 101, &Claude, None).await?, Claude);
        assert!(
            channel_ai(&pool, 101, 101, &Claude, Some(&Codex))
                .await
                .is_err()
        );
        pool.close().await;
        db.drop().await;
        Ok(())
    }

    #[tokio::test]
    async fn automatic_channel_assignment_first_write_wins_until_manual_or_clear_pg() -> Result<()>
    {
        use crate::db::session_transcripts::{
            RecentContextBoundary, RecentContextBoundaryKind, record_recent_context_boundary,
        };
        use ProviderKind::{Claude, Codex};
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        insert_agent_channels_for_tests(&pool, "auto-solo", Some("103"), None).await;
        let assignment = |provider| ChannelAssignment {
            provider,
            model: "selected-model".into(),
            effort: "medium".into(),
            reason: "selected".into(),
        };
        assert!(!auto_channel_mode(&pool, 103, 103).await?);
        set_auto_channel_mode(&pool, 103, 103, true).await?;
        use AutoPlan::{Pick, Ready};
        use ConversationRoute::{Assigned, Current, Stale};
        let (first, concurrent) = tokio::join!(
            prepare_auto_channel(&pool, 103, 103, &Claude, None),
            prepare_auto_channel(&pool, 103, 103, &Claude, None)
        );
        let (Pick(pick), Pick(concurrent)) = (first?, concurrent?) else {
            panic!("preparing a decision must not reserve the channel")
        };
        let before = channel_snapshot(&pool, 103).await?;
        assert!(before.get("auto_claim").is_none());
        drop(concurrent);
        assert!(auto_channel_assignment(&pool, 103).await?.is_none());
        assert_eq!(
            channel_ai(&pool, 103, 103, &Claude, Some(&Claude)).await?,
            Claude
        );
        assert!(!auto_channel_mode(&pool, 103, 103).await?);
        assert_eq!(pick.finish(&pool, assignment(Codex)).await?, Current);
        assert_eq!(channel_ai(&pool, 103, 103, &Claude, None).await?, Claude);
        set_auto_channel_mode(&pool, 103, 103, true).await?;
        assert_eq!(pick.finish(&pool, assignment(Codex)).await?, Current);
        assert!(auto_channel_assignment(&pool, 103).await?.is_none());
        let before = channel_snapshot(&pool, 103).await?;
        let Pick(abandoned) = prepare_auto_channel(&pool, 103, 103, &Claude, None).await? else {
            panic!("re-enabling must allow a fresh decision")
        };
        drop(abandoned);
        assert_eq!(channel_snapshot(&pool, 103).await?, before);
        let Pick(pick) = prepare_auto_channel(&pool, 103, 103, &Claude, None).await? else {
            panic!("a restarted turn may decide immediately")
        };
        let Pick(other) = prepare_auto_channel(&pool, 103, 103, &Claude, None).await? else {
            panic!("a second caller can also decide")
        };
        let fallback = ChannelAssignment {
            reason: "deadline".into(),
            ..assignment(Claude)
        };
        assert_eq!(
            other.finish(&pool, fallback.clone()).await?,
            Assigned(fallback.clone())
        );
        assert_eq!(
            pick.finish(&pool, assignment(Codex)).await?,
            Assigned(fallback.clone())
        );
        let Ready(Assigned(saved)) = prepare_auto_channel(&pool, 103, 103, &Codex, None).await?
        else {
            panic!("a later input must reuse the fallback")
        };
        assert_eq!(saved, fallback);
        let state = channel_snapshot(&pool, 103).await?;
        assert_eq!(state["provider"], "claude");
        assert_eq!(state["model"], fallback.model);
        assert_eq!(state["effort"], fallback.effort);
        assert_eq!(state["auto_reason"], fallback.reason);
        assert!(state.get("auto_assignment").is_none());
        assert!(auto_channel_mode(&pool, 203, 103).await?);
        let Pick(thread) = prepare_auto_channel(&pool, 203, 103, &Codex, None).await? else {
            panic!("a new thread must choose independently")
        };
        assert_eq!(thread.provider, Claude);
        assert_eq!(
            thread.finish(&pool, assignment(Codex)).await?,
            Assigned(assignment(Codex))
        );
        assert_eq!(
            auto_channel_assignment(&pool, 203).await?,
            Some(assignment(Codex))
        );
        finish_switch(&pool, 203, &Claude, &Codex).await?;
        assert_eq!(auto_channel_assignment(&pool, 103).await?, Some(fallback));
        record_recent_context_boundary(
            Some(&pool),
            "103",
            &RecentContextBoundary {
                kind: RecentContextBoundaryKind::Cleared,
                previous_session: None,
            },
        )
        .await?;
        assert!(auto_channel_mode(&pool, 103, 103).await?);
        assert!(auto_channel_assignment(&pool, 103).await?.is_none());
        let floor = channel_clear_floor(&pool, 103, &channel_snapshot(&pool, 103).await?).await?;
        assert!(matches!(
            prepare_auto_channel(&pool, 103, 103, &Claude, Some(floor)).await?,
            Ready(Stale)
        ));
        let Pick(pick) =
            prepare_auto_channel(&pool, 103, 103, &Claude, Some(floor.saturating_add(1))).await?
        else {
            panic!("a new message must choose after clear")
        };
        record_recent_context_boundary(
            Some(&pool),
            "103",
            &RecentContextBoundary {
                kind: RecentContextBoundaryKind::Cleared,
                previous_session: None,
            },
        )
        .await?;
        assert_eq!(pick.finish(&pool, assignment(Codex)).await?, Stale);
        set_auto_channel_mode(&pool, 103, 103, false).await?;
        assert_eq!(pick.finish(&pool, assignment(Codex)).await?, Stale);
        assert_eq!(
            auto_channel_status(&pool, 203, 103).await?,
            (false, Some(assignment(Codex)))
        );
        assert!(set_auto_channel_mode(&pool, 203, 103, false).await?);
        assert_eq!(auto_channel_status(&pool, 203, 103).await?, (false, None));
        set_auto_channel_mode(&pool, 203, 103, true).await?;
        let Pick(pick) = prepare_auto_channel(&pool, 203, 103, &Codex, None).await? else {
            panic!("new thread should admit its first decision")
        };
        sqlx::query(
            "INSERT INTO sessions(session_key,provider,status,channel_id,raw_provider_session_id)
            VALUES ('existing-auto-thread','codex','idle','203','existing-thread-native')",
        )
        .execute(&pool)
        .await?;
        assert_eq!(pick.finish(&pool, assignment(Claude)).await?, Current);
        sqlx::raw_sql(
            "INSERT INTO routines(id,script_ref,name) VALUES ('r','r.js','r');
             INSERT INTO routine_runs(id,routine_id,status,turn_id)
             VALUES ('run','r','succeeded','discord:203:1');
             INSERT INTO turns(turn_id,channel_id,started_at,finished_at)
             VALUES ('discord:203:1','203',NOW(),NOW())",
        )
        .execute(&pool)
        .await?;
        assert!(matches!(
            prepare_auto_channel(&pool, 203, 103, &Codex, None).await?,
            Pick(_)
        ));
        sqlx::query(
            "INSERT INTO turns(turn_id,channel_id,started_at,finished_at)
             VALUES ('discord:203:2','203',NOW(),NOW())",
        )
        .execute(&pool)
        .await?;
        assert!(matches!(
            prepare_auto_channel(&pool, 203, 103, &Codex, None).await?,
            Ready(Current)
        ));
        assert_eq!(channel_ai(&pool, 203, 103, &Codex, None).await?, Codex);
        assert!(auto_channel_assignment(&pool, 203).await?.is_none());
        set_auto_channel_mode(&pool, 103, 103, true).await?;
        sqlx::query(
            "INSERT INTO intake_outbox (
                target_instance_id, forwarded_by_instance_id, required_labels, channel_id, user_msg_id,
                request_owner_id, user_text, turn_kind, agent_id, provider, status, attempt_no
             ) VALUES ('test-worker','test-leader','[]'::jsonb,'103','queued-auto','test-user',
                'queued request','standard','auto-solo','claude','pending',1)",
        ).execute(&pool).await?;
        assert!(matches!(
            prepare_auto_channel(&pool, 103, 103, &Claude, None).await?,
            Ready(Current)
        ));
        assert!(auto_channel_assignment(&pool, 103).await?.is_none());
        record_recent_context_boundary(
            Some(&pool),
            "103",
            &RecentContextBoundary {
                kind: RecentContextBoundaryKind::Cleared,
                previous_session: None,
            },
        )
        .await?;
        let Pick(left) = prepare_auto_channel(&pool, 103, 103, &Claude, None).await? else {
            panic!("clear must allow a fresh decision even after queued input")
        };
        let Pick(right) = prepare_auto_channel(&pool, 103, 103, &Claude, None).await? else {
            panic!("both callers should reach the decision step")
        };
        let (left, right) = tokio::join!(
            left.finish(&pool, assignment(Claude)),
            right.finish(&pool, assignment(Codex))
        );
        let Assigned(winner) = left? else {
            panic!("one of the concurrent assignments must win")
        };
        assert_eq!(right?, Assigned(winner.clone()));
        assert_eq!(auto_channel_assignment(&pool, 103).await?, Some(winner));
        pool.close().await;
        db.drop().await;
        Ok(())
    }

    #[tokio::test]
    async fn disabled_switch_keeps_the_configured_ai_with_and_without_auto_pg() -> Result<()> {
        use ProviderKind::{Claude, Codex};
        let _guard = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        crate::config_live_reload::install(crate::config::Config::default());
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        insert_agent_channels_for_tests(&pool, "fixed-solo", Some("103"), None).await;
        update_channel(&pool, 103, |state| {
            state["provider"] = Codex.as_str().into();
            state["previous"] = Claude.as_str().into();
        })
        .await?;
        assert!(!auto_channel_mode(&pool, 103, 103).await?);
        assert_eq!(channel_ai(&pool, 103, 103, &Codex, None).await?, Claude);
        assert!(!set_auto_channel_mode(&pool, 103, 103, false).await?);
        let state = channel_snapshot(&pool, 103).await?;
        assert_eq!(selection_from(&state)?, Some((Claude, None)));
        assert!(state.get("auto_mode").is_none());
        assert!(state.get("auto_reason").is_none());
        set_auto_channel_mode(&pool, 103, 103, true).await?;
        let AutoPlan::Pick(pick) = prepare_auto_channel(&pool, 103, 103, &Codex, None).await?
        else {
            panic!("expected a model choice within the configured AI")
        };
        assert!(pick.fixed);
        assert_eq!(pick.provider, Claude);
        let other = ChannelAssignment {
            provider: Codex,
            model: "other-model".into(),
            effort: "high".into(),
            reason: "selected".into(),
        };
        assert_eq!(pick.finish(&pool, other).await?, ConversationRoute::Stale);
        assert_eq!(channel_ai(&pool, 103, 103, &Codex, None).await?, Claude);
        assert!(auto_channel_assignment(&pool, 103).await?.is_none());
        pool.close().await;
        db.drop().await;
        Ok(())
    }

    #[tokio::test]
    async fn fixed_channels_can_choose_models_but_cannot_change_company_automatically_pg()
    -> Result<()> {
        use ProviderKind::{Claude, Codex};
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        insert_agent_channels_for_tests(&pool, "auto-pair", Some("101"), Some("102")).await;
        set_auto_channel_mode(&pool, 101, 101, true).await?;
        let AutoPlan::Pick(pick) = prepare_auto_channel(&pool, 101, 101, &Claude, None).await?
        else {
            panic!("a fixed channel can still choose a model")
        };
        assert_eq!(pick.provider, Claude);
        assert!(pick.fixed);
        let other = ChannelAssignment {
            provider: Codex,
            model: "other-model".into(),
            effort: "high".into(),
            reason: "selected".into(),
        };
        assert_eq!(
            pick.finish(&pool, other.clone()).await?,
            ConversationRoute::Stale
        );
        let same = ChannelAssignment {
            provider: Claude,
            model: "same-model".into(),
            ..other
        };
        assert_eq!(
            pick.finish(&pool, same.clone()).await?,
            ConversationRoute::Assigned(same.clone())
        );
        assert_eq!(auto_channel_assignment(&pool, 101).await?, Some(same));
        assert_eq!(channel_ai(&pool, 101, 101, &Claude, None).await?, Claude);
        pool.close().await;
        db.drop().await;
        Ok(())
    }

    #[tokio::test]
    async fn provider_channels_antigravity_binding_pg() {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let agent = "multi-provider";
        insert_agent_channels_for_tests(&pool, agent, Some("101"), Some("102")).await;
        sqlx::query("UPDATE agents SET provider_channels = $1 WHERE id = $2")
            .bind(serde_json::json!({"claude":"101","codex":"102","antigravity":" 103 "}))
            .bind(agent)
            .execute(&pool)
            .await
            .unwrap();
        let bindings = load_agent_channel_bindings_pg(&pool, agent)
            .await
            .unwrap()
            .unwrap();
        let all = load_all_agent_channel_bindings_pg(&pool).await.unwrap();
        pool.close().await;
        db.drop().await;
        assert_eq!(bindings, all[agent]);
        let mut channels = bindings.all_channels();
        channels.sort();
        assert_eq!(channels, ["101", "102", "103"]);
        let agy = ProviderKind::Antigravity;
        assert_eq!(
            bindings.provider_specific_channel(&agy).as_deref(),
            Some("103")
        );
        assert_eq!(bindings.provider_for_channel(|id| id == "103"), Some(agy));
        assert_eq!(
            bindings
                .channel_for_provider(Some("antigravity"))
                .as_deref(),
            Some("103")
        );
    }
}

use crate::db::postgres::shared_config::Setting;

pub async fn check_channel_choice<'e>(
    db: impl sqlx::PgExecutor<'e>,
    key: &str,
    state: &Value,
    initial: &ProviderKind,
    target: &ProviderKind,
) -> Result<()> {
    anyhow::ensure!(
        target.is_supported() && channel_provider(state, "provider").as_ref() == Some(initial),
        "채널 담당이 바뀌었습니다. 다시 선택해 주세요."
    );
    anyhow::ensure!(
        state["previous"].is_null(),
        "앞선 AI 전환을 마친 뒤에 다시 선택해 주세요."
    );
    anyhow::ensure!(
        !crate::db::dispatched_sessions::hosted_execution::external::thread_is_external_pg(db, key)
            .await
            .map_err(|_| anyhow::anyhow!("외부 연결 상태를 확인하지 못했어요."))?,
        "외부 연결을 해제한 뒤 AI를 바꿀 수 있습니다."
    );
    Ok(())
}

pub async fn channel_ai(
    pool: &PgPool,
    id: u64,
    parent: u64,
    initial: &ProviderKind,
    change: Option<&ProviderKind>,
) -> Result<ProviderKind> {
    resolve_channel_ai(pool, id, parent, initial, change, None).await
}

pub fn record_initial_message(state: &mut Value, id: u64) -> bool {
    if let Some(floor) = channel_history_floor(state)
        && (state["floor_from_input"] != true || id > floor)
    {
        return false;
    }
    state["floor"] = id.saturating_sub(1).into();
    state["floor_from_input"] = true.into();
    true
}

pub async fn resolve_channel_ai(
    pool: &PgPool,
    id: u64,
    parent: u64,
    initial: &ProviderKind,
    change: Option<&ProviderKind>,
    message_id: Option<u64>,
) -> Result<ProviderKind> {
    let mut tx = pool.begin().await?;
    let key = id.to_string();
    let address = Setting("channel_ai", &key);
    let saved = address.lock_preference(&mut tx).await?;
    let mut state: Value = serde_json::from_str(saved.as_deref().unwrap_or("{}"))?;
    let owners = channel_owners_on(&mut *tx, parent).await?;
    let fixed = fixed_channel_provider(&owners, parent, initial);
    let missing = state["provider"].is_null();
    if missing && fixed.is_none() {
        let parent_key = parent.to_string();
        let inherited = if parent == id {
            None
        } else {
            Setting("channel_ai", &parent_key).read(&mut *tx).await?
        };
        let inherited: Value = serde_json::from_str(inherited.as_deref().unwrap_or("{}"))?;
        state["provider"] = inherited["provider"]
            .as_str()
            .unwrap_or(initial.as_str())
            .into();
    }
    let mut reset = false;
    if let Some(provider) = fixed {
        anyhow::ensure!(change.is_none(), "이 채널에서는 담당 AI를 바꿀 수 없어요.");
        reset = state["provider"] != provider.as_str() || !state["previous"].is_null();
        state["provider"] = provider.as_str().into();
        state["previous"] = Value::Null;
    }
    let current = channel_provider(&state, "provider")
        .ok_or_else(|| anyhow::anyhow!("invalid channel AI"))?;
    if let Some(target) = change {
        check_channel_choice(&mut *tx, &key, &state, initial, target).await?;
        choose_channel_ai(&mut state, &current, target);
        manual_channel_mode(&mut state);
    } else if reset {
        clear_auto_assignment(&mut state);
    }
    let remember_parent = parent != id && state["parent"].as_u64() != Some(parent);
    if remember_parent {
        state["parent"] = parent.into();
    }
    let earlier = message_id.is_some_and(|id| record_initial_message(&mut state, id));
    if change.is_some() || missing || reset || remember_parent || earlier {
        address.put(&mut *tx, &state.to_string(), true).await?;
    }
    tx.commit().await?;
    Ok(change.cloned().unwrap_or(current))
}

use serde_json::Value;

pub async fn update_channel<T>(
    pool: &PgPool,
    id: u64,
    change: impl FnOnce(&mut Value) -> T,
) -> Result<T> {
    let mut tx = pool.begin().await?;
    let key = id.to_string();
    let setting = Setting("channel_ai", &key);
    let saved = setting.lock_preference(&mut tx).await?;
    let mut state: Value = serde_json::from_str(saved.as_deref().unwrap_or("{}"))?;
    let switching = !state["previous"].is_null();
    let out = change(&mut state);
    setting.put(&mut *tx, &state.to_string(), true).await?;
    if switching && state["previous"].is_null() {
        let mode = Setting("channel_pref:tuimode", &key);
        let raw = mode.lock_preference(&mut tx).await?;
        let mut surface: Value = serde_json::from_str(raw.as_deref().unwrap_or("{}"))?;
        surface["mode"] = "stream".into();
        mode.put(&mut *tx, &surface.to_string(), false).await?;
        wake_switch_receiver(&mut *tx, id).await?;
    }
    tx.commit().await?;
    Ok(out)
}

pub async fn has_open_session(pool: &PgPool, id: u64, p: &str) -> sqlx::Result<bool> {
    open_channel_session(pool, id, Some(p)).await
}

pub async fn background(pool: &PgPool, id: u64, p: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions WHERE provider=$1 AND COALESCE(NULLIF(thread_channel_id,''),channel_id)=$2 AND closed_at IS NULL AND status='awaiting_bg')").bind(p).bind(id.to_string()).fetch_one(pool).await
}

pub async fn answering(pool: &PgPool, channel: u64, p: &str) -> sqlx::Result<bool> {
    answering_beyond(pool, channel, p, &[]).await
}

pub async fn answering_beyond(
    pool: &PgPool,
    channel: u64,
    p: &str,
    answered: &[String],
) -> sqlx::Result<bool> {
    let open = crate::db::intake_outbox_open_status::INTAKE_OUTBOX_OPEN_STATUSES_SQL;
    let done =
        crate::db::turns::input_recorded_sql("('discord:'||r.channel_id||':'||r.user_msg_id)");
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE provider=$1
            AND COALESCE(NULLIF(thread_channel_id,''),channel_id)=$2 AND closed_at IS NULL
            AND status IN ('working','turn_active') AND cardinality($3::text[])=0)
        OR EXISTS(SELECT 1 FROM intake_outbox d JOIN intake_outbox r ON r.id=d.routing_receipt_id
            WHERE d.provider=$1 AND d.channel_id=$2 AND d.routing_state IS DISTINCT FROM 'superseded'
            AND (d.status IN ({open}) OR d.routing_state='held')
            AND r.replay_disposition IN ('started_unclassified','registered_not_started')
            AND r.replay_request_key LIKE 'discord:%' AND r.user_msg_id<>ALL($3) AND NOT {done})")))
    .bind(p).bind(channel.to_string()).bind(answered).fetch_one(pool).await
}

pub async fn wake_switch_receiver(db: impl sqlx::PgExecutor<'_>, channel: u64) -> sqlx::Result<()> {
    sqlx::query(
        "SELECT pg_notify('adk_cluster_intake', json_build_array('channel-ai', $1::text)::text)",
    )
    .bind(channel.to_string())
    .execute(db)
    .await?;
    Ok(())
}

pub async fn switching_channels(pool: &PgPool) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT scope_key FROM kv_meta WHERE setting_name='channel_ai'
        AND (CASE WHEN setting_name='channel_ai' THEN value::jsonb END)->>'previous' IS NOT NULL",
    )
    .fetch_all(pool)
    .await
}

pub async fn finish_switch(
    pool: &PgPool,
    id: u64,
    old: &ProviderKind,
    new: &ProviderKind,
) -> Result<()> {
    finish_switch_with_background(pool, id, old, new, false).await
}

pub async fn finish_switch_with_background(
    pool: &PgPool,
    id: u64,
    old: &ProviderKind,
    new: &ProviderKind,
    running: bool,
) -> Result<()> {
    let state = channel_snapshot(pool, id).await?;
    let mut tree = state["worktree"].clone();
    if state["parent"].is_u64() && tree.is_null()
        && let Some((node, cwd)) = sqlx::query_as::<_, (String, String)>(
            "SELECT COALESCE(NULLIF(hosted_execution#>>'{location,execution_node}',''),instance_id,''), COALESCE(cwd,'')
             FROM sessions WHERE provider=$1 AND COALESCE(NULLIF(thread_channel_id,''),channel_id)=$2
             ORDER BY COALESCE(last_heartbeat,created_at) DESC, session_key DESC LIMIT 1",
        )
        .bind(old.as_str()).bind(id.to_string()).fetch_optional(pool).await?
    {
        tree = serde_json::json!({"node":node, "cwd":cwd});
    }
    if !tree.is_null() {
        tree["busy"] = (running || background(pool, id, old.as_str()).await?).into();
        tree["at"] = chrono::Utc::now().timestamp().into();
    }
    update_channel(pool, id, |state| {
        if state["previous"] == old.as_str() && state["provider"] == new.as_str() {
            if !tree.is_null() {
                state["worktree"] = tree;
            }
            state["previous"] = Value::Null;
        }
    })
    .await
}

pub fn channel_has_unread(state: &Value, provider: &str) -> bool {
    let reader = &state["read"][provider];
    if reader["from"].is_u64() {
        return true;
    }
    let Some(seen) = reader["seen"].as_u64() else {
        return false;
    };
    [("last", "last_provider"), ("consumed", "consumed_provider")]
        .into_iter()
        .any(|(id, author)| {
            state[id].as_u64().is_some_and(|m| m > seen)
                && state[author].as_str().is_some_and(|p| p != provider)
        })
}

pub async fn visible(pool: &PgPool, id: u64, p: &str, ids: &[u64], bot: Option<u64>) -> Result<()> {
    update_channel(pool, id, |s| {
        for &m in ids {
            if m <= s["floor"].as_u64().unwrap_or_default() {
                continue;
            }
            if let Some(bot) = bot {
                s["bots"][p] = bot.into();
            } else {
                if s["read"][p]["pending"]["id"] == m && allows_channel_input(s, p) {
                    let r = &mut s["read"][p];
                    let mut pending = r["pending"].take();
                    r["seen"] = pending["high"].take();
                    r["session"] = pending["session"].take();
                    if pending["revision"] == r["revision"] {
                        r["from"] = Value::Null;
                    } else if pending["from"].is_u64() {
                        r["from"] = pending["from"].take();
                    }
                }
                if crate::domain::human_input::is_synthetic_headless_message_id_raw(m) {
                    continue;
                }
                let reader = &mut s["read"][p];
                if reader["seen"].as_u64().is_some_and(|seen| m > seen)
                    && reader["pending"].is_null()
                    && !channel_has_unread(s, p)
                {
                    s["read"][p]["seen"] = m.into();
                }
                if m > s["consumed"].as_u64().unwrap_or_default() {
                    s["consumed"] = m.into();
                    s["consumed_provider"] = p.into();
                }
            }
            if m > s["last"].as_u64().unwrap_or_default() {
                s["last"] = m.into();
                s["last_provider"] = p.into();
            }
            if let Some(readers) = s["read"].as_object_mut() {
                for (name, r) in readers {
                    if name != p {
                        let pending = &r["pending"];
                        if let Some(high) = pending["high"].as_u64()
                            && (pending["revision"] == r["revision"] || pending["from"].is_u64())
                        {
                            let start = pending["from"].as_u64().unwrap_or(high);
                            r["pending"]["from"] = start.min(m - 1).into();
                        }
                        r["revision"] = (r["revision"].as_u64().unwrap_or_default() + 1).into();
                        let start = r["from"]
                            .as_u64()
                            .or_else(|| r["seen"].as_u64())
                            .unwrap_or_default();
                        r["from"] = start.min(m - 1).into();
                    }
                }
            }
        }
    })
    .await
}

pub async fn channel_selection(
    pool: &PgPool,
    channel: u64,
) -> Result<Option<(ProviderKind, Option<ProviderKind>)>> {
    selection_from(&channel_snapshot(pool, channel).await?)
}

#[derive(Debug, Default)]
pub struct SharedChannelAi {
    pub parent: u64,
    pub chosen: Vec<ProviderKind>,
    pub bound: Option<ProviderKind>,
}

pub async fn shared_channel_providers(
    pool: Option<&PgPool>,
    channel: u64,
    known_parent: u64,
) -> Result<SharedChannelAi> {
    let Some(pool) = pool else {
        return Ok(SharedChannelAi {
            parent: known_parent,
            ..Default::default()
        });
    };
    let state = channel_snapshot(pool, channel).await?;
    let parent = state["parent"]
        .as_u64()
        .filter(|id| *id != 0)
        .unwrap_or(known_parent);
    let owners = channel_owners_on(pool, parent).await?;
    let mut selection = selection_from(&state)?;
    if selection.is_none() && parent != channel && channel_switchable(&owners, None) != Some(false)
    {
        let inherited = channel_selection(pool, parent).await?;
        selection = inherited.map(|(current, _)| (current, None));
    }
    Ok(SharedChannelAi {
        parent,
        chosen: selection
            .into_iter()
            .flat_map(|(current, previous)| std::iter::once(current).chain(previous))
            .collect(),
        bound: bound_provider(&owners, parent),
    })
}

pub fn allows_channel_input(state: &Value, provider: &str) -> bool {
    state.is_object()
        && state["previous"].is_null()
        && (state["provider"].is_null() || state["provider"] == provider)
}

pub async fn can_join_turn(pool: &PgPool, channel: u64, provider: &str) -> bool {
    channel_snapshot(pool, channel).await.is_ok_and(|state| {
        let read = &state["read"][provider];
        let taken = &read["pending"];
        allows_channel_input(&state, provider)
            && state["reset"][provider] != true
            && (!channel_has_unread(&state, provider)
                || taken.is_object()
                    && taken["from"].is_null()
                    && taken.get("revision") == Some(&read["revision"]))
    })
}

pub fn selection_from(state: &Value) -> Result<Option<(ProviderKind, Option<ProviderKind>)>> {
    if state["provider"].is_null() {
        return Ok(None);
    }
    Ok(Some((
        channel_provider(state, "provider").ok_or_else(|| anyhow::anyhow!("invalid channel AI"))?,
        channel_provider(state, "previous"),
    )))
}

pub async fn retire_transferred(
    pool: &PgPool,
    id: u64,
    old: &str,
    message: u64,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE intake_outbox d SET status='unknown',routing_state='superseded'
        FROM intake_outbox r WHERE r.id=d.routing_receipt_id AND r.provider=$1 AND r.channel_id=$2
        AND $3=ANY(r.replay_source_message_ids) AND r.replay_disposition='registered_not_started'
        AND d.routing_state IN ('held','admitted')",
    )
    .bind(old)
    .bind(id.to_string())
    .bind(message.to_string())
    .execute(pool)
    .await
    .map(drop)
}

#[cfg(any(test, feature = "test-support"))]
pub async fn insert_agent_channels_for_tests(
    pool: &PgPool,
    agent_id: &str,
    cc: Option<&str>,
    cdx: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_cc, discord_channel_cdx)
         VALUES ($1, $1, 'claude', $2, $3)",
    )
    .bind(agent_id)
    .bind(cc)
    .bind(cdx)
    .execute(pool)
    .await
    .expect("seed agent channels"); // agentdesk-audit: allow-unwrap — #[cfg(test)] seed helper; a failed insert must abort the test
}

pub async fn resolve_existing_agent_id_with_pg(pool: &PgPool, agent_id: &str) -> Option<String> {
    try_resolve_existing_agent_id_with_pg(pool, agent_id)
        .await
        .ok()
        .flatten()
}

pub(super) async fn try_resolve_existing_agent_id_with_pg(
    pool: &PgPool,
    agent_id: &str,
) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar("SELECT id FROM agents WHERE id = $1 LIMIT 1")
        .bind(agent_id)
        .fetch_optional(pool)
        .await
}
