mod policy;
mod runtime;
mod types;

pub use runtime::key::capture_initial_keys;
pub use runtime::{DecisionGate, KeyLookupOutcome, SecretString, installed, usage};
pub use types::{
    DecisionRequest, DecisionResult, DecisionValue, Feature, NoAnswerReason, OffReason, Question,
    Scope,
};

pub async fn initialize(
    [primary, fallback]: [Option<SecretString>; 2],
    cancel: &tokio_util::sync::CancellationToken,
) -> KeyLookupOutcome {
    use runtime::key::load;
    let mut first = tokio::process::Command::new("agent-op");
    let mut second = tokio::process::Command::new("agent-op");
    let ((primary, outcome), (fallback, fallback_outcome)) = tokio::join!(
        load(
            primary,
            &mut first,
            "op://AgentDesk/Gemini API/credential",
            cancel
        ),
        load(
            fallback,
            &mut second,
            "op://AgentDesk/Gemini API Fallback/credential",
            cancel
        ),
    );
    let outcome = match (outcome, fallback_outcome) {
        (KeyLookupOutcome::Cancelled, _) | (_, KeyLookupOutcome::Cancelled) => {
            KeyLookupOutcome::Cancelled
        }
        (_, KeyLookupOutcome::On) => KeyLookupOutcome::On,
        (outcome, _) => outcome,
    };
    if outcome != KeyLookupOutcome::Cancelled {
        let source = std::sync::Arc::new(|| {
            crate::config::snapshot().map(|config| config.decision_gate.clone())
        });
        runtime::install(
            std::sync::Arc::new(DecisionGate::new(source, [primary, fallback])),
            outcome,
        );
    }
    outcome
}

#[cfg(test)]
mod tests;
