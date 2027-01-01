use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::dashboard_users::{OWNER, seat_owner};

const PAIRING_LIMIT: i64 = 3;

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

macro_rules! in_pairings {
    ($kind:expr, $before:expr, $after:literal) => {
        match $kind {
            PairingFor::Browser => concat!($before, "user_session_pairings", $after),
            PairingFor::Mobile => concat!($before, "mobile_pairings", $after),
        }
    };
}

pub(super) async fn expire_pairings(
    conn: &mut PgConnection,
    kind: PairingFor,
    only_for: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(in_pairings!(
        kind,
        "DELETE FROM ",
        " WHERE expires_at <= NOW() AND created_at <= NOW() - INTERVAL '10 minutes'
           AND (dm_message_id IS NULL OR decided_at IS NOT NULL)"
    ))
    .execute(&mut *conn)
    .await?;
    sqlx::query(in_pairings!(
        kind,
        "UPDATE ",
        " SET state = 'expired' WHERE state IN ('pending', 'approved')
           AND (expires_at <= NOW() OR discord_user_id <> $1)"
    ))
    .bind(only_for)
    .execute(conn)
    .await
    .map(drop)
}

pub(super) async fn still_usable(
    conn: &mut PgConnection,
    kind: PairingFor,
    held: &Pairing,
) -> Result<bool, sqlx::Error> {
    if held.state == PairingState::Approved || held.dm_state != DmState::Failed {
        return Ok(true);
    }
    sqlx::query(in_pairings!(
        kind,
        "UPDATE ",
        " SET state = 'expired' WHERE pairing_id = $1"
    ))
    .bind(held.pairing_id)
    .execute(conn)
    .await?;
    Ok(false)
}

pub(super) async fn retry_after(
    conn: &mut PgConnection,
    kind: PairingFor,
    person: Option<&str>,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(in_pairings!(
        kind,
        "SELECT GREATEST(1, CEIL(EXTRACT(EPOCH FROM
                    MIN(created_at) + INTERVAL '10 minutes' - NOW()))::BIGINT)
         FROM (SELECT created_at FROM ",
        " WHERE ($1::TEXT IS NULL OR discord_user_id = $1)
                 AND created_at > NOW() - INTERVAL '10 minutes'
               ORDER BY created_at DESC LIMIT $2) recent
         HAVING COUNT(*) >= $2"
    ))
    .bind(person)
    .bind(PAIRING_LIMIT)
    .fetch_optional(conn)
    .await
}

