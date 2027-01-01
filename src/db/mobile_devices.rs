use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::dashboard_users::{OWNER, seat_owner};
use super::user_sessions::{
    Pairing, PairingFor, PairingState, UserSession, announce, expire_pairings, free_code,
    pairing_columns, retry_after, still_usable,
};

const REQUESTS_A_MINUTE: i64 = 240;

#[derive(Clone, Copy, Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum DeviceState {
    Connected,
    Revoked,
    Expired,
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct MobileDevice {
    pub device_id: Uuid,
    pub key_thumbprint: String,
    pub linked_thumbprint: Option<String>,
    pub name: String,
    pub state: DeviceState,
    pub connected_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub renewal_due: bool,
}

macro_rules! device_columns {
    ($owner:literal) => {
        concat!(
            "device_id, key_thumbprint, linked_thumbprint, name, connected_at, expires_at,
             CASE WHEN revoked_at IS NOT NULL OR discord_user_id <> ",
            $owner,
            " THEN 'revoked'
              WHEN expires_at <= NOW() THEN 'expired'
              ELSE 'connected' END AS state,
             renewed_at <= NOW() - INTERVAL '24 hours' AS renewal_due"
        )
    };
}

#[derive(Clone, Copy)]
pub enum DeviceKey<'a> {
    Own(&'a str),
    Linked(&'a str),
}

pub struct PairingRequest<'a> {
    pub key_thumbprint: &'a str,
    pub linked_thumbprint: Option<&'a str>,
    pub device_name: &'a str,
}

pub enum Opened {
    Created(Pairing),
    Waiting(Pairing),
    Conflict,
    Connected,
    KeyEnded,
    LinkInUse,
    Limited { retry_after: i64 },
}

pub enum Claim {
    Device(MobileDevice),
    Unfinished(Pairing),
    LinkInUse,
    Unknown,
}

#[derive(sqlx::FromRow)]
struct HeldPairing {
    #[sqlx(flatten)]
    pairing: Pairing,
    same: bool,
}

pub async fn first_use(
    pool: &PgPool,
    key_thumbprint: &str,
    proof_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query("DELETE FROM mobile_request_proofs WHERE seen_at < NOW() - INTERVAL '5 minutes'")
        .execute(pool)
        .await?;
    let seen = sqlx::query(
        "INSERT INTO mobile_request_proofs (key_thumbprint, proof_id) VALUES ($1, $2)
         ON CONFLICT DO NOTHING",
    )
    .bind(key_thumbprint)
    .bind(proof_id)
    .execute(pool)
    .await?;
    Ok(seen.rows_affected() == 1)
}

pub async fn busy_for(pool: &PgPool, key_thumbprint: &str) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT CASE WHEN COUNT(*) >= $2
                THEN GREATEST(1, CEIL(EXTRACT(EPOCH FROM
                     MIN(seen_at) + INTERVAL '1 minute' - NOW())))::BIGINT END
         FROM mobile_request_proofs
         WHERE key_thumbprint = $1 AND seen_at > NOW() - INTERVAL '1 minute'",
    )
    .bind(key_thumbprint)
    .bind(REQUESTS_A_MINUTE)
    .fetch_one(pool)
    .await
}

