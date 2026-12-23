//! Typed create effect. The launch owner keeps its Pending row, permits and pane projection, and
//! reads the host's original reply from the outcome. tmux launches exist on unix only.
#[cfg(unix)]
use std::process::Output;

use super::HostKind;
#[cfg(unix)]
use crate::domain::session_identity::managed::ManagedIdentity;
#[cfg(unix)]
use crate::services::agy_acp::relay::launch::{CreateView, RelayLaunch};
#[cfg(unix)]
use crate::services::herdr_launch::HerdrPlacement;
use crate::services::herdr_launch::clear_epoch::EffectPermit;
use crate::services::herdr_launch::policy::UserDefaultCreateRequest;
use crate::services::herdr_launch::{HerdrCreateOutcome, HerdrLaunchHost};

const KIND_MISMATCH: &str = "host create target kind mismatch";

#[cfg(unix)]
pub(super) enum TmuxPlace<'a> {
    NewSession(&'a ManagedIdentity),
    /// The session's dead pane, started again in place; a live pane is refused.
    DeadPane,
}

#[cfg(unix)]
pub(super) struct TmuxCreate<'a> {
    pub(super) session: &'a str,
    pub(super) working_dir: Option<&'a str>,
    pub(super) command: &'a str,
    pub(super) place: TmuxPlace<'a>,
}

pub(super) enum Request<'a> {
    #[cfg(unix)]
    Tmux(TmuxCreate<'a>),
    HerdrUserDefault(&'a dyn HerdrLaunchHost, &'a UserDefaultCreateRequest),
    /// A recorded relay's create, admitted against its plan before the inner create is sent.
    #[cfg(unix)]
    Recorded(&'a RelayLaunch, Box<Request<'a>>),
}

/// A prepared launch its owner already admitted. Only the tmux adapter builds the tmux forms; a
/// Herdr form borrows the launch's clear-epoch effect permit, so it is held until the create ends.
pub struct HostCreate<'a>(pub(super) Request<'a>);

impl<'a> HostCreate<'a> {
    #[cfg(any(test, feature = "test-support"))]
    pub fn herdr_for_test(
        host: &'a dyn HerdrLaunchHost,
        request: &'a UserDefaultCreateRequest,
        _held: &'a EffectPermit,
    ) -> Self {
        Self::herdr_user_default(host, request, _held)
    }

    pub(crate) fn herdr_user_default(
        host: &'a dyn HerdrLaunchHost,
        request: &'a UserDefaultCreateRequest,
        _held: &'a EffectPermit,
    ) -> Self {
        Self(Request::HerdrUserDefault(host, request))
    }

    /// The create starts `relay`'s pane command: only the planned server, endpoint, owner's
    /// workspace and relay command pass; a host without recorded stdio sends nothing.
    #[cfg(unix)]
    pub fn recorded(self, relay: &'a RelayLaunch) -> Self {
        Self(Request::Recorded(relay, Box::new(self.0)))
    }
}

/// What the host did with a create. A reply is never a bound source; the owner records the pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HostCreation {
    /// Nothing reached the host.
    NotSent(String),
    /// The tmux session or Herdr pane the prepared command was started in.
    Created(String),
    /// The host may have acted without a usable confirmation; nothing is resent.
    Indeterminate(String),
}

enum Evidence {
    #[cfg(unix)]
    Output(Result<Output, String>),
    Herdr(HerdrCreateOutcome),
}

pub struct CreateOutcome {
    pub(crate) creation: HostCreation,
    evidence: Evidence,
}

impl CreateOutcome {
    #[cfg(unix)]
    fn output(session: &str, result: Result<Output, String>) -> Self {
        let creation = match &result {
            Ok(output) if output.status.success() => HostCreation::Created(session.to_owned()),
            Ok(output) => HostCreation::Indeterminate(
                String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            ),
            Err(error) => HostCreation::Indeterminate(error.clone()),
        };
        Self {
            creation,
            evidence: Evidence::Output(result),
        }
    }

