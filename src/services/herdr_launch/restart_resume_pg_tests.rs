use super::*;
use crate::services::herdr_launch::policy::{
    LaunchGrantStore, PermitFuture, UserDefaultCreateRequest,
};
use crate::services::herdr_launch::test_support::{
    launch_with_operator_preparation, load_channel_row,
};
use crate::services::tui_prompt_dedupe::binding_context::{ResumeStart, execution_context};
use crate::services::tui_prompt_dedupe::binding_events::SourceId;
use sha2::{Digest, Sha256};
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::AtomicBool;

use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
use crate::domain::provider_auth_profile::ProviderAuthOverlay;
use crate::services::claude::herdr_turn::{
    AttachRequest, HerdrTurn, HerdrTurnPorts, launched_source_for_test,
};
use crate::services::claude::session_handoff::{EarlierExecution, ExitSend, Liveness};
use crate::services::claude_tui::hook_server::{HookEvent, HookEventKind};
use crate::services::claude_tui::readiness;
use crate::services::provider::{CancelToken, ProviderKind, session_prompt};
use crate::services::session_host::HerdrTarget;
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, PANE};
use crate::services::tui_prompt_dedupe::{self as dedupe, binding_events as events};
use serde_json::json;
use tokio::sync::broadcast;

struct CodexHost(FakeHost);
impl HerdrLaunchHost for CodexHost {
    fn create_permit<'a>(&'a self, endpoint: &'a HerdrLaunchEndpoint) -> PermitFuture<'a> {
        self.0.create_permit(endpoint)
    }
    fn grants(&self) -> &dyn LaunchGrantStore {
        self.0.grants()
    }
    fn current_witness(&self, endpoint: &HerdrLaunchEndpoint) -> Result<ServerWitness, String> {
        self.0.current_witness(endpoint)
    }
    fn remember_grant(
        &self,
        grant: crate::services::session_host::policy::permit::LaunchAdmissionGrant,
    ) {
        self.0.remember_grant(grant)
    }
    fn create_user_default(&self, request: &UserDefaultCreateRequest) -> HerdrCreateOutcome {
        self.0.create_user_default(request)
    }
    fn launch_evidence(&self, p: &EvidenceProbe) -> Result<ExpectedExecution, EvidenceGap> {
        self.0.launch_evidence(p).map(|mut e| {
            e.binding_provider = "codex".into();
            e
        })
    }
}

#[tokio::test]
async fn codex_restart_pending_keeps_resume_boundary_before_create_pg() {
    codex_resume_boundary_pg(false).await;
}

#[tokio::test]
async fn codex_operator_resume_pins_exact_worktree_and_cannot_fall_back_pg() {
    codex_resume_boundary_pg(true).await;
}

#[tokio::test]
async fn operator_resume_commits_with_bound_before_any_reply_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{
        self as hosted, HostedCasOutcome,
        resume_plan::{self, OperatorSource, OperatorTarget},
    };
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for provider in ["codex", "claude"] {
        let mut owner = owner(CHANNEL);
        owner.provider = provider.into();
        let mut predecessor = record(&owner, "retired-before-resume", HostedState::Retired);
        predecessor.expected.as_mut().unwrap().binding_provider = provider.into();
        let fence = (provider == "claude")
            .then(crate::db::dispatched_sessions::provider_resume_fence::new_payload);
        let row: i64 = sqlx::query_scalar(
            "INSERT INTO sessions (session_key, provider, status, identity_kind,
                discord_token_hash, channel_id, hosted_execution, provider_resume_fence)
             VALUES ($1, $2, 'idle', 'discord_channel', $3, $4, $5, $6) RETURNING id",
        )
        .bind(format!("{provider}/operator-bind-fixture"))
        .bind(provider)
        .bind(&owner.discord_token_hash)
        .bind(CHANNEL)
        .bind(serde_json::to_value(&predecessor).unwrap())
        .bind(&fence)
        .fetch_one(&pool)
        .await
        .unwrap();
        let (generation, token) = resume_plan::operator_clear_pg(&pool, &owner, row)
            .await
            .unwrap();
        let target = OperatorTarget {
            owner: owner.clone(),
            predecessor: predecessor.execution_nonce.clone(),
            source: OperatorSource {
                session_id: "resumed-native".into(),
                path: "/fixture/sessions/resumed.jsonl".into(),
                dev: 3,
                ino: 7,
                binding_seq: 12,
                binding_nonce: "older-source-nonce".into(),
            },
            cwd: "/fixture/worktree".into(),
            provider_root: "/fixture/sessions".into(),
            profile: "fixture-profile".into(),
            clear_generation: generation,
            clear_token: token,
            launch_nonce: None,
            completed: false,
        };
        assert!(
            resume_plan::save_operator_target_pg(&pool, row, &predecessor, &target)
                .await
                .unwrap()
        );
        let old = load_channel_row(&pool, &owner).await.unwrap();
        let operator = resume_plan::load_operator_target_pg(&pool, &old)
            .await
            .unwrap()
            .unwrap();
        let nonce = "resumed-incarnation";
        let source = &target.source;
        assert_eq!(
            hosted::install_pending_pg(&pool, &old, pending(&owner, nonce)).await,
            Ok(HostedCasOutcome::Written),
        );
        sqlx::query(
            "UPDATE hosted_resume_targets
                SET evidence = jsonb_set(evidence, '{operator_resume,launch_nonce}', to_jsonb($3::text))
              WHERE session_id = $1 AND target_version = $2",
        )
        .bind(row)
        .bind(operator.version)
        .bind(nonce)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO hosted_resume_attempt_auth VALUES ($1, $2, $3, $4, $5)")
            .bind(row)
            .bind(nonce)
            .bind(&source.session_id)
            .bind(&target.profile)
            .bind(target.provider_root.to_str())
            .execute(&pool)
            .await
            .unwrap();
        let mut evidence = expected(nonce, 100);
        evidence.binding_provider = provider.into();
        let launched = load_channel_row(&pool, &owner).await.unwrap();
        assert_eq!(
            hosted::record_launch_evidence_pg(
                &pool,
                &launched,
                &owner,
                nonce,
                location("operator-resume-pane"),
                evidence
            )
            .await,
            Ok(HostedCasOutcome::Written),
        );
        let launched = load_channel_row(&pool, &owner).await.unwrap();
        let state = || async {
            sqlx::query_as::<_, (String, bool, Option<Value>)>(
                "SELECT hosted_execution->>'state',
                        (evidence#>>'{operator_resume,completed}')::boolean,
                        provider_resume_fence
                 FROM sessions s JOIN hosted_resume_targets t ON t.session_id = s.id
                 WHERE s.id = $1 AND t.evidence ? 'operator_resume'",
            )
            .bind(row)
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        let proof = (
            source.session_id.as_str(),
            source.path.as_path(),
            (source.dev, source.ino),
        );
        let wrong = (proof.0, proof.1, (source.dev, source.ino + 1));
        for check in [None, Some(wrong)] {
            assert_eq!(
                hosted::bind_published_source_pg(&pool, &launched, &owner, nonce, check).await,
                Ok(HostedCasOutcome::Stale)
            );
            assert_eq!(state().await, ("pending".into(), false, fence.clone()));
        }
        assert_eq!(
            hosted::bind_published_source_pg(&pool, &launched, &owner, nonce, Some(proof)).await,
            Ok(HostedCasOutcome::Written)
        );
        assert_eq!(state().await, ("bound".into(), true, None));
        let bound = load_channel_row(&pool, &owner).await.unwrap();
        assert_eq!(
            hosted::retire_pg(&pool, &bound, &owner, nonce).await,
            Ok(HostedCasOutcome::Written)
        );
        let retired = load_channel_row(&pool, &owner).await.unwrap();
        assert!(
            resume_plan::load_operator_target_pg(&pool, &retired)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            hosted::install_pending_pg(&pool, &retired, pending(&owner, "after-resume")).await,
            Ok(HostedCasOutcome::Written)
        );
        assert_eq!(state().await, ("pending".into(), true, None));
    }
    pool.close().await;
    db.drop().await;
}

