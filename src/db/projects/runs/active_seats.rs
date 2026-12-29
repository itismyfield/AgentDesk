use std::collections::{BTreeMap, BTreeSet, HashMap};

use sqlx::{PgConnection, types::Json};
use uuid::Uuid;

use crate::db::projects::error::Result;
use crate::domain::pipeline::{Run, State};

#[derive(sqlx::FromRow)]
pub(super) struct Mate {
    pub(super) id: Uuid,
    pub(super) item_uid: Uuid,
    pub(super) project_id: String,
    pub(super) evaluation: bool,
}

pub fn admits(active: &mut BTreeSet<Uuid>, cap: usize, run: &Run) -> bool {
    if !run.occupies_item_seat() {
        return true;
    }
    let admitted = active.len() < cap || active.contains(&run.item_uid);
    if admitted {
        active.insert(run.item_uid);
    }
    admitted
}

pub(super) async fn limit_new_items(
    conn: &mut PgConnection,
    caps: &BTreeMap<String, usize>,
    mates: &[Mate],
    runs: &mut Vec<Run>,
) -> Result<()> {
    if !runs.iter().any(|run| run.state == State::Reserved) {
        return Ok(());
    }
    let projects: Vec<_> = caps.keys().cloned().collect();
    let rows: Vec<(String, Json<Run>)> = sqlx::query_as(
        "SELECT i.project_id, to_jsonb(r) || jsonb_build_object('input_digest', encode(r.input_digest, 'hex'))
         FROM stage_runs r JOIN project_items i ON i.uid=r.item_uid
         WHERE i.project_id=ANY($1) AND i.eval IS NULL AND r.state NOT IN ('reserved','settled')",
    )
    .bind(projects).fetch_all(conn).await?;
    let mut occupied: HashMap<String, BTreeSet<Uuid>> = HashMap::new();
    for (project, Json(run)) in rows {
        if run.occupies_item_seat() {
            occupied.entry(project).or_default().insert(run.item_uid);
        }
    }
    runs.sort_by_key(|run| mates.iter().position(|mate| mate.id == run.id));
    runs.retain(|run| {
        if run.state != State::Reserved {
            return true;
        }
        let Some(mate) = mates.iter().find(|mate| mate.id == run.id) else {
            return false;
        };
        if mate.evaluation {
            return true;
        }
        let Some(cap) = caps.get(&mate.project_id) else {
            return false;
        };
        let active = occupied.entry(mate.project_id.clone()).or_default();
        admits(active, *cap, run)
    });
    Ok(())
}
