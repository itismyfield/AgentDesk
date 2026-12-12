use super::{enter_review_pg, review_work_context};
use serde_json::{Value, json};

#[tokio::test]
async fn review_entry_preserves_guards_and_creates_one_review_with_work_context_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::raw_sql(r#"INSERT INTO agents(id, name, discord_channel_cc, discord_channel_cdx) VALUES ('a','A','111','222'); INSERT INTO kv_meta(key,value) VALUES ('review_enabled','false') ON CONFLICT(key) DO UPDATE SET value='false';
        INSERT INTO kanban_cards(id,title,status,assigned_agent_id,review_round,metadata) VALUES ('off','c','review','a',0,NULL), ('cap','c','review','a',3,'{"advance_review_round_on_next_review":true}'), ('busy','c','review','a',0,NULL), ('ok','c','review','a',0,NULL)"#).execute(&pool).await.unwrap();
    enter_review_pg(&pool, "off", None).await.unwrap();
    sqlx::raw_sql(r#"UPDATE kv_meta SET value='true' WHERE key='review_enabled';
        INSERT INTO task_dispatches(id, kanban_card_id, dispatch_type, status, result, context) VALUES ('active','busy','rework','pending',NULL,NULL), ('parent','ok','implementation','completed','{"work_outcome":"noop","completed_commit":"abc"}','{"slot_index":"2"}')"#).execute(&pool).await.unwrap();
    for id in ["cap", "busy", "ok", "ok"] {
        enter_review_pg(&pool, id, None).await.unwrap();
    }
    let rows: Vec<(String, i64, i64, String)> = sqlx::query_as("SELECT kanban_card_id, (SELECT review_round FROM kanban_cards WHERE id='cap' AND metadata ? 'advance_review_round_on_next_review'), (SELECT review_round FROM card_review_state WHERE card_id='busy'), context::jsonb->>'slot_index' FROM task_dispatches WHERE dispatch_type='review' AND (SELECT review_round FROM kanban_cards WHERE id='off')=0").fetch_all(&pool).await.unwrap();
    assert_eq!(rows, [("ok".to_owned(), 3, 1, "2".to_owned())]);
    let (ctx, _) = review_work_context("p", &json!({"completed_commit":"abc"}), &Value::Null);
    assert_eq!(ctx["reviewed_commit"], "abc");
    pool.close().await;
    db.drop().await;
}