async fn codex_resume_boundary_pg(operator_mode: bool) {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let runtime = crate::config::runtime_root().unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut owner = owner(CHANNEL);
    owner.provider = "codex".into();
    owner.runtime_root = runtime.to_str().unwrap().into();
    let worktree = runtime.join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    let worktree = worktree.canonicalize().unwrap();
    let key = "codex/restart-boundary";
    let native = uuid::Uuid::new_v4().to_string();
    let root = runtime.join("codex/sessions");
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("rollout-{native}.jsonl"));
    let bytes = format!(
        "{}\n",
        serde_json::json!({"type":"session_meta","payload":{
        "id":native,"source":"cli","cwd":worktree,"originator":"codex_cli_rs"}})
    )
    .into_bytes();
    std::fs::write(&path, &bytes).unwrap();
    let path = path.canonicalize().unwrap();
    let meta = std::fs::metadata(&path).unwrap();
    let source = SourceId {
        session_id: native.clone(),
        path: path.clone(),
        dev: meta.dev(),
        ino: meta.ino(),
    };
    let cursor_dir = runtime.join("o_store").join(CHANNEL).join("cursor");
    std::fs::create_dir_all(&cursor_dir).unwrap();
    let cursor_path = cursor_dir.join("source.json");
    let cursor = crate::services::tui_o::store::spool::Cursor {
        source: source.clone(),
        captured_through: meta.len(),
        prefix_hash: hex::encode(Sha256::digest(&bytes)),
        retired: false,
        transition_cleanup: None,
    };
    std::fs::write(&cursor_path, serde_json::to_vec(&cursor).unwrap()).unwrap();
    let store = crate::services::tui_o::store::OStore::existing(&runtime).unwrap();
    let start = ResumeStart::capture_for_test(
        "explicit-restart".into(),
        CHANNEL.parse().unwrap(),
        &source,
        &store,
    )
    .unwrap();
    let mut old = record(
        &owner,
        "ffeeddccbbaa00998877665544332211",
        HostedState::Retired,
    );
    old.expected.as_mut().unwrap().binding_provider = "codex".into();
    sqlx::query("INSERT INTO sessions (session_key,provider,status,identity_kind,discord_token_hash,channel_id,hosted_execution) VALUES ($1,'codex','idle','discord_channel',$2,$3,$4)")
        .bind(key).bind(&owner.discord_token_hash).bind(CHANNEL).bind(serde_json::to_value(&old).unwrap()).execute(&pool).await.unwrap();
    let host = Arc::new(CodexHost(FakeHost::created("resume-pane")));
    let request = |start| HerdrLaunch {
        child: None,
        endpoint: Some(endpoint()),
        owner: owner.clone(),
        channel_id: Some(CHANNEL.parse().unwrap()),
        expected_native_session_id: Some(native.clone()),
        resume: true,
        resume_start: start,
        provider_root: Some(root.clone()),
    };
    let missing = launch_herdr_session(&pool, request(None), command, host.clone()).await;
    assert!(matches!(missing, Err(HerdrLaunchError::Prepare(_))));
    assert_eq!(host.0.creates.load(Ordering::SeqCst), 0);
    let mut behind = cursor.clone();
    behind.captured_through -= 1;
    std::fs::write(&cursor_path, serde_json::to_vec(&behind).unwrap()).unwrap();
    let drifted =
        launch_herdr_session(&pool, request(Some(start.clone())), command, host.clone()).await;
    assert!(matches!(drifted, Err(HerdrLaunchError::Prepare(_))));
    assert_eq!(host.0.creates.load(Ordering::SeqCst), 0);
    std::fs::write(&cursor_path, serde_json::to_vec(&cursor).unwrap()).unwrap();
    let (start, operator) = if operator_mode {
        use crate::db::dispatched_sessions::hosted_execution::resume_plan::{
            self, OperatorSource, OperatorTarget,
        };
        let observed = load_channel_row(&pool, &owner).await.unwrap();
        let (clear_generation, clear_token) =
            resume_plan::operator_clear_pg(&pool, &owner, observed.session_id())
                .await
                .unwrap();
        let mut target = OperatorTarget {
            owner: owner.clone(),
            predecessor: old.execution_nonce.clone(),
            source: OperatorSource {
                session_id: native.clone(),
                path: path.clone(),
                dev: meta.dev(),
                ino: meta.ino(),
                binding_seq: 1,
                binding_nonce: old.execution_nonce.clone(),
            },
            cwd: runtime.to_str().unwrap().into(),
            provider_root: root.clone(),
            profile: "fixture".into(),
            clear_generation,
            clear_token,
            launch_nonce: None,
            completed: false,
        };
        assert!(
            operator_codex_start(&target).is_err(),
            "another worktree cannot use this native ID"
        );
        target.cwd = worktree.to_str().unwrap().into();
        let approved = operator_codex_start(&target).unwrap();
        assert_eq!(approved.offset, start.offset);
        assert!(
            resume_plan::save_operator_target_pg(&pool, observed.session_id(), &old, &target)
                .await
                .unwrap()
        );
        let operator = resume_plan::load_operator_target_pg(&pool, &observed)
            .await
            .unwrap()
            .unwrap();
        let wrong_pane_cwd = launch_with_operator_preparation(
            &pool,
            request(Some(approved.clone())),
            |prepared| {
                command(prepared).map(|mut command| {
                    command.cwd = runtime.clone();
                    command
                })
            },
            host.clone(),
            Some((observed.clone(), operator.clone())),
        )
        .await;
        assert!(matches!(
            wrong_pane_cwd,
            Err(HerdrLaunchError::Ineligible(_))
        ));
        assert_eq!(host.0.creates.load(Ordering::SeqCst), 0);
        (approved, Some((observed, operator)))
    } else {
        (start, None)
    };
    let prepared_boundary = start.clone();
    let expected_native = native.clone();
    let outcome = launch_with_operator_preparation(
        &pool,
        request(Some(start.clone())),
        move |prepared| {
            assert_eq!(
                prepared.context.resume_start,
                Some(prepared_boundary.clone())
            );
            assert_eq!(
                execution_context("codex", &prepared.context.execution_nonce).unwrap(),
                prepared.context
            );
            assert_eq!(
                prepared.context.expected_native_session_id.as_deref(),
                Some(expected_native.as_str())
            );
            command(prepared).map(|mut command| {
                if operator_mode {
                    command.cwd = worktree;
                }
                command
            })
        },
        host.clone(),
        operator,
    )
    .await
    .unwrap();
    let HerdrLaunchOutcome::Launched {
        execution_nonce,
        evidence: Ok(()),
        ..
    } = outcome
    else {
        panic!("{outcome:?}")
    };
    let raw: Value =
        sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE session_key=$1")
            .bind(key)
            .fetch_one(&pool)
            .await
            .unwrap();
    let HostedRecord::Known(pending) = HostedRecord::decode(Some(&raw)) else {
        panic!("known successor")
    };
    assert_eq!(pending.state, HostedState::Pending);
    assert_eq!(pending.execution_nonce, execution_nonce);
    assert_eq!(
        execution_context("codex", &execution_nonce)
            .unwrap()
            .resume_start,
        Some(start)
    );
    assert_eq!(host.0.creates.load(Ordering::SeqCst), 1);
    pool.close().await;
    db.drop().await;
}

