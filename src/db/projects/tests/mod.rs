use std::collections::BTreeMap;

use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::control::{act, repin, resume, stop};
use super::items::Item;
use super::moving::transfer;
use super::runs::{ItemView, NO_SEAT, Open, Seat, change, choose, consume, get, submit, views};
use super::session_seat::{SeatAction, SeatRequest, session_seat};
use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::pipeline::{Action, ItemInput, ItemStatus, Move, Outcome, Plan, Run, State};
use crate::services::git::worktree_resolver::clean_review;

mod auto_repin;
mod graph;
mod reservations;
mod rounds;

const ME: &str = "tester";
const SCENES: [&str; 2] = ["s01", "s02"];

struct Lab {
    db: TestPostgresDb,
    pool: PgPool,
    workspaces: Workspaces,
    seats: BTreeMap<String, u32>,
    pipelines: Value,
}

fn reason(error: &ProjectError) -> &str {
    error.context["reason"].as_str().unwrap()
}

fn made(value: Value) -> Value {
    json!({"status": "ok", "outputs": value})
}

impl Lab {
    async fn new() -> Self {
        let text = include_str!("../../../../tests/fixtures/pipeline/store.yaml");
        let source: Value = serde_yaml::from_str(text).unwrap();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate_with_max_connections(8).await;
        Self {
            db,
            pool,
            workspaces: serde_json::from_value(source["workspaces"].clone()).unwrap(),
            seats: serde_json::from_value(source["projects"]["resources"].clone()).unwrap(),
            pipelines: source["pipelines"].clone(),
        }
    }

    async fn close(self) {
        self.pool.close().await;
        self.db.drop().await;
    }

    async fn project(&self, id: &str, pipeline: &str) -> Project {
        let input = ProjectInput {
            id: id.to_owned(),
            name: id.to_owned(),
            workspace_id: "lab".to_owned(),
            status: ProjectStatus::Active,
            ..ProjectInput::default()
        };
        create(
            &self.pool,
            &input,
            &pipelines::Expanded::plain(self.pipelines[pipeline].clone()),
            ME,
            &self.workspaces,
        )
        .await
        .unwrap()
    }

    async fn save(&self, project: &str, revision: i64, definition: &Value) {
        let mut conn = self.pool.acquire().await.unwrap();
        let found = find(&mut conn, project).await.unwrap();
        let (at, base) = ((project, &*found.owner_user_id), Some((&found, revision)));
        let ready = pipelines::expand(&mut conn, at, base, definition, &[]).await;
        let (ready, wanted) = (ready.unwrap(), (revision, false));
        let saved = pipelines::save(
            &self.pool,
            project,
            wanted,
            &ready,
            ME,
            "갱신",
            &self.workspaces,
        );
        saved.await.unwrap();
    }

    async fn add(&self, project: &str, id: &str, needs: &[&str]) -> Result<Item> {
        let input = json!({
            "id": id, "title": id, "body": "본문", "priority": "1", "depends_on": needs,
            "acceptance": [{"id": "done", "text": "된다"}],
        });
        let input: ItemInput = serde_json::from_value(input).unwrap();
        items::create(&self.pool, project, input, ME).await
    }

    async fn view(&self, project: &str, id: &str) -> ItemView {
        let mut conn = self.pool.acquire().await.unwrap();
        let mut views = views(&mut conn, project, Some(id), &self.workspaces)
            .await
            .unwrap();
        views.remove(0)
    }

    async fn plan(&self, uid: Uuid) -> (Plan, Vec<Run>) {
        let seat = Seat {
            seat: true,
            load: &|_, _, _| Ok(0),
            ..NO_SEAT
        };
        runs::plan(&self.pool, &self.workspaces, uid, seat, ME)
            .await
            .unwrap()
    }

    async fn runs(&self, uid: Uuid) -> Vec<Run> {
        let all = runs::since(&self.pool, None, None).await.unwrap();
        let mut mine: Vec<_> = all.into_iter().filter(|run| run.item_uid == uid).collect();
        mine.sort_by_key(|run| (run.reserved_at, run.attempt));
        mine
    }

    async fn open(&self, uid: Uuid, stage: &str, key: &str) -> Vec<Run> {
        let mut runs = self.runs(uid).await;
        runs.retain(|run| run.at(stage, key) && run.open());
        runs
    }

    async fn take(&self, id: Uuid) -> Result<Vec<Run>> {
        consume(&self.pool, &self.workspaces, &self.seats, id, "node").await
    }

    async fn report(&self, run: &Run, report: Value) -> (bool, Plan) {
        let token = run.evidence["token"].as_str();
        let (pool, spaces) = (&self.pool, &self.workspaces);
        submit(
            pool,
            spaces,
            run.id,
            runs::Submission::Token(token),
            &report,
            ME,
            (clean_review, async |_, _| None),
        )
        .await
        .unwrap()
    }

    async fn start(&self, uid: Uuid, stage: &str, key: &str) -> Run {
        self.plan(uid).await;
        let open = self.open(uid, stage, key).await;
        self.take(open[0].id).await.unwrap().remove(0)
    }

    async fn finish(&self, uid: Uuid, stage: &str, key: &str, report: Value) {
        let run = self.start(uid, stage, key).await;
        assert!(self.report(&run, report).await.0);
    }

    async fn events(&self, project: &str, kind: &str) -> Vec<Value> {
        let events = events::list(&self.pool, project, Some(kind), 0).await;
        events.unwrap().into_iter().map(|by| by.payload).collect()
    }
}

fn scenes() -> Value {
    json!({"scenes": SCENES.map(|key| json!({"key": key}))})
}
