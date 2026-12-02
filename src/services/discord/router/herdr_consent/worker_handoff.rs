use crate::db::intake_outbox::{consent_handoff, consent_projection::project};
use crate::domain::intake_consent::HoldInput;
use crate::intake_consent_authority::BeforeEffects;
use crate::services::session_host::policy::{
    consent::{Consent, ConsentStore, IntentRef},
    durable,
};
use sqlx::PgPool;

pub(super) async fn hold(
    pool: &PgPool,
    proof: BeforeEffects,
    store: &ConsentStore,
    expected: &Consent,
    intent: &IntentRef,
) -> Result<(), String> {
    let current = store
        .load(&expected.key)?
        .ok_or("consent custody missing")?;
    if current != *expected || !current.unresolved_intents().contains(intent) {
        return Err(
            "before-effects consent custody does not identify this exact worker payload".into(),
        );
    }
    let input = HoldInput::checked(&project(proof.row()), intent, durable::key(&current.key)?)?;
    consent_handoff::hold_before_effects(pool, proof, input).await
}