pub async fn open_pairing(
    pool: &PgPool,
    owner: u64,
    asked: &PairingRequest<'_>,
) -> Result<Opened, sqlx::Error> {
    let owner = owner.to_string();
    let mut tx = pool.begin().await?;
    seat_owner(&mut tx, &owner).await?;
    expire_pairings(&mut tx, PairingFor::Mobile, Some(&owner)).await?;
    let keys: Vec<&str> = [Some(asked.key_thumbprint), asked.linked_thumbprint]
        .into_iter()
        .flatten()
        .collect();
    let known: Vec<MobileDevice> = sqlx::query_as(concat!(
        "SELECT ",
        device_columns!("$2"),
        " FROM mobile_devices WHERE key_thumbprint = ANY($1) OR linked_thumbprint = ANY($1)"
    ))
    .bind(keys)
    .bind(&owner)
    .fetch_all(&mut *tx)
    .await?;
    let refused = if known
        .iter()
        .any(|device| device.state != DeviceState::Connected)
    {
        Some(Opened::KeyEnded)
    } else if known
        .iter()
        .any(|device| device.key_thumbprint == asked.key_thumbprint)
    {
        Some(Opened::Connected)
    } else {
        (!known.is_empty()).then_some(Opened::LinkInUse)
    };
    if let Some(refused) = refused {
        tx.commit().await?;
        return Ok(refused);
    }
    let held: Option<HeldPairing> = sqlx::query_as(concat!(
        "SELECT device_name = $2 AND linked_thumbprint IS NOT DISTINCT FROM $3 AS same, ",
        pairing_columns!(),
        " FROM mobile_pairings
         WHERE key_thumbprint = $1 AND state IN ('pending', 'approved') FOR UPDATE"
    ))
    .bind(asked.key_thumbprint)
    .bind(asked.device_name)
    .bind(asked.linked_thumbprint)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(HeldPairing { pairing, same }) = held
        && still_usable(&mut tx, PairingFor::Mobile, &pairing).await?
    {
        tx.commit().await?;
        return Ok(if same {
            Opened::Waiting(pairing)
        } else {
            Opened::Conflict
        });
    }
    if let Some(retry_after) = retry_after(&mut tx, PairingFor::Mobile, None).await? {
        tx.commit().await?;
        return Ok(Opened::Limited { retry_after });
    }
    let code = free_code(&mut tx, PairingFor::Mobile).await?;
    let created: Pairing = sqlx::query_as(concat!(
        "INSERT INTO mobile_pairings (pairing_id, key_thumbprint, linked_thumbprint, device_name,
                                      display_code, user_id, discord_user_id, expires_at)
         VALUES ($1, $2, $3, $4, $7, $5, $6, NOW() + INTERVAL '5 minutes') RETURNING ",
        pairing_columns!()
    ))
    .bind(Uuid::new_v4())
    .bind(asked.key_thumbprint)
    .bind(asked.linked_thumbprint)
    .bind(asked.device_name)
    .bind(OWNER)
    .bind(&owner)
    .bind(code)
    .fetch_one(&mut *tx)
    .await?;
    announce(tx).await?;
    Ok(Opened::Created(created))
}

pub async fn claim(
    pool: &PgPool,
    owner: u64,
    pairing_id: Uuid,
    key_thumbprint: &str,
) -> Result<Claim, sqlx::Error> {
    let owner_id = owner;
    let owner = owner.to_string();
    let mut tx = pool.begin().await?;
    let held: Option<HeldPairing> = sqlx::query_as(concat!(
        "SELECT discord_user_id = $3 AS same, ",
        pairing_columns!(),
        " FROM mobile_pairings WHERE pairing_id = $1 AND key_thumbprint = $2 FOR UPDATE"
    ))
    .bind(pairing_id)
    .bind(key_thumbprint)
    .bind(&owner)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(HeldPairing { mut pairing, same }) = held else {
        return Ok(Claim::Unknown);
    };
    match pairing.state {
        PairingState::Consumed => {
            tx.commit().await?;
            let connected = device(pool, owner_id, DeviceKey::Own(key_thumbprint)).await?;
            return Ok(connected.map_or(Claim::Unknown, Claim::Device));
        }
        PairingState::Pending | PairingState::Approved if !same => {
            pairing.state = PairingState::Expired;
        }
        _ => {}
    }
    if pairing.state != PairingState::Approved {
        return Ok(Claim::Unfinished(pairing));
    }
    let connected: Option<MobileDevice> = sqlx::query_as(concat!(
        "INSERT INTO mobile_devices (device_id, key_thumbprint, linked_thumbprint, name, user_id,
                                     discord_user_id, expires_at)
         SELECT $2, key_thumbprint, linked_thumbprint, device_name, user_id, discord_user_id,
                NOW() + INTERVAL '90 days'
         FROM mobile_pairings WHERE pairing_id = $1
         ON CONFLICT DO NOTHING RETURNING ",
        device_columns!("$3")
    ))
    .bind(pairing_id)
    .bind(Uuid::new_v4())
    .bind(&owner)
    .fetch_optional(&mut *tx)
    .await?;
    let ended = match connected {
        Some(_) => PairingState::Consumed,
        None => PairingState::Expired,
    };
    sqlx::query("UPDATE mobile_pairings SET state = $2 WHERE pairing_id = $1")
        .bind(pairing_id)
        .bind(ended)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(connected.map_or(Claim::LinkInUse, Claim::Device))
}

