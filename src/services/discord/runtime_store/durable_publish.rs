//! Opt-in durable publication: the `atomic_write` sequence, then, only after a successful rename,
//! a flush of the parent and of the directories up to a trusted root.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use super::durable_ancestors::fsync_created_ancestors;
use super::{AtomicWriteContext, PARENT_DIR_FSYNC_FLUSHES, classify_io_error};

mod publish_outcome {
    use super::FlushStatus;

    /// Step that failed before the rename made the new bytes visible.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum PrePublishStage {
        CreateDir,
        CreateTemp,
        Write,
        FileSync,
        Rename,
    }

    /// Nothing was published; the target still holds its previous bytes (or is still absent).
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct PrePublishError {
        pub stage: PrePublishStage,
        /// The same text `atomic_write` returns for this failure, ENOSPC classification included.
        pub message: String,
    }

    /// The new bytes are visible at the target path.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Published {
        pub flush_status: FlushStatus,
    }
}

#[cfg(not(any(test, feature = "test-support")))]
pub(crate) use publish_outcome::{PrePublishError, PrePublishStage, Published};
#[cfg(any(test, feature = "test-support"))]
pub use publish_outcome::{PrePublishError, PrePublishStage, Published};

impl std::fmt::Display for PrePublishError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Directory flush that failed after the rename.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncStage {
    ParentOpen,
    ParentSync,
    Ancestors,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlushStatus {
    /// The parent and every directory up to the trusted root were flushed.
    Flushed,
    /// The rename is visible, but this platform offers no directory flush.
    UnflushedPlatform,
    /// The rename is visible, but a directory flush failed: durability is unconfirmed.
    SyncFailed { stage: SyncStage, error: String },
}

#[cfg(any(test, feature = "test-support"))]
pub fn publish_durable_for_test(
    root: &Path,
    path: &Path,
    data: &str,
) -> Result<Published, PrePublishError> {
    publish_durable(root, path, data)
}

/// Publishes `data` at `path`, then flushes its parent and the directories up to `root`, the
/// deepest directory whose own entry the caller already trusts to be durable.
pub(crate) fn publish_durable(
    root: &Path,
    path: &Path,
    data: &str,
) -> Result<Published, PrePublishError> {
    write_and_rename(path, data)?;
    Ok(Published {
        flush_status: flush_published(root, path),
    })
}

fn write_and_rename(path: &Path, data: &str) -> Result<(), PrePublishError> {
    let failed = |stage, prefix| {
        move |error| PrePublishError {
            stage,
            message: classify_io_error(prefix, error),
        }
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(failed(PrePublishStage::CreateDir, "create_dir_all"))?;
    }
    let unique = uuid::Uuid::new_v4().simple();
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = path.with_file_name(format!(".{file_name}.{unique}.tmp"));
    #[cfg(any(test, feature = "test-support"))]
    flush_probe::inject(path, flush_probe::Step::CreateTemp, &tmp)
        .map_err(failed(PrePublishStage::CreateTemp, "create_tmp"))?;
    let mut file =
        fs::File::create(&tmp).map_err(failed(PrePublishStage::CreateTemp, "create_tmp"))?;
    #[cfg(any(test, feature = "test-support"))]
    flush_probe::inject(path, flush_probe::Step::Write, &tmp)
        .map_err(failed(PrePublishStage::Write, "write_all"))?;
    file.write_all(data.as_bytes())
        .map_err(failed(PrePublishStage::Write, "write_all"))?;
    #[cfg(any(test, feature = "test-support"))]
    flush_probe::inject(path, flush_probe::Step::FileSync, &tmp)
        .map_err(failed(PrePublishStage::FileSync, "sync_all"))?;
    file.sync_all()
        .map_err(failed(PrePublishStage::FileSync, "sync_all"))?;
    super::log_discord_inflight_atomic_replace(path);
    #[cfg(any(test, feature = "test-support"))]
    super::rename_fault::before(path, &tmp);
    let renamed = fs::rename(&tmp, path);
    #[cfg(any(test, feature = "test-support"))]
    super::rename_fault::after(path, &renamed);
    renamed.map_err(failed(PrePublishStage::Rename, "rename"))
}

/// Checks platform support before a writer replaces an existing recovery-critical snapshot.
pub fn directory_flush_supported(path: &Path) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if flush_probe::unflushed_platform(path) {
        return false;
    }
    let _ = path;
    PARENT_DIR_FSYNC_FLUSHES
}