struct ResumePorts {
    host: Arc<FakeHost>,
    delivery: Option<Arc<RebootDelivery>>,
    home: PathBuf,
    after_selection: Box<dyn Fn()>,
    exited: AtomicBool,
    hooks: broadcast::Sender<HookEvent>,
}

struct Ended;

impl EarlierExecution for Ended {
    fn liveness(&mut self) -> Liveness {
        Liveness::Ended
    }

    fn send_exit(&mut self) -> ExitSend {
        panic!("the retired predecessor needs no exit")
    }
}

impl HerdrTurnPorts for ResumePorts {
    fn child(
        &self,
        turn: &crate::services::claude::herdr_turn::HerdrTurn<'_>,
        nonce: &str,
    ) -> Result<
        Option<std::sync::Arc<dyn crate::services::claude::herdr_turn::ChildExecution>>,
        String,
    > {
        crate::services::claude::herdr_turn::child::of(turn, nonce)
    }

    fn launch_host(&self) -> Option<Arc<dyn HerdrLaunchHost>> {
        if let Some(delivery) = &self.delivery {
            return Some(delivery.clone());
        }
        Some(self.host.clone())
    }

    fn hook_events(&self) -> broadcast::Receiver<HookEvent> {
        (self.after_selection)();
        match self.delivery.is_some() || self.exited.load(Ordering::SeqCst) {
            true => self.hooks.subscribe(),
            false => broadcast::channel(1).1,
        }
    }

    fn provider_exited(&self, _: &HostedExecution) -> bool {
        self.exited.load(Ordering::SeqCst)
    }

    fn attach(&self, request: &AttachRequest<'_>) -> Result<bool, String> {
        let delivery = self.delivery.as_ref().expect("no SessionStart arrived");
        delivery.attach(request)
    }

    fn confirm_bound(
        &self,
        _: &HostedOwner,
        _: &HostedExecution,
        _: &HerdrTarget,
    ) -> Result<(), String> {
        panic!("no SessionStart arrived")
    }

    fn earlier_tmux<'a>(&self, _: &'a str) -> Box<dyn EarlierExecution + 'a> {
        Box::new(Ended)
    }

    fn auth_overlay(&self, _: &str) -> Result<ProviderAuthOverlay, String> {
        let mut overlay = ProviderAuthOverlay::default_for(ProviderKind::Claude);
        overlay.home = Some(self.home.clone());
        Ok(overlay)
    }

    fn owner_port(&self) -> OwnerPort {
        crate::services::discord::HERDR_OWNER_PORT
    }
}

const N0: &str = "aabbccddeeff00998877665544332211";

#[derive(Clone, Copy, Debug)]
enum ResumeDrift {
    None,
    Owner,
    Target,
    Clear,
    Profile,
    Root,
    Truncated,
    TruncatedBeforeRepin,
    Retry,
    ResetJournal,
    FreshRetry,
    LegacyStatus,
    AfterPendingTarget,
    AfterPendingOwner,
    DeadTwice,
    FreshDelivered,
    DeadThenLate,
    FreshUnsent,
    FreshUnconfirmed,
}

