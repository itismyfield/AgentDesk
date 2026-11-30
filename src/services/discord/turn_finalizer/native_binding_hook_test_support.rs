use crate::services::tui_prompt_dedupe::binding_events;
use std::cell::RefCell;
use std::pin::Pin;

pub(in crate::services::discord) struct BindingRoot(Option<std::path::PathBuf>);
impl BindingRoot {
    pub(in crate::services::discord) fn enter(root: Option<&std::path::Path>) -> Self {
        let previous = binding_events::test_root();
        binding_events::set_test_root(root);
        Self(previous)
    }
}
impl Drop for BindingRoot {
    fn drop(&mut self) {
        binding_events::set_test_root(self.0.as_deref());
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord::turn_finalizer) enum KeyRead {
    Ticket,
    Settlement,
}

type Bind = Pin<Box<dyn Future<Output = ()> + Send>>;
thread_local! {
    pub(super) static BIND_ON_READ: RefCell<Option<(KeyRead, Bind)>> = const { RefCell::new(None) };
}

async fn bind_at(read: KeyRead) {
    let bind = BIND_ON_READ.with(|slot| {
        let mut hook = slot.borrow_mut();
        if hook.as_ref().is_some_and(|(at, _)| *at == read) {
            hook.take().map(|(_, action)| action)
        } else {
            None
        }
    });
    if let Some(bind) = bind {
        bind.await;
    }
}

pub(in crate::services::discord::turn_finalizer) async fn bind_before_key_witness() {
    bind_at(KeyRead::Ticket).await;
    bind_at(KeyRead::Settlement).await;
}
