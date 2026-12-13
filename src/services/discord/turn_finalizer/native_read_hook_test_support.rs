use std::cell::RefCell;
use std::io;
use std::rc::Rc;

type AfterRead = Box<dyn FnOnce(&[u8]) -> io::Result<()>>;

thread_local! {
    static AFTER_READ: RefCell<Option<(Rc<()>, AfterRead)>> = const { RefCell::new(None) };
}

#[must_use]
pub struct ReadGuard(Rc<()>);

impl Drop for ReadGuard {
    fn drop(&mut self) {
        let _ = AFTER_READ.try_with(|slot| {
            slot.borrow_mut().take_if(|(id, _)| Rc::ptr_eq(id, &self.0))
        });
    }
}

pub fn after_next_read(inspect: impl FnOnce(&[u8]) -> io::Result<()> + 'static) -> ReadGuard {
    let id = Rc::new(());
    AFTER_READ.with_borrow_mut(|slot| {
        assert!(slot.is_none(), "a read probe is already registered");
        *slot = Some((id.clone(), Box::new(inspect)));
    });
    ReadGuard(id)
}

pub(super) fn after_read(bytes: &[u8]) -> io::Result<()> {
    if let Some((_, inspect)) = AFTER_READ.with(RefCell::take) {
        inspect(bytes)?;
    }
    Ok(())
}
