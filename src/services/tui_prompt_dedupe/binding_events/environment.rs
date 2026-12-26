use super::BINDING_EVENTS_DIR;
use std::io;
use std::path::PathBuf;

fn root() -> Option<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    if let Ok(Some(root)) = TEST_ROOT.try_with(|slot| slot.borrow().clone()) {
        return Some(root);
    }
    crate::config::runtime_root()
}

pub(super) fn events_dir() -> io::Result<PathBuf> {
    let missing = || io::Error::new(io::ErrorKind::NotFound, "runtime root unavailable");
    Ok(root().ok_or_else(missing)?.join(BINDING_EVENTS_DIR))
}

pub fn log_path(channel_id: u64) -> io::Result<PathBuf> {
    Ok(events_dir()?.join(format!("{channel_id}.log")))
}

pub(super) fn fault(step: &str) -> io::Result<()> {
    check_fault(step, APPEND_FAULT.get())
}

fn check_fault(step: &str, injected: Option<&str>) -> io::Result<()> {
    match injected {
        Some(armed) if armed == step => Err(io::Error::other(format!("injected {step}"))),
        _ => Ok(()),
    }
}

thread_local! {
    static TEST_ROOT: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    pub static APPEND_FAULT: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

pub fn test_root() -> Option<PathBuf> {
    TEST_ROOT.with_borrow(Clone::clone)
}

#[cfg(any(test, feature = "test-support"))]
pub fn set_test_root(root: Option<&std::path::Path>) {
    TEST_ROOT.set(root.map(PathBuf::from));
}
