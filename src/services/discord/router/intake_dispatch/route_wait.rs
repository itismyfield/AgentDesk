use std::time::Duration;

use sqlx::PgPool;

use super::{admission::OpenRouteWait, replay_admission};
use crate::db::intake_outbox_open_status::INTAKE_OUTBOX_OPEN_STATUSES_SQL;
use crate::db::replay_disposition::write::CanonicalInput;
use crate::services::cluster::intake_router_hook::TransientIntake;
use crate::services::discord::pg_wakeup;

pub(super) enum ReleaseWait {
    Route(OpenRouteWait),
    Replay(CanonicalInput),
}

impl ReleaseWait {
    pub(super) async fn wait(
        self,
        pool: &PgPool,
        mut pulse: pg_wakeup::Subscription,
        channel: &str,
        provider: &str,
    ) -> Result<(), TransientIntake> {
        use replay_admission::{ReplayDefer, ReplayPreflight};
        loop {
            pulse.begin_read();
            let deadline = match &self {
                Self::Route(route) => route.read(pool, channel, provider).await?,
                Self::Replay(input) => {
                    match replay_admission::preflight_source(pool, input).await {
                        ReplayPreflight::Defer(ReplayDefer::Transient(reason)) => {
                            return Err(reason);
                        }
                        ReplayPreflight::Defer(_) => Some(None),
                        _ => None,
                    }
                }
            };
            match deadline {
                None => return Ok(()),
                Some(Some(seconds)) if seconds <= 0.0 => return Ok(()),
                Some(Some(seconds)) => tokio::select! {
                    () = tokio::time::sleep(Duration::from_secs_f64(seconds)) => {},
                    () = pulse.changed() => {},
                },
                Some(None) => pulse.changed().await,
            }
        }
    }
}

impl OpenRouteWait {
    async fn read(
        self,
        pool: &PgPool,
        channel: &str,
        provider: &str,
    ) -> Result<Option<Option<f64>>, TransientIntake> {
        let sql = format!(
            "SELECT CASE WHEN id = $3 AND status = 'pending' AND $4::BIGINT IS NOT NULL
                         THEN GREATEST(0, EXTRACT(EPOCH FROM
                             (created_at + $4 * INTERVAL '1 second' - clock_timestamp())))
                         ELSE NULL END::DOUBLE PRECISION
               FROM intake_outbox
              WHERE channel_id = $1 AND ($3::BIGINT IS NULL OR id = $3)
                AND (status IN ({INTAKE_OUTBOX_OPEN_STATUSES_SQL})
                    OR ($3 IS NULL AND provider = $2 AND routing_state = 'held'))
              LIMIT 1"
        );
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(channel)
            .bind(provider)
            .bind(self.id)
            .bind(self.stale_after_secs.map(|secs| secs.max(1) as i64))
            .fetch_optional(pool)
            .await
            .map_err(|error| {
                tracing::warn!(%error, %channel, "held intake route could not be read");
                TransientIntake::Postgres("held intake route lookup")
            })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{IntakeDeps, watch_release};
    use super::*;
    use crate::db::{intake_outbox, test_postgres_db::TestPostgresDb};
    use crate::services::provider::ProviderKind;
    use poise::serenity_prelude::{ChannelId, MessageId};
    use tokio::time::timeout;

    const WAIT: Duration = Duration::from_secs(5);

    async fn running_route(pool: &PgPool, channel: &str) -> i64 {
        sqlx::query_scalar(
            "INSERT INTO intake_outbox (target_instance_id, forwarded_by_instance_id,
                channel_id, user_msg_id, provider, request_owner_id, user_text, turn_kind,
                agent_id, status, claim_owner, spawned_at)
             VALUES ('remote-worker', 'local-gateway', $1, $1, 'claude', 'user', 'fixture',
                     'standard', 'agent', 'spawned', 'runner', NOW()) RETURNING id",
        )
        .bind(channel)
        .fetch_one(pool)
        .await
        .expect("seed worker route")
    }

    #[tokio::test]
    async fn intake_outbox_terminal_notify_kicks_deferred_queue() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        use crate::services::discord::{
            IdleQueueKickoffChannelOutcome, make_shared_data_for_tests_with_storage,
            queue_io::set_idle_queue_kick_hook_for_tests, queue_persistence_context,
        };
        use std::sync::Arc;

