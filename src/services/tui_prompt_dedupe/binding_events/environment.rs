use super::BINDING_EVENTS_DIR;
use std::io;
use std::path::PathBuf;

pub(super) enum Root {
    Required(Option<PathBuf>),
    Disabled,
}

impl Root {
    fn events_dir(self) -> io::Result<Option<PathBuf>> {
        let Self::Required(root) = self else {
            return Ok(None);
        };
        let root = root
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "runtime root unavailable"))?;
        Ok(Some(root.join(BINDING_EVENTS_DIR)))
    }

    pub(super) fn log_path(self, channel_id: u64) -> io::Result<Option<PathBuf>> {
        Ok(self
            .events_dir()?
            .map(|dir| dir.join(format!("{channel_id}.log"))))
    }
}

struct Environment {
    root: fn() -> Root,
    append_fault: fn() -> Option<&'static str>,
}

const ENVIRONMENT: Environment = if cfg!(any(test, feature = "test-support")) {
    Environment {
        root: || match test_root() {
            Some(path) => Root::Required(Some(path)),
            None => Root::Disabled,
        },
        append_fault: || APPEND_FAULT.get(),
    }
} else {
    Environment {
        root: || Root::Required(crate::config::runtime_root()),
        append_fault: || None,
    }
};

pub(super) fn events_dir() -> io::Result<Option<PathBuf>> {
    (ENVIRONMENT.root)().events_dir()
}

pub fn log_path(channel_id: u64) -> io::Result<Option<PathBuf>> {
    (ENVIRONMENT.root)().log_path(channel_id)
}

pub(super) fn fault(step: &str) -> io::Result<()> {
    check_fault(step, (ENVIRONMENT.append_fault)())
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
