use super::dashboard_auth::DashboardAccess;
use axum::{
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use futures::{SinkExt, StreamExt, stream::SplitSink};
use serde_json::json;
use std::time::Duration;
use tokio::sync::broadcast;
use tokio::time::{Instant, interval_at, timeout};

use crate::eventbus::{BroadcastEvent, BroadcastTx, DASHBOARD_RESYNC, ResyncReason};

const PING_EVERY: Duration = Duration::from_secs(5);
const DEVICE_SEND_WAIT: Duration = Duration::from_secs(10);
const DEVICE_SILENT: Duration = Duration::from_secs(30);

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
    let ticket = query.get("ticket").map(String::as_str);
    let refused = |status| (status, "unauthorized").into_response();
    let device = match ticket.and_then(|ticket| access.device_of(ticket)) {
        Some(device) => match access.device_socket(device).await {
            Ok(socket) => Some(socket),
            Err(status) => return refused(status),
        },
        None if access.authorize_ws(&headers, ticket) => None,
        None => return refused(StatusCode::UNAUTHORIZED),
    };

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

    let audience = match device {
        Some(_) => Audience::Device {
            decisions: access.device_decisions(),
        },
        None => Audience::Browser,
    };

    ws.on_upgrade(move |socket| async move {
        let relay = relay(socket, tx, last_event_id, audience);
        match device {
            Some(device) => tokio::select! {
                () = relay => {}
                () = device.ended() => {}
            },
            None => relay.await,
        }
    })
    .into_response()
}

#[derive(Clone, Copy)]
enum Audience {
    Browser,
    Device { decisions: bool },
}

struct Outlet {
    sender: SplitSink<WebSocket, Message>,
    audience: Audience,
}

impl Outlet {
    async fn send(&mut self, frame: Message) -> bool {
        let sent = self.sender.send(frame);
        if matches!(self.audience, Audience::Browser) {
            return sent.await.is_ok();
        }
        let sent = timeout(DEVICE_SEND_WAIT, sent).await;
        sent.is_ok_and(|sent| sent.is_ok())
    }

    fn shows(&self, event: &BroadcastEvent) -> bool {
        let Audience::Device { decisions } = self.audience else {
            return true;
        };
        match event.event.as_str() {
            DASHBOARD_RESYNC => true,
            "dashboard_changed" => match event.data["topic"].as_str() {
                Some("turn" | "agent") => true,
                Some("decision") => decisions,
                _ => false,
            },
            _ => false,
        }
    }
}

