use super::*;
use crate::services::campaign_execution::{
    control::test_support as domain,
    review_dispatch::WebGptReply,
    stage_fsm::test_support as fsm,
};

fn fixture() -> (CampaignState, String, ReviewRequest) {
    let (mut state, work, review, seal) = fsm::handed_over();
    let v = fsm::execution(&state, &work.attempt_id).finish_executions[0].clone();
    fsm::run_v(&mut state, &v, &seal, 0);
    let run = state.run.as_mut().unwrap();
    run.seals.insert(work.attempt_id.clone(), seal.clone());
    let action = run
        .actions
        .values()
        .find(|a| a.binding == review)
        .unwrap()
        .clone();
    let actor = |binding: &AttemptBinding| ActorIdentity {
        attempt_id: binding.attempt_id.clone(),
        session: binding.session.clone(),
        native_conversation: format!("native-{}", binding.attempt_id),
    };
    let job = request(
        &action,
        seal.pin_hash,
        "profile".into(),
        actor(&work),
        actor(&review),
        None,
        vec!["pg".into()],
    );
    (state, action.id, job)
}

fn answer_for(request: &ReviewRequest, findings: Vec<Finding>) -> ReviewEvidence {
    ReviewEvidence {
        range: request.range.clone(),
        verdict: ReviewVerdict::Clean,
        findings,
        unverified: vec!["pg".into()],
        inherited: Vec::new(),
        webgpt: Vec::new(),
    }
}

fn test_fact(request: &ReviewRequest, selected: u32) -> ReviewFact {
    ReviewFact::Scope(ScopeTest {
        scope: "pg".into(),
        head_sha: request.range.head_sha.clone(),
        selected,
        executed: selected,
        failed: 0,
        result_ref: "runner/test".into(),
        outcome: ScopeOutcome::Passed,
    })
}

