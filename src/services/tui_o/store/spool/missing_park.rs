use super::super::{
    ChannelStore, Cursor, SourceId, StoreError, rejected, source_key, write_cursor,
};

impl ChannelStore {
    pub(crate) fn set_missing_parked_warning(
        &mut self,
        source: &SourceId,
        warned_through: Option<u64>,
    ) -> Result<(), StoreError> {
        self.mutate(|store| {
            let key = source_key(source);
            let spool = store
                .sources
                .get_mut(&key)
                .ok_or_else(|| rejected("source not attached"))?;
            let cursor = Cursor {
                missing_parked_warned_through: warned_through,
                ..spool.cursor.clone()
            };
            write_cursor(&store.dir, &key, &cursor)?;
            spool.cursor = cursor;
            Ok(())
        })
    }
}
