use super::*;
use crate::services::herdr_launch::policy::{
    LaunchGrantStore, PermitFuture, UserDefaultCreateRequest,
};
use crate::services::herdr_launch::test_support::{
    launch_with_operator_preparation, load_channel_row,
};
use crate::services::tui_prompt_dedupe::binding_context::{ResumeStart, execution_context};
use crate::services::tui_prompt_dedupe::binding_events::SourceId;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::os::unix::fs::MetadataExt;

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