fn flush_published(root: &Path, path: &Path) -> FlushStatus {
    if !directory_flush_supported(path) {
        return FlushStatus::UnflushedPlatform;
    }
    if let Err((stage, error)) = flush_parent(path) {
        return FlushStatus::SyncFailed {
            stage,
            error: error.to_string(),
        };
    }
    match fsync_created_ancestors(root, path) {
        Ok(()) => FlushStatus::Flushed,
        Err(error) => FlushStatus::SyncFailed {
            stage: SyncStage::Ancestors,
            error: error.to_string(),
        },
    }
}

/// The `fsync_parent_dir` contract (read-only open, then `sync_all`), reporting which half failed.
fn flush_parent(path: &Path) -> Result<(), (SyncStage, io::Error)> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    flush_dir(path, parent, SyncStage::ParentOpen, SyncStage::ParentSync)
}

/// Read-only open of `dir` (opening a directory for writing fails with `EISDIR`), then `sync_all`.
pub(super) fn flush_dir(
    target: &Path,
    dir: &Path,
    open_stage: SyncStage,
    sync_stage: SyncStage,
) -> Result<(), (SyncStage, io::Error)> {
    #[cfg(any(test, feature = "test-support"))]
    match flush_probe::dir_decision(target, open_stage, dir) {
        flush_probe::Decision::Proceed => {}
        flush_probe::Decision::Fail(stage, error) => return Err((stage, error)),
    }
    #[cfg(not(any(test, feature = "test-support")))]
    let _ = target;
    let opened = fs::File::open(dir).map_err(|error| (open_stage, error));
    let synced = opened.and_then(|file| file.sync_all().map_err(|error| (sync_stage, error)));
    #[cfg(any(test, feature = "test-support"))]
    flush_probe::record(
        target,
        synced.as_ref().err().map_or(sync_stage, |e| e.0),
        dir,
        synced.is_ok(),
    );
    synced
}

/// Flushes `path`'s parent and the directories up to `root` before `path` is published, so
/// files written in place there are durable before the publication that vouches for them.
pub fn flush_chain_before_publish(root: &Path, path: &Path) -> FlushStatus {
    flush_published(root, path)
}

/// `fsync_parent_dir`, then the directories up to the runtime root, for writers that classify the
/// post-rename outcome themselves; outside the runtime root only the parent is synced.
pub fn fsync_parent_and_ancestors(path: &Path) -> io::Result<()> {
    super::fsync_parent_dir(path)?;
    match super::runtime_root() {
        Some(root) if path.starts_with(&root) => fsync_created_ancestors(&root, path),
        _ => Ok(()),
    }
}

/// Flushes the parent after a successful removal so a crash cannot bring the file back; a
/// failure is only logged, because the removal already happened.
pub fn sync_removed(path: &Path) {
    if PARENT_DIR_FSYNC_FLUSHES && let Err((stage, error)) = flush_parent(path) {
        tracing::warn!(
            path = %path.display(),
            stage = ?stage,
            error = %error,
            removed = true,
            "recovery-critical file removed; directory sync failed (removal durability unconfirmed)"
        );
    }
}

/// After a rename of `from` to `to`, flushes the destination chain up to `root`, then the source,
/// so a crash never keeps the removal without the copy; failures are only logged.
pub fn sync_moved(root: &Path, from: &Path, to: &Path) {
    let failed = match flush_published(root, to) {
        FlushStatus::Flushed => flush_parent(from)
            .err()
            .map(|(stage, error)| (stage, error.to_string())),
        FlushStatus::UnflushedPlatform => None,
        FlushStatus::SyncFailed { stage, error } => Some((stage, error)),
    };
    if let Some((stage, error)) = failed {
        tracing::warn!(
            from = %from.display(),
            to = %to.display(),
            stage = ?stage,
            error = %error,
            moved = true,
            "recovery-critical file moved; directory sync failed (move durability unconfirmed)"
        );
    }
}

