use super::*;
use crate::config::session_hosts::EndpointMode;
use crate::services::claude_tui::host_input::{SpyGuard, SpyState};
use crate::services::herdr_launch::policy::UserDefaultCreateRequest;
use crate::services::session_host::herdr::policy::{
    ConfigChecker, PeerSource, ProofCache, Unverified, file, peer::PeerSnapshot,
    permit::CreatePermit,
};

struct Source {
    peer: PeerSnapshot,
    serving: Arc<AtomicU32>,
}

impl PeerSource for Source {
    fn snapshot(&self) -> Result<PeerSnapshot, Unverified> {
        let mut peer = self.peer.clone();
        let pid = self.serving.load(Ordering::SeqCst);
        peer.witness.pid = pid;
        peer.witness.start = start_of(pid).identity;
        Ok(peer)
    }
}

struct Checker;
#[async_trait::async_trait]
impl ConfigChecker for Checker {
    async fn check(&self, _: &PeerSnapshot) -> Result<(), Unverified> {
        Ok(())
    }
}

async fn request(
    server: &Server,
    host: &mut SocketHerdrLaunchHost,
    home: &Path,
    config: &Path,
    cwd: &Path,
) -> UserDefaultCreateRequest {
    let image = file::read(config).unwrap().token;
    let source = Arc::new(Source {
        peer: PeerSnapshot {
            witness: ServerWitness {
                socket: server.path.clone(),
                pid: 7,
                start: start_of(7).identity,
            },
            started: SystemTime::now(),
            home: home.into(),
            config: config.into(),
            checker: config.into(),
            image,
            socket_dir: file::directory_identity(server.path.parent().unwrap()).unwrap(),
        },
        serving: server.serving.clone(),
    });
    let proof = ProofCache::default()
        .next_restart(source.clone(), &Checker)
        .await
        .unwrap();
    host.sources = vec![source];
    host.endpoints[0].0 = host.endpoints[0]
        .0
        .clone()
        .with_mode(EndpointMode::UserDefault);
    let endpoint = launch_endpoint(server);
    UserDefaultCreateRequest {
        placement: crate::services::herdr_launch::HerdrPlacement::Workspace,
        permit: CreatePermit::new(endpoint.clone(), proof).unwrap(),
        endpoint,
        label: "AgentDesk-user-policy".into(),
        nonce: "0123456789abcdef0123456789abcdef".into(),
        cwd: cwd.into(),
        command: "bash /run/launch.sh".into(),
    }
}

fn config(home: &Path) -> PathBuf {
    let path = home.join("config.toml");
    std::fs::write(&path, CANONICAL_CONFIG).unwrap();
    path
}

#[tokio::test]
async fn policy_fence_refuses_file_change_before_workspace_create() {
    let (dir, cwd) = workdir();
    let config = config(dir.path());
    let server = serve(created(cwd.display().to_string()));
    let mut host = launch_host(&server);
    let request = request(&server, &mut host, dir.path(), &config, &cwd).await;
    std::fs::write(&config, b"[session]\nresume_agents_on_restore=true\n").unwrap();
    let spy = SpyGuard::install(SpyState::default());
    let outcome = host.create_user_default(&request);
    assert!(
        matches!(outcome, HerdrCreateOutcome::NotSent(ref reason) if reason.contains("policy fence")),
        "changed file must refuse before create: {outcome:?}"
    );
    assert!(
        server.methods().is_empty(),
        "no create or command before final token fence"
    );
    assert!(
        spy.calls().is_empty(),
        "policy refusal cannot fall back to tmux"
    );
}

#[tokio::test]
async fn policy_fence_refuses_command_after_workspace_reply_changes_witness() {
    let (dir, cwd) = workdir();
    let config = config(dir.path());
    let server = serve(created_then(cwd.display().to_string(), |serving| {
        serving.store(8, Ordering::SeqCst);
    }));
    let mut host = launch_host(&server);
    let request = request(&server, &mut host, dir.path(), &config, &cwd).await;
    let outcome = host.create_user_default(&request);
    assert!(
        matches!(outcome, HerdrCreateOutcome::CreatedUnconfirmed { ref pane_id, ref detail } if pane_id == "w1:p1" && detail.contains("policy fence")),
        "new server cannot receive provider command: {outcome:?}"
    );
    assert_eq!(
        server.methods(),
        ["workspace.create"],
        "provider command stays unsent after witness changed"
    );
}

#[test]
fn policy_boot_restore_errors_are_endpoint_scoped_and_cache_poison_remains_closed() {
    use crate::services::session_host::policy::grant_store::GrantRestoration;
    let server = serve(created("/tmp".into()));
    let endpoint = launch_endpoint(&server);
    let mut other = endpoint.clone();
    other.config_key = "another-endpoint".into();
    let restored = GrantRestoration {
        by_endpoint: [(other, Err(Unverified::Cache))].into_iter().collect(),
        unknown_failure: false,
    };
    let host = launch_host(&server).with_restored_for_test(restored);
    let configured = host.endpoints[0].0.clone();
    assert!(
        matches!(host.mutation_evidence(&configured, "missing"), Ok(ref evidence) if evidence.grant.is_none()),
        "foreign_endpoint_restore_error_does_not_block_current_contract"
    );

    for poison in ["grants", "witnessed", "proof"] {
        let host = launch_host(&server).with_prepared_for_test(Err(Unverified::Cache));
        host.seed_witness_for_test(
            &configured,
            ServerWitness {
                socket: server.path.clone(),
                pid: 7,
                start: start_of(7).identity,
            },
        );
        host.remember_grant(
            crate::services::session_host::policy::permit::grant_for_test(
                &endpoint,
                "remembered",
                ServerWitness {
                    socket: server.path.clone(),
                    pid: 7,
                    start: start_of(7).identity,
                },
            ),
        );
        match poison {
            "grants" => host.poison_grants_for_test(),
            "witnessed" => host.poison_witnessed_for_test(),
            _ => host.poison_proof_for_test(),
        }
        assert!(
            matches!(
                host.mutation_evidence(&configured, "remembered"),
                Err(Unverified::Cache)
            ),
            "remembered_grant_does_not_hide_poisoned_cache_contract: {poison}"
        );
    }
    assert!(
        server.methods().is_empty(),
        "endpoint_restore_errors_probe_zero_contract"
    );
}