async fn resume_plan_handoff(pool: &PgPool, drift: ResumeDrift) -> SourceId {
    use crate::config::TestEnvVarGuard;
    use crate::db::dispatched_sessions::hosted_execution::retire_pg;
    use crate::services::claude_tui::{owner_input, transcript_tail::claude_transcript_path};
    use crate::services::session_host::session_temp_path;
    use crate::services::tmux_common::{
        CLAUDE_TUI_LAUNCH_SCRIPT_TEMP_EXT, write_claude_session_auth,
    };

    let root = crate::config::runtime_root().unwrap();
    let old_log_root = events::test_root();
    events::set_test_root(Some(&root));
    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join("claude");
    std::fs::write(&bin, "#!/bin/bash\necho '2.1.0 (Claude Code)'\n").unwrap();
    std::fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let _bin = TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_CLAUDE_PATH", &bin);
    let owner = owner(CHANNEL);
    let channel = CHANNEL.parse().unwrap();
    let session_id = uuid::Uuid::new_v4().to_string();
    let cwd = home.path();
    let bytes = format!("{}\n", serde_json::json!({"sessionId": session_id}));
    let unverified = matches!(drift, ResumeDrift::TruncatedBeforeRepin);
    let truncated = unverified || matches!(drift, ResumeDrift::Truncated);
    let mut captured = bytes.clone();
    if truncated {
        captured.push_str("{}\n");
    }
    let make_source = |provider_home: &Path| {
        let path = claude_transcript_path(cwd, &session_id, Some(provider_home)).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &captured).unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        SourceId {
            session_id: session_id.clone(),
            path,
            dev: meta.dev(),
            ino: meta.ino(),
        }
    };
    let source = make_source(home.path());
    let selected_home = if matches!(drift, ResumeDrift::Root) {
        home.path().join("other-profile-home")
    } else {
        home.path().to_owned()
    };
    let mut pinned = source.clone();
    let legacy = matches!(drift, ResumeDrift::LegacyStatus);
    let force_fresh = matches!(drift, ResumeDrift::FreshRetry);
    if !legacy && !force_fresh {
        pinned.dev ^= 1;
    }
    let cursor_dir = root.join("o_store").join(CHANNEL).join("cursor");
    std::fs::create_dir_all(&cursor_dir).unwrap();
    let cursor = crate::services::tui_o::store::spool::Cursor {
        source: if matches!(drift, ResumeDrift::Root) {
            make_source(&selected_home)
        } else {
            source.clone()
        },
        captured_through: captured.len() as u64,
        prefix_hash: hex::encode(Sha256::digest(captured.as_bytes())),
        retired: false,
        transition_cleanup: None,
    };
    std::fs::write(
        cursor_dir.join("source.json"),
        serde_json::to_vec(&cursor).unwrap(),
    )
    .unwrap();
    if truncated {
        std::fs::OpenOptions::new()
            .write(true)
            .open(&source.path)
            .unwrap()
            .set_len(bytes.len() as u64)
            .unwrap();
    }
    let binding = serde_json::json!({
        "seq": 1, "channel_id": channel, "provider": "claude", "tmux_session": owner.logical_key,
        "execution_nonce": N0, "old": null, "new": {"source": pinned},
        "cause": if unverified { "resume" } else { "continuation" },
        "parent_hint": null, "evidence": {"hook_event": "session_start", "received_at": "2000-01-01T00:00:00Z"},
        "committed_at": "2000-01-01T00:00:00Z", "verified": !unverified,
    });
    let log = events::log_path(channel).unwrap().unwrap();
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::fs::write(&log, format!("{binding}\n")).unwrap();
    events::forget_channel_for_tests(channel);
    let marker = session_temp_path(&owner.logical_key, "spawn_nonce");
    std::fs::write(&marker, N0).unwrap();
    let predecessor_host = if legacy { "tmux" } else { "herdr" };
    std::fs::write(
        session_temp_path(&owner.logical_key, "host_kind"),
        predecessor_host,
    )
    .unwrap();
    write_claude_session_auth(&owner.logical_key, &session_id, "default").unwrap();
    if unverified {
        use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, context_path};
        let context = BindingContext {
            schema: 1,
            provider: "claude".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: N0.into(),
            tmux_session: owner.logical_key.clone(),
            channel_id: Some(channel),
            owner_runtime_root: owner.runtime_root.clone(),
            host: None,
            expected_native_session_id: Some(session_id.clone()),
            launch_mode: "resume".into(),
            provider_root: None,
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        };
        let context_file = context_path("claude", N0).unwrap();
        std::fs::create_dir_all(context_file.parent().unwrap()).unwrap();
        std::fs::write(context_file, serde_json::to_vec(&context).unwrap()).unwrap();
    }

    let rig = matches!(drift, ResumeDrift::FreshDelivered).then(HerdrRig::start);
    let mut target = endpoint();
    let mut row = record(&owner, N0, HostedState::Retired);
    if let Some(rig) = &rig {
        target.socket_addr = rig.socket().display().to_string();
        row.location
            .as_mut()
            .unwrap()
            .socket_addr
            .clone_from(&target.socket_addr);
    }
    seed_row(pool, (!legacy).then(|| wire(&row))).await;
    let row = if legacy {
        HostedRecord::Legacy
    } else {
        HostedRecord::Known(row)
    };
    let delivering = rig.is_some();
    let mut host = FakeHost::created(if delivering { PANE } else { "resume-pane" });
    if matches!(
        drift,
        ResumeDrift::AfterPendingTarget | ResumeDrift::AfterPendingOwner
    ) {
        let (pool, binding, log) = (pool.clone(), binding.clone(), log.clone());
        host.on_grant = Box::new(move || {
            tokio::task::block_in_place(|| {
                let raw = run(stored(&pool)).unwrap();
                assert_eq!(raw["state"], "pending");
                assert_ne!(raw["execution_nonce"], N0);
                if matches!(drift, ResumeDrift::AfterPendingTarget) {
                    let mut next = binding.clone();
                    next["seq"] = 2.into();
                    std::fs::write(&log, format!("{binding}\n{next}\n")).unwrap();
                } else {
                    run(replace_hosted_owner(&pool));
                }
            })
        });
    }
    let host = Arc::new(host);
    let dead = matches!(
        drift,
        ResumeDrift::DeadTwice
            | ResumeDrift::DeadThenLate
            | ResumeDrift::FreshUnsent
            | ResumeDrift::FreshUnconfirmed
    );
    let drift_pool = pool.clone();
    let (logical, native) = (owner.logical_key.clone(), session_id.clone());
    let (drift_log, drift_binding) = (log.clone(), binding.clone());
    let mut ports = ResumePorts {
        delivery: None,
        host: host.clone(),
        home: selected_home,
        after_selection: Box::new(move || match drift {
            ResumeDrift::None
            | ResumeDrift::Root
            | ResumeDrift::Truncated
            | ResumeDrift::TruncatedBeforeRepin
            | ResumeDrift::Retry
            | ResumeDrift::ResetJournal
            | ResumeDrift::FreshRetry
            | ResumeDrift::AfterPendingTarget
            | ResumeDrift::AfterPendingOwner
            | ResumeDrift::DeadTwice
            | ResumeDrift::FreshDelivered
            | ResumeDrift::DeadThenLate
            | ResumeDrift::FreshUnsent
            | ResumeDrift::FreshUnconfirmed => (),
            ResumeDrift::Owner => {
                run(replace_hosted_owner(&drift_pool));
            }
            ResumeDrift::Target => {
                let mut next = drift_binding.clone();
                next["seq"] = 2.into();
                std::fs::write(&drift_log, format!("{drift_binding}\n{next}\n")).unwrap();
                events::forget_channel_for_tests(channel);
            }
            ResumeDrift::Clear => {
                run(
                    crate::db::session_transcripts::record_recent_context_boundary(
                        Some(&drift_pool),
                        CHANNEL,
                        &crate::db::session_transcripts::clear_fence_pg_tests::CLEARED,
                    ),
                )
                .unwrap();
            }
            ResumeDrift::Profile => {
                write_claude_session_auth(&logical, &native, "replacement").unwrap()
            }
            ResumeDrift::LegacyStatus => {
                run(sqlx::query(
                    "UPDATE sessions SET status = 'disconnected' WHERE session_key = $1",
                )
                .bind(SESSION_KEY)
                .execute(&drift_pool))
                .unwrap();
            }
        }),
        exited: AtomicBool::new(dead),
        hooks: broadcast::channel(1).0,
    };
    let turn = HerdrTurn {
        pool,
        owner,
        channel_id: channel,
        endpoint: target,
        row: Some(&row),
        prompt: "original",
        working_dir: cwd.to_str().unwrap(),
        session_id: Some(&session_id),
        force_fresh,
        system_prompt: None,
        model: None,
        effort: None,
        fast_mode: None,
        hook_endpoint: Some("http://127.0.0.1:9".into()),
        cancel: None,
    };
    if let Some(rig) = rig {
        assert_ne!(pinned.dev, source.dev);
        deliver_after_reboot(turn, &mut ports, rig).await;
        events::forget_channel_for_tests(channel);
        events::set_test_root(old_log_root.as_deref());
        return pinned;
    }
    let (retry_owner, retry_hooks) = (turn.owner.clone(), turn.hook_endpoint.clone());
    let launch = |turn: &HerdrTurn<'_>, ticket: u64| {
        tokio::task::block_in_place(|| {
            owner_input::with_scope(
                "claude".into(),
                serde_json::json!({"_attempt": {"identity": {"primary": ticket, "queued_generation": 8}}}),
                channel,
                Arc::new(|_| Ok(())),
                Arc::new(|_, _| Ok(())),
                Arc::new(|_| Ok(())),
                || launched_source_for_test(turn, &tokio::runtime::Handle::current(), &ports),
            )
        })
    };
    let result = launch(&turn, 71);
    let raw = stored(pool).await;
    let error = result.err().expect("no launch was attached");
    let marker_nonce = std::fs::read_to_string(&marker).unwrap();
    if dead
        || matches!(
            drift,
            ResumeDrift::None
                | ResumeDrift::Retry
                | ResumeDrift::ResetJournal
                | ResumeDrift::FreshRetry
                | ResumeDrift::LegacyStatus
        )
    {
        assert_eq!(host.creates.load(Ordering::SeqCst), 1, "{drift:?}: {error}");
        let exited = ports.exited.load(Ordering::SeqCst);
        let ended = if exited {
            "provider exited"
        } else {
            "hook events closed"
        };
        assert!(error.contains(ended), "{error}");
        let raw = raw.unwrap();
        assert_eq!(raw["state"], "pending");
        assert_eq!(raw["execution_nonce"], marker_nonce.trim());
        assert_ne!(marker_nonce.trim(), N0);
    } else if matches!(
        drift,
        ResumeDrift::AfterPendingOwner | ResumeDrift::AfterPendingTarget
    ) {
        let raw = raw.unwrap();
        assert_ne!(marker_nonce.trim(), N0, "Pending and marker were installed");
        assert_eq!(host.creates.load(Ordering::SeqCst), 0, "{drift:?}: {error}");
        if matches!(drift, ResumeDrift::AfterPendingOwner) {
            assert_eq!(
                raw["state"], "pending",
                "do not retire another owner's Pending"
            );
        } else {
            assert_eq!(raw["state"], "retired");
        }
    } else {
        if unverified {
            let (pin, _) =
                events::claude_history_at(channel, &turn.owner.logical_key, Some(N0)).unwrap();
            assert_eq!(pin.as_ref().map(|(file, _)| file), Some(&source));
        }
        assert_eq!(host.creates.load(Ordering::SeqCst), 0, "{drift:?}: {error}");
        if truncated {
            assert!(
                error.contains("resume transcript shrank or changed identity"),
                "{error}"
            );
        }
        let raw = raw.unwrap();
        assert_eq!(raw["state"], "retired", "{drift:?}: {error}");
        assert_eq!(marker_nonce.trim(), N0);
    }
    let lookup = || load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(SESSION_KEY));
    if matches!(
        drift,
        ResumeDrift::Retry | ResumeDrift::ResetJournal | ResumeDrift::FreshRetry
    ) {
        use crate::db::dispatched_sessions::hosted_execution::resume_plan::load_plan_pg;
        let HostedLookup::Found(pending) = lookup().await else {
            panic!("missing N1")
        };
        let id = pending.session_id();
        let first = load_plan_pg(pool, id, (71, 8)).await.unwrap().unwrap();
        if force_fresh {
            use crate::services::tmux_common::claude_session_auth;
            let candidate = execution_context("claude", marker_nonce.trim())
                .unwrap()
                .expected_native_session_id
                .unwrap();
            assert_ne!(candidate, session_id);
            assert_eq!(
                claude_session_auth(&turn.owner.logical_key, &candidate).unwrap(),
                None
            );
        } else {
            let mut started = binding.clone();
            let reset = matches!(drift, ResumeDrift::ResetJournal);
            started["seq"] = serde_json::json!(if reset { 1 } else { 2 });
            started["execution_nonce"] = marker_nonce.trim().into();
            started["new"]["source"] = serde_json::to_value(&source).unwrap();
            started["committed_at"] = chrono::Utc::now().to_rfc3339().into();
            let journal = if reset {
                format!("{started}\n")
            } else {
                format!("{binding}\n{started}\n")
            };
            std::fs::write(&log, journal).unwrap();
        }
        assert_eq!(
            retire_pg(pool, &pending, &turn.owner, marker_nonce.trim()).await,
            Ok(HostedCasOutcome::Written)
        );
        events::forget_channel_for_tests(channel);
        let HostedLookup::Found(retired) = lookup().await else {
            panic!("missing retired N1")
        };
        let turn = HerdrTurn {
            row: Some(&retired.record),
            force_fresh: false,
            ..turn
        };
        let error = launch(&turn, if force_fresh { 72 } else { 71 })
            .err()
            .expect("no N2 start was sent");
        assert_eq!(
            host.creates.load(Ordering::SeqCst),
            2,
            "the same original must resume after an owned late start: {error}"
        );
        let pending = stored(pool).await.unwrap();
        assert_eq!(pending["state"], "pending");
        assert_ne!(pending["execution_nonce"], marker_nonce.trim());
        if force_fresh {
            let ctx =
                execution_context("claude", pending["execution_nonce"].as_str().unwrap()).unwrap();
            assert_eq!(ctx.launch_mode, "fresh");
            assert_ne!(
                ctx.expected_native_session_id.as_deref(),
                Some(session_id.as_str())
            );
        } else {
            let retry = load_plan_pg(pool, id, (71, 8)).await.unwrap().unwrap();
            assert_eq!(retry["deadline"], first["deadline"]);
            assert_eq!(retry["resume_remaining"], first["resume_remaining"]);
            assert_ne!(retry["target_version"], first["target_version"]);
        }
    }
    if dead {
        let script = session_temp_path(&retry_owner.logical_key, CLAUDE_TUI_LAUNCH_SCRIPT_TEMP_EXT);
        let path = format!("path={}", source.path.canonicalize().unwrap().display());
        let token = Arc::new(CancelToken::new());
        let claude = ProviderKind::Claude;
        session_prompt::arm(&token, None, &claude, channel, "retry", vec![]);
        session_prompt::arm_fallback(&token, |old| {
            let old = old.unwrap();
            let path = old.path.as_deref().and_then(Path::to_str).unwrap_or("none");
            format!("prior={} path={path}", old.session_id)
        });
        let late = matches!(drift, ResumeDrift::DeadThenLate);
        let unconfirmed = matches!(drift, ResumeDrift::FreshUnconfirmed);
        let mut previous = marker_nonce.trim().to_owned();
        let mut launched = vec![];
        for attempt in 0..if unconfirmed { 2 } else { 3 } {
            let HostedLookup::Found(pending) = lookup().await else {
                panic!("missing pending")
            };
            if matches!(&pending.record, HostedRecord::Known(row) if row.state == HostedState::Pending)
            {
                assert_eq!(
                    retire_pg(pool, &pending, &retry_owner, &previous).await,
                    Ok(HostedCasOutcome::Written)
                );
            }
            events::forget_channel_for_tests(channel);
            let HostedLookup::Found(retired) = lookup().await else {
                panic!("missing retired")
            };
            let foreign = unconfirmed && attempt == 1;
            if foreign {
                write_claude_session_auth(&retry_owner.logical_key, &session_id, "other").unwrap();
            }
            let next = HerdrTurn {
                owner: retry_owner.clone(),
                endpoint: endpoint(),
                row: Some(&retired.record),
                hook_endpoint: retry_hooks.clone(),
                cancel: Some(token.clone()),
                ..turn
            };
            ports
                .exited
                .store(!(late && attempt == 0), Ordering::SeqCst);
            let unproven = !late && attempt == 0;
            *host.evidence.lock().unwrap() = match unproven {
                true => Err(EvidenceGap::NoneYet),
                false => Ok(100),
            };
            *host.reply.lock().unwrap() = match (attempt, drift) {
                (1, ResumeDrift::FreshUnsent) => HerdrCreateOutcome::NotSent("injected".into()),
                (1, ResumeDrift::FreshUnconfirmed) => HerdrCreateOutcome::CreatedUnconfirmed {
                    pane_id: "resume-pane".into(),
                    detail: "unclear input reply".into(),
                },
                _ => HerdrCreateOutcome::Created {
                    pane_id: "resume-pane".into(),
                },
            };
            let error = launch(&next, 71).err().expect("no start was sent");
            assert_eq!(error.contains(":unproven"), unproven, "{error}");
            let current = std::fs::read_to_string(&marker).unwrap().trim().to_owned();
            assert_ne!(current, previous, "{drift:?} attempt {attempt}: {error}");
            let context = execution_context("claude", &current).unwrap();
            let resumed =
                context.expected_native_session_id.as_deref() == Some(session_id.as_str());
            assert_eq!(context.launch_mode == "resume", resumed, "{error}");
            let args = std::fs::read_to_string(&script).unwrap();
            assert_eq!(args.contains("--append-system-prompt"), !resumed);
            assert_eq!(args.contains(&format!("prior={session_id} ")), !resumed);
            assert_eq!(args.contains(&path), !resumed && !foreign);
            assert_eq!(args.contains(" path=none"), foreign);
            launched.push(resumed);
            if late && attempt == 0 {
                let mut started = binding.clone();
                started["seq"] = 2.into();
                started["execution_nonce"] = current.as_str().into();
                started["new"]["source"] = serde_json::to_value(&source).unwrap();
                started["committed_at"] = chrono::Utc::now().to_rfc3339().into();
                std::fs::write(&log, format!("{binding}\n{started}\n")).unwrap();
            }
            previous = current;
        }
        assert_eq!(host.creates.load(Ordering::SeqCst), launched.len() + 1);
        let notices: i64 =
            sqlx::query_scalar("SELECT count(*) FROM message_outbox WHERE content LIKE $1")
                .bind(format!("%{}을 이어받지 못해%", &session_id[..8]))
                .fetch_one(pool)
                .await
                .unwrap();
        match late {
            true => assert_eq!((launched.as_slice(), notices), (&[true, true, true][..], 0)),
            false if unconfirmed => {
                assert_eq!((launched.as_slice(), notices), (&[true, false][..], 1))
            }
            false => assert_eq!(
                (launched.as_slice(), notices),
                (&[true, false, false][..], 1)
            ),
        }
    }
    events::forget_channel_for_tests(channel);
    events::set_test_root(old_log_root.as_deref());
    pinned
}

