use std::fs;
use std::io::{self, Write};
use std::path::Path;

use super::durable_ancestors::fsync_created_ancestors;
use super::{AtomicWriteContext, PARENT_DIR_FSYNC_FLUSHES, classify_io_error};
use publish_outcome::Step;

mod publish_outcome {
    use super::{FlushStatus, SyncStage};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Step {
        CreateTemp,
        Write,
        FileSync,
        ParentOpen,
        ParentSync,
        Ancestors,
    }

    impl Step {
        pub(super) fn of(stage: SyncStage) -> Self {
            match stage {
                SyncStage::ParentOpen => Step::ParentOpen,
                SyncStage::ParentSync => Step::ParentSync,
                SyncStage::Ancestors => Step::Ancestors,
            }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum PrePublishStage {
        CreateDir,
        CreateTemp,
        Write,
        FileSync,
        Rename,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct PrePublishError {
        pub stage: PrePublishStage,
        pub message: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Published {
        pub flush_status: FlushStatus,
    }
}

pub use publish_outcome::PrePublishStage;
pub(crate) use publish_outcome::{PrePublishError, Published};

impl std::fmt::Display for PrePublishError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncStage {
    ParentOpen,
    ParentSync,
    Ancestors,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlushStatus {
    Flushed,
    UnflushedPlatform,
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

pub(crate) fn publish_durable(
    root: &Path,
    path: &Path,
    data: &str,
) -> Result<Published, PrePublishError> {
    publish_durable_with(root, path, |file| file.write_all(data.as_bytes()))
}

fn publish_durable_with(
    root: &Path,
    path: &Path,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> Result<Published, PrePublishError> {
    write_and_rename(
        path,
        write,
        |tmp| fs::File::create(tmp),
        |tmp, path| fs::rename(tmp, path),
    )?;
    Ok(Published {
        flush_status: flush_published(root, path),
    })
}

trait Observer {
    fn before(&self, _step: Step) -> io::Result<()> {
        Ok(())
    }

    fn record(&self, _target: &Path, _step: Step, _dir: &Path, _ok: bool) {}
}

struct Direct;

impl Observer for Direct {}

fn with_observer<T>(_target: &Path, run: impl FnOnce(&dyn Observer) -> T) -> T {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(entry) = flush_probe::selected(_target) {
        return run(entry.as_ref());
    }
    run(&Direct)
}

fn file_step<T>(
    target: &Path,
    tmp: &Path,
    step: Step,
    run: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    with_observer(target, |observer| {
        let result = observer.before(step).and_then(|()| run());
        observer.record(target, step, tmp, result.is_ok());
        result
    })
}

fn write_and_rename(
    path: &Path,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
    create: impl FnOnce(&Path) -> io::Result<fs::File>,
    rename: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> Result<(), PrePublishError> {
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
    let created = file_step(path, &tmp, Step::CreateTemp, || create(&tmp))
        .map_err(failed(PrePublishStage::CreateTemp, "create_tmp"))?;
    let cleanup = crate::domain::atomic_write::UnpublishedTemp::new(&tmp);
    let mut file = created;
    file_step(path, &tmp, Step::Write, || write(&mut file))
        .map_err(failed(PrePublishStage::Write, "write_all"))?;
    file_step(path, &tmp, Step::FileSync, || file.sync_all())
        .map_err(failed(PrePublishStage::FileSync, "sync_all"))?;
    #[cfg(any(test, feature = "test-support"))]
    super::rename_fault::before(path, &tmp);
    drop(file);
    let renamed = rename(&tmp, path);
    #[cfg(any(test, feature = "test-support"))]
    super::rename_fault::after(path, &renamed);
    renamed.map_err(failed(PrePublishStage::Rename, "rename"))?;
    cleanup.published();
    Ok(())
}

fn flush_published(root: &Path, path: &Path) -> FlushStatus {
    if !PARENT_DIR_FSYNC_FLUSHES {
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

fn flush_parent(path: &Path) -> Result<(), (SyncStage, io::Error)> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    flush_dir(path, parent, SyncStage::ParentOpen, SyncStage::ParentSync)
}

pub(super) fn flush_dir(
    target: &Path,
    dir: &Path,
    open_stage: SyncStage,
    sync_stage: SyncStage,
) -> Result<(), (SyncStage, io::Error)> {
    with_observer(target, |observer| {
        let opened = observer
            .before(Step::of(open_stage))
            .and_then(|()| fs::File::open(dir))
            .map_err(|error| (open_stage, error));
        let synced = opened.and_then(|file| {
            observer
                .before(Step::of(sync_stage))
                .and_then(|()| file.sync_all())
                .map_err(|error| (sync_stage, error))
        });
        let stage = synced.as_ref().err().map_or(sync_stage, |e| e.0);
        observer.record(target, Step::of(stage), dir, synced.is_ok());
        synced
    })
}

pub fn flush_chain_before_publish(root: &Path, path: &Path) -> FlushStatus {
    flush_published(root, path)
}

pub fn fsync_parent_and_ancestors(path: &Path) -> io::Result<()> {
    super::fsync_parent_dir(path)?;
    match super::runtime_root() {
        Some(root) if path.starts_with(&root) => fsync_created_ancestors(&root, path),
        _ => Ok(()),
    }
}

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

fn trusted_root(context: &AtomicWriteContext<'_>) -> std::path::PathBuf {
    match context.durable_root {
        Some(root) => root.to_path_buf(),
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

pub fn critical_publish(
    path: &Path,
    data: &str,
    context: AtomicWriteContext<'_>,
) -> Result<(), String> {
    critical_publish_status(path, data, context).map(|_| ())
}

#[cfg(windows)]
fn queue_parent(path: &Path, create: bool) -> io::Result<()> {
    use crate::services::platform::private_file::windows;
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let root = super::discord_pending_queue_root().filter(|root| parent.starts_with(root));
    let base = root.as_deref().and_then(Path::parent).unwrap_or(parent);
    let mut chain = Vec::new();
    for dir in parent.ancestors() {
        chain.push(dir);
        if dir == base {
            break;
        }
    }
    for current in chain.into_iter().rev() {
        if create
            && let Err(error) = windows::create_directory(current)
            && error.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(error);
        }
        if !windows::open_owned(current, false, false)?
            .metadata()?
            .is_dir()
        {
            return Err(io::ErrorKind::NotADirectory.into());
        }
    }
    Ok(())
}

pub fn read_queue(path: &Path) -> io::Result<String> {
    #[cfg(unix)]
    return fs::read_to_string(path);
    #[cfg(windows)]
    {
        queue_parent(path, false)?;
        let file =
            crate::services::platform::private_file::windows::open_owned(path, false, false)?;
        io::read_to_string(file)
    }
}

#[cfg(windows)]
pub fn publish_queue(path: &Path, data: &str) -> Result<FlushStatus, String> {
    use crate::services::platform::private_file::windows;
    queue_parent(path, true).map_err(|error| error.to_string())?;
    write_and_rename(
        path,
        |file| file.write_all(data.as_bytes()),
        |tmp| windows::create_private(tmp, false),
        windows::rename_write_through,
    )
    .map_err(|error| error.to_string())?;
    Ok(FlushStatus::UnflushedPlatform)
}

pub fn critical_publish_status(
    path: &Path,
    data: &str,
    context: AtomicWriteContext<'_>,
) -> Result<FlushStatus, String> {
    critical_publish_stream(path, |file| file.write_all(data.as_bytes()), context)
}

pub fn critical_publish_stream(
    path: &Path,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
    context: AtomicWriteContext<'_>,
) -> Result<FlushStatus, String> {
    match publish_durable_with(&trusted_root(&context), path, write) {
        Ok(published) => {
            log_flush_status(path, &context, &published.flush_status);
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

#[cfg(any(test, feature = "test-support"))]
pub mod flush_probe {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Condvar, Mutex};

    use super::Observer;
    pub use super::publish_outcome::Step;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Event {
        pub target: PathBuf,
        pub step: Step,
        pub dir: PathBuf,
        pub ok: bool,
        pub target_bytes: Option<String>,
    }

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

    #[derive(Clone, Default)]
    pub struct Plan {
        pub fail: Vec<Step>,
        pub block: Option<Arc<Gate>>,
    }

    pub(super) struct Entry {
        scope: PathBuf,
        plan: Plan,
        events: Mutex<Vec<Event>>,
    }

    static WATCHED: Mutex<Vec<Arc<Entry>>> = Mutex::new(Vec::new());

    pub struct Watch(Arc<Entry>);

    impl Watch {
        pub fn new(scope: &Path, plan: Plan) -> Self {
            let entry = Arc::new(Entry {
                scope: scope.to_path_buf(),
                plan,
                events: Mutex::new(Vec::new()),
            });
            WATCHED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(entry.clone());
            Self(entry)
        }

        pub fn events(&self) -> Vec<Event> {
            self.0
                .events
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }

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
            WATCHED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|entry| !Arc::ptr_eq(entry, &self.0));
        }
    }

    pub(super) fn selected(target: &Path) -> Option<Arc<Entry>> {
        WATCHED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .rev()
            .find(|entry| target.starts_with(&entry.scope))
            .cloned()
    }

    impl Observer for Entry {
        fn before(&self, step: Step) -> std::io::Result<()> {
            if step == Step::ParentOpen
                && let Some(gate) = &self.plan.block
            {
                gate.pass();
            }
            if self.plan.fail.contains(&step) {
                return Err(std::io::Error::from_raw_os_error(5));
            }
            Ok(())
        }

        fn record(&self, target: &Path, step: Step, dir: &Path, ok: bool) {
            let event = Event {
                target: target.to_path_buf(),
                step,
                dir: dir.to_path_buf(),
                ok,
                target_bytes: std::fs::read_to_string(target).ok(),
            };
            self.events
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(event);
        }
    }
}
