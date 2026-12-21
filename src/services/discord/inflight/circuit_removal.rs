use super::relay_circuit_evidence;
use super::*;

pub(super) trait CircuitDiscardGuard {
    fn state_path(&self) -> &Path;
}

impl CircuitDiscardGuard for super::store::InflightStateFileLock {
    fn state_path(&self) -> &Path {
        self.state_path()
    }
}

pub(super) fn handoff_before_discard_locked(
    guard: &impl CircuitDiscardGuard,
) -> Result<(), String> {
    let path = guard.state_path();
    let data = match fs::read_to_string(path) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    let value: serde_json::Value =
        serde_json::from_str(&data).map_err(|error| error.to_string())?;
    let Some(pending) = value.get("pending_circuit_evidence") else {
        return Ok(());
    };
    let pending: Vec<relay_circuit_evidence::CircuitDeliveryEvidence> =
        serde_json::from_value(pending.clone()).map_err(|error| error.to_string())?;
    let runtime = path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .ok_or("inflight path lacks runtime root")?;
    for evidence in &pending {
        relay_circuit_evidence::handoff(runtime, evidence)?;
    }
    Ok(())
}

pub(super) fn delete(provider: &ProviderKind, channel: u64) -> bool {
    let Some(root) = inflight_runtime_root() else {
        return false;
    };
    let path = inflight_state_path(&root, provider, channel);
    let Ok(lock) = lock_inflight_state_path(&path) else {
        return false;
    };
    if receipt_protected_path(&path) || handoff_before_discard_locked(&lock).is_err() {
        return false;
    }
    log_inflight_remove_for_path(provider, channel, "delete_inflight_state_file", &path);
    super::row_removed::unlink(&path, || fs::remove_file(&path)).is_ok()
}