struct RebootDelivery {
    host: Arc<FakeHost>,
    rig: HerdrRig,
    hooks: broadcast::Sender<HookEvent>,
    home: PathBuf,
    start: Mutex<Option<HookEvent>>,
}

impl HerdrLaunchHost for RebootDelivery {
    fn create_permit<'a>(&'a self, endpoint: &'a HerdrLaunchEndpoint) -> PermitFuture<'a> {
        self.host.create_permit(endpoint)
    }
    fn grants(&self) -> &dyn LaunchGrantStore {
        self.host.grants()
    }
    fn current_witness(&self, endpoint: &HerdrLaunchEndpoint) -> Result<ServerWitness, String> {
        self.host.current_witness(endpoint)
    }
    fn remember_grant(
        &self,
        grant: crate::services::session_host::policy::permit::LaunchAdmissionGrant,
    ) {
        self.host.remember_grant(grant)
    }
    fn create_user_default(&self, request: &UserDefaultCreateRequest) -> HerdrCreateOutcome {
        self.host.create_user_default(request)
    }
    fn launch_evidence(&self, probe: &EvidenceProbe) -> Result<ExpectedExecution, EvidenceGap> {
        use crate::services::claude_tui::transcript_tail::claude_transcript_path;
        use crate::services::tui_prompt_dedupe::binding_context::context_path;

        let nonce = &probe.execution_nonce;
        let context = execution_context("claude", nonce).unwrap();
        if context.launch_mode == "fresh" {
            let session_id = context.expected_native_session_id.clone().unwrap();
            let path = claude_transcript_path(&self.home, &session_id, Some(&self.home)).unwrap();
            self.rig
                .run_provider(&context_path("claude", nonce).unwrap(), false);
            self.rig.show_panes(&[PANE]);
            let event = HookEvent {
                provider: "claude".into(),
                kind: HookEventKind::SessionStart,
                payload: json!({"source":"startup","session_id":session_id,"transcript_path":path}),
                session_id,
                original_context: Some(context),
                ..Default::default()
            };
            readiness::note_hook(
                &event.provider,
                &event.kind,
                &event.session_id,
                &event.payload,
                event.original_context.as_ref(),
                Some(event.received_at),
                false,
            );
            *self.start.lock().unwrap() = Some(event.clone());
            self.hooks.send(event).unwrap();
        }
        Ok(self.rig.expected(nonce))
    }
}

