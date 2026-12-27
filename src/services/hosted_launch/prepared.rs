use super::*;
pub(super) fn pending(
    owner: HostedOwner,
    nonce: &str,
    relay: &super::RecordedRelay,
) -> HostedExecution {
    let source = super::source_ref(&owner, nonce);
    let source = super::SourceRef {
        initial_source: relay.as_ref().and_then(|relay| relay.cancel_source()),
        ..source
    };
    HostedExecution::pending(owner, nonce.to_owned(), source)
}
