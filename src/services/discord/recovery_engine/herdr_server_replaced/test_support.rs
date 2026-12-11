use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[cfg(any(test, feature = "test-support"))]
use super::{ChannelId, HostedObservation, ProviderKind, canonical_row};
use super::{
    GrantedServer, HerdrLaunchEndpoint, HostedExecution, HostedLocation, HostedState, SharedData,
};
use crate::db::dispatched_sessions::hosted_execution::{
    ExpectedExecution, HostedOwner, ProcessStamp, SourceRef,
};
#[cfg(any(test, feature = "test-support"))]
use crate::services::discord::recovery_engine::herdr_row_end::owner::{
    RowHold, server_replaced_hold,
};
use crate::services::herdr_launch::HerdrLaunchHost;
use crate::services::session_host::ServerWitness;
use crate::services::session_host::autostart::spawn::{Context, scoped_context};

thread_local! {
    /// Runs once where a request takes its claim, as a recovery ending there would.
    pub(super) static BEFORE_CLAIM: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

pub const CHANNEL: u64 = 7_638_200_001;
/// Hex, as launch contexts name their executions.
pub(super) const NONCE: &str = "7638b2000000000000000000000000aa";
pub(super) const LOGICAL: &str = "replaced-server-session";

pub struct Fx {
    db: crate::db::auto_queue::test_support::TestPostgresDb,
    pool: sqlx::PgPool,
    pub shared: Arc<SharedData>,
    #[cfg(any(test, feature = "test-support"))]
    pub home: PathBuf,
    pub(super) runtime_root: String,
    launch: HerdrLaunchEndpoint,
    _dir: Option<tempfile::TempDir>,
    _hosts: crate::config::session_hosts::ForcedSessionHosts,
    _registry: Box<dyn std::any::Any>,
    _context: Box<dyn std::any::Any>,
}

impl Fx {
    pub async fn new(make_shared: fn(Option<sqlx::PgPool>) -> Arc<SharedData>) -> Self {
        Self::on_host(true, make_shared).await
    }

    /// `new` on a host that may start servers (`supported`) or one that never does.
    pub(super) async fn on_host(
        supported: bool,
        make_shared: fn(Option<sqlx::PgPool>) -> Arc<SharedData>,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        std::fs::create_dir_all(home.join(".config/herdr")).unwrap();
        // No binary is found, so a start this test asks for is refused before any spawn.
        let context = Context {
            env: crate::services::session_host::autostart::Environment {
                home: Some(home.clone()),
                path: None,
                excluded: vec![home.clone(), "/opt/homebrew".into(), "/usr/local".into()],
            },
            local_node: Some("node".into()),
            records: None,
            grace_rounds: 0,
            lock_wait: Duration::from_millis(200),
            ready_wait: Duration::from_millis(200),
            supported,
        };
        let mut fx = Self::from_home(home, context, "/fixture/runtime".into(), make_shared).await;
        fx._dir = Some(dir);
        fx
    }

    /// The user_default endpoint of `home`'s default socket, with `context` for any start.
    pub(super) async fn from_home(
        home: PathBuf,
        context: Context,
        runtime_root: String,
        make_shared: fn(Option<sqlx::PgPool>) -> Arc<SharedData>,
    ) -> Self {
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let mut shared = make_shared(Some(pool.clone()));
        Arc::get_mut(&mut shared).unwrap().token_hash = "replaced-token".into();
        let socket = home.join(".config/herdr/herdr.sock");
        let config: crate::config::Config = serde_json::from_value(serde_json::json!({
            "server": {},
            "cluster": {"instance_id": "node"},
            "agents": [{"id": "replaced", "name": "Replaced", "channels": {
                "claude": {"id": CHANNEL.to_string(), "runtime": "tui"}
            }}],
            "session_hosts": {"herdr": {
                "endpoints": {"user": {
                    "mode": "user_default",
                    "execution_node": "node",
                    "socket_path": socket,
                    "herdr_home": "",
                    "herdr_session": "default"
                }},
                "channels": {CHANNEL.to_string(): "user"}
            }}
        }))
        .unwrap();
        let hosts = crate::config::session_hosts::force_config_for_test(&config);
        let boot = crate::config::session_hosts::BootSessionHosts::from_config(&config).unwrap();
        let registry =
            crate::services::session_host::herdr_socket_rig_tests::boot_registry_on_this_thread(
                &boot,
            );
        let context = scoped_context(&socket, context);
        let launch = HerdrLaunchEndpoint {
            execution_node: "node".into(),
            config_key: "user".into(),
            socket_addr: socket.display().to_string(),
            herdr_session: "default".into(),
        };
        Self {
            db,
            pool,
            shared,
            #[cfg(any(test, feature = "test-support"))]
            home,
            runtime_root,
            launch,
            _dir: None,
            _hosts: hosts,
            _registry: Box::new(registry),
            _context: Box::new(context),
        }
    }

    pub fn shared(&self) -> &Arc<SharedData> {
        &self.shared
    }

    pub fn socket_addr(&self) -> String {
        self.launch.socket_addr.clone()
    }

    pub fn socket(&self) -> PathBuf {
        PathBuf::from(&self.launch.socket_addr)
    }

    /// The channel's Bound row on the endpoint's pane.
    pub async fn bound(&self) {
        self.insert(|_| {}).await;
    }

    /// The channel's row: Bound on pane `w1-1` of the endpoint, as `edit` leaves it.
    pub(super) async fn insert(&self, edit: impl FnOnce(&mut HostedExecution)) {
        let channel = CHANNEL.to_string();
        let owner = HostedOwner {
            provider: "claude".into(),
            discord_token_hash: self.shared.token_hash.clone(),
            channel_id: channel.clone(),
            logical_key: LOGICAL.into(),
            owner_node: "node".into(),
            runtime_root: self.runtime_root.clone(),
        };
        let stamp = |pid, start: &str| ProcessStamp {
            pid,
            start: start.into(),
        };
        let mut record = HostedExecution::pending(
            owner.clone(),
            NONCE.into(),
            SourceRef {
                runtime_root: owner.runtime_root.clone(),
                channel: channel.clone(),
                provider: "claude".into(),
                logical_key: owner.logical_key.clone(),
                execution_nonce: NONCE.into(),
                initial_source: None,
                baseline_event_seq: None,
            },
        );
        record.state = HostedState::Bound;
        record.location = Some(HostedLocation {
            host: "herdr".into(),
            execution_node: "node".into(),
            endpoint_config_key: "user".into(),
            socket_addr: self.launch.socket_addr.clone(),
            named_session: "default".into(),
            pane_id: "w1-1".into(),
        });
        record.expected = Some(ExpectedExecution {
            binding_provider: "claude".into(),
            binding_nonce: NONCE.into(),
            root: stamp(10, "darwin:1001.000000"),
            provider_process: stamp(20, "darwin:1002.000000"),
            provenance: "herdr_launch:ppid+env;exec=?".into(),
        });
        edit(&mut record);
        sqlx::query("INSERT INTO sessions (session_key,provider,status,identity_kind,discord_token_hash,channel_id,hosted_execution) VALUES ($1,'claude','idle','discord_channel',$2,$3,$4)")
            .bind(&owner.logical_key).bind(&self.shared.token_hash).bind(channel)
            .bind(serde_json::to_value(record).unwrap())
            .execute(&self.pool).await.unwrap();
    }

    /// The server this test answers as, read by the launch host against a grant naming another.
    pub fn current(&self) -> ServerWitness {
        self.grant(ServerWitness {
            socket: self.socket(),
            pid: 1,
            start: crate::services::session_host::StartIdentity::Darwin {
                seconds: 1,
                micros: 0,
            },
        });
        let host = crate::services::session_host::herdr_endpoints()
            .launch_host()
            .unwrap();
        match host.granted_server(&self.launch, NONCE) {
            GrantedServer::Replaced(server) => server.current,
            other => panic!("the listening socket is no server: {other:?}"),
        }
    }

    pub fn grant(&self, witness: ServerWitness) {
        use crate::services::session_host::policy::permit::grant_for_test;
        let host = crate::services::session_host::herdr_endpoints()
            .launch_host()
            .unwrap();
        host.remember_grant(grant_for_test(&self.launch, NONCE, witness));
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn hold(&self) -> Option<RowHold> {
        let channel = ChannelId::new(CHANNEL);
        server_replaced_hold(&self.shared, &ProviderKind::Claude, channel).await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn row(&self) -> Option<HostedObservation> {
        let channel = ChannelId::new(CHANNEL);
        canonical_row(
            &self.pool,
            &self.shared.token_hash,
            &ProviderKind::Claude,
            channel,
        )
        .await
    }

    pub async fn close(self) {
        self.pool.close().await;
        self.db.drop().await;
    }
}
