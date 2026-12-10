use super::*;

#[test]
fn compressed_memory_counts_as_used_without_zeroing_available() {
    // vm_stat on a 48 GiB M4 Pro: 21.5 GB in the compressor exceeded
    // free + inactive + purgeable, which sysinfo's formula turns into 0 B.
    let pages = memory::VmPages {
        internal: 830_977,
        purgeable: 23,
        wired: 461_830,
        compressed: 1_312_786,
    };
    let memory = memory::activity_monitor(51_539_607_552, 16_384, pages);
    assert_eq!(memory.used_bytes, 2_605_570 * 16_384);
    assert_eq!(memory.available_bytes, 51_539_607_552 - 2_605_570 * 16_384);

    let overcommitted = memory::activity_monitor(1_000, 100, pages);
    assert_eq!(
        (overcommitted.used_bytes, overcommitted.available_bytes),
        (1_000, 0)
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_memory_is_read_from_vm_statistics() {
    let pages = memory::vm_pages(memory::host_port()).expect("host_statistics64");
    assert!(pages.wired > 0);
    assert!(memory::page_bytes().is_some_and(|bytes| bytes.is_power_of_two()));
}
