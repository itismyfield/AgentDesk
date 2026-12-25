use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Postgres, Transaction, types::Json};
use uuid::Uuid;

pub const WORKER_LOCK: i64 = 7_801_104;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "MyTaskFields"))]
pub struct TaskFields {
    pub list_id: String,
    pub title: String,
    #[serde(default)]
    pub notes: String,
    pub due_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub completed: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct DeviceTask {
    pub id: String,
    pub list_id: String,
    pub title: String,
    pub notes: String,
    pub due_at: Option<DateTime<Utc>>,
    pub completed: bool,
    pub completed_at: Option<DateTime<Utc>>,
    pub modified_at: Option<DateTime<Utc>>,
    pub marker: Option<String>,
}

impl DeviceTask {
    fn fields(&self) -> TaskFields {
        TaskFields {
            list_id: self.list_id.clone(),
            title: self.title.clone(),
            notes: self.notes.clone(),
            due_at: self.due_at,
            completed: self.completed,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize, sqlx::FromRow)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "MyTaskList"))]
pub struct DeviceList {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct DeviceSnapshot {
    pub lists: Vec<DeviceList>,
    pub tasks: Vec<DeviceTask>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "MyTaskSyncFailure"))]
pub enum SyncFailure {
    ChangedOnDevice,
    UnconfirmedDeviceChange,
}

#[derive(Clone, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "MyTask"))]
pub struct Task {
    pub id: Uuid,
    #[serde(flatten)]
    pub fields: TaskFields,
    pub completed_at: Option<DateTime<Utc>>,
    pub revision: i64,
    #[cfg_attr(
        feature = "dashboard-ts",
        ts(type = "\"synced\" | \"pending\" | \"failed\"")
    )]
    pub sync_state: String,
    pub sync_error: Option<SyncFailure>,
    pub updated_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct SavedTask {
    id: Uuid,
    fields: Json<TaskFields>,
    device: Option<Json<DeviceTask>>,
    completed_at: Option<DateTime<Utc>>,
    revision: i64,
    sync_state: String,
    sync_error: Option<SyncFailure>,
    updated_at: DateTime<Utc>,
    deleted: bool,
}

impl SavedTask {
    fn visible(&self) -> Task {
        Task {
            id: self.id,
            fields: self.fields.0.clone(),
            completed_at: self.completed_at,
            revision: self.revision,
            sync_state: self.sync_state.clone(),
            sync_error: self.sync_error,
            updated_at: self.updated_at,
        }
    }
}

pub struct Page {
    pub tasks: Vec<Task>,
    pub lists: Vec<DeviceList>,
    pub as_of: Option<DateTime<Utc>>,
    pub fresh: bool,
}

#[derive(Debug)]
pub enum Failure {
    Missing,
    MissingList,
    Conflict(i64),
    Idempotency,
    Pending,
    Uncertain,
    Invalid,
}

pub type Mutation = Result<Task, Failure>;

pub async fn page(
    pool: &PgPool,
    owner: &str,
    worker: &str,
    completed: Option<bool>,
    list_id: Option<&str>,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Page, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let tasks: Vec<SavedTask> = sqlx::query_as(
        "SELECT * FROM my_tasks WHERE owner_id = $1 AND NOT deleted
         AND ($2::boolean IS NULL OR (fields->>'completed')::boolean=$2)
         AND ($3::text IS NULL OR fields->>'list_id'=$3)
         AND ($4::uuid IS NULL OR id>$4) ORDER BY id LIMIT $5",
    )
    .bind(owner)
    .bind(completed)
    .bind(list_id)
    .bind(after)
    .bind(limit)
    .fetch_all(&mut *tx)
    .await?;
    let lists = sqlx::query_as("SELECT id,name FROM my_task_lists WHERE owner_id=$1 ORDER BY id")
        .bind(owner)
        .fetch_all(&mut *tx)
        .await?;
    let source: Option<(DateTime<Utc>, bool)> = sqlx::query_as(
        "SELECT as_of, available AND EXISTS (
           SELECT 1 FROM worker_nodes WHERE instance_id=$2 AND status='online'
           AND capabilities @> '{\"reminders\":true}'::jsonb
           AND last_heartbeat_at>NOW()-INTERVAL '90 seconds')
           AND EXISTS (SELECT 1 FROM pg_locks WHERE locktype='advisory' AND granted AND objsubid=1
             AND database=(SELECT oid FROM pg_database WHERE datname=current_database())
             AND classid=0 AND objid=$3::bigint::oid) FROM my_task_sync WHERE owner_id=$1",
    )
    .bind(owner)
    .bind(worker)
    .bind(WORKER_LOCK)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Page {
        tasks: tasks.iter().map(SavedTask::visible).collect(),
        lists,
        as_of: source.map(|(date, _)| date),
        fresh: source.is_some_and(|(_, fresh)| fresh),
    })
}

