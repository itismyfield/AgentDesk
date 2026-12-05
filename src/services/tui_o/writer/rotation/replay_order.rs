use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::store::rotation::Rotation;
use crate::services::tui_o::store::spool::{Cursor, source_key};

#[derive(Default)]
pub(super) struct OrderWork {
    #[cfg(any(test, feature = "test-support"))]
    pub(super) links_checked: usize,
}

impl OrderWork {
    fn check_link(&mut self) {
        #[cfg(any(test, feature = "test-support"))]
        {
            self.links_checked += 1;
        }
    }
}

pub(super) fn sort(rotation: &Rotation, cursors: &mut [Cursor]) -> OrderWork {
    let mut work = OrderWork::default();
    cursors.sort_by_key(|cursor| {
        let seq = rotation.link(&cursor.source).map_or(0, |link| link.seq);
        (predecessors(rotation, &cursor.source, &mut work), seq)
    });
    work
}

fn predecessors(rotation: &Rotation, source: &SourceId, work: &mut OrderWork) -> usize {
    let (mut key, mut count) = (source_key(source), 0);
    while count < rotation.successors.len() {
        let Some(prev) = rotation.successors.iter().find(|(_, next)| {
            work.check_link();
            source_key(&next.source) == key
        }) else {
            break;
        };
        (key, count) = (prev.0.clone(), count + 1);
    }
    count
}
