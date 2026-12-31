use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::dashboard_users::{OWNER, seat_owner};

pub struct Secret {
    pub token: String,
    pub hash: String,
}

impl Secret {
    pub fn generate() -> Self {
        let token = hex::encode(rand::random::<[u8; 32]>());
        let hash = hash(&token);
        Self { token, hash }
    }
}

pub fn hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
pub enum PairingState {
    Pending,
    Approved,
    Rejected,
    Expired,
    Consumed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
pub enum DmState {
    Pending,
    Sent,
    Failed,
}

#[derive(Clone, Debug, serde::Serialize, sqlx::FromRow)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
pub struct Pairing {
    pub pairing_id: Uuid,
    pub display_code: String,
    pub state: PairingState,
    pub dm_state: DmState,
    pub expires_at: DateTime<Utc>,
}

macro_rules! pairing_columns {
    () => {
        "pairing_id, display_code::TEXT AS display_code,
         CASE WHEN state IN ('pending', 'approved') AND expires_at <= NOW() THEN 'expired'
              ELSE state END AS state,
         CASE WHEN dm_state = 'pending' AND dm_claimed_at <= NOW() - INTERVAL '30 seconds'
              THEN 'failed' ELSE dm_state END AS dm_state,
         expires_at"
    };
}
pub(super) use pairing_columns;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairingFor {
    Browser,
    Mobile,
}

macro_rules! for_pairing {
    ($kind:expr, $sql:ident $(, $part:literal)* $(,)?) => {
        match $kind {
            PairingFor::Browser => $sql!("user_session_pairings", "browser" $(, $part)*),
            PairingFor::Mobile => $sql!("mobile_pairings", "device_name" $(, $part)*),
        }
    };
}

const PAIRING_LIMIT: i64 = 3;

macro_rules! table_sql {
    ($table:literal, $device:literal, $before:literal, $after:literal) => {
        concat!($before, $table, $after)
    };
}

macro_rules! new_pairing {
    ($table:literal, $columns:literal, $values:literal) => {
        concat!(
            "INSERT INTO ",
            $table,
            " (pairing_id, display_code, user_id, discord_user_id, expires_at, ",
            $columns,
            ")
             SELECT $1, code, $2, $3, NOW() + INTERVAL '5 minutes', ",
            $values,
            "
             FROM generate_series(10, 99) code WHERE NOT EXISTS (SELECT 1 FROM ",
            $table,
            " other
                 WHERE other.state = 'pending' AND other.display_code = code)
             ORDER BY RANDOM() LIMIT 1 RETURNING ",
            pairing_columns!()
        )
    };
}

pub(super) enum PairingBinding<'a> {
    Browser {
        held: Option<&'a str>,
        binding_hash: &'a str,
    },
    Mobile {
        key: &'a str,
        linked: Option<&'a str>,
    },
}

#[derive(sqlx::FromRow)]
pub(super) struct HeldPairing {
    #[sqlx(flatten)]
    pub(super) pairing: Pairing,
    pub(super) same: bool,
}

pub(super) enum OpenResult {
    Created(Pairing),
    Waiting(HeldPairing),
    Limited(i64),
}