async fn relay(
    socket: WebSocket,
    tx: BroadcastTx,
    last_event_id: Option<String>,
    audience: Audience,
) {
    let to_device = matches!(audience, Audience::Device { .. });
    let (sender, mut receiver) = socket.split();
    let mut outlet = Outlet { sender, audience };
    let mut rx = tx.subscribe();

    let connected = json!({"type": "connected"}).to_string();
    let mut backlog = vec![Message::Text(connected.into())];
    if let Some(since) = last_event_id.as_deref().filter(|s| !s.is_empty()) {
        let replayed = tx.replay_since(since);
        backlog.extend(replayed.missed.map(resync));
        let shown = replayed.events.iter().filter(|event| outlet.shows(event));
        backlog.extend(shown.map(|event| Message::Text(event.as_ws_message().into())));
    }
    let mut backlog = backlog.into_iter();

    let send = async {
        let mut ping = interval_at(Instant::now() + PING_EVERY, PING_EVERY);
        loop {
            let frame = tokio::select! {
                biased;
                _ = ping.tick() => Message::Ping(vec![].into()),
                Some(frame) = async { backlog.next() } => frame,
                result = rx.recv() => match result {
                    Ok(event) if outlet.shows(&event) => Message::Text(event.as_ws_message().into()),
                    Ok(_) => continue,
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::debug!("[ws] Client lagged, skipped {n} messages");
                        resync(ResyncReason::ClientLagged)
                    }
                    Err(_) => break,
                },
            };
            if !outlet.send(frame).await {
                break;
            }
        }
    };
    let receive = async {
        loop {
            let heard = receiver.next();
            let heard = match to_device {
                true => timeout(DEVICE_SILENT, heard).await.ok().flatten(),
                false => heard.await,
            };
            let Some(Ok(msg)) = heard else {
                break;
            };
            if matches!(msg, Message::Close(_)) {
                break;
            }
        }
    };

    tokio::select! {
        () = send => {}
        () = receive => {}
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
    use crate::server::routes::request_actor::{DashboardState, DeviceUser};
    use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};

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

    async fn device(pool: &sqlx::PgPool) -> DeviceUser {
        let id = Uuid::new_v4();
        for statement in [
            "UPDATE dashboard_users SET discord_user_id = '7' WHERE id = 'u_owner' AND $1 <> ''",
            "INSERT INTO mobile_devices
                 (device_id, key_thumbprint, name, user_id, discord_user_id, expires_at)
             VALUES ($1::uuid, $1, 'phone', 'u_owner', '7', NOW() + INTERVAL '1 day')",
        ] {
            sqlx::query(statement)
                .bind(id.to_string())
                .execute(pool)
                .await
                .unwrap();
        }
        DeviceUser(id)
    }

    #[tokio::test]
    async fn revoked_device_socket_closes_within_a_minute_pg() {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let bus = new_broadcast();
        let access = DashboardAccess::new(&crate::config::Config::default())
            .with_devices(DashboardState::new(Some(pool.clone()), Some(7)));
        let app = Router::new()
            .route("/ws", get(ws_handler))
            .with_state((bus.clone(), access.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/ws", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let open = async |device, since: &str| {
            let (ticket, _) = access.issue_to_device(device).unwrap();
            let url = format!("{url}?ticket={ticket}&since={since}");
            match await_within(connect_async(url), WAIT_CAP).await {
                Ok((socket, _)) => Ok(socket),
                Err(tungstenite::Error::Http(refused)) => Err(refused.status().as_u16()),
                Err(error) => panic!("{error}"),
            }
        };
        let phone = device(&pool).await;
        let changed = |topic: &str| json!({"topic": topic, "id": topic});

        let mut live = open(phone, "").await.unwrap();
        assert_eq!(next(&mut live).await["type"], "connected");
        emit_event(&bus, "dashboard_changed", changed("agent"));
        let first = next(&mut live).await;
        assert_eq!(first["data"], changed("agent"));
        for (event, data) in [
            ("dispatched_session_update", json!({"cwd": "private"})),
            ("agent_created", json!({})),
            ("dashboard_changed", changed("decision")),
            ("dashboard_changed", changed("project_item")),
            ("dashboard_changed", json!({})),
            ("dashboard_changed", changed("turn")),
        ] {
            emit_event(&bus, event, data);
        }
        assert_eq!(next(&mut live).await["data"], changed("turn"));
        let mut replayed = open(phone, first["id"].as_str().unwrap()).await.unwrap();
        assert_eq!(next(&mut replayed).await["type"], "connected");
        assert_eq!(next(&mut replayed).await["data"], changed("turn"));

        let third = open(phone, "").await.unwrap();
        let _fourth = open(phone, "").await.unwrap();
        assert_eq!(open(phone, "").await.err(), Some(429));
        drop(third);
        let reopened = async || open(phone, "").await.map_err(|status| status.to_string());
        poll_within(reopened, WAIT_CAP, "a closed socket frees its place")
            .await
            .unwrap();

        sqlx::query("UPDATE mobile_devices SET revoked_at = NOW()")
            .execute(&pool)
            .await
            .unwrap();
        let revoked = std::time::Instant::now();
        assert_eq!(open(phone, "").await.err(), Some(401));
        let closed = async { while let Some(Ok(_)) = live.next().await {} };
        await_within(closed, std::time::Duration::from_secs(60)).await;
        assert!(revoked.elapsed().as_secs() < 60);
        pool.close().await;
        db.drop().await;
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

        for statement in [
            "INSERT INTO agents (id, name) VALUES ('agent', 'agent')",
            "INSERT INTO sessions (session_key, provider, status, agent_id, channel_id, active_turn_nonce)
             VALUES ('key', 'claude', 'idle', 'agent', '42', 'nonce')",
        ] {
            sqlx::query(statement).execute(&writer).await.unwrap();
        }
        let since = "2027-01-02T00:00:00+00:00".to_owned();
        crate::db::dispatched_sessions::recorded_turn::announce_tool_pg(
            &writer,
            ("42", "nonce"),
            "discord:42:43",
            (Some("Bash"), Some(since.clone())),
        )
        .await
        .unwrap();
        assert_eq!(
            next(&mut socket).await["data"]["hint"],
            json!({"agent_id": "agent", "channel_id": "42", "running": true, "session_key": "key",
                   "tool": {"name": "Bash", "started_at": since}})
        );
        for (status, active) in [("turn_active", true), ("idle", false)] {
            sqlx::query("UPDATE sessions SET status = $1, last_heartbeat = NOW()")
                .bind(status)
                .execute(&writer)
                .await
                .unwrap();
            assert_eq!(
                next(&mut socket).await["data"]["hint"],
                json!({"working": active, "session": {"key": "key", "active": active}})
            );
        }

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

    #[tokio::test]
    async fn failed_and_recovered_routine_runs_reach_the_socket_pg() {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let bus = new_broadcast();
        let mut socket = connect(&bus, "").await;
        crate::server::dashboard_events::spawn(&pool, bus);
        assert_resync(&mut socket, "listener_reconnected").await;
        sqlx::query("INSERT INTO routines (id, script_ref, name) VALUES ('routine', 's', 'n')")
            .execute(&pool)
            .await
            .unwrap();

        for (run, outcome, announced) in [
            ("first", "failed", true),
            ("second", "succeeded", true),
            ("third", "succeeded", false),
        ] {
            sqlx::query("INSERT INTO routine_runs (id, routine_id) VALUES ($1, 'routine')")
                .bind(run)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("UPDATE routine_runs SET status = $2 WHERE id = $1")
                .bind(run)
                .bind(outcome)
                .execute(&pool)
                .await
                .unwrap();
            if announced {
                assert_eq!(
                    next(&mut socket).await["data"],
                    json!({"topic": "routine", "id": "routine", "project_id": null,
                           "op": "updated", "revision": null, "hint": null}),
                    "{run}"
                );
            }
        }
        let request = ask(&mut pool.acquire().await.unwrap()).await;
        assert_eq!(next(&mut socket).await["data"]["id"], json!(request));

        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn device_socket_receives_decision_events_only_with_manage_access_pg() {
        use crate::config::MobileAccess;

        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let phone = device(&pool).await;
        let changed = |topic: &str| json!({"topic": topic, "id": topic});
        for access_level in [
            MobileAccess::None,
            MobileAccess::Read,
            MobileAccess::Talk,
            MobileAccess::Manage,
        ] {
            let bus = new_broadcast();
            let mut config = crate::config::Config::default();
            config.mobile.access = access_level;
            let access = DashboardAccess::new(&config)
                .with_devices(DashboardState::new(Some(pool.clone()), Some(7)));
            let app = Router::new()
                .route("/ws", get(ws_handler))
                .with_state((bus.clone(), access.clone()));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("ws://{}/ws", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let open = async |since: &str| {
                let (ticket, _) = access.issue_to_device(phone).unwrap();
                let url = format!("{base}?ticket={ticket}&since={since}");
                let (mut socket, _) = await_within(connect_async(url), WAIT_CAP).await.unwrap();
                assert_eq!(next(&mut socket).await["type"], "connected");
                socket
            };

            let mut live = open("").await;
            emit_event(&bus, "dashboard_changed", changed("agent"));
            let first = next(&mut live).await;
            assert_eq!(first["data"], changed("agent"));
            for (event, data) in [
                ("dashboard_changed", changed("decision")),
                ("dashboard_changed", changed("project_item")),
                ("dispatched_session_update", json!({"cwd": "private"})),
                ("agent_created", json!({})),
                ("dashboard_changed", changed("turn")),
            ] {
                emit_event(&bus, event, data);
            }
            let expected: &[&str] = if access_level == MobileAccess::Manage {
                &["decision", "turn"]
            } else {
                &["turn"]
            };
            for topic in expected {
                assert_eq!(
                    next(&mut live).await["data"],
                    changed(topic),
                    "{access_level:?}"
                );
            }
            let mut replayed = open(first["id"].as_str().unwrap()).await;
            for topic in expected {
                assert_eq!(
                    next(&mut replayed).await["data"],
                    changed(topic),
                    "replay {access_level:?}"
                );
            }
        }
        pool.close().await;
        db.drop().await;
    }
}