/// Recovery-critical publication of `<trusted root>/<store>/<provider>/<file>`, the trusted root
/// being the runtime root in production; store and provider names come from the path.
pub fn publish_store_row(path: &Path, data: &str) -> Result<(), String> {
    fn name(dir: Option<&Path>) -> Option<&str> {
        dir.and_then(Path::file_name).and_then(|name| name.to_str())
    }
    let mut above = path.ancestors().skip(1);
    let (provider, store) = (name(above.next()), name(above.next()));
    let root = above.next().unwrap_or(Path::new(""));
    let mut context = AtomicWriteContext::new(store.unwrap_or("unknown")).durable_root(root);
    context.provider = provider;
    let stem = path.file_stem().and_then(|stem| stem.to_str());
    context.channel_id = stem.and_then(|stem| stem.parse().ok());
    critical_publish(path, data, context)
}

/// Trusted root of a context: the one it names, else the runtime root every store hangs from.
fn trusted_root(context: &AtomicWriteContext<'_>) -> std::path::PathBuf {
    match context.durable_root {
        Some(root) => root.to_path_buf(),
        // Without a runtime root no chain can be bounded, so the ancestor flush reports failure.
        None => super::runtime_root().unwrap_or_default(),
    }
}

fn log_flush_status(path: &Path, context: &AtomicWriteContext<'_>, status: &FlushStatus) {
    match status {
        FlushStatus::Flushed => {}
        FlushStatus::UnflushedPlatform => tracing::debug!(
            store = context.store,
            path = %path.display(),
            provider = ?context.provider,
            channel_id = ?context.channel_id,
            published = true,
            "snapshot published without a directory flush on this platform (durability unconfirmed)"
        ),
        FlushStatus::SyncFailed { stage, error } => tracing::warn!(
            store = context.store,
            path = %path.display(),
            provider = ?context.provider,
            token_hash = ?context.token_hash,
            channel_id = ?context.channel_id,
            session_key = ?context.session_key,
            turn_id = ?context.turn_id,
            stage = ?stage,
            error = %error,
            published = true,
            "recovery-critical snapshot published; directory sync failed (durability unconfirmed)"
        ),
    }
}

/// Recovery-critical publication: only a pre-rename failure is an `Err` (same text and log as
/// before); a later flush failure is logged as published so callers never roll memory back.
pub fn critical_publish(
    path: &Path,
    data: &str,
    context: AtomicWriteContext<'_>,
) -> Result<(), String> {
    critical_publish_status(path, data, context).map(|_| ())
}

pub fn critical_publish_status(
    path: &Path,
    data: &str,
    context: AtomicWriteContext<'_>,
) -> Result<FlushStatus, String> {
    match publish_durable(&trusted_root(&context), path, data) {
        Ok(published) => {
            log_flush_status(path, &context, &published.flush_status);
            #[cfg(any(test, feature = "test-support"))]
            if published.flush_status == FlushStatus::Flushed {
                flush_probe::after_publish(path);
            }
            Ok(published.flush_status)
        }
        Err(error) => {
            tracing::error!(
                store = context.store,
                path = %path.display(),
                provider = ?context.provider,
                token_hash = ?context.token_hash,
                channel_id = ?context.channel_id,
                session_key = ?context.session_key,
                turn_id = ?context.turn_id,
                stage = ?error.stage,
                error = %error.message,
                "recovery-critical atomic write failed"
            );
            Err(error.message)
        }
    }
}

pub fn retry_published_status(path: &Path, context: AtomicWriteContext<'_>) -> FlushStatus {
    let status = flush_published(&trusted_root(&context), path);
    log_flush_status(path, &context, &status);
    status
}

/// Best-effort durable publication: never fails its caller, but every failure is logged.
pub fn best_effort_publish_logged(path: &Path, data: &str, context: AtomicWriteContext<'_>) {
    match publish_durable(&trusted_root(&context), path, data) {
        Ok(published) => log_flush_status(path, &context, &published.flush_status),
        Err(error) => tracing::warn!(
            store = context.store,
            path = %path.display(),
            provider = ?context.provider,
            token_hash = ?context.token_hash,
            channel_id = ?context.channel_id,
            session_key = ?context.session_key,
            turn_id = ?context.turn_id,
            stage = ?error.stage,
            error = %error.message,
            "best-effort atomic write failed"
        ),
    }
}

