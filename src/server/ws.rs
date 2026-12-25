//! WebSocket upgrade handler (axum) for the dashboard live feed.
//!
//! The broadcast bus primitives (`BroadcastTx`, `emit_event`, …) live in
//! `crate::eventbus`; callers import them from there.

use super::dashboard_auth::DashboardAccess;
#[cfg(test)]
use super::dashboard_auth::ws_token_authorized;
use axum::{
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::HeaderMap,
    response::IntoResponse,
};
use futures::{SinkExt, StreamExt};
use serde_json::json;
use tokio::sync::broadcast;

use crate::eventbus::{BroadcastTx, DASHBOARD_RESYNC, ResyncReason};

fn resync(reason: ResyncReason) -> Message {
    let frame = json!({"type": DASHBOARD_RESYNC, "id": null, "data": {"reason": reason}});
    Message::Text(frame.to_string().into())
}

pub(crate) async fn ws_handler(
    ws: WebSocketUpgrade,
    State((tx, access)): State<(BroadcastTx, DashboardAccess)>,
    query: axum::extract::Query<std::collections::HashMap<String, String>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !access.authorize_ws(&headers, query.get("ticket").map(String::as_str)) {
        return axum::response::Response::builder()
            .status(401)
            .body(axum::body::Body::from("unauthorized"))
            .unwrap()
            .into_response();
    }

    // #2050 P1 finding 2 — accept `?since=<id>` (or legacy `?last_event_id=`)
    // query parameter, or `Last-Event-Id` header, so reconnecting clients can
    // replay events they missed while disconnected. The id is the
    // `<incarnation>-<seq>` envelope id assigned by BroadcastBus.
    let last_event_id = query
        .get("since")
        .or_else(|| query.get("last_event_id"))
        .cloned()
        .or_else(|| {
            headers
                .get("last-event-id")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        });

    ws.on_upgrade(move |socket| handle_socket(socket, tx, last_event_id))
        .into_response()
}

