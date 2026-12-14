//! An origin given to the start route or a started human input rides the execution's own inflight
//! row to the receipt the bridge commits, and an exact retry keeps it on the same execution.
use super::*;
use crate::services::agents::input_result::{InputResult, OriginChannel, lookup};

const AGENT: &str = "origin-headless-agent";

type Receipt = (String, Vec<String>, Option<String>);

async fn receipts_naming(pool: &sqlx::PgPool, origin: &str) -> Vec<Receipt> {
    sqlx::query_as(
        "SELECT turn_id, consumed_origin_ids, terminal_outcome FROM turns
         WHERE consumed_origin_ids @> ARRAY[$1]::TEXT[] ORDER BY turn_id",
    )
    .bind(origin)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// The origin the running row names, read through the same lookup the GET route uses.
async fn running_lookup(host: &Host, channel: ChannelId, origin: &str) -> Option<InputResult> {
    let channels = [OriginChannel {
        provider: "claude".into(),
        channel_id: channel.get(),
    }];
    lookup(&host.pool, AGENT, origin, &channels).await.unwrap()
}

/// The start route puts the body's origin on the execution it starts: the running row of the
/// returned turn names it. Its end is the bridge's receipt, shown on the same start path below.
#[test]
fn p7340_start_route_origin_reaches_the_started_execution_pg() {
    let name = concat!(
        module_path!(),
        "::p7340_start_route_origin_reaches_the_started_execution_pg"
    );
    if !child(name) {
        return;
    }
    intake_replay_rt().block_on(async {
        let channel = ChannelId::new(7_340_401);
        let host = Host::new(&[channel]).await;
        crate::db::agents::insert_agent_channels_for_tests(
            &host.pool,
            AGENT,
            Some(&channel.to_string()),
            None,
        )
        .await;
        let config = crate::config::Config::default();
        let broadcast_tx = crate::eventbus::new_broadcast();
        let state = crate::app_state::AppState {
            pg_pool: Some(host.pool.clone()),
            engine: crate::ke_engine_test_host::policy_engine(&config).unwrap(),
            config: Arc::new(config),
            batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
            broadcast_tx,
            health_registry: Some(host.registry.clone()),
            cluster_instance_id: None,
        };
        let body = crate::server::routes::agents::StartAgentTurnBody {
            prompt: "caller rendered original".into(),
            metadata: None,
            source: Some("imessage".into()),
            provider: None,
            channel_id: None,
            dm_user_id: None,
            origin_id: Some("G-start-route".into()),
        };
        let (status, axum::Json(answer)) = crate::server::routes::agents::start_agent_turn(
            axum::extract::State(state),
            axum::extract::Path(AGENT.to_string()),
            axum::Json(body),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{answer}");
        assert_eq!(answer["status"], "started", "{answer}");
        let turn_id = answer["turn_id"].as_str().unwrap().to_string();
        assert_eq!(
            running_lookup(&host, channel, "G-start-route").await,
            Some(InputResult::Running {
                channel_id: channel.get(),
                execution_id: turn_id,
            }),
            "the started execution's own row names the origin"
        );
        host.close().await;
    });
}

#[test]
fn refused_delegation_releases_the_caller_origin_for_another_worker_pg() {
    let name = concat!(
        module_path!(),
        "::refused_delegation_releases_the_caller_origin_for_another_worker_pg"
    );
    if !child(name) {
        return;
    }
    intake_replay_rt().block_on(async {
        use crate::server::routes::agents::{AgentHandoffBody, agent_handoff};
        use axum::{
            Json,
            extract::{Path, State},
            http::StatusCode,
        };

        let channel = ChannelId::new(7_340_403);
        let requester_channel = ChannelId::new(7_340_404);
        let host = Host::new(&[channel, requester_channel]).await;
        for (agent, cc) in [
            (AGENT, Some(channel.to_string())),
            ("delegation-requester", Some(requester_channel.to_string())),
            ("worker-without-mailbox", None),
        ] {
            crate::db::agents::insert_agent_channels_for_tests(
                &host.pool,
                agent,
                cc.as_deref(),
                None,
            )
            .await;
        }
        let config = crate::config::Config::default();
        let broadcast_tx = crate::eventbus::new_broadcast();
        let state = crate::app_state::AppState {
            pg_pool: Some(host.pool.clone()),
            engine: crate::ke_engine_test_host::policy_engine(&config).unwrap(),
            config: Arc::new(config),
            batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
            broadcast_tx,
            health_registry: Some(host.registry.clone()),
            cluster_instance_id: None,
        };
        let origin = "G-handoff-retry";
        let send = |target: &str| {
            agent_handoff(
                State(state.clone()),
                Path(target.to_string()),
                Json(AgentHandoffBody {
                    from_agent_id: "delegation-requester".into(),
                    prompt: "caller rendered original".into(),
                    channel_kind: None,
                    prefix: None,
                    expect_reply: None,
                    source: Some("imessage".into()),
                    metadata: None,
                    origin_id: Some(origin.into()),
                    delegation: Some(true),
                }),
            )
        };
        for (target, expected) in [
            ("missing-worker", StatusCode::NOT_FOUND),
            ("worker-without-mailbox", StatusCode::UNPROCESSABLE_ENTITY),
        ] {
            let (status, Json(answer)) = send(target).await;
            assert_eq!(status, expected, "{answer}");
        }
        let (status, Json(answer)) = send(AGENT).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["origin_id"], origin);
        assert_eq!(
            running_lookup(&host, channel, origin).await,
            Some(InputResult::Running {
                channel_id: channel.get(),
                execution_id: answer["turn_id"].as_str().unwrap().into(),
            }),
        );
        let (status, Json(answer)) = send("missing-worker").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
        assert_eq!(answer["error"], "origin_id_conflict");
        host.close().await;
    });
}

#[test]
fn p7340_exact_retry_keeps_the_origin_on_the_same_execution_pg() {
    let name = concat!(
        module_path!(),
        "::p7340_exact_retry_keeps_the_origin_on_the_same_execution_pg"
    );
    if !child(name) {
        return;
    }
    intake_replay_rt().block_on(async {
        let channel = ChannelId::new(7_340_405);
        let host = Host::new(&[channel]).await;
        host.stale_cli(None);
        let _active =
            crate::services::discord::replay_policy::activation::test_activation::activate(
                channel.get(),
            );
        let reservation = health::reserve_headless_agent_turn(channel);
        let turn_id = reservation.turn_id().to_owned();
        let metadata = serde_json::json!({
            "routine_id": "origin-routine", "routine_run_id": "origin-run", "turn_id": turn_id,
            "execution_strategy": "fresh", "execution_mode": "process", "delivery_bot": "claude",
            "silent": false
        });
        crate::db::agents::insert_agent_channels_for_tests(
            &host.pool,
            "delegation-requester",
            Some("7340406"),
            None,
        )
        .await;
        use crate::services::agents::delegation::{
            ReservedRun, handoff_origin, publish_result_cards,
        };
        let prepared = handoff_origin(
            &host.pool,
            "delegation-requester",
            AGENT,
            true,
            Some("G-exact"),
            Some(metadata),
        )
        .await
        .unwrap();
        let run = ReservedRun::new(
            channel.get(),
            "claude".into(),
            turn_id.clone(),
            "exact-retry-fixture".into(),
            false,
        );
        prepared
            .route
            .unwrap()
            .reserve(&host.pool, run)
            .await
            .unwrap();
        let outcome = host
            .start(channel, "imessage", prepared.metadata, reservation)
            .await;
        assert_eq!(outcome.unwrap().turn_id, turn_id);
        host.disposition("classified_normal").await;
        host.settled(channel).await;
        assert_eq!(host.starts(), 2, "one exact retry, same headless path");
        let receipts = receipts_naming(&host.pool, "G-exact").await;
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].0, turn_id);
        assert_eq!(receipts[0].2.as_deref(), Some("completed"));
        assert_eq!(publish_result_cards(&host.pool).await.unwrap(), 1);
        host.close().await;
    });
}