/// The plain `atomic_write` with the recovery-critical failure log, kept for test fixtures.
#[cfg(any(test, feature = "test-support"))]
pub fn critical_atomic_write(
    path: &Path,
    data: &str,
    context: AtomicWriteContext<'_>,
) -> Result<(), String> {
    super::atomic_write(path, data).map_err(|error| {
        tracing::error!(
            store = context.store,
            path = %path.display(),
            provider = ?context.provider,
            token_hash = ?context.token_hash,
            channel_id = ?context.channel_id,
            error = %error,
            "recovery-critical atomic write failed"
        );
        error
    })
}

/// Test-only view of every directory flush and injected step failure, scoped by target path so
/// parallel tests in separate temp directories never see each other's events.
#[cfg(any(test, feature = "test-support"))]
pub mod flush_probe {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Condvar, Mutex};

    use super::SyncStage;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Step {
        Read,
        ConfirmFileSync,
        UnflushedPlatform,
        CreateTemp,
        Write,
        FileSync,
        ParentOpen,
        ParentSync,
        Ancestors,
    }

    impl Step {
        fn of(stage: SyncStage) -> Self {
            match stage {
                SyncStage::ParentOpen => Step::ParentOpen,
                SyncStage::ParentSync => Step::ParentSync,
                SyncStage::Ancestors => Step::Ancestors,
            }
        }
    }

    /// One write or flush step, with the target's bytes as they stood when it ran.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Event {
        pub target: PathBuf,
        pub step: Step,
        pub dir: PathBuf,
        pub ok: bool,
        pub target_bytes: Option<String>,
    }

    /// Holds a flush until released; `entered` reports that a flush reached it.
    #[derive(Default)]
    pub struct Gate {
        state: Mutex<(bool, bool)>,
        changed: Condvar,
    }

    impl Gate {
        pub fn release(&self) {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).1 = true;
            self.changed.notify_all();
        }

        pub fn wait_entered(&self, timeout: std::time::Duration) -> bool {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let (guard, _) = self
                .changed
                .wait_timeout_while(guard, timeout, |state| !state.0)
                .unwrap_or_else(|e| e.into_inner());
            guard.0
        }

        fn pass(&self) {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.0 = true;
            self.changed.notify_all();
            while !guard.1 {
                guard = self.changed.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
        }
    }

    /// What a watched scope does to flushes under it.
    #[derive(Clone, Default)]
    pub struct Plan {
        /// Every attempt of these steps fails with `EIO`.
        pub fail: Vec<Step>,
        /// Parent flushes wait here before running.
        pub block: Option<Arc<Gate>>,
    }

    struct Entry {
        scope: PathBuf,
        plan: Plan,
        events: Vec<Event>,
        fail_once: Vec<Step>,
        after_publish: Option<Arc<Gate>>,
    }

    static WATCHED: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

    /// Applies `plan` to every target under `scope` until dropped.
    pub struct Watch(PathBuf);

    impl Watch {
        pub fn new(scope: &Path, plan: Plan) -> Self {
            WATCHED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(Entry {
                    scope: scope.to_path_buf(),
                    plan,
                    events: Vec::new(),
                    fail_once: Vec::new(),
                    after_publish: None,
                });
            Self(scope.to_path_buf())
        }

        pub fn pause_after_durable_publish(&self, gate: Arc<Gate>) {
            let mut watched = WATCHED.lock().unwrap_or_else(|error| error.into_inner());
            watched
                .iter_mut()
                .rev()
                .find(|entry| entry.scope == self.0)
                .expect("live probe watch")
                .after_publish = Some(gate);
        }

        pub fn fail_once(&self, step: Step) {
            let mut watched = WATCHED.lock().unwrap_or_else(|error| error.into_inner());
            watched
                .iter_mut()
                .rev()
                .find(|entry| entry.scope == self.0)
                .expect("live probe watch")
                .fail_once
                .push(step);
        }

        pub fn events(&self) -> Vec<Event> {
            WATCHED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .find(|entry| entry.scope == self.0)
                .map(|entry| entry.events.clone())
                .unwrap_or_default()
        }

        /// Successful `step`s for targets under `scope`, as the directories they ran on.
        pub fn flushed(&self, step: Step) -> Vec<PathBuf> {
            self.events()
                .into_iter()
                .filter(|event| event.step == step && event.ok)
                .map(|event| event.dir)
                .collect()
        }

        pub fn count(&self, step: Step) -> usize {
            self.events().iter().filter(|e| e.step == step).count()
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            let mut watched = WATCHED.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(index) = watched.iter().position(|entry| entry.scope == self.0) {
                watched.remove(index);
            }
        }
    }

    fn plan_for(target: &Path) -> Option<Plan> {
        WATCHED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .rev()
            .find(|entry| target.starts_with(&entry.scope))
            .map(|entry| entry.plan.clone())
    }

    pub(super) fn after_publish(target: &Path) {
        let gate = WATCHED
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .rev()
            .find(|entry| target.starts_with(&entry.scope))
            .and_then(|entry| entry.after_publish.clone());
        if let Some(gate) = gate {
            gate.pass();
        }
    }

    fn consume_failure(target: &Path, step: Step) -> bool {
        let mut watched = WATCHED.lock().unwrap_or_else(|error| error.into_inner());
        let Some(entry) = watched
            .iter_mut()
            .rev()
            .find(|entry| target.starts_with(&entry.scope))
        else {
            return false;
        };
        if let Some(index) = entry.fail_once.iter().position(|&once| once == step) {
            entry.fail_once.remove(index);
            true
        } else {
            entry.plan.fail.contains(&step)
        }
    }

    pub(super) fn unflushed_platform(path: &Path) -> bool {
        let unsupported =
            plan_for(path).is_some_and(|plan| plan.fail.contains(&Step::UnflushedPlatform));
        if unsupported {
            push(path, Step::UnflushedPlatform, path, false);
        }
        unsupported
    }

    pub fn snapshot_read(path: &Path) -> std::io::Result<()> {
        let result = inject(path, Step::Read, path);
        if result.is_err()
            && plan_for(path).is_some_and(|plan| plan.fail.contains(&Step::ParentOpen))
        {
            return Err(std::io::Error::from_raw_os_error(13));
        }
        result
    }

    pub fn snapshot_sync(path: &Path) -> std::io::Result<()> {
        inject(path, Step::ConfirmFileSync, path)
    }

    fn eio() -> std::io::Error {
        std::io::Error::from_raw_os_error(5)
    }

    /// Injected failure of a pre-publication step; every attempt is recorded.
    pub(super) fn inject(target: &Path, step: Step, tmp: &Path) -> std::io::Result<()> {
        let fail = consume_failure(target, step);
        push(target, step, tmp, !fail);
        if fail { Err(eio()) } else { Ok(()) }
    }

    pub(super) enum Decision {
        Proceed,
        Fail(SyncStage, std::io::Error),
    }

    pub(super) fn dir_decision(target: &Path, open_stage: SyncStage, dir: &Path) -> Decision {
        let Some(plan) = plan_for(target) else {
            return Decision::Proceed;
        };
        if open_stage == SyncStage::ParentOpen
            && let Some(gate) = &plan.block
        {
            gate.pass();
        }
        let sync_stage = match open_stage {
            SyncStage::ParentOpen => SyncStage::ParentSync,
            other => other,
        };
        for stage in [open_stage, sync_stage] {
            if consume_failure(target, Step::of(stage)) {
                record(target, stage, dir, false);
                return Decision::Fail(stage, eio());
            }
        }
        Decision::Proceed
    }

    pub(super) fn record(target: &Path, stage: SyncStage, dir: &Path, ok: bool) {
        push(target, Step::of(stage), dir, ok);
    }

    fn push(target: &Path, step: Step, dir: &Path, ok: bool) {
        let target_bytes = std::fs::read_to_string(target).ok();
        let mut watched = WATCHED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = watched
            .iter_mut()
            .rev()
            .find(|entry| target.starts_with(&entry.scope))
        {
            entry.events.push(Event {
                target: target.to_path_buf(),
                step,
                dir: dir.to_path_buf(),
                ok,
                target_bytes,
            });
        }
    }
}
