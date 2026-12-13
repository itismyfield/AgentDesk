use super::LivePorts;

#[cfg(any(test, feature = "test-support"))]
mod binding_root {
    use super::LivePorts;
    use crate::services::tui_prompt_dedupe::binding_events as events;
    use std::path::PathBuf;

    pub(super) struct Restore(Option<PathBuf>);

    impl Restore {
        pub(super) fn enter(ports: &LivePorts) -> Self {
            let previous = Self(events::test_root());
            events::set_test_root(ports.root.as_deref());
            previous
        }
    }

    impl Drop for Restore {
        fn drop(&mut self) {
            events::set_test_root(self.0.as_deref());
        }
    }
}

impl LivePorts {
    fn read_scoped<R>(&self, read: impl FnOnce() -> R) -> R {
        #[cfg(any(test, feature = "test-support"))]
        let _scope = binding_root::Restore::enter(self);
        read()
    }

    #[cfg(not(any(test, feature = "test-support")))]
    pub(in crate::services::discord) fn scoped<R>(&self, read: impl FnOnce() -> R) -> R {
        self.read_scoped(read)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn scoped<R>(&self, read: impl FnOnce() -> R) -> R {
        self.read_scoped(read)
    }
}
