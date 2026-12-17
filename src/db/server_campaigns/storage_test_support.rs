use crate::db::server_campaigns::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::campaign::model::*;
use crate::services::campaign_execution::{commands, control::test_support as domain};
use sqlx::PgPool;

pub(super) const PRESENCE_UNBOUND_WAKEUP: (i64, &[&str]) = (
    242,
    &[
        "function:adk_notify_presence_unbound",
        "trigger:sessions:adk_presence_sessions_wakeup",
        "trigger:session_key_aliases:adk_presence_aliases_wakeup",
        "trigger:routine_runs:adk_presence_runs_wakeup",
    ],
);

pub(super) const OWNER_CONTROL_WAKEUP: (i64, &[&str]) = (
    240,
    &[
        "function:adk_notify_owner_control",
        "trigger:intake_session_owners:adk_owner_control_wakeup",
        "trigger:intake_outbox:adk_owner_intake_wakeup",
    ],
);

pub(super) fn render(outcome: &CommandOutcome) -> StoreResult<ReceiptResponse> {
    Ok(ReceiptResponse {
        status: match outcome {
            CommandOutcome::Decided(Ok(_)) => 200,
            CommandOutcome::Decided(Err(_)) => 409,
            CommandOutcome::NotFound => 404,
        },
        body: serde_json::to_value(outcome)?,
    })
}

pub(crate) async fn execute(
    pool: &PgPool,
    id: &str,
    envelope: &CommandEnvelope,
) -> StoreResult<CommandReply> {
    commands::execute(pool, id, envelope, render).await
}

pub(crate) struct Harness {
    pub fixture: TestPostgresDb,
    pub pool: PgPool,
}

impl Harness {
    pub async fn new() -> Self {
        let fixture = TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        Self { fixture, pool }
    }

    // This fixture can seed only its own isolated database, never a caller's pool.
    pub async fn seed(&self, state: CampaignState) {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("INSERT INTO server_campaign_keys (campaign_id) VALUES ($1)")
            .bind(&state.id)
            .execute(&mut *tx)
            .await
            .unwrap();
        let event = Event {
            sequence: state.event_sequence,
            run_id: state.run.as_ref().map(|r| r.id.clone()),
            command_id: "fixture".into(),
            observed_at: domain::now(),
            kind: EventKind::DefinitionCreated,
        };
        let result = CommandResult {
            definition_revision: state.definition_revision,
            run_id: event.run_id.clone(),
            control_version: state.run.as_ref().map(|r| r.control_version),
            event_sequence: state.event_sequence,
            control: state.control,
        };
        persist_for_test(
            &mut tx,
            None,
            &Decision {
                records: Vec::new(),
                state,
                events: vec![event],
                result,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    pub async fn reconnect(&mut self) {
        self.pool.close().await;
        self.pool = self.fixture.connect_and_migrate().await;
    }

    pub async fn close(self) {
        self.pool.close().await;
        self.fixture.drop().await;
    }
}

pub(crate) fn envelope(key: &str, command: Command) -> CommandEnvelope {
    CommandEnvelope {
        idempotency_key: key.into(),
        observed_at: domain::now(),
        command,
    }
}

pub(crate) async fn send(pool: &PgPool, key: &str, command: Command) -> CommandOutcome {
    execute(pool, "campaign", &envelope(key, command))
        .await
        .unwrap()
        .outcome
}

pub(crate) fn applied(outcome: CommandOutcome) -> CommandResult {
    match outcome {
        CommandOutcome::Decided(Ok(result)) => result,
        other => panic!("expected decision, got {other:?}"),
    }
}

pub(crate) fn rejected(outcome: CommandOutcome, code: RejectionCode) {
    assert_eq!(outcome, CommandOutcome::Decided(Err(Rejection::new(code))));
}

pub(super) fn edit(revision: u64, title: &str) -> Command {
    let mut definition = domain::input();
    definition.title = title.into();
    Command::EditDefinition {
        expected_revision: revision,
        definition,
        change: None,
    }
}

pub(crate) fn stop(mode: StopMode) -> Command {
    Command::RequestStop {
        expected_revision: 1,
        expected_run: "run".into(),
        mode,
    }
}