pub(super) async fn free_code(
    conn: &mut PgConnection,
    kind: PairingFor,
) -> Result<i16, sqlx::Error> {
    sqlx::query_scalar(in_pairings!(
        kind,
        "SELECT code::SMALLINT FROM generate_series(10, 99) code
         WHERE NOT EXISTS (SELECT 1 FROM ",
        " other WHERE other.state = 'pending' AND other.display_code = code)
         ORDER BY RANDOM() LIMIT 1"
    ))
    .fetch_one(conn)
    .await
}

pub(super) async fn announce(mut tx: Transaction<'_, Postgres>) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_notify('adk_user_pairing', '')")
        .execute(&mut *tx)
        .await?;
    tx.commit().await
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
    let mut tx = pool.begin().await?;
    seat_owner(&mut tx, &owner.to_string()).await?;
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
    expire_pairings(&mut tx, PairingFor::Browser, None).await?;
    let waiting: Option<Pairing> = sqlx::query_as(concat!(
        "SELECT ",
        pairing_columns!(),
        " FROM user_session_pairings
         WHERE binding_hash = $1 AND discord_user_id = $2 AND state IN ('pending', 'approved') FOR UPDATE"
    ))
    .bind(held)
    .bind(&approver)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(waiting) = waiting
        && still_usable(&mut tx, PairingFor::Browser, &waiting).await?
    {
        tx.commit().await?;
        return Ok(Opened::Waiting(waiting));
    }
    if let Some(retry_after) = retry_after(&mut tx, PairingFor::Browser, Some(&approver)).await? {
        return Ok(Opened::Limited { retry_after });
    }
    let code = free_code(&mut tx, PairingFor::Browser).await?;
    let created: Pairing = sqlx::query_as(concat!(
        "INSERT INTO user_session_pairings
             (pairing_id, binding_hash, display_code, browser, user_id, discord_user_id, expires_at)
         VALUES ($1, $2, $6, $3, $4, $5, NOW() + INTERVAL '5 minutes') RETURNING ",
        pairing_columns!()
    ))
    .bind(Uuid::new_v4())
    .bind(binding_hash)
    .bind(browser)
    .bind(user_id)
    .bind(&approver)
    .bind(code)
    .fetch_one(&mut *tx)
    .await?;
    announce(tx).await?;
    Ok(Opened::Created(created))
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

pub async fn waiting_dms(
    pool: &PgPool,
    kind: PairingFor,
    owner: u64,
) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(in_pairings!(
        kind,
        "SELECT pairing_id FROM ",
        " WHERE (user_id <> $2 OR discord_user_id = $1) AND state = 'pending'
           AND dm_claimed_at IS NULL AND expires_at > NOW() ORDER BY created_at"
    ))
    .bind(owner.to_string())
    .bind(OWNER)
    .fetch_all(pool)
    .await
}

pub async fn claim_dm(
    pool: &PgPool,
    kind: PairingFor,
    pairing_id: Uuid,
    bot: u64,
    button_hash: &str,
) -> Result<Option<ClaimedPairing>, sqlx::Error> {
    macro_rules! sql {
        ($table:literal, $device:literal) => {
            concat!(
                "UPDATE ",
                $table,
                " SET button_hash = $2, dm_claimed_at = NOW(), dm_bot_id = $3
                 WHERE pairing_id = $1 AND state = 'pending'
                   AND dm_claimed_at IS NULL AND expires_at > NOW()
                 RETURNING pairing_id, display_code::TEXT AS display_code, ",
                $device,
                " AS device, created_at, discord_user_id"
            )
        };
    }
    let claim = match kind {
        PairingFor::Browser => sql!("user_session_pairings", "browser"),
        PairingFor::Mobile => sql!("mobile_pairings", "device_name"),
    };
    sqlx::query_as(claim)
        .bind(pairing_id)
        .bind(button_hash)
        .bind(bot.to_string())
        .fetch_optional(pool)
        .await
}

pub async fn settle_dm(
    pool: &PgPool,
    kind: PairingFor,
    pairing_id: Uuid,
    sent: Option<(u64, u64)>,
) -> Result<(), sqlx::Error> {
    sqlx::query(in_pairings!(
        kind,
        "UPDATE ",
        " SET dm_state = $2, dm_channel_id = $3, dm_message_id = $4 WHERE pairing_id = $1"
    ))
    .bind(pairing_id)
    .bind(sent.map_or(DmState::Failed, |_| DmState::Sent))
    .bind(sent.map(|(channel, _)| channel.to_string()))
    .bind(sent.map(|(_, message)| message.to_string()))
    .execute(pool)
    .await
    .map(drop)
}

pub async fn lock_lapsed_dm(
    conn: &mut PgConnection,
    kind: PairingFor,
    bot: u64,
    after: Uuid,
) -> Result<Option<(Uuid, String, String)>, sqlx::Error> {
    sqlx::query_as(in_pairings!(
        kind,
        "SELECT pairing_id, dm_channel_id, dm_message_id FROM ",
        " WHERE dm_bot_id = $1 AND pairing_id > $2
           AND dm_message_id IS NOT NULL AND decided_at IS NULL
           AND (state = 'expired' OR expires_at <= NOW())
         ORDER BY pairing_id LIMIT 1 FOR UPDATE SKIP LOCKED"
    ))
    .bind(bot.to_string())
    .bind(after)
    .fetch_optional(conn)
    .await
}

pub async fn forget_dm(
    conn: &mut PgConnection,
    kind: PairingFor,
    pairing_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(in_pairings!(
        kind,
        "UPDATE ",
        " SET dm_message_id = NULL WHERE pairing_id = $1"
    ))
    .bind(pairing_id)
    .execute(conn)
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
    sqlx::query_scalar(in_pairings!(
        kind,
        "SELECT discord_user_id = $2 AND (user_id <> $3 OR discord_user_id = $4) FROM ",
        " WHERE button_hash = $1"
    ))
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
    let presser = presser.to_string();
    let decided = sqlx::query(in_pairings!(
        kind,
        "UPDATE ",
        " SET state = CASE WHEN $3 THEN 'approved' ELSE 'rejected' END, decided_at = NOW(),
                     expires_at = CASE WHEN $3 THEN NOW() + INTERVAL '5 minutes' ELSE expires_at END
                 WHERE button_hash = $1 AND discord_user_id = $2 AND state = 'pending'
                   AND expires_at > NOW()"
    ))
    .bind(button_hash)
    .bind(&presser)
    .bind(approve)
    .execute(pool)
    .await?;
    if decided.rows_affected() == 1 {
        return Ok(Press::Decided);
    }
    let late: Option<Pairing> = sqlx::query_as(in_pairings!(
        kind,
        concat!("SELECT ", pairing_columns!(), " FROM "),
        " WHERE button_hash = $1 AND discord_user_id = $2"
    ))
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
         SELECT s.*, u.name, u.role, u.color, u.home_start_views, FALSE AS renewal_due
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
    pub home_start_views: i16,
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
        "SELECT s.user_id, u.name, u.role, u.color, u.home_start_views, s.discord_user_id, s.secure, s.expires_at,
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
