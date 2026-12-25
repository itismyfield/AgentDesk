use super::*;

std::thread_local! {
    static READS: std::cell::RefCell<HashMap<PathBuf, usize>> = Default::default();
}
type Pause = (
    PathBuf,
    std::sync::mpsc::Sender<()>,
    std::sync::mpsc::Receiver<()>,
);
static PAUSES: Mutex<Vec<Pause>> = Mutex::new(Vec::new());
static LOCK_WATCH: Mutex<Vec<(PathBuf, std::sync::mpsc::Sender<()>)>> = Mutex::new(Vec::new());
static CALLS: Mutex<Vec<(&'static str, u64)>> = Mutex::new(Vec::new());

pub(super) fn note_read(path: &Path) {
    READS.with(|reads| *reads.borrow_mut().entry(path.to_path_buf()).or_default() += 1);
}

pub fn reads(provider: &ProviderKind) -> usize {
    let path = ring_path(provider).expect("runtime root");
    READS.with(|reads| reads.borrow().get(&path).copied().unwrap_or(0))
}

pub fn ring_file(provider: &ProviderKind) -> PathBuf {
    ring_path(provider).expect("runtime root")
}

pub fn table_built() -> bool {
    TABLE.get().is_some()
}

pub fn age(provider: &ProviderKind, message: u64, by: Duration) {
    let Some(table) = TABLE.get() else {
        return;
    };
    let mut tables = lock_table(table);
    if let Some(table) = tables.get_mut(provider.as_str()) {
        let back = |at: Instant| at.checked_sub(by).expect("aged instant");
        if let Some(entry) = table.terminal.get_mut(&message) {
            entry.2 = back(entry.2);
        }
        for slot in table.order.iter_mut().filter(|slot| slot.0 == message) {
            slot.1 = back(slot.1);
        }
    }
}

#[cfg(unix)]
pub fn park_before_write(
    path: &Path,
) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
    let (reached_tx, reached_rx) = std::sync::mpsc::channel();
    let (go_tx, go_rx) = std::sync::mpsc::channel();
    PAUSES
        .lock()
        .unwrap()
        .push((path.to_path_buf(), reached_tx, go_rx));
    (reached_rx, go_tx)
}

pub(super) fn pause_before_write(path: &Path) {
    let parked = {
        let mut pauses = PAUSES.lock().unwrap();
        let at = pauses.iter().position(|(parked, _, _)| parked == path);
        at.map(|at| pauses.remove(at))
    };
    if let Some((_, reached, go)) = parked {
        let _ = reached.send(());
        let _ = go.recv();
    }
}

#[cfg(unix)]
pub fn watch_lock(path: &Path) -> std::sync::mpsc::Receiver<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    LOCK_WATCH.lock().unwrap().push((path.to_path_buf(), tx));
    rx
}

pub(super) fn before_lock(path: &Path) {
    let watched = {
        let mut watches = LOCK_WATCH.lock().unwrap();
        let at = watches.iter().position(|(watched, _)| watched == path);
        at.map(|at| watches.remove(at))
    };
    if let Some((_, reached)) = watched {
        let _ = reached.send(());
    }
}

pub(super) fn note_call(call: &'static str, message: u64) {
    CALLS.lock().unwrap().push((call, message));
}

pub fn calls(message: u64) -> Vec<&'static str> {
    let calls = CALLS.lock().unwrap();
    let mine = calls.iter().filter(|(_, id)| *id == message);
    mine.map(|(call, _)| *call).collect()
}

pub fn order_slots(provider: &ProviderKind, message: u64) -> usize {
    let Some(table) = TABLE.get() else {
        return 0;
    };
    let tables = lock_table(table);
    let Some(table) = tables.get(provider.as_str()) else {
        return 0;
    };
    table.order.iter().filter(|slot| slot.0 == message).count()
}