impl RebootDelivery {
    fn attach(&self, request: &AttachRequest<'_>) -> Result<bool, String> {
        use crate::services::claude_tui::hook_server::observation_ingress::tests::claude;
        let start = self
            .start
            .lock()
            .unwrap()
            .take()
            .expect("one fresh SessionStart");
        let nonce = &request.record.execution_nonce;
        assert_eq!(start.original_context.unwrap().execution_nonce, *nonce);
        assert_eq!(start.session_id, request.session_id);
        assert_eq!(start.payload["transcript_path"], json!(request.transcript));
        assert!(request.target.execution_confirmed());
        assert!(self.rig.sends().is_empty());
        let logical = &request.owner.logical_key;
        dedupe::register_tmux_channel(logical, CHANNEL.parse().unwrap());
        let binding = claude(request.transcript, request.session_id);
        let publish = dedupe::register_launched_tmux_runtime_binding_under_source_authority;
        let attached = session_host::with_tmux_source_authority(logical, |a| publish(a, binding));
        assert!(attached);
        dedupe::admit_herdr_execution(logical, nonce);
        let path = request.transcript.to_owned();
        let mut prompt = String::new();
        self.rig.on_send(move |sent| {
            if let Some(text) = sent["text"].as_str() {
                prompt = text
                    .trim_start_matches("\x1b[200~")
                    .trim_end_matches("\x1b[201~")
                    .into();
            }
            if sent["keys"] == json!(["enter"]) {
                let user = json!({
                    "type":"user", "sessionId":start.session_id, "timestamp":chrono::Utc::now(),
                    "message":{"role":"user","content":prompt}
                });
                let done = json!({"type":"result","sessionId":start.session_id,"result":"ok"});
                std::fs::write(&path, format!("{user}\n{done}\n")).unwrap();
            }
        });
        Ok(false)
    }
}