impl PairingBinding<'_> {
    fn kind(&self) -> PairingFor {
        match self {
            Self::Browser { .. } => PairingFor::Browser,
            Self::Mobile { .. } => PairingFor::Mobile,
        }
    }

    pub(super) async fn begin(
        &self,
        pool: &PgPool,
        owner: &str,
    ) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
        let mut tx = pool.begin().await?;
        seat_owner(&mut tx, owner).await?;
        let kind = self.kind();
        sqlx::query(for_pairing!(
            kind,
            table_sql,
            "DELETE FROM ",
            " WHERE expires_at <= NOW() AND created_at <= NOW() - INTERVAL '10 minutes'"
        ))
        .execute(&mut *tx)
        .await?;
        sqlx::query(for_pairing!(
            kind,
            table_sql,
            "UPDATE ",
            " SET state = 'expired' WHERE state IN ('pending', 'approved')
             AND (expires_at <= NOW() OR discord_user_id <> $1)"
        ))
        .bind(matches!(self, Self::Mobile { .. }).then_some(owner))
        .execute(&mut *tx)
        .await?;
        Ok(tx)
    }

    pub(super) async fn open(
        &self,
        conn: &mut PgConnection,
        user_id: &str,
        approver: &str,
        name: &str,
    ) -> Result<OpenResult, sqlx::Error> {
        let kind = self.kind();
        let held: Option<HeldPairing> = match self {
            Self::Browser { held, .. } => sqlx::query_as(concat!(
                "SELECT TRUE AS same, ", pairing_columns!(), " FROM user_session_pairings
                 WHERE binding_hash = $1 AND discord_user_id = $2 AND state IN ('pending', 'approved') FOR UPDATE"
            )).bind(*held).bind(approver),
            Self::Mobile { key, linked } => sqlx::query_as(concat!(
                "SELECT device_name = $2 AND linked_thumbprint IS NOT DISTINCT FROM $3 AS same, ", pairing_columns!(),
                " FROM mobile_pairings WHERE key_thumbprint = $1 AND state IN ('pending', 'approved') FOR UPDATE"
            )).bind(*key).bind(name).bind(*linked),
        }.fetch_optional(&mut *conn).await?;
        if let Some(held) = held {
            if held.pairing.state == PairingState::Approved
                || held.pairing.dm_state != DmState::Failed
            {
                return Ok(OpenResult::Waiting(held));
            }
            sqlx::query(for_pairing!(
                kind,
                table_sql,
                "UPDATE ",
                " SET state = 'expired' WHERE pairing_id = $1"
            ))
            .bind(held.pairing.pairing_id)
            .execute(&mut *conn)
            .await?;
        }
        let retry: Option<i64> = sqlx::query_scalar(for_pairing!(kind, table_sql,
            "SELECT CEIL(EXTRACT(EPOCH FROM MIN(created_at) + INTERVAL '10 minutes' - NOW()))::BIGINT
             FROM (SELECT created_at FROM ", " WHERE created_at > NOW() - INTERVAL '10 minutes'
                   AND ($1::TEXT IS NULL OR discord_user_id = $1)
                   ORDER BY created_at DESC LIMIT $2) recent HAVING COUNT(*) >= $2"
        ))
        .bind(matches!(self, Self::Browser { .. }).then_some(approver))
        .bind(PAIRING_LIMIT)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(seconds) = retry {
            return Ok(OpenResult::Limited(seconds.max(1)));
        }

        let (sql, key) = match self {
            Self::Browser { binding_hash, .. } => (
                new_pairing!("user_session_pairings", "binding_hash, browser", "$4, $5"),
                *binding_hash,
            ),
            Self::Mobile { key, .. } => (
                new_pairing!(
                    "mobile_pairings",
                    "key_thumbprint, device_name, linked_thumbprint",
                    "$4, $5, $6"
                ),
                *key,
            ),
        };
        let mut insert = sqlx::query_as(sql)
            .bind(Uuid::new_v4())
            .bind(user_id)
            .bind(approver)
            .bind(key)
            .bind(name);
        if let Self::Mobile { linked, .. } = self {
            insert = insert.bind(*linked);
        }
        let pairing = insert.fetch_one(&mut *conn).await?;
        sqlx::query("SELECT pg_notify('adk_user_pairing', '')")
            .execute(conn)
            .await?;
        Ok(OpenResult::Created(pairing))
    }
}

pub enum Opened {
    Created(Pairing),
    Waiting(Pairing),
    Limited { retry_after: i64 },
    UnknownUser,
}

pub async fn open_pairing(
    pool: &PgPool,
    owner: u64,
    user_id: Option<&str>,
    held: Option<&str>,
    binding_hash: &str,
    browser: &str,
) -> Result<Opened, sqlx::Error> {
    let user_id = user_id.unwrap_or(OWNER);
    let binding = PairingBinding::Browser { held, binding_hash };
    let mut tx = binding.begin(pool, &owner.to_string()).await?;
    let approver: Option<String> =
        sqlx::query_scalar("SELECT discord_user_id FROM dashboard_users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(approver) = approver else {
        return Ok(Opened::UnknownUser);
    };
    sqlx::query("DELETE FROM user_sessions WHERE expires_at <= NOW()")
        .execute(&mut *tx)
        .await?;
    let opened = match binding.open(&mut tx, user_id, &approver, browser).await? {
        OpenResult::Created(pairing) => Opened::Created(pairing),
        OpenResult::Waiting(held) => Opened::Waiting(held.pairing),
        OpenResult::Limited(retry_after) => return Ok(Opened::Limited { retry_after }),
    };
    tx.commit().await?;
    Ok(opened)
}

pub async fn pairing(
    pool: &PgPool,
    pairing_id: Uuid,
    binding_hash: &str,
) -> Result<Option<Pairing>, sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT ",
        pairing_columns!(),
        " FROM user_session_pairings WHERE pairing_id = $1 AND binding_hash = $2"
    ))
    .bind(pairing_id)
    .bind(binding_hash)
    .fetch_optional(pool)
    .await
}