pub async fn find(
    pool: &PgPool,
    owner: u64,
    key: DeviceKey<'_>,
) -> Result<Option<MobileDevice>, sqlx::Error> {
    let (sql, thumbprint) = match key {
        DeviceKey::Own(key) => (
            concat!(
                "SELECT ",
                device_columns!("$2"),
                " FROM mobile_devices WHERE key_thumbprint = $1"
            ),
            key,
        ),
        DeviceKey::Linked(key) => (
            concat!(
                "SELECT ",
                device_columns!("$2"),
                " FROM mobile_devices WHERE linked_thumbprint = $1"
            ),
            key,
        ),
    };
    sqlx::query_as(sql)
        .bind(thumbprint)
        .bind(owner.to_string())
        .fetch_optional(pool)
        .await
}

pub async fn renewed(pool: &PgPool, mut device: MobileDevice) -> Result<MobileDevice, sqlx::Error> {
    if device.state == DeviceState::Connected && device.renewal_due {
        let renewed = sqlx::query_scalar(
            "UPDATE mobile_devices SET renewed_at = NOW(), expires_at = NOW() + INTERVAL '90 days'
             WHERE device_id = $1 AND revoked_at IS NULL AND expires_at > NOW()
             RETURNING expires_at",
        )
        .bind(device.device_id)
        .fetch_optional(pool)
        .await?;
        device.expires_at = renewed.unwrap_or(device.expires_at);
    }
    Ok(device)
}

pub async fn device(
    pool: &PgPool,
    owner: u64,
    key: DeviceKey<'_>,
) -> Result<Option<MobileDevice>, sqlx::Error> {
    match find(pool, owner, key).await? {
        Some(device) => renewed(pool, device).await.map(Some),
        None => Ok(None),
    }
}

pub async fn user(pool: &PgPool, device_id: Uuid) -> Result<Option<UserSession>, sqlx::Error> {
    sqlx::query_as(
        "SELECT d.user_id, u.name, u.role, u.color, u.home_start_views, d.discord_user_id, TRUE AS secure,
                d.expires_at, FALSE AS renewal_due
         FROM mobile_devices d JOIN dashboard_users u ON u.id = d.user_id
         WHERE d.device_id = $1 AND d.revoked_at IS NULL AND d.expires_at > NOW()",
    )
    .bind(device_id)
    .fetch_optional(pool)
    .await
}

pub async fn devices(pool: &PgPool, owner: u64) -> Result<Vec<MobileDevice>, sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT ",
        device_columns!("$1"),
        " FROM mobile_devices ORDER BY connected_at DESC, device_id"
    ))
    .bind(owner.to_string())
    .fetch_all(pool)
    .await
}

pub async fn revoke(pool: &PgPool, device_id: Uuid) -> Result<bool, sqlx::Error> {
    let known = sqlx::query(
        "UPDATE mobile_devices SET revoked_at = COALESCE(revoked_at, NOW()) WHERE device_id = $1",
    )
    .bind(device_id)
    .execute(pool)
    .await?;
    Ok(known.rows_affected() == 1)
}

pub async fn revoke_linked(
    pool: &PgPool,
    linked_thumbprint: &str,
) -> Result<Option<Uuid>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "UPDATE mobile_pairings SET state = 'expired'
         WHERE linked_thumbprint = $1 AND state IN ('pending', 'approved')",
    )
    .bind(linked_thumbprint)
    .execute(&mut *tx)
    .await?;
    let revoked = sqlx::query_scalar(
        "UPDATE mobile_devices SET revoked_at = COALESCE(revoked_at, NOW())
         WHERE linked_thumbprint = $1 RETURNING device_id",
    )
    .bind(linked_thumbprint)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(revoked)
}
