use super::*;
#[cfg(test)]
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::cluster::intake_router_hook::owner_record::{
    OwnerIdentity, TransferOutcome, transfer_owner_in_tx,
};
use sqlx::{Postgres, Transaction};
#[cfg(test)]
use std::time::Duration;

pub async fn seed(pool: &PgPool, channel: &str, status: &str, stamp: bool) -> i64 {
    sqlx::query("INSERT INTO agents (id, name, provider) VALUES ('fence-agent', 'Fence', 'claude') ON CONFLICT DO NOTHING")
        .execute(pool).await.unwrap();
    let id = sqlx::query_scalar(
        "INSERT INTO intake_outbox
        (target_instance_id, forwarded_by_instance_id, channel_id, user_msg_id,
         request_owner_id, user_text, turn_kind, agent_id, provider, status, claim_owner,
         claimed_at, owner_instance_id, owner_generation, admission_kind)
        VALUES ('fence-worker', 'leader', $1, $1, '100', 'hello', 'standard',
                'fence-agent', 'claude', $2, 'token', NOW() - INTERVAL '1 hour',
                $3, $4, 'forwarded') RETURNING id",
    )
    .bind(channel)
    .bind(status)
    .bind(stamp.then_some("fence-worker"))
    .bind(stamp.then_some(0_i64))
    .fetch_one(pool)
    .await
    .unwrap();
    if stamp {
        sqlx::query(
            "INSERT INTO intake_session_owners
            (provider, raw_channel_id, owner_instance_id, generation, status)
            VALUES ('claude', $1, 'fence-worker', 0, 'active')",
        )
        .bind(channel.trim())
        .execute(pool)
        .await
        .unwrap();
    }
    id
}

pub async fn snapshot(pool: &PgPool, id: i64) -> Value {
    sqlx::query_scalar("SELECT to_jsonb(io) FROM intake_outbox io WHERE id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

pub async fn owners(pool: &PgPool, channel: &str) -> Value {
    sqlx::query_scalar(
        "SELECT jsonb_agg(to_jsonb(o) ORDER BY generation)
        FROM intake_session_owners o WHERE provider='claude' AND raw_channel_id=$1",
    )
    .bind(channel.trim())
    .fetch_one(pool)
    .await
    .unwrap()
}

pub(crate) async fn transfer(tx: &mut Transaction<'_, Postgres>, channel: &str, target: &str) {
    let identity = OwnerIdentity::new("claude", channel);
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(identity.advisory_key())
        .execute(&mut **tx)
        .await
        .unwrap();
    assert_eq!(
        transfer_owner_in_tx(tx, &identity, "fence-worker", 0, target)
            .await
            .unwrap(),
        TransferOutcome::Transferred { new_generation: 1 }
    );
}

pub async fn move_owner(pool: &PgPool, channel: &str, target: &str) {
    let mut tx = pool.begin().await.unwrap();
    transfer(&mut tx, channel, target).await;
    tx.commit().await.unwrap();
}

#[cfg(test)]
const STATES: [&str; 8] = [
    "pending", "claimed", "accepted", "spawned", "claimed", "accepted", "spawned", "claimed",
];

#[cfg(test)]
async fn write(pool: &PgPool, id: i64, action: usize) -> Result<bool, sqlx::Error> {
    match action {
        0 => Ok(
            claim_pending_for_target(pool, "fence-worker", "claude", "token")
                .await?
                .is_some(),
        ),
        1 => mark_accepted(pool, id, "token").await,
        2 => mark_spawned(pool, id, "token").await,
        3 => mark_done(pool, id, "token").await,
        4 => mark_failed_pre_accept(pool, id, "token", "failure").await,
        5 | 6 => mark_failed_post_accept(pool, id, "token", "failure").await,
        7 => return_claimed_to_pending(pool, id, "token").await,
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn owner_fence_all_writers_reject_transferred_and_same_instance_generation_pg() {
    let pg = TestPostgresDb::create().await;
    let pool = pg.connect_and_migrate().await;
    let mut violations = Vec::new();
    for target in ["successor", "fence-worker"] {
        for (action, state) in STATES.iter().enumerate() {
            let channel = format!("{target}-{action}");
            let id = seed(&pool, &channel, state, true).await;
            move_owner(&pool, &channel, target).await;
            let before = snapshot(&pool, id).await;
            let successor = owners(&pool, &channel).await;
            assert_eq!(successor[0]["status"], "superseded");
            assert_eq!(successor[1]["generation"], 1);
            assert_eq!(successor[1]["status"], "active");
            assert_eq!(successor.as_array().unwrap().len(), 2);
            let changed = write(&pool, id, action).await.unwrap();
            if changed || snapshot(&pool, id).await != before {
                violations.push(format!("stale writer {action}, {target}"));
            }
            assert_eq!(owners(&pool, &channel).await, successor);
        }
    }
    assert!(violations.is_empty(), "{}", violations.join("; "));
    pool.close().await;
    pg.drop().await;
}

#[tokio::test]
async fn owner_fence_legacy_read_cannot_overwrite_new_stamp_pg() {
    let pg = TestPostgresDb::create().await;
    let pool = pg.connect_and_migrate().await;
    for (case, owner, generation) in [
        ("full", Some("new-owner"), Some(1_i64)),
        ("owner-only", Some("new-owner"), None),
        ("generation-only", None, Some(1)),
    ] {
        let channel = format!("legacy-cas-{case}");
        let id = seed(&pool, &channel, "spawned", false).await;
        let mut lock = pool.begin().await.unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *lock)
            .await
            .unwrap();
        sqlx::query("SELECT id FROM intake_outbox WHERE id=$1 FOR UPDATE")
            .bind(id)
            .execute(&mut *lock)
            .await
            .unwrap();
        let writer = mark_done(&pool, id, "token");
        tokio::pin!(writer);
        let blocked = async {
            loop {
                let waiting: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid)))")
                .bind(pid).fetch_one(&pool).await.unwrap();
                if waiting {
                    break;
                }
                tokio::task::yield_now().await;
            }
        };
        tokio::select! {
            result = &mut writer => panic!("row lock must block UPDATE: {result:?}"),
            result = tokio::time::timeout(Duration::from_secs(10), blocked) => result.unwrap()
        }
        sqlx::query(
            "UPDATE intake_outbox SET owner_instance_id=$2, owner_generation=$3 WHERE id=$1",
        )
        .bind(id)
        .bind(owner)
        .bind(generation)
        .execute(&mut *lock)
        .await
        .unwrap();
        lock.commit().await.unwrap();
        let before = snapshot(&pool, id).await;
        assert!(
            !writer.await.unwrap(),
            "legacy UPDATE requires NULL/NULL at the write boundary"
        );
        assert_eq!(snapshot(&pool, id).await, before);
    }
    pool.close().await;
    pg.drop().await;
}
