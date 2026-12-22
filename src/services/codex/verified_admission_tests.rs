use super::herdr_turn::{
    CodexHerdrPorts, CodexHerdrTurn, execute,
    verified_support::{verified_composer_for_test, verified_read_for_test},
};
use crate::db::dispatched_sessions::hosted_execution::{
    ExpectedExecution, HostedExecution, HostedOwner, HostedRecord,
};
use crate::services::agent_protocol::StreamMessage;
use crate::services::claude::herdr_turn::gate;
use crate::services::herdr_launch::{
    EvidenceProbe, HerdrCreateOutcome, HerdrCreateRequest, HerdrLaunch, HerdrLaunchEndpoint,
    HerdrLaunchHost, OwnerPort, launch_herdr_session,
};
use crate::services::provider::CancelToken;
use crate::services::session_host::herdr_socket_rig_tests::{
    HerdrRig, IdleCodex, KEY, NODE, PANE, SESSION,
};
use crate::services::session_host::{EvidenceGap, HerdrTarget, RestoreResume, ServerWitness};
use crate::services::tui_prompt_dedupe::binding_context::{self, PreparedIncarnation};
use std::{path::Path, sync::Arc, time::Duration};

struct NoEffects;

impl HerdrLaunchHost for NoEffects {
    fn mode(&self, _: &HerdrLaunchEndpoint) -> crate::config::session_hosts::EndpointMode {
        crate::config::session_hosts::EndpointMode::LegacyDedicated
    }

    fn restore_resume(&self, _: &HerdrLaunchEndpoint) -> RestoreResume {
        RestoreResume::Off {
            witness: ServerWitness::for_test(1),
        }
    }

    fn create(&self, _: &HerdrCreateRequest) -> HerdrCreateOutcome {
        panic!("refusal must precede any create")
    }

    fn launch_evidence(&self, _: &EvidenceProbe) -> Result<ExpectedExecution, EvidenceGap> {
        panic!("refusal must precede any provider probe")
    }
}

impl CodexHerdrPorts for NoEffects {
    fn launch_host(&self) -> Option<Arc<dyn HerdrLaunchHost>> {
        panic!("cancelled turn cannot request a launch host")
    }

    fn attach(
        &self,
        _: &HostedOwner,
        _: &HostedExecution,
        _: &crate::services::tui_prompt_dedupe::binding_events::SourceId,
        _: &HerdrTarget,
    ) -> Result<bool, String> {
        panic!("cancelled turn cannot attach a transcript")
    }

    fn confirm_bound(
        &self,
        _: &HostedOwner,
        _: &HostedExecution,
        _: &HerdrTarget,
    ) -> Result<(), String> {
        panic!("cancelled turn cannot inspect its pane")
    }

    fn owner_port(&self) -> OwnerPort {
        panic!("cancelled turn cannot retire a pane")
    }
}

fn endpoint(rig: &HerdrRig) -> HerdrLaunchEndpoint {
    HerdrLaunchEndpoint {
        execution_node: NODE.into(),
        config_key: KEY.into(),
        socket_addr: rig.socket().display().to_string(),
        herdr_session: SESSION.into(),
    }
}

fn request<'a>(
    pool: &'a sqlx::PgPool,
    idle: &'a IdleCodex,
    rig: &HerdrRig,
    row: &'a HostedRecord,
    cancel: Arc<CancelToken>,
) -> CodexHerdrTurn<'a> {
    CodexHerdrTurn {
        pool,
        owner: idle.row.owner.clone(),
        channel_id: idle.row.owner.channel_id.parse().unwrap(),
        endpoint: endpoint(rig),
        row: Some(row),
        prompt: "must not reach the pane",
        working_dir: "/missing/verified-workspace",
        system_prompt: None,
        allowed_tools: &[],
        model: None,
        effort: None,
        fast_mode: None,
        goals: None,
        compact_token_limit: None,
        cancel: Some(cancel),
        bootstrap: false,
    }
}

fn no_pane_mutation(rig: &HerdrRig) {
    assert!(rig.sends().is_empty());
    assert!(!rig.requests().iter().any(|rpc| {
        rpc["method"]
            .as_str()
            .is_some_and(|method| method.ends_with(".close") || method.ends_with(".create"))
    }));
}

#[tokio::test(flavor = "current_thread")]
async fn verified_existing_ingress_holds_before_auth_lookup_cleanup_or_launch() {
    let rig = HerdrRig::start();
    let idle = rig.idle_codex();
    let _registry = rig.registry_on_this_thread();
    let token = Arc::new(CancelToken::new());
    token
        .cancelled
        .store(true, std::sync::atomic::Ordering::Release);
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::services::provider::cancel_token_claude_interrupt::HERDR_SETTLEMENT_OVERRIDE
                .set(self.0);
        }
    }
    let _settle = Restore(
        crate::services::provider::cancel_token_claude_interrupt::HERDR_SETTLEMENT_OVERRIDE
            .replace(true),
    );
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://fixture:fixture@127.0.0.1:1/refused")
        .unwrap();
    let row = HostedRecord::Known(idle.row.clone());
    let before = std::fs::read(&idle.context).unwrap();
    let calls = rig.requests().len();
    let (sender, receiver) = std::sync::mpsc::channel();
    let result = execute(request(&pool, &idle, &rig, &row, token), &NoEffects, sender);
    assert_eq!(
        result.unwrap_err(),
        crate::services::codex_tui::input::PROMPT_READY_CANCELLED_ERROR
    );
    assert_eq!(rig.requests().len(), calls);
    assert_eq!(std::fs::read(&idle.context).unwrap(), before);
    assert!(receiver.try_recv().is_err());
}

