/// Estimate live entries and their heap data without walking the full map.
/// Allocator overhead, spare capacity and table metadata are omitted.
pub(super) fn map_bytes<'a, K: 'a, V: 'a>(
    entries: impl ExactSizeIterator<Item = (&'a K, &'a V)>,
    heap_bytes: impl FnMut((&'a K, &'a V)) -> usize,
) -> usize {
    let len = entries.len();
    let sample_size = len.min(128);
    if sample_size == 0 {
        return 0;
    }
    let sampled_heap: usize = entries.take(sample_size).map(heap_bytes).sum();
    len * size_of::<(K, V)>() + sampled_heap.saturating_mul(len) / sample_size
}
