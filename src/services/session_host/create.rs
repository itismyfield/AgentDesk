//! Typed create effect. The launch owner keeps its Pending row, permits and pane projection, and
//! reads the host's original reply from the outcome. tmux launches exist on unix only.
#[cfg(unix)]
use std::process::Output;

use super::HostKind;
#[cfg(unix)]
use crate::domain::session_identity::managed::ManagedIdentity;
#[cfg(unix)]
use crate::services::agy_acp::relay::launch::{CreateView, RelayLaunch};
use crate::services::herdr_launch::clear_epoch::EffectPermit;
use crate::services::herdr_launch::policy::UserDefaultCreateRequest;
use crate::services::herdr_launch::{HerdrCreateOutcome, HerdrCreateRequest, HerdrLaunchHost};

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
    Herdr(&'a dyn HerdrLaunchHost, &'a HerdrCreateRequest),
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
        request: &'a HerdrCreateRequest,
        _held: &'a EffectPermit,
    ) -> Self {
        Self::herdr(host, request, _held)
    }

    pub(crate) fn herdr(
        host: &'a dyn HerdrLaunchHost,
        request: &'a HerdrCreateRequest,
        _held: &'a EffectPermit,
    ) -> Self {
        Self(Request::Herdr(host, request))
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
            HerdrCreateOutcome::CreatedUnconfirmed { pane_id, detail } => {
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
        (HostKind::Herdr, Request::Herdr(host, request)) => {
            CreateOutcome::herdr(host.create(request))
        }
        (HostKind::Herdr, Request::HerdrUserDefault(host, request)) => {
            CreateOutcome::herdr(host.create_user_default(request))
        }
        #[cfg(unix)]
        (kind, Request::Recorded(relay, inner)) => match admit_recorded(kind, relay, &inner) {
            Ok(()) => create(kind, HostCreate(*inner)),
            Err(detail) => CreateOutcome::herdr(HerdrCreateOutcome::NotSent(detail)),
        },
        (_, Request::Herdr(..) | Request::HerdrUserDefault(..)) => CreateOutcome::mismatch(
            Evidence::Herdr(HerdrCreateOutcome::NotSent(KIND_MISMATCH.into())),
        ),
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
        Request::Herdr(_, request) => CreateView {
            endpoint: &request.endpoint,
            label: &request.label,
            cwd: &request.cwd,
            command: &request.command,
            witness: &request.restore_off_witness,
        },
        Request::HerdrUserDefault(_, request) => CreateView {
            endpoint: &request.endpoint,
            label: &request.label,
            cwd: &request.cwd,
            command: &request.command,
            witness: request.permit.witness(),
        },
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
        EvidenceGap, InteractiveSessionHost, RestoreResume, ServerWitness, TmuxHost, host_for,
    };

    struct Replying(HerdrCreateOutcome, Mutex<Vec<(HerdrCreateRequest, bool)>>);

    impl HerdrLaunchHost for Replying {
        fn mode(&self, _: &HerdrLaunchEndpoint) -> crate::config::session_hosts::EndpointMode {
            crate::config::session_hosts::EndpointMode::LegacyDedicated
        }
        fn restore_resume(&self, _: &HerdrLaunchEndpoint) -> RestoreResume {
            RestoreResume::Off {
                witness: ServerWitness::for_test(1),
            }
        }
        fn create(&self, request: &HerdrCreateRequest) -> HerdrCreateOutcome {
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
        let launching = clear_epoch::Launching::for_launch(&owner("1479671301387059404")).unwrap();
        let permit = launching
            .scope()
            .check_epoch()
            .unwrap()
            .begin_effect()
            .unwrap();
        let request = HerdrCreateRequest {
            endpoint: HerdrLaunchEndpoint {
                execution_node: "test-node".into(),
                config_key: "herdr.default".into(),
                socket_addr: "/adk/herdr.sock".into(),
                herdr_session: "agentdesk".into(),
            },
            label: "AgentDesk-claude-hosted#n1".into(),
            cwd: "/tmp".into(),
            command: "bash launch.sh".into(),
            restore_off_witness: ServerWitness::for_test(1),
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
            let host = Replying(reply.clone(), Mutex::default());
            let herdr = host_for(HostKind::Herdr);
            let outcome = herdr.create(HostCreate::herdr(&host, &request, &permit));
            assert_eq!(outcome.creation, creation, "{reply:?}");
            assert_eq!(outcome.into_herdr(), reply);
            assert_eq!(
                *host.1.lock().unwrap(),
                [(request.clone(), true)],
                "{reply:?}"
            );

            let other = TmuxHost.create(HostCreate::herdr(&host, &request, &permit));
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
    // ② #8339 S1b: a recorded relay's create reaches only the planned server for the planned
    // owner; the relay it starts serves only its own execution and outlives AgentDesk's client.
    #[cfg(unix)]
    mod recorded_relay {
        use std::path::Path;
        use std::sync::{Arc, Mutex};

        use super::*;
        use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
        use crate::db::dispatched_sessions::hosted_execution::test_support::{location, pending};
        use crate::db::dispatched_sessions::hosted_execution::{HostedOwner, HostedState};
        use crate::services::agy_acp::lifecycle_tests::{alive, fake_launch, pid_file};
        use crate::services::agy_acp::plan::RecordedStdio;
        use crate::services::agy_acp::relay::Controller;
        use crate::services::agy_acp::relay::launch::serve;
        use crate::services::herdr_launch::workspace_marker;
        use crate::test_support::wait::WAIT_CAP;

        type Served = tokio::task::JoinHandle<std::io::Result<()>>;

        /// A pane that runs its command: the relay entry with the spec the command names.
        struct Pane(tokio::runtime::Handle, Mutex<Option<Served>>);

        impl HerdrLaunchHost for Pane {
            fn mode(&self, _: &HerdrLaunchEndpoint) -> crate::config::session_hosts::EndpointMode {
                crate::config::session_hosts::EndpointMode::LegacyDedicated
            }
            fn restore_resume(&self, _: &HerdrLaunchEndpoint) -> RestoreResume {
                RestoreResume::On
            }
            fn create(&self, request: &HerdrCreateRequest) -> HerdrCreateOutcome {
                let quoted = request.command.split('\'').skip(1).step_by(2);
                let spec = quoted.into_iter().find(|word| word.ends_with("/spec.json"));
                let spec = spec.unwrap().to_owned();
                let served = self.0.spawn(async move { serve(Path::new(&spec)).await });
                *self.1.lock().unwrap() = Some(served);
                HerdrCreateOutcome::Created {
                    pane_id: "w1:p1".into(),
                }
            }
            fn launch_evidence(&self, _: &EvidenceProbe) -> Result<ExpectedExecution, EvidenceGap> {
                Err(EvidenceGap::UnknownEndpoint)
            }
        }

        const CHANNEL: &str = "1479671301387059405";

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
                endpoint,
                owner,
                identity,
                execution_nonce: uuid::Uuid::new_v4(),
                witness: ServerWitness::for_test(1),
            };
            let provider = fake_launch(dir, "pane");
            let entry = Path::new("/adk/bin/agentdesk");
            RelayLaunch::prepare(&dir.join("relays"), plan, &provider, "cfg".into(), entry).unwrap()
        }

        fn request(relay: &RelayLaunch) -> HerdrCreateRequest {
            HerdrCreateRequest {
                endpoint: endpoint(),
                label: workspace_marker(&owner(CHANNEL).logical_key, &relay.plan().nonce()),
                cwd: relay.cwd().into(),
                command: relay.command().into(),
                restore_off_witness: ServerWitness::for_test(1),
            }
        }

        fn create(
            on: &dyn InteractiveSessionHost,
            host: &dyn HerdrLaunchHost,
            request: &HerdrCreateRequest,
            relay: &RelayLaunch,
        ) -> HostCreation {
            let launching = clear_epoch::Launching::for_launch(&owner(CHANNEL)).unwrap();
            let checked = launching.scope().check_epoch().unwrap();
            let permit = checked.begin_effect().unwrap();
            let create = HostCreate::herdr(host, request, &permit).recorded(relay);
            on.create(create).creation
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn a_relay_launch_attaches_its_own_execution_and_outlives_its_client() {
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let relay = prepared(tmp.path());
            let pane = Pane(tokio::runtime::Handle::current(), Mutex::default());
            let herdr = host_for(HostKind::Herdr);
            let created = create(herdr, &pane, &request(&relay), &relay);
            assert_eq!(created, HostCreation::Created("w1:p1".into()));
            assert_eq!(relay.header().execution_nonce, relay.plan().execution_nonce);
            let first = relay.attach(WAIT_CAP).await.unwrap();
            let pid = pid_file(tmp.path(), "pane.log.pid");
            drop(first);
            // AgentDesk's side is gone; the relay still serves this execution and agy still runs.
            let again = relay.attach(WAIT_CAP).await.unwrap();
            assert!(again.barrier().start > 0);
            assert!(alive(pid));
            let mut foreign = relay.header().clone();
            foreign.execution_nonce = uuid::Uuid::new_v4();
            assert!(Controller::attach(relay.dir(), &foreign).await.is_err());
            let served = pane.1.lock().unwrap().take().unwrap();
            assert!(!served.is_finished());
            drop(again);
            assert_eq!(unsafe { libc::kill(-(pid as i32), libc::SIGKILL) }, 0);
            tokio::time::timeout(WAIT_CAP, served)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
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
                ));
                let launch = HerdrLaunch {
                    endpoint: Some(endpoint()),
                    owner: super::owner(CHANNEL),
                    channel_id: None,
                    expected_native_session_id: None,
                    resume: false,
                    resume_start: None,
                    provider_root: None,
                    takeover_ended: |_, _, _| {},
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

        // ② A relay plan never takes over another execution's pane awaiting evidence: the
        // launch is held and that row stays as it was. ① The channel entry still reads the
        // DiscordChannel row and probes that pane, as before the relay existed.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_relay_plan_never_probes_another_executions_pending_pane_pg() {
            use crate::services::herdr_launch::{
                HerdrLaunch, HerdrLaunchCommand, HerdrLaunchError, launch_herdr_session,
                launch_herdr_session_as,
            };
            let _root = crate::config::TestRuntimeRootGuard::new();
            let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            let mut waiting = pending(&owner(CHANNEL), "nonce-a");
            waiting.location = Some(location("pane-a"));
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, identity_kind,
                                       discord_token_hash, channel_id, hosted_execution)
                 VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3, $4)",
            )
            .bind("claude/discord_0123456789abcdef/test-node:AgentDesk-claude-hosted")
            .bind(&owner(CHANNEL).discord_token_hash)
            .bind(CHANNEL)
            .bind(serde_json::to_value(&waiting).unwrap())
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
            let before = stored().await;
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let relay = prepared(tmp.path());
            let host = Arc::new(Replying(
                HerdrCreateOutcome::NotSent("unused".into()),
                Mutex::default(),
            ));
            let launch = || HerdrLaunch {
                endpoint: Some(endpoint()),
                owner: owner(CHANNEL),
                channel_id: None,
                expected_native_session_id: None,
                resume: false,
                resume_start: None,
                provider_root: None,
                takeover_ended: |_, _, _| {},
            };
            let command = |_: &_| -> Result<HerdrLaunchCommand, String> {
                panic!("an occupied row prepares nothing")
            };
            let as_relay = (SessionIdentityKind::DiscordChannel, Some(Arc::new(relay)));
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
            assert!(host.1.lock().unwrap().is_empty());
        }

        #[test]
        fn a_relay_create_naming_another_server_owner_or_host_never_reaches_the_host() {
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let relay = prepared(tmp.path());
            let reply = HerdrCreateOutcome::Created {
                pane_id: "w1:p1".into(),
            };
            let host = Replying(reply, Mutex::default());
            let planned = request(&relay);
            let other_server = HerdrCreateRequest {
                restore_off_witness: ServerWitness::for_test(2),
                ..planned.clone()
            };
            let other_owner = HerdrCreateRequest {
                label: workspace_marker("AgentDesk-claude-other", &relay.plan().nonce()),
                ..planned.clone()
            };
            let herdr = host_for(HostKind::Herdr);
            for request in [&other_server, &other_owner] {
                let created = create(herdr, &host, request, &relay);
                assert!(matches!(created, HostCreation::NotSent(_)), "{request:?}");
            }
            let tmux = create(&TmuxHost, &host, &planned, &relay);
            assert_eq!(tmux, HostCreation::NotSent(KIND_MISMATCH.into()));
            assert!(host.1.lock().unwrap().is_empty());
            let created = create(herdr, &host, &planned, &relay);
            assert_eq!(created, HostCreation::Created("w1:p1".into()));
            assert_eq!(*host.1.lock().unwrap(), [(planned, true)]);
        }
    }
}
