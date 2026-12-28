use super::*;
use crate::utils::process_image::provenance::StartIdentity;
use std::time::SystemTime;
fn start_at(seconds: u64, micros: u64) -> ProcessStart {
    ProcessStart {
        identity: StartIdentity::Darwin { seconds, micros },
        wall_clock: SystemTime::UNIX_EPOCH,
    }
}

fn mapped(changed: (i64, i64)) -> Mapped {
    Mapped {
        cputype: CPU_TYPE_ARM64,
        offset: 0,
        protection: 5,
        path: b"/opt/app/bin/app".to_vec(),
        text_path: b"/opt/app/bin/app".to_vec(),
        dev: 7,
        ino: 11,
        changed,
        filesystem: b"apfs".to_vec(),
    }
}

#[test]
fn hosted_loaded_image_macos_hfs_second_resolution_is_never_verified() {
    let start = start_at(10, 200_000);
    for filesystem in [&b"hfs"[..], b"msdos", b"", b"apfsx"] {
        let mut observed = mapped((10, 0));
        observed.filesystem = filesystem.to_vec();
        assert_eq!(
            judge(&observed, &start),
            Err(Unverified::ImageFilesystemUnsupported),
            "{filesystem:?}"
        );
    }
}

#[test]
fn hosted_loaded_image_macos_same_microsecond_change_is_ambiguous() {
    let start = start_at(10, 200_000);
    let bound = 200_000_000;
    let at = |nanos: i64| judge(&mapped((10, bound + nanos)), &start);
    assert_eq!(at(0), Ok(LoadedImage { dev: 7, ino: 11 }));
    assert_eq!(at(1), Err(Unverified::ImageTimeAmbiguous));
    assert_eq!(at(999), Err(Unverified::ImageTimeAmbiguous));
    assert_eq!(at(1_000), Err(Unverified::ImageChangedSinceStart));
}