async fn locked<'a>(
    pool: &'a PgPool,
    owner: &str,
) -> Result<Transaction<'a, Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('adk-my-tasks-data:' || $1, 0))")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

async fn task(
    conn: &mut PgConnection,
    owner: &str,
    id: Uuid,
) -> Result<Option<SavedTask>, sqlx::Error> {
    sqlx::query_as("SELECT * FROM my_tasks WHERE owner_id=$1 AND id=$2")
        .bind(owner)
        .bind(id)
        .fetch_optional(conn)
        .await
}

async fn list_exists(conn: &mut PgConnection, owner: &str, id: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM my_task_lists WHERE owner_id=$1 AND id=$2)")
        .bind(owner)
        .bind(id)
        .fetch_one(conn)
        .await
}

fn valid_fields(fields: &TaskFields) -> bool {
    !fields.title.trim().is_empty()
        && fields.title.len() <= 4096
        && fields.notes.len() <= 65536
        && !fields.list_id.trim().is_empty()
        && fields.list_id.len() <= 4096
}

fn user_actor(id: &str) -> Value {
    json!({"kind":"user","id":id,"verified":true})
}
fn sync_actor() -> Value {
    json!({"kind":"system","id":"reminders_sync","verified":true})
}

async fn insert_command(
    conn: &mut PgConnection,
    owner: &str,
    row: &SavedTask,
    op: &str,
    key: Option<&str>,
    desired: &TaskFields,
    actor: &Value,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO my_task_commands(owner_id,id,task_id,op,idempotency_key,desired,baseline,actor)
        VALUES ($1,$2,$3,$4,$5,$6,$7,$8)")
        .bind(owner).bind(Uuid::new_v4()).bind(row.id).bind(op).bind(key)
        .bind(Json(desired)).bind(&row.device).bind(actor).execute(&mut *conn).await?;
    sqlx::query("SELECT pg_notify('adk_reminders_commands', '')")
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn create(
    pool: &PgPool,
    owner: &str,
    actor: &str,
    key: &str,
    fields: TaskFields,
) -> Result<Mutation, sqlx::Error> {
    if !valid_fields(&fields) || key.trim().is_empty() || key.len() > 128 {
        return Ok(Err(Failure::Invalid));
    }
    let mut tx = locked(pool, owner).await?;
    let existing: Option<(Uuid, Json<TaskFields>)> = sqlx::query_as(
        "SELECT task_id,desired FROM my_task_commands WHERE owner_id=$1 AND idempotency_key=$2",
    )
    .bind(owner)
    .bind(key)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((id, original)) = existing {
        return if fields != original.0 {
            Ok(Err(Failure::Idempotency))
        } else {
            let row = task(&mut tx, owner, id)
                .await?
                .ok_or(sqlx::Error::RowNotFound)?;
            Ok(Ok(row.visible()))
        };
    }
    if !list_exists(&mut tx, owner, &fields.list_id).await? {
        return Ok(Err(Failure::MissingList));
    }
    let actor = user_actor(actor);
    let id = Uuid::new_v4();
    let row: SavedTask = sqlx::query_as(
        "INSERT INTO my_tasks(owner_id,id,fields,sync_state,actor)
        VALUES($1,$2,$3,'pending',$4) RETURNING *",
    )
    .bind(owner)
    .bind(id)
    .bind(Json(&fields))
    .bind(&actor)
    .fetch_one(&mut *tx)
    .await?;
    insert_command(&mut tx, owner, &row, "create", Some(key), &fields, &actor).await?;

    tx.commit().await?;
    Ok(Ok(row.visible()))
}

#[derive(Default)]
pub struct Patch {
    pub title: Option<String>,
    pub notes: Option<String>,
    pub list_id: Option<String>,
    pub due_at: Option<Option<DateTime<Utc>>>,
    pub completed: Option<bool>,
}

impl Patch {
    fn apply(self, fields: &mut TaskFields) {
        if let Some(x) = self.title {
            fields.title = x;
        }
        if let Some(x) = self.notes {
            fields.notes = x;
        }
        if let Some(x) = self.list_id {
            fields.list_id = x;
        }
        if let Some(x) = self.due_at {
            fields.due_at = x;
        }
        if let Some(x) = self.completed {
            fields.completed = x;
        }
    }
}

pub async fn change(
    pool: &PgPool,
    owner: &str,
    actor: &str,
    id: Uuid,
    expected: i64,
    patch: Option<Patch>,
) -> Result<Mutation, sqlx::Error> {
    let mut tx = locked(pool, owner).await?;
    let Some(row) = task(&mut tx, owner, id).await?.filter(|x| !x.deleted) else {
        return Ok(Err(Failure::Missing));
    };
    if row.revision != expected {
        return Ok(Err(Failure::Conflict(row.revision)));
    }
    if row.sync_state == "pending" {
        return Ok(Err(Failure::Pending));
    }
    if row.device.is_none() {
        return Ok(Err(Failure::Uncertain));
    }
    let mut fields = row.fields.0.clone();
    let op = if let Some(patch) = patch {
        patch.apply(&mut fields);
        "update"
    } else {
        "delete"
    };
    if op == "update" && !valid_fields(&fields) {
        return Ok(Err(Failure::Invalid));
    }
    if op == "update" && !list_exists(&mut tx, owner, &fields.list_id).await? {
        return Ok(Err(Failure::MissingList));
    }
    if op == "update" && fields == row.fields.0 && row.sync_state == "synced" {
        return Ok(Ok(row.visible()));
    }
    let actor = user_actor(actor);
    let changed:SavedTask=sqlx::query_as("UPDATE my_tasks SET fields=$3,sync_state='pending',sync_error=NULL,
        revision=revision+1, updated_at=NOW(), actor=$4, completed_at=CASE WHEN ($3::jsonb->>'completed')::boolean THEN completed_at ELSE NULL END
        WHERE owner_id=$1 AND id=$2 RETURNING *").bind(owner).bind(id).bind(Json(&fields)).bind(&actor)
        .fetch_one(&mut *tx).await?;
    insert_command(&mut tx, owner, &row, op, None, &fields, &actor).await?;

    tx.commit().await?;
    Ok(Ok(changed.visible()))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Command {
    pub id: Uuid,
    pub task_id: Uuid,
    pub op: String,
    pub baseline: Option<DeviceTask>,
    pub desired: TaskFields,
    pub device_id: Option<String>,
    pub recovering: bool,
}

#[derive(sqlx::FromRow)]
struct Claimed {
    id: Uuid,
    task_id: Uuid,
    op: String,
    baseline: Option<Json<DeviceTask>>,
    desired: Json<TaskFields>,
    recovering: bool,
}

pub enum Outcome {
    Applied(Option<DeviceTask>),
    ChangedOnDevice(DeviceTask),
    Indeterminate,
    DeviceUnavailable,
}

pub async fn pending_claim(pool: &PgPool, owner: &str) -> Result<Option<Command>, sqlx::Error> {
    let mut tx = locked(pool, owner).await?;
    let command: Option<Claimed> = sqlx::query_as(
        "SELECT id,task_id,op,baseline,desired,status='executing' AS recovering
        FROM my_task_commands WHERE owner_id=$1 AND status IN ('queued','executing')
        ORDER BY (status='executing') DESC,created_at,id LIMIT 1",
    )
    .bind(owner)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(command) = command else {
        return Ok(None);
    };
    sqlx::query("UPDATE my_task_commands SET status='executing' WHERE owner_id=$1 AND id=$2")
        .bind(owner)
        .bind(command.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let baseline = command.baseline.map(|x| x.0);
    Ok(Some(Command {
        id: command.id,
        task_id: command.task_id,
        op: command.op,
        device_id: baseline.as_ref().map(|x| x.id.clone()),
        baseline,
        desired: command.desired.0,
        recovering: command.recovering,
    }))
}

pub async fn settle_command(
    pool: &PgPool,
    owner: &str,
    command: &Command,
    outcome: Outcome,
) -> Result<(), sqlx::Error> {
    let mut tx = locked(pool, owner).await?;
    let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM my_task_commands WHERE owner_id=$1 AND id=$2 AND task_id=$3 AND status='executing')")
        .bind(owner).bind(command.id).bind(command.task_id).fetch_one(&mut *tx).await?;
    if !active {
        return Ok(());
    }
    if matches!(&outcome, Outcome::DeviceUnavailable) {
        if !command.recovering {
            sqlx::query("UPDATE my_task_commands SET status='queued' WHERE owner_id=$1 AND id=$2")
                .bind(owner)
                .bind(command.id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
        }
        return Ok(());
    }
    let (device, sync_state, error, deleted) = match outcome {
        Outcome::Applied(Some(task)) if command.op != "delete" => {
            (Some(task), "synced", None, false)
        }
        Outcome::Applied(None) if command.op == "delete" && !command.recovering => {
            (None, "synced", None, true)
        }
        Outcome::ChangedOnDevice(task) => (
            Some(task),
            "failed",
            Some(SyncFailure::ChangedOnDevice),
            false,
        ),
        _ => (
            None,
            "failed",
            Some(SyncFailure::UnconfirmedDeviceChange),
            false,
        ),
    };
    let fields = device.as_ref().map(DeviceTask::fields);
    let previous = task(&mut tx, owner, command.task_id)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    let completed_at = device.as_ref().and_then(|x| x.completed_at);
    let confirmed_device = device.map(Json);
    let retain_device = error == Some(SyncFailure::UnconfirmedDeviceChange);
    let (fields, device, completed_at) = if retain_device {
        (
            Some(previous.fields),
            previous.device,
            previous.completed_at,
        )
    } else {
        (fields.map(Json), confirmed_device, completed_at)
    };
    sqlx::query("UPDATE my_tasks SET fields=COALESCE($3,fields),device=$4,completed_at=$5,sync_state=$6,sync_error=$7,
        deleted=$8,revision=revision+1,updated_at=NOW(),actor=$9 WHERE owner_id=$1 AND id=$2")
        .bind(owner).bind(command.task_id).bind(fields).bind(device).bind(completed_at)
        .bind(sync_state).bind(error).bind(deleted).bind(sync_actor()).execute(&mut *tx).await?;
    sqlx::query("UPDATE my_task_commands SET status=$3 WHERE owner_id=$1 AND id=$2")
        .bind(owner)
        .bind(command.id)
        .bind(if sync_state == "synced" {
            "done"
        } else {
            "failed"
        })
        .execute(&mut *tx)
        .await?;
    if !retain_device {
        sqlx::query("UPDATE my_task_sync SET as_of=NOW() WHERE owner_id=$1")
            .bind(owner)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn ingest_snapshot(
    pool: &PgPool,
    owner: &str,
    snapshot: DeviceSnapshot,
) -> Result<(), sqlx::Error> {
    let mut tx = locked(pool, owner).await?;
    let rows: Vec<SavedTask> =
        sqlx::query_as("SELECT * FROM my_tasks WHERE owner_id=$1 AND NOT deleted")
            .bind(owner)
            .fetch_all(&mut *tx)
            .await?;
    let old_lists: Vec<DeviceList> =
        sqlx::query_as("SELECT id,name FROM my_task_lists WHERE owner_id=$1 ORDER BY id")
            .bind(owner)
            .fetch_all(&mut *tx)
            .await?;
    let mut lists = snapshot.lists;
    lists.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    let list_changed = lists != old_lists;
    if list_changed {
        let wanted: std::collections::HashSet<_> = lists.iter().map(|l| l.id.as_str()).collect();
        if wanted.len() != lists.len() {
            return Err(sqlx::Error::Protocol(
                "duplicate reminders list identifier".into(),
            ));
        }
        for list in old_lists.iter().filter(|l| !wanted.contains(l.id.as_str())) {
            sqlx::query("DELETE FROM my_task_lists WHERE owner_id=$1 AND id=$2")
                .bind(owner)
                .bind(&list.id)
                .execute(&mut *tx)
                .await?;
        }
        for list in lists.iter().filter(|list| !old_lists.contains(list)) {
            sqlx::query("INSERT INTO my_task_lists(owner_id,id,name) VALUES($1,$2,$3) ON CONFLICT(owner_id,id)
                DO UPDATE SET name=EXCLUDED.name WHERE my_task_lists.name IS DISTINCT FROM EXCLUDED.name")
                .bind(owner).bind(&list.id).bind(&list.name).execute(&mut *tx).await?;
        }
    }
    let mut changed = list_changed;
    let unresolved:Vec<(String,Uuid,String)>=sqlx::query_as("SELECT id::text,task_id,status FROM my_task_commands WHERE owner_id=$1 AND op='create' AND status<>'done'")
        .bind(owner).fetch_all(&mut *tx).await?;
    let mut seen = std::collections::HashSet::new();
    let mut counts = std::collections::HashMap::<String, usize>::new();
    for remote in &snapshot.tasks {
        if let Some(marker) = &remote.marker {
            *counts.entry(marker.clone()).or_default() += 1;
        }
    }
    for remote in snapshot.tasks {
        if !seen.insert(remote.id.clone()) {
            return Err(sqlx::Error::Protocol(
                "duplicate reminders identifier".into(),
            ));
        }
        if let Some(row) = rows
            .iter()
            .find(|r| r.device.as_ref().is_some_and(|x| x.0.id == remote.id))
        {
            if row.sync_state == "pending" {
                continue;
            }
            if row.fields.0 == remote.fields() && row.completed_at == remote.completed_at {
                if row.device.as_ref().is_some_and(|d| d.0 == remote) {
                    continue;
                }
                sqlx::query("UPDATE my_tasks SET device=$3 WHERE owner_id=$1 AND id=$2")
                    .bind(owner)
                    .bind(row.id)
                    .bind(Json(&remote))
                    .execute(&mut *tx)
                    .await?;
                continue;
            }
            sqlx::query("UPDATE my_tasks SET fields=$3,device=$4,completed_at=$5,revision=revision+1,updated_at=NOW(),actor=$6 WHERE owner_id=$1 AND id=$2")
                .bind(owner).bind(row.id).bind(Json(remote.fields())).bind(Json(&remote)).bind(remote.completed_at)
                .bind(sync_actor()).execute(&mut *tx).await?;
        } else {
            let marker = remote
                .marker
                .as_ref()
                .filter(|m| counts.get(*m) == Some(&1))
                .and_then(|m| unresolved.iter().find(|(id, _, _)| id == m));
            if let Some((_, task_id, status)) = marker {
                if status != "failed" {
                    continue;
                }
                if let Some(row) = rows.iter().find(|r| {
                    r.id == *task_id
                        && r.device.is_none()
                        && r.sync_error == Some(SyncFailure::UnconfirmedDeviceChange)
                }) {
                    sqlx::query("UPDATE my_tasks SET fields=$3,device=$4,completed_at=$5,revision=revision+1,updated_at=NOW(),actor=$6 WHERE owner_id=$1 AND id=$2")
                        .bind(owner).bind(row.id).bind(Json(remote.fields())).bind(Json(&remote)).bind(remote.completed_at)
                        .bind(sync_actor()).execute(&mut *tx).await?;

                    changed = true;
                    continue;
                }
            }
            let id = Uuid::new_v4();
            sqlx::query("INSERT INTO my_tasks(owner_id,id,fields,device,completed_at,sync_state,actor) VALUES($1,$2,$3,$4,$5,'synced',$6)")
                .bind(owner).bind(id).bind(Json(remote.fields())).bind(Json(&remote)).bind(remote.completed_at)
                .bind(sync_actor()).execute(&mut *tx).await?;
        }
        changed = true;
    }
    for row in rows {
        if row.sync_state == "pending"
            || row.sync_error == Some(SyncFailure::UnconfirmedDeviceChange)
            || row.device.as_ref().is_none_or(|d| seen.contains(&d.0.id))
        {
            continue;
        }
        sqlx::query("UPDATE my_tasks SET device=NULL,deleted=TRUE,revision=revision+1,updated_at=NOW(),actor=$3 WHERE owner_id=$1 AND id=$2")
            .bind(owner).bind(row.id).bind(sync_actor()).execute(&mut *tx).await?;

        changed = true;
    }
    let was_available: Option<bool> =
        sqlx::query_scalar("SELECT available FROM my_task_sync WHERE owner_id=$1")
            .bind(owner)
            .fetch_optional(&mut *tx)
            .await?;
    match was_available {
        None => {
            sqlx::query("INSERT INTO my_task_sync(owner_id) VALUES($1)")
                .bind(owner)
                .execute(&mut *tx)
                .await?;
        }
        Some(available) if changed || !available => {
            sqlx::query("UPDATE my_task_sync SET available=TRUE,as_of=CASE WHEN $2 THEN NOW() ELSE as_of END WHERE owner_id=$1")
                .bind(owner).bind(changed).execute(&mut *tx).await?;
        }
        Some(_) => {}
    }
    tx.commit().await?;
    Ok(())
}

pub async fn mark_unavailable(pool: &PgPool, owner: &str) -> Result<(), sqlx::Error> {
    let mut tx = locked(pool, owner).await?;
    sqlx::query("UPDATE my_task_sync SET available=FALSE WHERE owner_id=$1 AND available")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}