        let channel = ChannelId::new(32001);
        let input = MessageId::new(32003);
        let provider = ProviderKind::Claude;
        let id = running_route(&pool, &channel.to_string()).await;
        let unrelated = running_route(&pool, "32002").await;
        let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let http = Arc::new(poise::serenity_prelude::Http::new("route-test-token"));
        let deps = IntakeDeps {
            http: &http,
            cache: None,
            ctx_for_chained_dispatch: None,
            shared: &shared,
            token: "route-test-token",
        };
        let held = super::super::super::response_format::build_race_requeued_intervention(
            poise::serenity_prelude::UserId::new(32004),
            input,
            "held behind the route",
            true,
            None,
            false,
            false,
            Vec::new(),
        );
        shared
            .mailbox(channel)
            .replace_queue(
                vec![held],
                queue_persistence_context(&shared, &provider, channel),
            )
            .await;
        let (tx, mut wakes) = tokio::sync::mpsc::unbounded_channel();
        let _hook =
            set_idle_queue_kick_hook_for_tests(Arc::new(move |runtime, provider, at, reason| {
                let tx = tx.clone();
                Box::pin(async move {
                    if at != channel {
                        return None;
                    }
                    assert_eq!(reason, "intake_route_released");
                    let took = runtime
                        .mailbox(at)
                        .take_next_soft(queue_persistence_context(&runtime, &provider, at))
                        .await;
                    let taken = took.intervention.map(|item| item.message_id);
                    tx.send((taken, took.dispatch_lease)).unwrap();
                    Some(IdleQueueKickoffChannelOutcome::default())
                })
            }));
        let mut listening = pg_wakeup::subscribe_intake(&pool, "remote-worker", "claude");
        timeout(WAIT, listening.changed())
            .await
            .expect("LISTEN reconciliation");
        let held_route = OpenRouteWait {
            id: Some(id),
            stale_after_secs: None,
        };
        for _ in 0..2 {
            let wait = ReleaseWait::Route(held_route);
            watch_release(wait, &deps, provider.clone(), (channel, input));
        }

        assert!(
            intake_outbox::mark_done(&pool, unrelated, "runner")
                .await
                .expect("other worker")
        );
        assert!(
            timeout(Duration::from_millis(100), wakes.recv())
                .await
                .is_err()
        );
        assert_eq!(
            shared.mailbox(channel).snapshot().await.intervention_queue[0].message_id,
            input
        );

        assert!(
            intake_outbox::mark_done(&pool, id, "runner")
                .await
                .expect("settle worker route")
        );
        let (taken, _dispatch) = timeout(WAIT, wakes.recv())
            .await
            .expect("release reaches queue drain hook")
            .expect("the drain hook stays installed");
        assert_eq!(taken, Some(input));
        assert!(
            shared
                .mailbox(channel)
                .snapshot()
                .await
                .intervention_queue
                .is_empty()
        );
        assert!(
            !intake_outbox::mark_done(&pool, id, "runner")
                .await
                .expect("duplicate completion")
        );
        assert!(
            timeout(Duration::from_millis(100), wakes.recv())
                .await
                .is_err()
        );

        let channel = channel.to_string();
        let after_settlement =
            pg_wakeup::watch_route(&pool, &channel, "recovered").expect("late listener");
        timeout(
            WAIT,
            ReleaseWait::Route(OpenRouteWait {
                id: Some(id),
                stale_after_secs: None,
            })
            .wait(&pool, after_settlement, &channel, "claude"),
        )
        .await
        .expect("committed state is sufficient even without a notification")
        .expect("read terminal route");
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn stale_local_pending_releases_without_terminal_event() {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let channel = "32101";
        let id = running_route(&pool, channel).await;
        sqlx::query("UPDATE intake_outbox SET status='pending', created_at=NOW() - INTERVAL '2 seconds' WHERE id=$1")
            .bind(id).execute(&pool).await.expect("age pending route");
        let pulse = pg_wakeup::watch_route(&pool, channel, "claude").expect("route listener");
        timeout(
            WAIT,
            ReleaseWait::Route(OpenRouteWait {
                id: Some(id),
                stale_after_secs: Some(1),
            })
            .wait(&pool, pulse, channel, "claude"),
        )
        .await
        .expect("the pending deadline fires without a terminal notification")
        .expect("read pending deadline");
        pool.close().await;
        db.drop().await;
    }
}