async fn deliver_after_reboot(turn: HerdrTurn<'_>, ports: &mut ResumePorts, rig: HerdrRig) {
    use crate::services::claude::fresh_notice::posted_for_tests;
    use crate::services::claude::herdr_turn::dispatch::execute;
    use crate::services::claude_tui::owner_input;

    readiness::initialize();
    let ep = &turn.endpoint;
    let _registry =
        rig.registry_as_on_this_thread(&ep.execution_node, &ep.config_key, &ep.herdr_session);
    rig.show_panes(&[]);
    let idle = include_str!("../../../tests/fixtures/tui_input/claude-2.1.293-idle.txt");
    rig.answer(
        "pane.read",
        json!({"type":"pane_read","read":{
            "pane_id":PANE,"source":"recent_unwrapped","text":idle,"revision":1,"truncated":false
        }}),
    );
    let original = turn.session_id.unwrap();
    let delivery = Arc::new(RebootDelivery {
        host: ports.host.clone(),
        rig,
        hooks: ports.hooks.clone(),
        home: ports.home.clone(),
        start: Mutex::default(),
    });
    ports.delivery = Some(delivery.clone());
    let lookup = || load_hosted_execution_pg(turn.pool, HostedLookupKey::SessionKey(SESSION_KEY));
    for attempt in 1..=3 {
        ports.exited.store(attempt < 3, Ordering::SeqCst);
        let HostedLookup::Found(before) = lookup().await else {
            panic!("missing predecessor")
        };
        let next = HerdrTurn {
            row: Some(&before.record),
            owner: turn.owner.clone(),
            endpoint: ep.clone(),
            hook_endpoint: turn.hook_endpoint.clone(),
            cancel: None,
            ..turn
        };
        let (tx, _rx) = std::sync::mpsc::channel();
        let result = tokio::task::block_in_place(|| {
            owner_input::with_scope(
                "claude".into(),
                json!({"host":"herdr","owner":turn.owner.logical_key,"root":ep.socket_addr,
                "_attempt":{"identity":{"primary":71,"queued_generation":8}}}),
                turn.channel_id,
                Arc::new(|_| Ok(())),
                Arc::new(|_, _| Ok(())),
                Arc::new(|_| Ok(())),
                || execute(next, ports, tx),
            )
        });
        let HostedLookup::Found(after) = lookup().await else {
            panic!("missing successor")
        };
        let HostedRecord::Known(row) = &after.record else {
            panic!("missing execution")
        };
        assert_eq!(
            delivery.host.creates.load(Ordering::SeqCst),
            attempt,
            "{result:?}"
        );
        let context = execution_context("claude", &row.execution_nonce).unwrap();
        let native = context.expected_native_session_id.unwrap();
        if attempt < 3 {
            assert_eq!(row.state, HostedState::Pending);
            let error = result.unwrap_err();
            assert!(
                error.contains("provider exited before SessionStart"),
                "{error}"
            );
            assert_eq!(context.launch_mode, "resume");
            assert_eq!(native, original);
            assert_eq!(posted_for_tests(original), 0);
            assert!(delivery.rig.sends().is_empty());
            retire::observed(turn.pool, &after, retire::Scope::Missing)
                .await
                .unwrap();
        } else {
            result.unwrap();
            assert_eq!(context.launch_mode, "fresh");
            assert_ne!(native, original);
            assert_eq!(posted_for_tests(original), 1);
            assert_eq!(row.state, HostedState::Bound);
            assert!(delivery.start.lock().unwrap().is_none());
            assert_eq!(
                delivery.rig.sends(),
                [
                    json!({"pane_id":PANE,"text":format!("\x1b[200~{}\x1b[201~",turn.prompt)}),
                    json!({"pane_id":PANE,"keys":["enter"]}),
                ]
            );
            dedupe::clear_tmux_runtime_binding(&turn.owner.logical_key);
            dedupe::release_herdr_execution(&turn.owner.logical_key, &row.execution_nonce);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_reboot_after_two_unstarted_resumes_delivers_original_once_to_fresh_session_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    resume_plan_handoff(&db.connect_and_migrate().await, ResumeDrift::FreshDelivered).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_resume_whose_provider_exits_twice_starts_the_same_original_fresh_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    resume_plan_handoff(&db.connect_and_migrate().await, ResumeDrift::DeadTwice).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_fresh_decision_survives_an_unsent_create_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    resume_plan_handoff(&db.connect_and_migrate().await, ResumeDrift::FreshUnsent).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_fresh_decision_is_told_once_when_its_create_is_unconfirmed_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    resume_plan_handoff(
        &db.connect_and_migrate().await,
        ResumeDrift::FreshUnconfirmed,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_resume_that_starts_late_between_exits_keeps_resuming_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    resume_plan_handoff(&db.connect_and_migrate().await, ResumeDrift::DeadThenLate).await;
}

async fn replace_hosted_owner(pool: &PgPool) {
    sqlx::query("UPDATE sessions SET hosted_execution = jsonb_set(hosted_execution, '{owner,owner_node}', '\"replacement\"') WHERE session_key = $1")
        .bind(SESSION_KEY).execute(pool).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_resume_plan_preserves_reboot_evidence_after_pending_and_marker_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let pin = resume_plan_handoff(&pool, ResumeDrift::None).await;
    use crate::db::dispatched_sessions::hosted_execution::resume_plan::{
        load_plan_pg, load_target_pg,
    };
    let HostedLookup::Found(row) =
        load_hosted_execution_pg(&pool, HostedLookupKey::SessionKey(SESSION_KEY)).await
    else {
        panic!("successor row missing")
    };
    let evidence = load_target_pg(&pool, row.session_id())
        .await
        .unwrap()
        .expect("the N1 launch must preserve the exact N0 evidence in PG");
    assert_eq!(evidence["binding_nonce"], N0);
    assert_eq!(evidence["binding_version"], 1);
    assert_eq!(evidence["source"], serde_json::to_value(&pin).unwrap());
    assert_eq!(evidence["prior_end"], "herdr_retired");
    assert_eq!(evidence["reboot_handoff"], true);
    assert_eq!(evidence["profile"], "default");
    let auth: (String, String, String) = sqlx::query_as(
        "SELECT native_session_id, profile, provider_root FROM hosted_resume_attempt_auth a
         JOIN sessions s ON s.id = a.session_id
         WHERE s.id = $1 AND a.execution_nonce = s.hosted_execution->>'execution_nonce'",
    )
    .bind(row.session_id())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(auth.0, pin.session_id);
    assert_eq!(auth.1, "default");
    assert_eq!(evidence["provider_root"], auth.2);
    let plan = load_plan_pg(&pool, row.session_id(), (71, 8))
        .await
        .unwrap()
        .expect("original plan missing");
    assert_eq!(plan["target_version"], evidence["target_version"]);
    assert_eq!(plan["clear_generation"], 0);
    assert_eq!(plan["next_mode"], "resume");
    assert_eq!(plan["resume_remaining"], 2);
    assert_eq!(plan["fresh_remaining"], 1);
    assert_eq!(plan["create_recovery_remaining"], 1);
    let deadline =
        chrono::DateTime::parse_from_rfc3339(plan["deadline"].as_str().unwrap()).unwrap();
    assert!(deadline.with_timezone(&chrono::Utc) > chrono::Utc::now());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_resume_plan_rejects_stale_owner_target_and_clear_before_effect_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for drift in [
        ResumeDrift::Owner,
        ResumeDrift::Target,
        ResumeDrift::Clear,
        ResumeDrift::Profile,
        ResumeDrift::Root,
        ResumeDrift::Truncated,
        ResumeDrift::TruncatedBeforeRepin,
    ] {
        sqlx::query("DELETE FROM sessions")
            .execute(&pool)
            .await
            .unwrap();
        resume_plan_handoff(&pool, drift).await;
        let saved: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM hosted_resume_targets) OR EXISTS (SELECT 1 FROM hosted_resume_plans) OR EXISTS (SELECT 1 FROM hosted_resume_attempt_auth)").fetch_one(&pool).await.unwrap();
        assert!(!saved, "{drift:?} must leave no plan or candidate auth");
    }
    for drift in [
        ResumeDrift::AfterPendingTarget,
        ResumeDrift::AfterPendingOwner,
    ] {
        sqlx::query("DELETE FROM sessions")
            .execute(&pool)
            .await
            .unwrap();
        resume_plan_handoff(&pool, drift).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_resume_plan_retries_the_same_original_after_a_late_own_start_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for drift in [ResumeDrift::Retry, ResumeDrift::ResetJournal] {
        sqlx::query("DELETE FROM sessions")
            .execute(&pool)
            .await
            .unwrap();
        resume_plan_handoff(&pool, drift).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_resume_plan_ignores_legacy_status_drift_during_handoff_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    resume_plan_handoff(&db.connect_and_migrate().await, ResumeDrift::LegacyStatus).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_resume_plan_keeps_force_fresh_fence_after_an_unbound_exit_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    resume_plan_handoff(&db.connect_and_migrate().await, ResumeDrift::FreshRetry).await;
}
