//! Observation-only session binding: one SELECT snapshot, with ambiguous owners refused.

use super::agents::AgentChannelBindings;
use serde::Serialize;
use sqlx::{PgPool, Row, postgres::PgRow};

#[derive(Debug, Serialize)]
pub struct SessionEvidence {
    pub agent_id: String,
    pub channel_id: Option<String>,
    pub provider: Option<String>,
    pub session_key: Option<String>,
    pub raw_provider_session_id: Option<String>,
}

pub struct SessionEvidenceRow(PgRow);

impl SessionEvidenceRow {
    pub fn decode_binding(&self) -> Result<(String, AgentChannelBindings), sqlx::Error> {
        let agent_id = self.0.try_get("agent_id")?;
        let bindings = AgentChannelBindings::from_row(&self.0)?;
        Ok((agent_id, bindings))
    }

    pub fn matches_session(
        &self,
        channel_id: &Option<String>,
        provider: &Option<String>,
    ) -> Result<bool, sqlx::Error> {
        Ok(
            self.0.try_get::<Option<String>, _>("channel_id")? == *channel_id
                && self.0.try_get::<Option<String>, _>("session_provider")? == *provider
                && provider.is_some(),
        )
    }

    pub fn decode_session_key(&self) -> Result<Option<String>, sqlx::Error> {
        self.0.try_get("session_key")
    }

    /// Ended rows (`disconnected`/`aborted`) are history, never a concurrent run.
    pub fn decode_is_terminal(&self) -> Result<bool, sqlx::Error> {
        let status: Option<String> = self.0.try_get("status")?;
        Ok(status.is_some_and(|status| {
            matches!(
                status.trim().to_ascii_lowercase().as_str(),
                "disconnected" | "aborted"
            )
        }))
    }

    pub fn decode_raw_provider_session_id(&self) -> Result<Option<String>, sqlx::Error> {
        self.0.try_get("raw_provider_session_id")
    }
}

pub async fn load_session_evidence_rows_pg(
    pool: &PgPool,
    identifier: &str,
) -> Result<Vec<SessionEvidenceRow>, sqlx::Error> {
    // Only stored fixed-channel identities count; channel-less free slots are not evidence.
    let rows = sqlx::query(
        "SELECT a.id AS agent_id, a.provider, a.provider_channels,
                a.discord_channel_id, a.discord_channel_alt,
                a.discord_channel_cc, a.discord_channel_cdx,
                s.provider AS session_provider, s.channel_id, s.session_key, s.raw_provider_session_id, s.status
         FROM agents a
         LEFT JOIN sessions s ON (s.agent_id = a.id OR s.agent_id IS NULL)
             AND s.thread_channel_id IS NULL
             AND s.identity_kind IS DISTINCT FROM 'scheduled_snapshot'
             AND s.session_key NOT LIKE '%:AgentDesk-' || s.provider || '-scheduled-%'
             AND s.channel_id IN (BTRIM(a.discord_channel_id), BTRIM(a.discord_channel_alt),
                                  BTRIM(a.discord_channel_cc), BTRIM(a.discord_channel_cdx))
         WHERE a.id = $1 OR $1 IN (BTRIM(a.discord_channel_id), BTRIM(a.discord_channel_alt),
                                  BTRIM(a.discord_channel_cc), BTRIM(a.discord_channel_cdx))
         ORDER BY a.id, s.id",
    )
    .bind(identifier)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(SessionEvidenceRow).collect())
}
