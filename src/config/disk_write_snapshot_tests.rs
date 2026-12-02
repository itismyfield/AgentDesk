use super::*;
use crate::config::snapshot_reader_support::{Fixture, isolated};

#[test]
fn snapshot_source_metadata_is_excluded_from_write_roundtrip() {
    isolated(|| {
        let fixture = Fixture::new();
        fixture.write("server: {port: 41}");
        let expected = crate::config::load_from_path(&fixture.path).unwrap();
        assert!(expected.runtime_source.is_some());
        let rendered = serde_yaml::to_string(&expected).unwrap();
        check_reads_back(&expected, &rendered).unwrap();
        crate::config::save_to_path(&fixture.path, &expected).unwrap();
        assert_eq!(
            crate::config::load_from_path(&fixture.path)
                .unwrap()
                .server
                .port,
            41
        );
    });
}
