//! Only fixed labels enter diagnostics; approval dedup never depends on progress deltas.
use super::inflight_identity::Kind;
use super::*;
use std::sync::LazyLock;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rejection {
    ReadFailed {
        phase: &'static str,
        field: &'static str,
    },
    InputsChanged {
        phase: &'static str,
        field: &'static str,
    },
    GuardRejected {
        guard: &'static str,
    },
    Superseded {
        phase: &'static str,
        field: &'static str,
    },
}
impl Rejection {
    pub(super) fn collected(phase: &'static str, error: &str) -> Self {
        let field = match error {
            "owner_epoch" => "owner.epoch",
            "membership" => "owner.membership",
            "providers_busy" => "providers_busy",
            "watch_busy" => "watch_busy",
            "registry_busy" => "registry_busy",
            "core_busy" => "core_busy",
            _ => {
                return Self::ReadFailed {
                    phase,
                    field: "snapshot",
                };
            }
        };
        Self::Superseded { phase, field }
    }
    pub(super) fn retryable(&self) -> bool {
        matches!(
            self,
            Self::InputsChanged {
                phase: "admission_pair",
                ..
            } | Self::Superseded { .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Signature {
    Accepted(Kind),
    Rejected(Rejection),
}
type Slot = (u64, String, u64, &'static str);
static LOGGED: LazyLock<Mutex<BTreeMap<Slot, Signature>>> = LazyLock::new(Default::default);

pub(super) fn record(
    provider: &ProviderKind,
    channel: ChannelId,
    slot: &'static str,
    phase: &'static str,
    result: Result<Kind, Rejection>,
    ignored: &[&'static str],
) -> bool {
    let phase = match &result {
        Err(
            Rejection::ReadFailed { phase, .. }
            | Rejection::InputsChanged { phase, .. }
            | Rejection::Superseded { phase, .. },
        ) => *phase,
        Err(Rejection::GuardRejected { .. }) => "admission_guard",
        Ok(_) => phase,
    };
    let generation = runtime_store::process_generation();
    let signature = match result {
        Ok(kind) => Signature::Accepted(kind),
        Err(error) => Signature::Rejected(error),
    };
    let key = (
        generation,
        provider.as_str().to_owned(),
        channel.get(),
        slot,
    );
    let mut logged = lock(&LOGGED);
    if logged.get(&key) == Some(&signature) {
        return false;
    }
    logged.insert(key, signature.clone());
    drop(logged);
    tracing::info!(boot_generation = generation, channel_id = channel.get(),
        provider = provider.as_str(), slot, phase, result = ?signature,
        ignored_fields = ?ignored, legacy_raw_would_reject = !ignored.is_empty(),
        "[turn_presence] inflight_admission");
    true
}