#[derive(sqlx::FromRow)]
pub struct ClaimedPairing {
    pub pairing_id: Uuid,
    pub display_code: String,
    pub device: String,
    pub created_at: DateTime<Utc>,
    pub discord_user_id: String,
}

pub async fn claim_dm(
    pool: &PgPool,
    kind: PairingFor,
    owner: u64,
    button_hash: &str,
) -> Result<Option<ClaimedPairing>, sqlx::Error> {
    macro_rules! sql {
        ($table:literal, $device:literal) => {
            concat!(
                "UPDATE ",
                $table,
                " SET button_hash = $2, dm_claimed_at = NOW()
                 WHERE pairing_id = (
                     SELECT pairing_id FROM ",
                $table,
                "    WHERE (user_id <> $3 OR discord_user_id = $1) AND state = 'pending'
                       AND dm_claimed_at IS NULL AND expires_at > NOW()
                     ORDER BY created_at LIMIT 1 FOR UPDATE SKIP LOCKED)
                 RETURNING pairing_id, display_code::TEXT AS display_code, ",
                $device,
                " AS device, created_at, discord_user_id"
            )
        };
    }
    sqlx::query_as(for_pairing!(kind, sql))
        .bind(owner.to_string())
        .bind(button_hash)
        .bind(OWNER)
        .fetch_optional(pool)
        .await
}

pub async fn settle_dm(
    pool: &PgPool,
    kind: PairingFor,
    pairing_id: Uuid,
    sent: bool,
) -> Result<(), sqlx::Error> {
    macro_rules! sql {
        ($table:literal, $device:literal) => {
            concat!(
                "UPDATE ",
                $table,
                " SET dm_state = $2 WHERE pairing_id = $1"
            )
        };
    }
    sqlx::query(for_pairing!(kind, sql))
        .bind(pairing_id)
        .bind(if sent { DmState::Sent } else { DmState::Failed })
        .execute(pool)
        .await
        .map(drop)
}

pub async fn may_press(
    pool: &PgPool,
    kind: PairingFor,
    button_hash: &str,
    owner: u64,
    presser: u64,
) -> Result<Option<bool>, sqlx::Error> {
    macro_rules! sql {
        ($table:literal, $device:literal) => {
            concat!(
                "SELECT discord_user_id = $2 AND (user_id <> $3 OR discord_user_id = $4) FROM ",
                $table,
                " WHERE button_hash = $1"
            )
        };
    }
    sqlx::query_scalar(for_pairing!(kind, sql))
        .bind(button_hash)
        .bind(presser.to_string())
        .bind(OWNER)
        .bind(owner.to_string())
        .fetch_optional(pool)
        .await
}

pub enum Press {
    Decided,
    Late(PairingState),
    Unknown,
}

pub async fn press(
    pool: &PgPool,
    kind: PairingFor,
    button_hash: &str,
    presser: u64,
    approve: bool,
) -> Result<Press, sqlx::Error> {
    macro_rules! decide {
        ($table:literal, $device:literal) => {
            concat!(
                "UPDATE ",
                $table,
                " SET state = CASE WHEN $3 THEN 'approved' ELSE 'rejected' END, decided_at = NOW(),
                     expires_at = CASE WHEN $3 THEN NOW() + INTERVAL '5 minutes' ELSE expires_at END
                 WHERE button_hash = $1 AND discord_user_id = $2 AND state = 'pending'
                   AND expires_at > NOW()"
            )
        };
    }
    macro_rules! read {
        ($table:literal, $device:literal) => {
            concat!(
                "SELECT ",
                pairing_columns!(),
                " FROM ",
                $table,
                " WHERE button_hash = $1 AND discord_user_id = $2"
            )
        };
    }
    let presser = presser.to_string();
    let decided = sqlx::query(for_pairing!(kind, decide))
        .bind(button_hash)
        .bind(&presser)
        .bind(approve)
        .execute(pool)
        .await?;
    if decided.rows_affected() == 1 {
        return Ok(Press::Decided);
    }
    let late: Option<Pairing> = sqlx::query_as(for_pairing!(kind, read))
        .bind(button_hash)
        .bind(&presser)
        .fetch_optional(pool)
        .await?;
    Ok(late.map_or(Press::Unknown, |pairing| Press::Late(pairing.state)))
}