struct CountChecker {
    calls: std::sync::atomic::AtomicUsize,
    result: Result<(), Unverified>,
}

#[async_trait::async_trait]
impl ConfigChecker for CountChecker {
    async fn check(&self, _: &PeerSnapshot) -> Result<(), Unverified> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.result
    }
}

struct PreparingSource {
    peer: PeerSnapshot,
    failure: AtomicBool,
    reads: std::sync::atomic::AtomicUsize,
}

impl PeerSource for PreparingSource {
    fn snapshot(&self) -> Result<PeerSnapshot, Unverified> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.failure.load(Ordering::SeqCst) {
            Err(Unverified::Peer)
        } else {
            Ok(self.peer.clone())
        }
    }
}

struct ExistingPolicyCase {
    home: tempfile::TempDir,
    host: SocketHerdrLaunchHost,
    source: Arc<PreparingSource>,
    checker: Arc<CountChecker>,
}

impl ExistingPolicyCase {
    fn new(server: &Server, result: Result<(), Unverified>) -> Self {
        let (home, cwd) = workdir();
        let config = config(&cwd);
        let checker_path = cwd.join("checker");
        std::fs::write(&checker_path, b"checker-image").unwrap();
        let source = Arc::new(PreparingSource {
            peer: PeerSnapshot {
                witness: ServerWitness {
                    socket: server.path.clone(),
                    pid: 7,
                    start: start_of(7).identity,
                },
                started: SystemTime::UNIX_EPOCH,
                home: cwd,
                config,
                checker: checker_path.clone(),
                image: file::image(&checker_path).unwrap(),
                socket_dir: file::directory_identity(server.path.parent().unwrap()).unwrap(),
            },
            failure: AtomicBool::new(false),
            reads: std::sync::atomic::AtomicUsize::new(0),
        });
        let checker = Arc::new(CountChecker {
            calls: std::sync::atomic::AtomicUsize::new(0),
            result,
        });
        let mut host = launch_host(server)
            .with_prepared_for_test(Ok(Vec::new()))
            .with_policy_source_for_test(source.clone())
            .with_policy_checker_for_test(checker.clone());
        host.endpoints[0].0 = host.endpoints[0]
            .0
            .clone()
            .with_mode(EndpointMode::UserDefault);
        Self {
            home,
            host,
            source,
            checker,
        }
    }

    fn rewrite_config(&self, text: &[u8]) {
        std::fs::write(self.home.path().join("config.toml"), text).unwrap();
    }

    fn checks(&self) -> usize {
        self.checker.calls.load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn prepare_existing_policy_remembers_failed_check_for_postdated_config() {
    let server = serve(created("/tmp".into()));
    let case = ExistingPolicyCase::new(&server, Err(Unverified::Checker));
    for _ in 0..3 {
        assert_eq!(
            case.host
                .prepare_existing_policy(&launch_endpoint(&server), "old-nonce")
                .await,
            Err(Unverified::Checker),
            "same failed observation remains unverified"
        );
    }
    assert_eq!(
        case.checks(),
        1,
        "one checker call for one witness/file token"
    );
    assert!(
        case.host
            .mutation_evidence(&case.host.endpoints[0].0, "old-nonce")
            .unwrap()
            .startup
            .is_none(),
        "a failed observation cannot produce startup evidence"
    );
}

#[tokio::test]
async fn prepare_existing_policy_retries_when_config_token_changes() {
    let server = serve(created("/tmp".into()));
    let case = ExistingPolicyCase::new(&server, Err(Unverified::Checker));
    assert_eq!(
        case.host
            .prepare_existing_policy(&launch_endpoint(&server), "old-nonce")
            .await,
        Err(Unverified::Checker)
    );
    case.rewrite_config(b"[session]\nresume_agents_on_restore=false\n# changed token\n");
    assert_eq!(
        case.host
            .prepare_existing_policy(&launch_endpoint(&server), "old-nonce")
            .await,
        Err(Unverified::Checker)
    );
    assert_eq!(
        case.checks(),
        2,
        "a new file token permits a new observation"
    );
}

#[tokio::test]
async fn prepare_existing_policy_does_not_promote_postdated_next_restart_proof() {
    let server = serve(created("/tmp".into()));
    let case = ExistingPolicyCase::new(&server, Ok(()));
    assert_eq!(
        case.host
            .prepare_existing_policy(&launch_endpoint(&server), "old-nonce")
            .await,
        Ok(())
    );
    let evidence = case
        .host
        .mutation_evidence(&case.host.endpoints[0].0, "old-nonce")
        .unwrap();
    assert_eq!(case.checks(), 1, "the current config was checked");
    assert!(
        evidence.startup.is_none(),
        "a postdated file proves no startup policy"
    );
    assert!(matches!(
        super::super::ExistingMutationPermit::issue(
            &launch_endpoint(&server),
            "old-nonce",
            case.source.peer.witness.clone(),
            &evidence,
        ),
        Err(Unverified::Identity)
    ));
}
