use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub reads: usize,
    pub stats: usize,
}

thread_local! {
    static COUNTS: RefCell<HashMap<PathBuf, Counts>> = RefCell::new(HashMap::new());
}

pub(crate) fn read(path: &Path) {
    COUNTS.with_borrow_mut(|counts| counts.entry(path.to_path_buf()).or_default().reads += 1);
}

pub(crate) fn stat(path: &Path) {
    COUNTS.with_borrow_mut(|counts| counts.entry(path.to_path_buf()).or_default().stats += 1);
}

pub fn take(path: &Path) -> Counts {
    COUNTS.with_borrow_mut(|counts| counts.remove(path).unwrap_or_default())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    AfterRead,
    BeforeValidate,
}

struct Mutation {
    stage: Stage,
    change: Box<dyn FnOnce(&Path)>,
}

thread_local! {
    static NEXT: RefCell<Option<Mutation>> = const { RefCell::new(None) };
}

pub struct Injection;

impl Injection {
    pub fn fired(&self) -> bool {
        NEXT.with_borrow(Option::is_none)
    }
}

impl Drop for Injection {
    fn drop(&mut self) {
        let _ = NEXT.with_borrow_mut(Option::take);
    }
}

pub fn mutate_once(stage: Stage, change: impl FnOnce(&Path) + 'static) -> Injection {
    NEXT.with_borrow_mut(|next| {
        assert!(
            next.replace(Mutation {
                stage,
                change: Box::new(change)
            })
            .is_none()
        );
    });
    Injection
}

pub(super) fn point(stage: Stage, path: &Path) {
    let change = NEXT.with_borrow_mut(|next| {
        if next.as_ref().is_some_and(|hook| hook.stage == stage) {
            next.take().map(|hook| hook.change)
        } else {
            None
        }
    });
    if let Some(change) = change {
        change(path);
    }
}
