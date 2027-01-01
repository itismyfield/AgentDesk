use super::commit_latch::{committed_nonce, latch_commit};
use crate::services::chat::*;

pub fn restart_file_nonce(root: &std::path::Path, name: &str) -> Option<String> {
    file_nonce(&root.join(name))
}

pub fn publish_restart_terminal(
    root: &std::path::Path,
    nonce: &str,
    body: &str,
    parent_dir_flushes: bool,
) -> std::io::Result<()> {
    let Some(identity) = request_artifact_path(root, "restart_persisted", nonce) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "restart-nonce-unsafe: refusing to publish a terminal artifact",
        ));
    };
    runtime_store::atomic_write(&identity, body).map_err(std::io::Error::other)?;
    latch_commit(nonce);
    match runtime_store::fsync_parent_dir(&identity) {
        Err(error) => {
            tracing::warn!(%error, "restart persisted parent dir fsync failed; commit proceeds");
            return Ok(());
        }
        Ok(()) if !parent_dir_flushes => return Ok(()),
        Ok(()) => {}
    }
    let staged = root.join(format!(".restart_persisted.idx.{}", uuid::Uuid::new_v4()));
    if let Err(error) = std::fs::hard_link(&identity, &staged)
        .and_then(|()| std::fs::rename(&staged, root.join("restart_persisted")))
    {
        discard_restart_artifact(&staged);
        tracing::warn!(%error, "restart persisted index refresh failed; commit proceeds");
    }
    Ok(())
}

use crate::services::chat::restart_terminal_proof::{
    TerminalProof, file_nonce, persisted_proof, request_artifact_path,
};

pub struct DeferredRestartPermit;

pub fn restart_request_matches(root: &std::path::Path, name: &str, nonce: &str) -> bool {
    !nonce.is_empty() && restart_file_nonce(root, name).as_deref() == Some(nonce)
}

pub struct DeferredRestartCancellationGuard {
    shared: Arc<SharedData>,
    root: std::path::PathBuf,
    nonce: String,
    armed: bool,
}

impl DeferredRestartCancellationGuard {
    pub fn new(shared: Arc<SharedData>, root: std::path::PathBuf, nonce: String) -> Self {
        Self {
            shared,
            root,
            nonce,
            armed: true,
        }
    }

    pub fn cancelled(&self) -> bool {
        restart_request_matches(&self.root, "restart_cancelled", &self.nonce)
    }

    pub fn disarm(&mut self) {
        self.armed = false;
    }
}

pub fn restart_commit_is_proven(root: &std::path::Path, nonce: &str) -> bool {
    committed_nonce().is_some() || persisted_proof(root, nonce) == TerminalProof::Proven
}

impl Drop for DeferredRestartCancellationGuard {
    fn drop(&mut self) {
        if !self.armed || restart_commit_is_proven(&self.root, &self.nonce) {
            return;
        }
        if self.cancelled() || restart_request_matches(&self.root, "restart_pending", &self.nonce) {
            rollback_deferred_restart(&self.shared);
        }
    }
}

pub fn begin_deferred_restart(shared: &SharedData) -> Option<DeferredRestartPermit> {
    shared.restart.intake_worker_lifecycle.fence_admission();
    shared.restart.legacy_deferred_begin();
    shared
        .restart
        .shutdown_counted
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .ok()
        .map(|_| DeferredRestartPermit)
}

pub async fn prepare_deferred_restart(
    shared: &Arc<SharedData>,
    root: &std::path::Path,
    nonce: String,
) -> Option<(DeferredRestartPermit, DeferredRestartCancellationGuard)> {
    let permit = begin_deferred_restart(shared)?;
    let guard = DeferredRestartCancellationGuard::new(shared.clone(), root.to_path_buf(), nonce);
    shared
        .restart
        .intake_worker_lifecycle
        .wait_until_drained()
        .await;
    if guard.cancelled() {
        return None;
    }
    shared.restart.legacy_deferred_ack();
    Some((permit, guard))
}

pub fn finish_deferred_restart(shared: &SharedData, _permit: DeferredRestartPermit) -> bool {
    let is_final = shared
        .restart
        .shutdown_remaining
        .fetch_sub(1, Ordering::AcqRel)
        == 1;
    shared
        .restart
        .shutdown_slot_consumed
        .store(true, Ordering::Release);
    is_final
}

pub fn commit_deferred_restart_sentinel(
    root: &std::path::Path,
    provider: &ProviderKind,
    nonce: &str,
    guard: &DeferredRestartCancellationGuard,
) -> std::io::Result<bool> {
    let request = std::fs::read_to_string(root.join("restart_pending")).unwrap_or_default();
    if guard.cancelled()
        || request.lines().find_map(|line| line.strip_prefix("nonce=")) != Some(nonce)
    {
        return Ok(false);
    }
    let identity = request_artifact_path(root, "restart_persisted", nonce).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "restart-nonce-unsafe")
    })?;
    if identity.try_exists()? {
        return Ok(persisted_proof(root, nonce) == TerminalProof::Proven);
    }
    let handoff = crate::services::chat::restart_report::prepare_handoff(&request, nonce)
        .map_err(std::io::Error::other)?;
    let body = format!(
        "nonce={nonce}\nprovider={}\ncommitted_at={}\n{handoff}",
        provider.as_str(),
        chrono::Utc::now().to_rfc3339()
    );
    publish_restart_terminal(root, nonce, &body, runtime_store::PARENT_DIR_FSYNC_FLUSHES)?;
    Ok(true)
}

fn discard_restart_artifact(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
}

pub fn identity_safe_dispose_restart_marker(root: &std::path::Path, nonce: &str) {
    let disposed = format!(".restart_pending.dispose.{}", uuid::Uuid::new_v4());
    if std::fs::rename(root.join("restart_pending"), root.join(&disposed)).is_ok() {
        restore_foreign_disposed_marker(root, &disposed, nonce);
    }
    if let Some(identity) = request_artifact_path(root, "restart_pending", nonce) {
        discard_restart_artifact(&identity);
    }
}

pub fn restore_foreign_disposed_marker(root: &std::path::Path, disposed: &str, nonce: &str) {
    let path = root.join(disposed);
    if restart_request_matches(root, disposed, nonce)
        || std::fs::hard_link(&path, root.join("restart_pending")).is_ok()
    {
        discard_restart_artifact(&path);
        return;
    }
    tracing::warn!(
        disposed = %path.display(),
        expected = nonce,
        found = ?restart_file_nonce(root, disposed),
        "restart-dispose-restore-eexist: keeping the disposed marker as recovery residue"
    );
}

pub fn release_deferred_restart_ownership(shared: &SharedData) {
    shared
        .restart
        .shutdown_counted
        .store(false, Ordering::Release);
    if shared
        .restart
        .shutdown_slot_consumed
        .swap(false, Ordering::AcqRel)
    {
        shared
            .restart
            .shutdown_remaining
            .fetch_add(1, Ordering::AcqRel);
    }
}

pub fn rollback_deferred_restart(shared: &SharedData) {
    shared.restart.intake_worker_lifecycle.unfence_admission();
    shared.restart.legacy_deferred_rollback();
    release_deferred_restart_ownership(shared);
}

pub fn restart_request_is_superseded(root: &std::path::Path, nonce: &str) -> bool {
    let marker = root.join("restart_pending");
    marker.exists() && !restart_request_matches(root, "restart_pending", nonce)
}
