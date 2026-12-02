use std::collections::BTreeMap;

use crate::db::server_campaigns::*;
use crate::domain::campaign::model::*;
use crate::services::campaign_execution::control::test_support as domain;
use crate::services::krx_db_tests::server_campaigns_storage::{
    Harness, applied, edit, rejected, send, stop,
};
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::{PgPool, Postgres, Transaction};

fn observe(binding: &AttemptBinding, observation: ActionObservation) -> Command {
    Command::ObserveAction {
        action_id: "action".into(),
        binding: Box::new(binding.clone()),
        observation,
    }
}

async fn ack(
    pool: &PgPool,
    key: &str,
    expected_run: &str,
    gate: &HostGate,
    version: u64,
) -> CommandOutcome {
    send(
        pool,
        key,
        Command::AcknowledgeFence {
            expected_run: expected_run.into(),
            target: gate.clone(),
            control_version: version,
        },
    )
    .await
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct FakeGate {
    target: HostGate,
    run_id: String,
    version: u64,
    fenced: bool,
    journal: BTreeMap<String, (AttemptBinding, Option<String>)>,
    effects: u32,
}

impl FakeGate {
    async fn install(pool: &PgPool, binding: &AttemptBinding) {
        sqlx::query(
            "CREATE TABLE fake_host_gate (id INTEGER PRIMARY KEY, document JSONB NOT NULL)",
        )
        .execute(pool)
        .await
        .unwrap();
        let gate = Self {
            target: binding.session.gate.clone(),
            run_id: binding.run_id.clone(),
            version: 1,
            fenced: false,
            journal: BTreeMap::new(),
            effects: 0,
        };
        sqlx::query("INSERT INTO fake_host_gate VALUES (1, $1)")
            .bind(Json(gate))
            .execute(pool)
            .await
            .unwrap();
    }

    async fn load(pool: &PgPool) -> Self {
        sqlx::query_scalar::<_, Json<Self>>("SELECT document FROM fake_host_gate WHERE id = 1")
            .fetch_one(pool)
            .await
            .unwrap()
            .0
    }

    async fn save(&self, tx: &mut Transaction<'_, Postgres>) {
        sqlx::query("UPDATE fake_host_gate SET document = $1 WHERE id = 1")
            .bind(Json(self))
            .execute(&mut **tx)
            .await
            .unwrap();
    }

    async fn initiate(
        pool: &PgPool,
        binding: &AttemptBinding,
        crash_before_receipt: bool,
    ) -> Option<String> {
        let mut tx = pool.begin().await.unwrap();
        let mut gate = sqlx::query_scalar::<_, Json<Self>>(
            "SELECT document FROM fake_host_gate WHERE id = 1 FOR UPDATE",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap()
        .0;
        if let Some((recorded, receipt)) = gate.journal.get("action") {
            return (recorded == binding).then(|| receipt.clone()).flatten();
        }
        if gate.fenced
            || gate.version != binding.control_version
            || gate.target != binding.session.gate
            || gate.run_id != binding.run_id
        {
            return None;
        }
        gate.effects += 1;
        let receipt = (!crash_before_receipt).then(|| "fake-effect-receipt".into());
        gate.journal
            .insert("action".into(), (binding.clone(), receipt.clone()));
        gate.save(&mut tx).await;
        tx.commit().await.unwrap();
        receipt
    }

    async fn fence(pool: &PgPool, version: u64) {
        let mut tx = pool.begin().await.unwrap();
        let mut gate = sqlx::query_scalar::<_, Json<Self>>(
            "SELECT document FROM fake_host_gate WHERE id = 1 FOR UPDATE",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap()
        .0;
        gate.version = version;
        gate.fenced = true;
        gate.save(&mut tx).await;
        tx.commit().await.unwrap();
    }
}

#[tokio::test]
async fn fake_gate_crash_after_start_before_receipt_keeps_unknown_and_never_repeats_pg() {
    let mut h = Harness::new().await;
    let state = domain::with_action(ActionState::StartPending, false);
    let binding = domain::binding(&state);
    h.seed(state).await;
    FakeGate::install(&h.pool, &binding).await;
    assert_eq!(FakeGate::initiate(&h.pool, &binding, true).await, None);
    h.reconnect().await;
    assert_eq!(FakeGate::initiate(&h.pool, &binding, false).await, None);
    assert_eq!(FakeGate::load(&h.pool).await.effects, 1);
    applied(
        send(
            &h.pool,
            "unknown",
            observe(
                &binding,
                ActionObservation::Unknown {
                    reason: "fake host crashed after effect, receipt missing".into(),
                },
            ),
        )
        .await,
    );
    let restored = get(&h.pool, "campaign").await.unwrap().unwrap();
    assert_eq!(
        restored.run.as_ref().unwrap().actions["action"].state,
        ActionState::Unknown
    );
    applied(send(&h.pool, "stop", stop(StopMode::Immediate)).await);
    FakeGate::fence(&h.pool, 2).await;
    h.reconnect().await;
    rejected(
        ack(
            &h.pool,
            "unclassified-ack",
            &binding.run_id,
            &binding.session.gate,
            2,
        )
        .await,
        RejectionCode::UnreconciledActions,
    );
    rejected(
        send(&h.pool, "unclassified-fence", Command::ConfirmStopFence).await,
        RejectionCode::FenceIncomplete,
    );
    rejected(
        send(&h.pool, "unsafe-edit", edit(1, "Unsafe")).await,
        RejectionCode::InvalidState,
    );
    rejected(
        send(&h.pool, "unsafe-stopped", Command::ConfirmStopped).await,
        RejectionCode::FenceIncomplete,
    );
    assert_eq!(FakeGate::initiate(&h.pool, &binding, false).await, None);
    assert_eq!(FakeGate::load(&h.pool).await.effects, 1);
    h.close().await;
}