pub enum Redemption {
    Issued(UserSession),
    BrowserMismatch,
    OwnerChanged,
    Unfinished(PairingState),
}

pub async fn redeem(
    pool: &PgPool,
    (pairing_id, binding_hash): (Uuid, &str),
    owner: u64,
    (token_hash, secure): (&str, bool),
) -> Result<Redemption, sqlx::Error> {
    let owner = owner.to_string();
    let mut tx = pool.begin().await?;
    let issued = sqlx::query_as(
        "WITH consumed AS (
             UPDATE user_session_pairings p SET state = 'consumed'
             FROM dashboard_users u
             WHERE p.pairing_id = $1 AND p.binding_hash = $2 AND u.id = p.user_id
               AND p.discord_user_id = CASE u.role WHEN 'owner' THEN $3 ELSE u.discord_user_id END
               AND p.state = 'approved' AND p.expires_at > NOW()
             RETURNING p.user_id, p.discord_user_id
         ), issued AS (
             INSERT INTO user_sessions (token_hash, user_id, discord_user_id, secure, expires_at)
             SELECT $4, user_id, discord_user_id, $5, NOW() + INTERVAL '90 days' FROM consumed
             RETURNING user_id, discord_user_id, secure, expires_at
         )
         SELECT s.*, u.name, u.role, u.color, FALSE AS renewal_due
         FROM issued s JOIN dashboard_users u ON u.id = s.user_id",
    )
    .bind(pairing_id)
    .bind(binding_hash)
    .bind(&owner)
    .bind(token_hash)
    .bind(secure)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    if let Some(user) = issued {
        if let Err(error) = sqlx::query("SELECT pg_notify('adk_project_engine', '')")
            .execute(pool)
            .await
        {
            tracing::warn!(%error, "paired session saved; project engine wakeup failed");
        }
        return Ok(Redemption::Issued(user));
    }
    let Some(held) = pairing(pool, pairing_id, binding_hash).await? else {
        return Ok(Redemption::BrowserMismatch);
    };
    let same_person: Option<bool> = sqlx::query_scalar(
        "SELECT p.discord_user_id = CASE u.role WHEN 'owner' THEN $2 ELSE u.discord_user_id END
         FROM user_session_pairings p JOIN dashboard_users u ON u.id = p.user_id
         WHERE p.pairing_id = $1",
    )
    .bind(pairing_id)
    .bind(&owner)
    .fetch_optional(pool)
    .await?;
    let live = matches!(held.state, PairingState::Pending | PairingState::Approved);
    Ok(if live && same_person != Some(true) {
        Redemption::OwnerChanged
    } else {
        Redemption::Unfinished(held.state)
    })
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct UserSession {
    pub user_id: String,
    pub name: String,
    pub role: String,
    pub color: String,
    pub discord_user_id: String,
    pub secure: bool,
    pub expires_at: DateTime<Utc>,
    pub renewal_due: bool,
}

macro_rules! live_session {
    () => {
        "s.revoked_at IS NULL AND s.expires_at > NOW()"
    };
}

pub(crate) async fn owner_device_connected(conn: &mut PgConnection) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM user_sessions s JOIN dashboard_users u ON u.id = s.user_id
         WHERE u.role = 'owner' AND ",
        live_session!(),
        ")"
    ))
    .fetch_one(conn)
    .await
}

pub async fn session(pool: &PgPool, token_hash: &str) -> Result<Option<UserSession>, sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT s.user_id, u.name, u.role, u.color, s.discord_user_id, s.secure, s.expires_at,
                s.renewed_at <= NOW() - INTERVAL '24 hours' AS renewal_due
         FROM user_sessions s JOIN dashboard_users u ON u.id = s.user_id
         WHERE s.token_hash = $1 AND ",
        live_session!()
    ))
    .bind(token_hash)
    .fetch_optional(pool)
    .await
}

pub async fn renew(pool: &PgPool, token_hash: &str) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE user_sessions SET renewed_at = NOW(), expires_at = NOW() + INTERVAL '90 days'
         WHERE token_hash = $1 AND revoked_at IS NULL AND expires_at > NOW()
           AND renewed_at <= NOW() - INTERVAL '24 hours'
         RETURNING expires_at",
    )
    .bind(token_hash)
    .fetch_optional(pool)
    .await
}

pub async fn revoke(pool: &PgPool, token_hash: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE user_sessions SET revoked_at = NOW() WHERE token_hash = $1 AND revoked_at IS NULL",
    )
    .bind(token_hash)
    .execute(pool)
    .await
    .map(drop)
}