#[tokio::test(flavor = "current_thread")]
async fn verified_preflight_and_archive_fail_before_any_pane_effect_pg() {
    let rig = HerdrRig::start();
    let idle = rig.idle_codex();
    let _registry = rig.registry_on_this_thread();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let owner = idle.row.owner.clone();
    let channel = owner.channel_id.parse().unwrap();
    let key = format!(
        "codex/{}/{}:{}",
        owner.discord_token_hash, owner.owner_node, owner.logical_key
    );
    sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id) VALUES ($1,'codex','idle','discord_channel',$2,$3)")
        .bind(&key).bind(&owner.discord_token_hash).bind(&owner.channel_id)
        .execute(&pool).await.unwrap();
    let before = std::fs::read(&idle.context).unwrap();
    let launch = || HerdrLaunch {
        child: None,
        endpoint: Some(endpoint(&rig)),
        owner: owner.clone(),
        channel_id: Some(channel),
        expected_native_session_id: None,
        resume: false,
        provider_root: idle.rollout.parent().map(Path::to_path_buf),
        resume_start: None,
    };
    for fault in ["file", "link", "parent"] {
        struct ClearFault;
        impl Drop for ClearFault {
            fn drop(&mut self) {
                binding_context::CREATE_FAULT.set(None);
            }
        }
        let _fault = ClearFault;
        binding_context::CREATE_FAULT.set(Some(fault));
        let result = launch_herdr_session(
            &pool,
            launch(),
            |_| panic!("durable preflight failed before rendering"),
            Arc::new(NoEffects),
        )
        .await;
        assert!(
            matches!(result, Err(error) if format!("{error:?}").contains(&format!("injected {fault}")))
        );
        let row: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE session_key = $1")
                .bind(&key)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(row.is_none());
    }
    for fault in ["archive_directory", "archive_link", "archive_parent"] {
        binding_context::CREATE_FAULT.set(Some(fault));
        let mut context: binding_context::BindingContext = serde_json::from_slice(&before).unwrap();
        context.source_policy = Some("verified".into());
        context.execution_nonce = uuid::Uuid::new_v4().simple().to_string();
        let actual = PreparedIncarnation::create(context);
        binding_context::CREATE_FAULT.set(None);
        assert!(matches!(actual, Err(error) if error.to_string().contains(fault)));
    }
    assert_eq!(std::fs::read(&idle.context).unwrap(), before);
    no_pane_mutation(&rig);
    pool.close().await;
    db.drop().await;
}

#[test]
fn verified_startup_dialog_error_returns_reason_without_teardown() {
    let rig = HerdrRig::start();
    let idle = rig.idle_codex();
    let _registry = rig.registry_on_this_thread();
    let target = gate(&idle.row).unwrap();
    let before = std::fs::read(&idle.context).unwrap();
    rig.answer("pane.read", serde_json::json!({"type":"pane_read","read":{
        "pane_id":PANE, "source":"recent_unwrapped", "revision":1, "truncated":false,
        "text":"Do you trust the files in this folder?\n› 1. Yes, continue\n  2. No, quit\nEnter to confirm"
    }}));
    assert_eq!(
        verified_composer_for_test(&target, Duration::from_millis(250)).unwrap_err(),
        "herdr turn: a codex modal holds the composer"
    );
    assert_eq!(std::fs::read(&idle.context).unwrap(), before);
    no_pane_mutation(&rig);
}

#[tokio::test(flavor = "current_thread")]
async fn verified_tail_error_preserves_live_and_ended_herdr_panes() {
    for live in [true, false] {
        let rig = HerdrRig::start();
        let idle = rig.idle_codex();
        let _registry = rig.registry_on_this_thread();
        let target = gate(&idle.row).unwrap();
        if !live {
            rig.provider_seen(&idle.context, false);
        }
        let before = std::fs::read(&idle.context).unwrap();
        let rollout = std::fs::read(&idle.rollout).unwrap();
        let token = Arc::new(CancelToken::new());
        let row = HostedRecord::Known(idle.row.clone());
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://fixture:fixture@127.0.0.1:1/refused")
            .unwrap();
        let turn = request(&pool, &idle, &rig, &row, token.clone());
        let (sender, receiver) = std::sync::mpsc::channel();
        let _fault = crate::services::provider::read_fault::after_offset(&idle.rollout, 0);
        let error = verified_read_for_test(&turn, &target, &idle.rollout, sender).unwrap_err();
        assert!(error.contains("scoped transcript read failure"), "{error}");
        assert!(
            !receiver
                .try_iter()
                .any(|event| matches!(event, StreamMessage::RuntimeReady { .. }))
        );
        assert!(!token.cancelled.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(std::fs::read(&idle.context).unwrap(), before);
        assert_eq!(std::fs::read(&idle.rollout).unwrap(), rollout);
        no_pane_mutation(&rig);
    }
}
