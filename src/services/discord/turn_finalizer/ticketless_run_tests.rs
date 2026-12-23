use super::native_redesign_red::r3_boot;
use super::terminal::{bound_herdr_session, effect_fixture};
use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::inflight;
use adk_runtime::services::transcript_view::{
    TranscriptCursor, TranscriptEventsMode, TranscriptListOptions, list_transcripts_page_pg,
};
use chrono::{DateTime, SubsecRound, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

const AGENT: &str = "ticketless-agent";
const FRAME: &str = "한국어 원본 입력";

struct Script {
    path: PathBuf,
    base: DateTime<Utc>,
    rows: i64,
}

impl Script {
    fn row(&mut self, mut row: Value) -> DateTime<Utc> {
        self.rows += 1;
        let at = self.base + chrono::Duration::seconds(self.rows);
        row["sessionId"] = json!("native");
        row["timestamp"] = json!(at.to_rfc3339());
        let file = std::fs::File::options().append(true).open(&self.path);
        writeln!(file.unwrap(), "{row}").unwrap();
        at
    }

    fn notice(&mut self, id: &str) {
        self.row(json!({
            "parentUuid":null, "isSidechain":false, "promptId":format!("prompt-{id}"), "type":"user",
            "message":{"role":"user","content":format!(
                "<task-notification>\n<task-id>{id}</task-id>\n<tool-use-id>toolu_{id}</tool-use-id>\n<status>completed</status>\n<summary>Background command completed</summary>\n</task-notification>"
            )},
            "uuid":id, "permissionMode":"auto", "origin":{"kind":"task-notification"},
            "promptSource":"system", "turnOrigin":"task_notification", "userType":"external",
            "entrypoint":"cli", "version":"2.1.355"
        }));
    }

    fn answer(&mut self, id: &str, text: &str) {
        self.row(json!({
            "type":"assistant", "uuid":id, "apiBlockIndex":0,
            "message":{"id":id, "role":"assistant", "stop_reason":"end_turn",
                "content":[{"type":"text", "text":text}]}
        }));
    }

    fn close(&mut self) -> DateTime<Utc> {
        self.row(json!({"type":"system", "subtype":"turn_duration"}))
    }

    fn notified(&mut self, id: &str) -> DateTime<Utc> {
        self.notice(id);
        self.answer(&format!("{id}-answer"), &format!("{id}\0 reply"));
        self.close()
    }

    fn queue(&mut self, operation: &str, fields: Value) {
        let mut row = json!({"type":"queue-operation", "operation":operation});
        row.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        self.row(row);
    }
}

type Stored = (String, String, String, DateTime<Utc>, bool, String);

async fn stored(pool: &sqlx::PgPool) -> Vec<Stored> {
    sqlx::query_as(
        "SELECT turn_id, user_message, assistant_message, created_at, channel_context, xmin::text
         FROM session_transcripts ORDER BY created_at, id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

fn read(capture: &mut SupplyCapture) {
    capture.sources.follow(&mut capture.writer).unwrap();
    capture
        .sources
        .capture(&mut capture.writer, &mut capture.deriver, &mut capture.owed)
        .unwrap();
}

async fn poll_until_stored(
    capture: &mut SupplyCapture,
    shared: &Arc<SharedData>,
    pool: &sqlx::PgPool,
    turn: &str,
) {
    let saved = async {
        while !stored(pool).await.iter().any(|row| row.0 == turn) {
            capture.poll(shared).await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let saved = tokio::time::timeout(Duration::from_secs(10), saved).await;
    assert!(saved.is_ok(), "{turn} was never stored");
}

async fn joined_turn(
    shared: &Arc<SharedData>,
    pool: &sqlx::PgPool,
    root: &Path,
    channel: u64,
) -> (Fixture, Script, String) {
    let target = json!({"host":"herdr", "owner":"fixture-pane", "root":root, "execution_nonce":"incarnation-1"});
    bound_herdr_session(shared, channel, &target).await;
    sqlx::query("INSERT INTO agents (id, name) VALUES ($1, $1)")
        .bind(AGENT)
        .execute(pool)
        .await
        .unwrap();
    let key: String = sqlx::query_scalar(
        "UPDATE sessions SET agent_id = $1 WHERE channel_id = $2 RETURNING session_key",
    )
    .bind(AGENT)
    .bind(channel.to_string())
    .fetch_one(pool)
    .await
    .unwrap();
    let path = root.join(format!("{channel}.json"));
    let (fixture, _, _) = effect_fixture(shared, &path, channel, true, target).await;
    b2b_active(&fixture, shared).await;
    let mut row = b2b_row(&fixture);
    row.session_key = Some(key);
    inflight::save_inflight_state(&row).unwrap();
    let script = Script {
        path: fixture.ticket.source.as_ref().unwrap().transcript.clone(),
        base: Utc::now().trunc_subsecs(0) - chrono::Duration::minutes(10),
        rows: 0,
    };
    let turn = crate::db::turns::discord_turn_id(channel, row.user_msg_id);
    (fixture, script, turn)
}

#[tokio::test]
async fn ticketless_runs_are_stored_once_at_their_own_time_across_a_restart_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    let channel = 10_376_001;
    let dir = root.join("runtime");
    let (fixture, mut script, user_turn) = joined_turn(&shared, &pool, &dir, channel).await;
    let run = |id: &str| format!("claude-run:{channel}:{id}");

    script.queue("enqueue", json!({"content":FRAME}));
    script.queue("dequeue", json!({}));
    script.row(json!({"type":"user", "uuid":"own", "message":{"content":FRAME}}));
    script.answer("own-answer", "user reply");
    script.close();
    let mut capture = SupplyCapture::new(&fixture, &dir.join("live-writer"), true);
    poll_until_stored(&mut capture, &shared, &pool, &user_turn).await;
    let user_row = stored(&pool).await.remove(0);
    assert_eq!(user_row.1, "original");
    assert_eq!(user_row.2, "user reply");

    let first = script.notified("notice-1");
    poll_until_stored(&mut capture, &shared, &pool, &run("notice-1")).await;

    let second = script.notified("notice-2");
    let mut blocked = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE session_transcripts IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocked)
        .await
        .unwrap();
    for _ in 0..3 {
        tokio::time::timeout(Duration::from_secs(5), capture.poll(&shared))
            .await
            .expect("a waiting save must not hold the writer");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    blocked.rollback().await.unwrap();
    poll_until_stored(&mut capture, &shared, &pool, &run("notice-2")).await;
    let before = stored(&pool).await;

    let third = script.notified("notice-3");
    script.row(
        json!({"type":"user", "uuid":"typed", "promptSource":"typed", "turnOrigin":"human",
        "message":{"role":"user", "content":"터미널 입력"}}),
    );
    read(&mut capture);
    let prefix = std::fs::read(&script.path).unwrap();
    drop(capture);
    drop(shared);
    script.answer("typed-answer", "typed reply");
    let typed = script.close();
    script.row(
        json!({"type":"user", "uuid":"fire", "isMeta":true, "promptSource":"system",
        "turnOrigin":"scheduled", "message":{"role":"user", "content":"scheduled prompt"}}),
    );
    script.answer("fire-answer", "scheduled reply");
    let scheduled = script.close();

    let shared = r3_boot(&root, &authority, &pool, 2);
    let mut capture = SupplyCapture::resume_at(
        &fixture,
        &dir.join("restarted-writer"),
        true,
        prefix.len() as u64,
        hex::encode(Sha256::digest(&prefix)),
    );
    poll_until_stored(&mut capture, &shared, &pool, &run("fire-answer")).await;

    let rows = stored(&pool).await;
    for kept in &before {
        assert!(rows.contains(kept), "a rescan rewrote {kept:?}");
    }
    let expected = [
        ("notice-1", "", "notice-1 reply", first),
        ("notice-2", "", "notice-2 reply", second),
        ("notice-3", "", "notice-3 reply", third),
        ("typed", "터미널 입력", "typed reply", typed),
        ("fire-answer", "", "scheduled reply", scheduled),
    ]
    .map(|(id, input, reply, at)| (run(id), input.to_string(), reply.to_string(), at, false));
    let runs: Vec<_> = rows
        .iter()
        .filter(|row| row.0 != user_turn)
        .map(|(turn, input, reply, at, context, _)| {
            (turn.clone(), input.clone(), reply.clone(), *at, *context)
        })
        .collect();
    assert_eq!(runs, expected);
    assert_eq!(rows.len(), expected.len() + 1);

    let mut listed = Vec::new();
    let mut before = None;
    loop {
        let options = TranscriptListOptions {
            limit: 2,
            channel_id: None,
            before,
            events: TranscriptEventsMode::Full,
        };
        let page = list_transcripts_page_pg(&pool, AGENT, options)
            .await
            .unwrap();
        listed.extend(page.transcripts.into_iter().map(|row| row.turn_id));
        let Some(next) = page.next_before else { break };
        before = TranscriptCursor::decode(&next);
    }
    let newest_first: Vec<_> = rows.iter().rev().map(|row| row.0.clone()).collect();
    assert_eq!(listed, newest_first);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_ticketless_run_ends_where_a_registered_input_joins_it_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    let channel = 10_376_002;
    let dir = root.join("runtime");
    let (fixture, mut script, user_turn) = joined_turn(&shared, &pool, &dir, channel).await;

    script.notice("notice");
    script.answer("front", "front reply");
    script.queue("enqueue", json!({"content":FRAME}));
    script.queue(
        "remove",
        json!({"content":FRAME, "reason":"absorbed_mid_turn"}),
    );
    script.row(json!({"type":"attachment", "uuid":"own-command", "attachment":{
        "type":"queued_command", "prompt":FRAME, "commandMode":"prompt", "origin":{"kind":"human"}}}));
    script.answer("back", "back reply");
    script.close();
    let mut capture = SupplyCapture::new(&fixture, &dir.join("joined-writer"), true);
    poll_until_stored(&mut capture, &shared, &pool, &user_turn).await;
    poll_until_stored(
        &mut capture,
        &shared,
        &pool,
        &format!("claude-run:{channel}:notice"),
    )
    .await;
    let replies: Vec<_> = stored(&pool)
        .await
        .into_iter()
        .map(|row| (row.0, row.2))
        .collect();
    assert_eq!(
        replies,
        [
            (
                format!("claude-run:{channel}:notice"),
                "front reply".to_string()
            ),
            (user_turn, "back reply".to_string()),
        ]
    );
    pool.close().await;
    db.drop().await;
}
