use std::cell::RefCell;

type RestoreHook = (&'static str, Box<dyn FnOnce()>);

thread_local! {
    static BEFORE_RESTORE: RefCell<Option<RestoreHook>> = const { RefCell::new(None) };
}

pub(crate) fn before_restore(key: &str) {
    let hook = BEFORE_RESTORE.with(|hook| {
        let mut hook = hook.borrow_mut();
        if hook.as_ref().is_some_and(|(expected, _)| *expected == key) {
            return hook.take();
        }
        None
    });
    if let Some((_, callback)) = hook {
        callback();
    }
}

pub fn on_before_restore_of(key: &'static str, callback: impl FnOnce() + 'static) -> impl Drop {
    struct Restore(Option<RestoreHook>);
    impl Drop for Restore {
        fn drop(&mut self) {
            BEFORE_RESTORE.with(|hook| *hook.borrow_mut() = self.0.take());
        }
    }
    Restore(BEFORE_RESTORE.with(|hook| hook.borrow_mut().replace((key, Box::new(callback)))))
}
