use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::tui_o::exact_episode::*;
use crate::services::tui_o::exact_pg::*;
use uuid::Uuid;

#[cfg(unix)]
#[tokio::test]
async fn exact_duplicate_pg_full_fields_and_legacy_same_key_other_attempt() {
    crate::services::discord::exact_duplicate_pg_full_fields_and_legacy_same_key_other_attempt()
        .await;
}

fn recursive_files(
    root: &std::path::Path,
) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    fn visit(
        base: &std::path::Path,
        path: &std::path::Path,
        files: &mut std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>,
    ) {
        for entry in std::fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(base, &path, files);
            } else {
                files.insert(
                    path.strip_prefix(base).unwrap().to_owned(),
                    std::fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut files = std::collections::BTreeMap::new();
    visit(root, root, &mut files);
    files
}