#[tokio::test]
async fn m5_webgpt_pro_reuses_its_receipt_and_stores_scope_evidence_pg() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::db::server_campaigns::command_transaction::{self, Preparation};
    use crate::domain::campaign::pipeline_rules::MinimalPipelineScope;
    use crate::domain::campaign::profile::Observation;
    use crate::services::campaign_execution::{
        adk_resources::AdkResources,
        host_identity,
        host_worker::HostWorker,
        review_dispatch::{ReviewDispatcher, ReviewProgress, WebGptAdmission, WebGptPro},
        runtime_profile::{
            RuntimeProfile,
            tests::{rule_files, witness},
        },
        verification_spec::adk_verification_spec,
    };

    struct Provider {
        full: AtomicBool,
        sends: AtomicUsize,
    }

    impl WebGptPro for Provider {
        type Slot = ();

        fn reserve(&self) -> WebGptAdmission<()> {
            if self.full.load(Ordering::SeqCst) {
                WebGptAdmission::Full
            } else {
                WebGptAdmission::Ready(())
            }
        }

        fn send_pro(&self, _: (), _: &ReviewRequest, nonce: &str) -> std::io::Result<String> {
            assert!(!nonce.is_empty());
            self.sends.fetch_add(1, Ordering::SeqCst);
            Ok("one-remote-receipt".into())
        }

        fn collect_pro(&self, request: &ReviewRequest, receipt: &str) -> WebGptReply {
            assert_eq!(receipt, "one-remote-receipt");
            let json = serde_json::to_string(&answer_for(request, Vec::new())).unwrap();
            WebGptReply::Output {
                receipt: receipt.into(),
                body: format!("{json}\nVERDICT: CLEAN"),
            }
        }
    }

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    rule_files(root);
    let shim = root.join("scripts/cargo-shim/cargo");
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(
        root.join("scripts/wait_headroom.sh"),
        "printf 'HEADROOM_SUSTAINED ok=1 at 00:00:00\\n'",
    )
    .unwrap();
    let hostname = std::process::Command::new("/bin/hostname")
        .output()
        .unwrap();
    let hostname = String::from_utf8(hostname.stdout).unwrap();
    let host = host_identity::observe(hostname.trim(), "campaign").unwrap();
    let (mut state, action_id, mut job) = fixture();
    let run = state.run.as_mut().unwrap();
    for attempt in run.attempts.values_mut() {
        attempt.binding.session.gate = host.clone();
    }
    let review_action = run.actions.get_mut(&action_id).unwrap();
    review_action.target = host.clone();
    review_action.binding.session.gate = host.clone();
    let review_binding = review_action.binding.clone();
    for prerequisite in run.prerequisites.values_mut() {
        let target = &prerequisite.target;
        *prerequisite = StagePrerequisite::bind(
            &run.verifications[&target.execution_id],
            &run.seals[&target.owner_attempt],
            &review_binding,
            prerequisite.consumer_node_epoch,
            prerequisite.run_control_version,
        )
        .unwrap();
    }
    job.reviewer.session.gate = host.clone();
    job.implementer.session.gate = host.clone();
    let scope =
        MinimalPipelineScope::minimal(7438, host.host.clone(), ["scope".into(), "approved".into()]);
    let roles = |role| {
        let mut evidence = witness(role, &host);
        evidence.session = if role == Role::Review {
            job.reviewer.session.clone()
        } else {
            job.implementer.session.clone()
        };
        Observation::Observed {
            evidence,
            observed_at: Utc::now(),
        }
    };
    let runtime = RuntimeProfile {
        rule_root: root,
        scope: &scope,
        tool_policy_digest: "tool-policy",
        observer: &roles,
    };
    let profile_hash = runtime
        .observe(&host, &adk_verification_spec())
        .unwrap()
        .profile()
        .hash()
        .unwrap();

    let render = |outcome: &CommandOutcome| {
        Ok(ReceiptResponse {
            status: 200,
            body: serde_json::to_value(outcome)?,
        })
    };
    commands::create(
        &pool,
        &state.id,
        &domain::input(),
        "create",
        Utc::now(),
        render,
    )
    .await
    .unwrap();
    // The upstream Work handover is fixture state. M5 transitions below use the real command writer.
    let tx = pool.begin().await.unwrap();
    let Preparation::Fresh(prepared) = command_transaction::prepare(
        tx,
        &state.id,
        "seed-handover",
        Utc::now(),
        StoreRequest::Command(Command::ConfirmStopped),
    )
    .await
    .unwrap() else {
        panic!("missing fixture command");
    };
    state.event_sequence = prepared.previous().unwrap().event_sequence + 1;
    let command_result = CommandResult {
        definition_revision: state.definition_revision,
        run_id: Some("run".into()),
        control_version: Some(1),
        event_sequence: state.event_sequence,
        control: state.control,
    };
    let decision = Decision {
        events: vec![Event {
            sequence: state.event_sequence,
            run_id: Some("run".into()),
            command_id: "seed-handover".into(),
            observed_at: Utc::now(),
            kind: EventKind::RunStarted,
        }],
        result: command_result,
        state: state.clone(),
        records: Vec::new(),
    };
    let staged = prepared.stage(Some(Ok(decision))).await.unwrap();
    let response = render(staged.outcome()).unwrap();
    let (tx, _) = staged.record_receipt(response).await.unwrap();
    tx.commit().await.unwrap();

    let raw = fsm::accept(
        &state,
        &job.reviewer.attempt_id,
        Some(StageAssessment::pass(Vec::new())),
    );
    let rejected = commands::execute(&pool, &state.id, &domain::envelope(raw), render)
        .await
        .unwrap();
    assert!(matches!(rejected.outcome, CommandOutcome::Decided(Err(_))));
    let mut request = job.clone();
    request.profile_hash = profile_hash;
    record(
        &pool,
        &state.id,
        &action_id,
        ReviewFact::Prepare(Box::new(request.clone())),
    )
    .await
    .unwrap();
    let resources = AdkResources::new(root, root).unwrap();
    let open = || {
        HostWorker::open(
            root,
            &state.id,
            "a",
            &host.host,
            "campaign",
            resources.clone(),
            Utc::now(),
        )
        .unwrap()
    };
    let mut worker = open();
    let transport = Provider {
        full: AtomicBool::new(true),
        sends: AtomicUsize::new(0),
    };
    let driver = ReviewDispatcher {
        campaign: &state.id,
        transport: &transport,
        runtime,
    };
    let headroom = Duration::from_secs(5);
    assert_eq!(
        driver
            .step(&pool, &mut worker, &action_id, headroom)
            .await
            .unwrap(),
        ReviewProgress::WaitingForSlot
    );
    transport.full.store(false, Ordering::SeqCst);
    assert_eq!(
        driver
            .step(&pool, &mut worker, &action_id, headroom)
            .await
            .unwrap(),
        ReviewProgress::AwaitingReply
    );
    drop(worker);
    let mut worker = open();
    assert_eq!(
        driver
            .step(&pool, &mut worker, &action_id, headroom)
            .await
            .unwrap(),
        ReviewProgress::Recorded
    );
    assert_eq!(transport.sends.load(Ordering::SeqCst), 1);
    let ReviewFact::Scope(test) = test_fact(&request, 1) else {
        unreachable!();
    };
    driver
        .scope_test(
            &pool,
            &action_id,
            Observation::Observed {
                evidence: test,
                observed_at: Utc::now(),
            },
        )
        .await
        .unwrap();
    driver.finalize(&pool, &action_id).await.unwrap();
    let records: Vec<String> = sqlx::query_scalar(
        "SELECT document->'envelope'->'payload'->>'class' FROM server_campaign_evidence WHERE campaign_id = $1 ORDER BY evidence_id",
    ).bind(&state.id).fetch_all(&pool).await.unwrap();
    assert_eq!(records, ["review_result", "review_scope"]);
    let final_state = store::get(&pool, &state.id).await.unwrap().unwrap();
    assert_eq!(final_state.nodes["a"].stage, Stage::Landing);
    drop(worker);
    pool.close().await;
    db.drop().await;
}
