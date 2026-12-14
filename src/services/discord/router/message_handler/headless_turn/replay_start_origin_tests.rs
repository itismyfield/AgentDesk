//! An origin given to the start route or a started human input rides the execution's own inflight
//! row to the receipt the bridge commits, and an exact retry keeps it on the same execution.
use super::*;
use crate::services::agents::input_result::{InputResult, OriginChannel, lookup};

const AGENT: &str = "origin-headless-agent";

type Receipt = (String, Vec<String>, Option<String>);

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
