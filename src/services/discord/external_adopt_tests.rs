use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Mutex;

use super::*;
use crate::db::dispatched_sessions::hosted_execution::test_support;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::session_host::herdr::contract::ServerWitness;

const NODE: &str = "test-node";
const PARENT: u64 = 826_600;
const THREAD: u64 = 826_601;
const SID: &str = "82650000-0000-4000-8000-000000000061";
const NONCE: &str = "82650000000000000000000000000061";

fn thread(kind: u8, archived: bool) -> Value {
    json!({"id": THREAD.to_string(), "guild_id": "1", "parent_id": PARENT.to_string(),
        "type": kind, "name": "ops", "position": 0, "permission_overwrites": [],
        "thread_metadata": {"archived": archived, "auto_archive_duration": 10080,
            "archive_timestamp": "2026-12-23T00:00:00+00:00", "locked": false}})
}

struct Fixture {
    _root: crate::config::TestRuntimeRootGuard,
    _hosts: crate::config::session_hosts::ForcedSessionHosts,
    db: TestPostgresDb,
    pool: PgPool,
    answer: Arc<Mutex<Value>>,
    place: Place,
    endpoint: HerdrLaunchEndpoint,
    session: ExternalSession,
    children: PathBuf,
}

impl Fixture {
    async fn new() -> Self {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let root = crate::config::runtime_root().unwrap();
        let events = root.join("binding-log");
        let transcript = root.join("projects/work").join(format!("{SID}.jsonl"));
        let children = transcript.with_extension("").join("subagents");
        for dir in [&events, &children] {
            std::fs::create_dir_all(dir).unwrap();
        }
        binding_events::set_test_root(Some(&events));
        std::fs::write(&transcript, "{}\n").unwrap();
        let answer = Arc::new(Mutex::new(thread(11, false)));
        let served = answer.clone();
        let app = axum::Router::new().fallback(move || {
            let body = served.lock().unwrap().clone();
            async move { axum::Json(body) }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = Arc::new(
            poise::serenity_prelude::HttpBuilder::new("test-token")
                .proxy(proxy)
                .ratelimiter_disabled(true)
                .build(),
        );
        let parent = json!({"id": PARENT.to_string(), "guild_id": "1", "type": 0, "name": "ops",
            "position": 0, "permission_overwrites": []});
        let place = Place {
            shared: crate::services::discord::make_shared_data_for_tests(),
            http,
            parent: serde_json::from_value(parent).unwrap(),
            thread: serde_json::from_value(thread(11, false)).unwrap(),
            created: false,
        };
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate_with_max_connections(4).await;
        Self {
            _hosts: crate::config::session_hosts::force_for_test(Some(NODE), &[]),
            db,
            pool,
            answer,
            place,
            endpoint: HerdrLaunchEndpoint {
                execution_node: NODE.into(),
                config_key: "herdr.default".into(),
                socket_addr: "/adk/herdr.sock".into(),
                herdr_session: "agentdesk".into(),
            },
            session: ExternalSession {
                provider: ProviderKind::Claude,
                pane_id: "w1-1".into(),
                witness: ServerWitness {
                    socket: "/adk/herdr.sock".into(),
                    pid: 7,
                    start: crate::services::session_host::StartIdentity::LinuxTicks(1),
                },
                expected: test_support::expected(NONCE, 100),
                provider_session_id: SID.into(),
                transcript,
                cwd: root,
            },
            children,
            _root,
        }
    }

    async fn commit(&self) -> Result<HostedExecution, Refusal> {
        commit(
            &self.pool,
            &self.place,
            &self.endpoint,
            &self.session,
            NONCE,
            None,
        )
        .await
    }

    async fn close(self) {
        self.pool.close().await;
        self.db.drop().await;
    }
}

#[tokio::test]
async fn a_thread_closed_before_the_claim_is_not_adopted_pg() {
    let fixture = Fixture::new().await;
    for (now, code) in [
        (thread(11, true), "thread_closed"),
        (thread(10, false), "not_a_thread"),
    ] {
        *fixture.answer.lock().unwrap() = now;
        assert_eq!(fixture.commit().await.unwrap_err().code, code);
    }
    *fixture.answer.lock().unwrap() = thread(11, false);
    fixture.commit().await.unwrap();
    fixture.close().await;
}

#[tokio::test]
async fn unreadable_children_keep_their_past_output_out_of_the_thread_pg() {
    let fixture = Fixture::new().await;
    let child = fixture.children.join("agent-past.jsonl");
    let row = json!({"type": "assistant", "sessionId": SID, "isSidechain": true});
    std::fs::write(&child, format!("{row}\n")).unwrap();
    let mode = |path: &PathBuf, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    for (path, readable) in [(&fixture.children, 0o755), (&child, 0o644)] {
        mode(path, 0o000);
        let refused = fixture.commit().await;
        mode(path, readable);
        assert_eq!(refused.unwrap_err().code, "children_unreadable");
    }
    let record = fixture.commit().await.unwrap();
    let pinned = &record.external().unwrap().children;
    assert_eq!(pinned.len(), 1);
    assert_eq!(
        pinned[0].delivery_start,
        std::fs::metadata(&child).unwrap().len()
    );
    fixture.close().await;
}
