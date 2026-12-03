use super::*;
use std::path::Path;

fn ids(values: &[&str]) -> BTreeSet<String> {
    values.iter().map(ToString::to_string).collect()
}

fn manifest_at(dir: &Path, body: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("manifest.json");
    std::fs::write(&path, body).unwrap();
    path
}

fn audit(
    config: &[&str],
    db: Option<&[&str]>,
    workspaces: Option<&[&str]>,
    manifests: Vec<PathBuf>,
) -> ManifestAuditReport {
    audit_skill_manifest_agents(build_manifest_audit_request(
        ids(config),
        db.map(ids),
        workspaces.map(ids),
        manifests
            .into_iter()
            .map(|path| (path, DirectoryScope::OwnManifest))
            .collect(),
    ))
}

fn skips(report: &ManifestAuditReport) -> Vec<&'static str> {
    report.skipped.iter().copied().collect()
}

#[test]
fn union_covers_db_only_ids_and_a_failed_source_stops_grading() {
    let temp = tempfile::tempdir().unwrap();
    let manifest = manifest_at(temp.path(), r#"{"skills":{"s":{"agents":["db-only"]}}}"#);
    let walked = Some(&["db-only"][..]);

    // Config alone does not know `db-only`; the db half of the union does.
    let united = audit(
        &["cfg-only"],
        Some(&["db-only"][..]),
        walked,
        vec![manifest.clone()],
    );
    assert!(united.skipped.is_empty(), "{:?}", skips(&united));
    assert!(united.findings.is_empty(), "{:?}", united.findings);

    let db_dropped = audit(
        &["cfg-only"],
        Some(&[] as &[&str]),
        walked,
        vec![manifest.clone()],
    );
    assert_eq!(db_dropped.findings[0]["agent_id"], "db-only");
    assert!(skips(&db_dropped).is_empty());

    let db_failed = audit(&["cfg-only"], None, walked, vec![manifest]);
    assert!(db_failed.findings.is_empty(), "{:?}", db_failed.findings);
    assert_eq!(skips(&db_failed), vec![ROSTER_SOURCE_UNAVAILABLE]);
}

#[test]
fn the_four_manifest_read_states_stay_distinguishable() {
    let temp = tempfile::tempdir().unwrap();
    let roster = Some(&["agentdesk"][..]);
    let walked = Some(&["agentdesk"][..]);

    let missing = audit(&["agentdesk"], roster, walked, vec![]);
    assert_eq!(skips(&missing), vec![NO_MANIFEST]);

    // A path that resolves to a directory reads as unreadable, not missing.
    let unreadable = audit(
        &["agentdesk"],
        roster,
        walked,
        vec![temp.path().to_path_buf()],
    );
    assert_eq!(skips(&unreadable), vec![UNREADABLE_MANIFEST]);

    let broken = manifest_at(&temp.path().join("broken"), "{ not json");
    let unparsable = audit(&["agentdesk"], roster, walked, vec![broken]);
    assert_eq!(skips(&unparsable), vec![UNPARSABLE_MANIFEST]);

    let empty = manifest_at(&temp.path().join("empty"), "{}");
    let no_roster = audit(&[], Some(&[] as &[&str]), walked, vec![empty]);
    assert_eq!(skips(&no_roster), vec![EMPTY_ROSTER]);
}