async fn handle_socket(socket: WebSocket, tx: BroadcastTx, last_event_id: Option<String>) {
    let (mut sender, mut receiver) = socket.split();
    let mut rx = tx.subscribe();

    // Send connected event
    let connected = json!({"type": "connected"}).to_string();
    if sender.send(Message::Text(connected.into())).await.is_err() {
        return;
    }

    // Flush any events that happened after the client's last seen id (#2050 P1 #2).
    if let Some(since) = last_event_id.as_deref().filter(|s| !s.is_empty()) {
        let replayed = tx.replay_since(since);
        if let Some(reason) = replayed.missed
            && sender.send(resync(reason)).await.is_err()
        {
            return;
        }
        for replay in replayed.events {
            if sender
                .send(Message::Text(replay.as_ws_message().into()))
                .await
                .is_err()
            {
                return;
            }
        }
    }

    // Forward broadcast messages to this client
    let mut send_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                result = rx.recv() => {
                    match result {
                        Ok(msg) => {
                            if sender.send(Message::Text(msg.as_ws_message().into())).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            tracing::debug!("[ws] Client lagged, skipped {n} messages");
                            if sender.send(resync(ResyncReason::ClientLagged)).await.is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                // Send ping every 5s — #2050 P3 finding 21. The previous
                // 30s tick let `send_task` linger up to 30s after a client
                // disconnect before the next failed write tripped `break`.
                // Under rapid HMR / large reconnect storms that produced
                // pile-ups of stale tasks. 5s gives the loop a chance to
                // observe broadcast errors and exit promptly while still
                // being conservative on bandwidth.
                _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {
                    if sender.send(Message::Ping(vec![].into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    // Consume incoming messages (ignore them, just detect disconnect)
    let mut recv_task = tokio::spawn(async move {
        while let Some(Ok(msg)) = receiver.next().await {
            if matches!(msg, Message::Close(_)) {
                break;
            }
        }
    });

    // Wait for either task to finish
    tokio::select! {
        _ = &mut send_task => { recv_task.abort(); }
        _ = &mut recv_task => { send_task.abort(); }
    }
}

#[cfg(test)]
mod ws_auth_gate_tests {
    use super::ws_token_authorized;

    #[test]
    fn configured_token_rejects_wrong_missing_and_prefix_tokens() {
        let expected = Some("dashboard-secret-token");

        assert!(!ws_token_authorized(expected, ""));
        assert!(!ws_token_authorized(expected, "dashboard-secret-taken"));
        assert!(!ws_token_authorized(expected, "dashboard-secret"));
        assert!(!ws_token_authorized(expected, "dashboard-secret-token-x"));
    }

    #[test]
    fn configured_token_accepts_only_the_exact_token() {
        assert!(ws_token_authorized(
            Some("dashboard-secret-token"),
            "dashboard-secret-token"
        ));
    }

    /// The open-route contract this fix deliberately does not change: an unset
    /// or empty `server.auth_token` leaves `/ws` unauthenticated (#5750 is the
    /// write-back that silently produced the unset state, not the state itself).
    #[test]
    fn unset_or_empty_configured_token_leaves_the_route_open() {
        assert!(ws_token_authorized(None, ""));
        assert!(ws_token_authorized(None, "anything"));
        assert!(ws_token_authorized(Some(""), ""));
    }
}

#[cfg(test)]
mod dashboard_relay_tests {
    use axum::{Router, routing::get};
    use serde_json::{Value, json};
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite};
    use uuid::Uuid;

    use super::{BroadcastTx, DashboardAccess, StreamExt, ws_handler};
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::eventbus::{emit_event, new_broadcast};
    use crate::test_support::wait::{WAIT_CAP, await_within};

    type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

    async fn connect(bus: &BroadcastTx, since: &str) -> Socket {
        let access = DashboardAccess::new(&crate::config::Config::default());
        let app = Router::new()
            .route("/ws", get(ws_handler))
            .with_state((bus.clone(), access));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/ws?since={since}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (mut socket, _) = await_within(connect_async(url), WAIT_CAP).await.unwrap();
        assert_eq!(next(&mut socket).await["type"], "connected");
        socket
    }

    #[track_caller]
    fn next(socket: &mut Socket) -> impl Future<Output = Value> {
        let event = async move {
            loop {
                let frame = socket.next().await.unwrap().unwrap();
                if let tungstenite::Message::Text(text) = frame {
                    return serde_json::from_str(&text).unwrap();
                }
            }
        };
        await_within(event, WAIT_CAP)
    }

    async fn assert_resync(socket: &mut Socket, reason: &str) {
        let frame = next(socket).await;
        assert_eq!(frame["type"], "dashboard_resync", "{reason}: {frame}");
        assert_eq!(frame["data"], json!({ "reason": reason }));
    }

    #[tokio::test]
    async fn socket_that_lost_events_is_told_to_resync() {
        let bus = new_broadcast();
        let mut live = connect(&bus, "").await;
        emit_event(&bus, "change", json!(0));
        let cursor = next(&mut live).await["id"].as_str().unwrap().to_owned();
        for n in 1..=257 {
            emit_event(&bus, "change", json!(n));
        }

        assert_resync(&mut live, "client_lagged").await;
        let kept = next(&mut live).await;
        assert_eq!(kept["data"], 2);
        assert_resync(&mut connect(&bus, &cursor).await, "history_gap").await;
        assert_resync(
            &mut connect(&new_broadcast(), &cursor).await,
            "server_restarted",
        )
        .await;
        let mut resumed = connect(&bus, kept["id"].as_str().unwrap()).await;
        assert_eq!(next(&mut resumed).await["data"], 3);
    }

    async fn ask(tx: &mut sqlx::PgConnection) -> Uuid {
        let request = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO decision_requests (request_id, requester_agent_id, logical_channel_id,
                 target_channel_id, request_ref, idempotency_key, payload_sha256,
                 capability_sha256, title, context, record_only)
             VALUES ($1, 'asker', '1', '1', $1::TEXT, $1::TEXT, '', '', 'title', 'body', FALSE)",
        )
        .bind(request)
        .execute(tx)
        .await
        .unwrap();
        request
    }

    #[tokio::test]
    async fn committed_decision_on_another_node_reaches_the_socket_pg() {
        let db = TestPostgresDb::create().await;
        let writer = db.connect_and_migrate().await;
        let reader = db.connect_and_migrate().await;
        let bus = new_broadcast();
        let mut socket = connect(&bus, "").await;
        crate::server::dashboard_events::spawn(&reader, bus);
        assert_resync(&mut socket, "listener_reconnected").await;

        let mut rolled_back = writer.begin().await.unwrap();
        ask(&mut rolled_back).await;
        rolled_back.rollback().await.unwrap();
        for after_reconnect in [false, true] {
            if after_reconnect {
                sqlx::query(
                    "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
                     WHERE datname = current_database()
                       AND application_name = 'agentdesk-pg-wakeup'",
                )
                .execute(&writer)
                .await
                .unwrap();
                assert_resync(&mut socket, "listener_reconnected").await;
            }
            let request = ask(&mut writer.acquire().await.unwrap()).await;
            let frame = next(&mut socket).await;
            assert_eq!(frame["type"], "dashboard_changed");
            assert_eq!(
                frame["data"],
                json!({"topic": "decision", "id": request, "project_id": null,
                       "op": "created", "revision": null, "hint": null})
            );
        }

        let item = json!({"topic": "project_item", "id": "i", "project_id": "p", "op": "updated",
                          "revision": 8, "hint": {"board_stage": "review"}});
        let mut leaky = item.clone();
        leaky["title"] = json!("title");
        leaky["hint"]["title"] = json!("title");
        sqlx::query("SELECT pg_notify('adk_dashboard', $1)")
            .bind(leaky.to_string())
            .execute(&writer)
            .await
            .unwrap();
        assert_eq!(next(&mut socket).await["data"], item);

        sqlx::query(
            "INSERT INTO session_transcripts (turn_id, channel_id, agent_id, user_message, assistant_message)
             VALUES ('discord:42:43', '42', 'agent', 'private question', 'private answer')",
        )
        .execute(&writer)
        .await
        .unwrap();
        assert_eq!(
            next(&mut socket).await["data"],
            json!({"topic": "turn", "id": "discord:42:43", "project_id": null, "op": "updated",
                   "revision": null,
                   "hint": {"agent_id": "agent", "channel_id": "42", "running": false}})
        );

        reader.close().await;
        writer.close().await;
        db.drop().await;
    }
}