    fn herdr(reply: HerdrCreateOutcome) -> Self {
        let creation = match &reply {
            HerdrCreateOutcome::Created { pane_id } if !pane_id.trim().is_empty() => {
                HostCreation::Created(pane_id.clone())
            }
            HerdrCreateOutcome::Created { .. } => {
                HostCreation::Indeterminate("create reply named no pane".into())
            }
            HerdrCreateOutcome::NotSent(detail) => HostCreation::NotSent(detail.clone()),
            HerdrCreateOutcome::Indeterminate(detail) => {
                HostCreation::Indeterminate(detail.clone())
            }
            HerdrCreateOutcome::CreatedWithoutCommand { pane_id, detail }
            | HerdrCreateOutcome::CreatedUnconfirmed { pane_id, detail } => {
                HostCreation::Indeterminate(format!("pane {pane_id}: {detail}"))
            }
        };
        Self {
            creation,
            evidence: Evidence::Herdr(reply),
        }
    }

    fn mismatch(evidence: Evidence) -> Self {
        Self {
            creation: HostCreation::NotSent(KIND_MISMATCH.into()),
            evidence,
        }
    }

    /// tmux's raw result, so the launch keeps its exit status and stderr handling.
    #[cfg(unix)]
    pub(crate) fn into_output(self) -> Result<Output, String> {
        match self.evidence {
            Evidence::Output(output) => output,
            Evidence::Herdr(_) => {
                Err("host create evidence does not contain command output".into())
            }
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn into_herdr_for_test(self) -> HerdrCreateOutcome {
        self.into_herdr()
    }

    /// Herdr's own reply, including an unconfirmed pane the launch still records.
    pub(crate) fn into_herdr(self) -> HerdrCreateOutcome {
        match self.evidence {
            Evidence::Herdr(reply) => reply,
            // A reply of another host proves nothing was left unsent, so no Pending is retired on it.
            #[cfg(unix)]
            Evidence::Output(_) => {
                HerdrCreateOutcome::Indeterminate("host create evidence is not Herdr".into())
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! { static IN_PORT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

/// Whether this thread is inside the create port, for a fake host to tell a bypassing caller.
#[cfg(any(test, feature = "test-support"))]
pub fn create_in_effect() -> bool {
    IN_PORT.get()
}

pub(super) fn create(kind: HostKind, request: HostCreate<'_>) -> CreateOutcome {
    #[cfg(any(test, feature = "test-support"))]
    let entered = IN_PORT.replace(true);
    let outcome = match (kind, request.0) {
        #[cfg(unix)]
        (HostKind::Tmux, Request::Tmux(request)) => {
            CreateOutcome::output(request.session, super::tmux_host::create(&request))
        }
        (HostKind::Herdr, Request::HerdrUserDefault(host, request)) => {
            CreateOutcome::herdr(host.create_user_default(request))
        }
        #[cfg(unix)]
        (kind, Request::Recorded(relay, inner)) => match admit_recorded(kind, relay, &inner) {
            Ok(()) => create(kind, HostCreate(*inner)),
            Err(detail) => CreateOutcome::herdr(HerdrCreateOutcome::NotSent(detail)),
        },
        (_, Request::HerdrUserDefault(..)) => CreateOutcome::mismatch(Evidence::Herdr(
            HerdrCreateOutcome::NotSent(KIND_MISMATCH.into()),
        )),
        #[cfg(unix)]
        _ => CreateOutcome::mismatch(Evidence::Output(Err(KIND_MISMATCH.into()))),
    };
    #[cfg(any(test, feature = "test-support"))]
    IN_PORT.set(entered);
    tracing::debug!(?kind, creation = ?outcome.creation, "host create effect");
    outcome
}

/// Only a Herdr create carries recorded stdio; tmux and the direct child have no relay pane.
#[cfg(unix)]
fn admit_recorded(kind: HostKind, relay: &RelayLaunch, inner: &Request<'_>) -> Result<(), String> {
    let view = match inner {
        Request::HerdrUserDefault(_, request) if request.placement == HerdrPlacement::Workspace => {
            CreateView {
                endpoint: &request.endpoint,
                label: &request.label,
                nonce: &request.nonce,
                cwd: &request.cwd,
                command: &request.command,
                witness: request.permit.witness(),
            }
        }
        _ => return Err(KIND_MISMATCH.into()),
    };
    if kind != HostKind::Herdr {
        return Err(KIND_MISMATCH.into());
    }
    relay.admit(view)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::db::dispatched_sessions::hosted_execution::{
        ExpectedExecution, test_support::owner,
    };
    use crate::services::herdr_launch::{EvidenceProbe, HerdrLaunchEndpoint, clear_epoch};
    use crate::services::session_host::{
        EvidenceGap, InteractiveSessionHost, ServerWitness, TmuxHost, host_for,
    };

    fn fixture_permit(
        endpoint: &HerdrLaunchEndpoint,
        pid: u32,
    ) -> crate::services::session_host::policy::permit::CreatePermit {
        let witness = crate::services::herdr_launch::policy::fixture::witness(endpoint, pid);
        crate::services::session_host::policy::permit::create_for_test(endpoint.clone(), witness)
    }

    struct Replying(
        HerdrCreateOutcome,
        Mutex<Vec<(UserDefaultCreateRequest, bool)>>,
        crate::services::herdr_launch::policy::fixture::Grants,
    );

    impl HerdrLaunchHost for Replying {
        fn create_permit<'a>(
            &'a self,
            endpoint: &'a HerdrLaunchEndpoint,
        ) -> crate::services::herdr_launch::policy::PermitFuture<'a> {
            crate::services::herdr_launch::policy::fixture::permit(endpoint, 1)
        }
        fn current_witness(&self, endpoint: &HerdrLaunchEndpoint) -> Result<ServerWitness, String> {
            Ok(crate::services::herdr_launch::policy::fixture::witness(
                endpoint, 1,
            ))
        }
        fn grants(&self) -> &dyn crate::services::herdr_launch::policy::LaunchGrantStore {
            &self.2
        }
        fn create_user_default(&self, request: &UserDefaultCreateRequest) -> HerdrCreateOutcome {
            let seen = (request.clone(), create_in_effect());
            self.1.lock().unwrap().push(seen);
            self.0.clone()
        }
        fn launch_evidence(&self, _: &EvidenceProbe) -> Result<ExpectedExecution, EvidenceGap> {
            Err(EvidenceGap::UnknownEndpoint)
        }
    }

    // One admitted request reaches the Herdr host once and unchanged, every reply keeps its own
    // meaning for the launch, and a host of another kind sends nothing.
    #[test]
    fn herdr_create_sends_the_admitted_request_once_and_keeps_every_reply_distinct() {
        let launching = clear_epoch::Launching::for_launch(&owner("1479671299260000004")).unwrap();
        let permit = launching
            .scope()
            .check_epoch()
            .unwrap()
            .begin_effect()
            .unwrap();
        let endpoint = HerdrLaunchEndpoint {
            execution_node: "test-node".into(),
            config_key: "herdr.default".into(),
            socket_addr: "/adk/herdr.sock".into(),
            herdr_session: "agentdesk".into(),
        };
        let request = UserDefaultCreateRequest {
            placement: crate::services::herdr_launch::HerdrPlacement::Workspace,
            endpoint: endpoint.clone(),
            label: "AgentDesk-claude-hosted".into(),
            nonce: "0123456789abcdef0123456789abcdef".into(),
            cwd: "/tmp".into(),
            command: "bash launch.sh".into(),
            permit: fixture_permit(&endpoint, 1),
        };
        let pane = |pane_id: &str| HerdrCreateOutcome::Created {
            pane_id: pane_id.into(),
        };
        let unconfirmed = HerdrCreateOutcome::CreatedUnconfirmed {
            pane_id: "w1:p1".into(),
            detail: "command input lost".into(),
        };
        let uncertain = |detail: &str| HostCreation::Indeterminate(detail.into());
        let cases = [
            (pane("w1:p1"), HostCreation::Created("w1:p1".into())),
            (pane(" "), uncertain("create reply named no pane")),
            (unconfirmed, uncertain("pane w1:p1: command input lost")),
            (
                HerdrCreateOutcome::Indeterminate("reply EOF".into()),
                uncertain("reply EOF"),
            ),
            (
                HerdrCreateOutcome::NotSent("refused".into()),
                HostCreation::NotSent("refused".into()),
            ),
        ];
        for (reply, creation) in cases {
            let host = Replying(reply.clone(), Mutex::default(), Default::default());
            let herdr = host_for(HostKind::Herdr);
            let outcome = herdr.create(HostCreate::herdr_user_default(&host, &request, &permit));
            assert_eq!(outcome.creation, creation, "{reply:?}");
            assert_eq!(outcome.into_herdr(), reply);
            assert_eq!(
                *host.1.lock().unwrap(),
                [(request.clone(), true)],
                "{reply:?}"
            );

            let other = TmuxHost.create(HostCreate::herdr_user_default(&host, &request, &permit));
            assert_eq!(other.creation, HostCreation::NotSent(KIND_MISMATCH.into()));
            assert_eq!(
                other.into_herdr(),
                HerdrCreateOutcome::NotSent(KIND_MISMATCH.into())
            );
            assert_eq!(
                host.1.lock().unwrap().len(),
                1,
                "{reply:?}: a tmux host sent it"
            );
        }
        assert!(!create_in_effect());
    }
    #[cfg(unix)]
    mod recorded_relay {
        use std::path::Path;
        use std::sync::{Arc, Mutex};

        use super::*;
        use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
        use crate::db::dispatched_sessions::hosted_execution::{HostedOwner, HostedState};
        use crate::services::agy_acp::lifecycle_tests::fake_launch;
        use crate::services::agy_acp::plan::RecordedStdio;

        const CHANNEL: &str = "1479671299260000005";

        fn endpoint() -> HerdrLaunchEndpoint {
            HerdrLaunchEndpoint {
                execution_node: "test-node".into(),
                config_key: "herdr.default".into(),
                socket_addr: "/adk/herdr.sock".into(),
                herdr_session: "agentdesk".into(),
            }
        }

        fn prepared(dir: &Path) -> RelayLaunch {
            planned(
                dir,
                owner(CHANNEL),
                SessionIdentityKind::DiscordChannel,
                endpoint(),
            )
        }

        fn planned(
            dir: &Path,
            owner: HostedOwner,
            identity: SessionIdentityKind,
            endpoint: HerdrLaunchEndpoint,
        ) -> RelayLaunch {
            let plan = RecordedStdio {
                logical_channel: owner.channel_id.parse().unwrap(),
                endpoint: endpoint.clone(),
                owner,
                identity,
                execution_nonce: uuid::Uuid::new_v4(),
                witness: crate::services::herdr_launch::policy::fixture::witness(&endpoint, 1),
            };
            let provider = fake_launch(dir, "pane");
            let entry = Path::new("/adk/bin/agentdesk");
            RelayLaunch::prepare(&dir.join("relays"), plan, &provider, "cfg".into(), entry).unwrap()
        }

        fn request(relay: &RelayLaunch) -> UserDefaultCreateRequest {
            UserDefaultCreateRequest {
                placement: crate::services::herdr_launch::HerdrPlacement::Workspace,
                endpoint: endpoint(),
                label: owner(CHANNEL).logical_key,
                nonce: relay.plan().nonce(),
                cwd: relay.cwd().into(),
                command: relay.command().into(),
                permit: fixture_permit(&endpoint(), 1),
            }
        }

        fn create(
            on: &dyn InteractiveSessionHost,
            host: &dyn HerdrLaunchHost,
            request: &UserDefaultCreateRequest,
            relay: &RelayLaunch,
        ) -> HostCreation {
            let launching = clear_epoch::Launching::for_launch(&owner(CHANNEL)).unwrap();
            let checked = launching.scope().check_epoch().unwrap();
            let permit = checked.begin_effect().unwrap();
            let create = HostCreate::herdr_user_default(host, request, &permit).recorded(relay);
            on.create(create).creation
        }

        // The Herdr launch acts only for the owner, row kind and endpoint the relay plan names:
        // any other is refused before a row read, a Pending or a create.
        #[tokio::test]
        async fn a_relay_plan_for_another_owner_kind_or_endpoint_is_refused_before_any_io() {
            use crate::services::herdr_launch::{
                HerdrLaunch, HerdrLaunchCommand, HerdrLaunchError, RELAY_PLAN_DIFFERS,
                launch_herdr_session_as,
            };
            use SessionIdentityKind::{DiscordChannel, ScheduledSnapshot};
            let _root = crate::config::TestRuntimeRootGuard::new();
            let pool = sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://127.0.0.1:1/unused")
                .unwrap();
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let mut other = owner(CHANNEL);
            other.logical_key = "AgentDesk-claude-other".into();
            let mut elsewhere = endpoint();
            elsewhere.socket_addr = "/adk/other.sock".into();
            let cases = [
                (other, DiscordChannel, endpoint()),
                (owner(CHANNEL), ScheduledSnapshot, endpoint()),
                (owner(CHANNEL), DiscordChannel, elsewhere),
            ];
            for (owner, identity, planned_at) in cases {
                let relay = planned(tmp.path(), owner, identity, planned_at);
                let host = Arc::new(Replying(
                    HerdrCreateOutcome::NotSent("unused".into()),
                    Mutex::default(),
                    Default::default(),
                ));
                let launch = HerdrLaunch {
                    child: None,
                    endpoint: Some(endpoint()),
                    owner: super::owner(CHANNEL),
                    channel_id: None,
                    expected_native_session_id: None,
                    resume: false,
                    resume_start: None,
                    provider_root: None,
                };
                let command = |_: &_| -> Result<HerdrLaunchCommand, String> {
                    panic!("prepared for a refused relay plan")
                };
                let authority = (DiscordChannel, Some(Arc::new(relay)));
                let launched =
                    launch_herdr_session_as(&pool, launch, authority, command, host.clone());
                let refused = HerdrLaunchError::Unsupported(RELAY_PLAN_DIFFERS);
                assert_eq!(launched.await, Err(refused));
                assert!(host.1.lock().unwrap().is_empty());
            }
        }

        // A relay plan never takes over another execution's pane awaiting evidence, while the
        // channel entry still reads its DiscordChannel row and probes that pane.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_relay_plan_never_probes_another_executions_pending_pane_pg() {
            use crate::services::herdr_launch::{
                HerdrLaunch, HerdrLaunchCommand, HerdrLaunchError, HerdrLaunchOutcome,
                launch_herdr_session, launch_herdr_session_as,
            };
            let _root = crate::config::TestRuntimeRootGuard::new();
            let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, identity_kind,
                                       discord_token_hash, channel_id)
                 VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3)",
            )
            .bind("claude/discord_0123456789abcdef/test-node:AgentDesk-claude-hosted")
            .bind(&owner(CHANNEL).discord_token_hash)
            .bind(CHANNEL)
            .execute(&pool)
            .await
            .unwrap();
            let stored = || async {
                sqlx::query_scalar::<_, serde_json::Value>(
                    "SELECT hosted_execution FROM sessions WHERE channel_id = $1",
                )
                .bind(CHANNEL)
                .fetch_one(&pool)
                .await
                .unwrap()
            };
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let host = Arc::new(Replying(
                HerdrCreateOutcome::Created {
                    pane_id: "pane-a".into(),
                },
                Mutex::default(),
                Default::default(),
            ));
            let launch = || HerdrLaunch {
                child: None,
                endpoint: Some(endpoint()),
                owner: owner(CHANNEL),
                channel_id: None,
                expected_native_session_id: None,
                resume: false,
                resume_start: None,
                provider_root: None,
            };
            let first = Arc::new(prepared(tmp.path()));
            let launched = launch_herdr_session_as(
                &pool,
                launch(),
                (SessionIdentityKind::DiscordChannel, Some(first.clone())),
                |_| {
                    Ok(HerdrLaunchCommand {
                        cwd: first.cwd().into(),
                        command: first.command().into(),
                    })
                },
                host.clone(),
            )
            .await;
            let Ok(HerdrLaunchOutcome::Launched {
                execution_nonce,
                evidence: Err(_),
                ..
            }) = launched
            else {
                panic!("the first create must leave a pane awaiting evidence: {launched:?}");
            };
            assert_eq!(execution_nonce, first.plan().nonce());
            let before = stored().await;
            let command = |_: &_| -> Result<HerdrLaunchCommand, String> {
                panic!("an occupied row prepares nothing")
            };
            let as_relay = (
                SessionIdentityKind::DiscordChannel,
                Some(Arc::new(prepared(tmp.path()))),
            );
            let held = launch_herdr_session_as(&pool, launch(), as_relay, command, host.clone());
            let occupied = HerdrLaunchError::Occupied(Some(HostedState::Pending));
            assert_eq!(held.await, Err(occupied));
            assert_eq!(stored().await, before);
            let probed = launch_herdr_session(&pool, launch(), command, host.clone()).await;
            // Reaching the pane's evidence probe proves the DiscordChannel row was read; another
            // row kind would find no row.
            let reached = matches!(probed, Err(HerdrLaunchError::Evidence(_)));
            assert!(reached, "the channel entry reads its own row: {probed:?}");
            assert_eq!(stored().await, before);
            assert_eq!(host.1.lock().unwrap().len(), 1);
            pool.close().await;
            db.drop().await;
        }

        #[test]
        fn a_relay_create_naming_another_server_owner_or_host_never_reaches_the_host() {
            let _root = crate::config::TestRuntimeRootGuard::new();
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let relay = prepared(tmp.path());
            let reply = HerdrCreateOutcome::Created {
                pane_id: "w1:p1".into(),
            };
            let host = Replying(reply, Mutex::default(), Default::default());
            let planned = request(&relay);
            let other_server = UserDefaultCreateRequest {
                permit: fixture_permit(&planned.endpoint, 2),
                ..planned.clone()
            };
            let other_owner = UserDefaultCreateRequest {
                label: "AgentDesk-claude-other".into(),
                ..planned.clone()
            };
            let other_execution = UserDefaultCreateRequest {
                nonce: uuid::Uuid::new_v4().simple().to_string(),
                ..planned.clone()
            };
            let other_placement = UserDefaultCreateRequest {
                placement: HerdrPlacement::ParentTab {
                    workspace_id: "w1".into(),
                    parent: crate::services::herdr_launch::policy::ParentExecutionIdentity {
                        pane: "w1:p1".into(),
                        provider: "claude".into(),
                        nonce: planned.nonce.clone(),
                        root: (1, "a".into()),
                        process: (2, "b".into()),
                    },
                },
                ..planned.clone()
            };
            let herdr = host_for(HostKind::Herdr);
            for request in [&other_server, &other_owner, &other_placement] {
                let created = create(herdr, &host, request, &relay);
                assert!(matches!(created, HostCreation::NotSent(_)), "{request:?}");
            }
            assert_eq!(
                create(herdr, &host, &other_execution, &relay),
                HostCreation::NotSent("relay create nonce differs from the plan".into())
            );
            let tmux = create(&TmuxHost, &host, &planned, &relay);
            assert_eq!(tmux, HostCreation::NotSent(KIND_MISMATCH.into()));
            assert!(host.1.lock().unwrap().is_empty());
            let created = create(herdr, &host, &planned, &relay);
            assert_eq!(created, HostCreation::Created("w1:p1".into()));
            assert_eq!(*host.1.lock().unwrap(), [(planned, true)]);
        }
    }
}
