use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

pub const OWNER: &str = "u_owner";

type Stored<T> = Result<T, sqlx::Error>;

#[derive(Clone, Debug, serde::Serialize, sqlx::FromRow)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
pub struct DashboardUser {
    pub id: String,
    pub name: String,
    #[cfg_attr(feature = "dashboard-ts", ts(type = "\"owner\" | \"member\""))]
    pub role: String,
    pub color: String,
    pub discord_user_id: Option<String>,
    pub revision: i64,
}

pub async fn list(pool: &PgPool) -> Stored<Vec<DashboardUser>> {
    sqlx::query_as(
        "SELECT id, name, role, color, discord_user_id, revision FROM dashboard_users
         ORDER BY role <> 'owner', name, id",
    )
    .fetch_all(pool)
    .await
}

pub async fn add_member(
    pool: &PgPool,
    name: &str,
    color: &str,
    discord_user_id: u64,
) -> Stored<Option<DashboardUser>> {
    sqlx::query_as(
        "INSERT INTO dashboard_users (id, name, color, role, discord_user_id)
         VALUES ($1, $2, $3, 'member', $4) ON CONFLICT (discord_user_id) DO NOTHING
         RETURNING id, name, role, color, discord_user_id, revision",
    )
    .bind(format!("u_{}", Uuid::new_v4().simple()))
    .bind(name)
    .bind(color)
    .bind(discord_user_id.to_string())
    .fetch_optional(pool)
    .await
}

pub enum Edit {
    Saved(DashboardUser),
    Conflict { current: i64 },
    Missing,
}

pub async fn edit(
    pool: &PgPool,
    id: &str,
    expected_revision: i64,
    name: Option<&str>,
    color: Option<&str>,
) -> Stored<Edit> {
    let saved = sqlx::query_as(
        "UPDATE dashboard_users
         SET name = COALESCE($3, name), color = COALESCE($4, color), revision = revision + 1
         WHERE id = $1 AND revision = $2
         RETURNING id, name, role, color, discord_user_id, revision",
    )
    .bind(id)
    .bind(expected_revision)
    .bind(name)
    .bind(color)
    .fetch_optional(pool)
    .await?;
    if let Some(user) = saved {
        return Ok(Edit::Saved(user));
    }
    let current = sqlx::query_scalar("SELECT revision FROM dashboard_users WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(current.map_or(Edit::Missing, |current| Edit::Conflict { current }))
}

type Person = (String, String, String, Option<String>);

pub(super) async fn seat_owner(conn: &mut PgConnection, discord_user_id: &str) -> Stored<()> {
    const PUT: &str = "UPDATE dashboard_users
         SET name = $2, color = $3, discord_user_id = $4, revision = revision + 1 WHERE id = $1";
    let (_, name, color, held): Person = sqlx::query_as(
        "SELECT id, name, color, discord_user_id FROM dashboard_users WHERE id = $1 FOR UPDATE",
    )
    .bind(OWNER)
    .fetch_one(&mut *conn)
    .await?;
    if held.as_deref() == Some(discord_user_id) {
        return Ok(());
    }
    let member: Option<Person> = sqlx::query_as(
        "SELECT id, name, color, discord_user_id FROM dashboard_users
         WHERE discord_user_id = $1 FOR UPDATE",
    )
    .bind(discord_user_id)
    .fetch_optional(&mut *conn)
    .await?;
    let (owner_name, owner_color) = match member {
        Some((member, member_name, member_color, _)) => {
            sqlx::query("UPDATE dashboard_users SET discord_user_id = NULL WHERE id = $1")
                .bind(OWNER)
                .execute(&mut *conn)
                .await?;
            sqlx::query(PUT)
                .bind(&member)
                .bind(name)
                .bind(color)
                .bind(held)
                .execute(&mut *conn)
                .await?;
            sqlx::query("DELETE FROM user_sessions WHERE user_id = $1")
                .bind(&member)
                .execute(&mut *conn)
                .await?;
            (member_name, member_color)
        }
        None => (name, color),
    };
    sqlx::query(PUT)
        .bind(OWNER)
        .bind(owner_name)
        .bind(owner_color)
        .bind(discord_user_id)
        .execute(conn)
        .await
        .map(drop)
}

pub async fn claim_start_card(pool: &PgPool, id: &str) -> Result<Option<i16>, sqlx::Error> {
    sqlx::query_scalar("UPDATE dashboard_users SET home_start_views=home_start_views+1 WHERE id=$1 AND home_start_views < 2 RETURNING home_start_views")
        .bind(id).fetch_optional(pool).await
}
