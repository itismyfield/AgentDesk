//! Skill root discovery and manifest-to-agent-roster audit for managed skills.
//!
//! Nothing is graded until its premise is confirmed at runtime; an unconfirmed premise
//! becomes a named skip in `audit_skipped` instead of a guess.

use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;

/// Both existence sources are empty, so every id would look dead.
const EMPTY_ROSTER: &str = "empty_roster";
/// An existence source failed. Grading on the surviving half yields false
/// positives, so a partial roster grades nothing.
const ROSTER_SOURCE_UNAVAILABLE: &str = "roster_source_unavailable";
const NO_MANIFEST: &str = "no_manifest";
const UNREADABLE_MANIFEST: &str = "unreadable_manifest";
const UNPARSABLE_MANIFEST: &str = "unparsable_manifest";
const UNREADABLE_SKILL_DIRECTORY: &str = "unreadable_skill_directory";
/// The distributor does not walk this workspace. A manually created, renamed
/// or deleted directory is indistinguishable from a dead id, so this is a skip.
const NESTED_ID_MISMATCH: &str = "nested_workspace_id_mismatch";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DirectoryScope {
    OwnManifest,
    AnyManifest,
}

/// `None` means "source failed", which is not an empty set and never becomes one.
#[derive(Debug, Default)]
pub(crate) struct ManifestAuditRequest {
    roster: Option<BTreeSet<String>>,
    distributed_workspaces: Option<BTreeSet<String>>,
    manifests: Vec<(PathBuf, DirectoryScope)>,
}

#[derive(Debug, Default)]
pub(crate) struct ManifestAuditReport {
    findings: Vec<Value>,
    skipped: BTreeSet<&'static str>,
    inspection_errors: Vec<Value>,
}

impl ManifestAuditReport {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            // False while any premise is unconfirmed, so empty `findings` never reads as clean.
            "audited": self.skipped.is_empty(),
            "audit_skipped": &self.skipped,
            "findings": &self.findings,
            "inspection_errors": &self.inspection_errors,
        })
    }

    pub(crate) fn warning(&self) -> Option<String> {
        if self.findings.is_empty() && self.skipped.is_empty() {
            return None;
        }
        Some(format!(
            "skill manifest audit: findings={} skipped={} sample={}",
            self.findings.len(),
            json!(&self.skipped),
            json!(self.findings.iter().take(5).collect::<Vec<_>>()),
        ))
    }

    fn unavailable(&mut self, reason: &'static str, path: &std::path::Path) {
        self.skipped.insert(reason);
        self.inspection_errors
            .push(json!({"reason": reason, "path": path.display().to_string()}));
    }
}

/// `version` and `global_core_skills` are declared, as in `runtime_layout::skill_sync`,
/// so `#[serde(flatten)]` does not sweep them into the legacy map and fail to type them.
#[derive(Debug, Default, Deserialize)]
#[allow(dead_code)]
struct AuditManifest {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    global_core_skills: Vec<String>,
    #[serde(default)]
    skills: BTreeMap<String, AuditEntry>,
    #[serde(flatten)]
    legacy: BTreeMap<String, AuditEntry>,
}

impl AuditManifest {
    fn skill_names(&self) -> BTreeSet<String> {
        self.skills
            .keys()
            .chain(self.legacy.keys())
            .chain(self.global_core_skills.iter())
            .cloned()
            .collect()
    }
}

/// Workspace selectors and agent selectors have separate namespaces.
#[derive(Debug, Default, Deserialize)]
struct AuditEntry {
    #[serde(default)]
    workspaces: Vec<String>,
    #[serde(default)]
    agents: Vec<String>,
}

/// Trim, drop blanks and the bare `*` wildcard. `*` is matched before trimming, as the
/// Python distributor does: there ` * ` matches no agent and must not become the wildcard.
fn pinned_agent_ids(raw: &[String]) -> BTreeSet<String> {
    raw.iter()
        .filter(|value| value.as_str() != "*")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SkillRootKind {
    ManagedDirectory,
    CachedDirectory,
    Directory,
    MarkdownFile,
}

fn push_skill_root(
    roots: &mut Vec<(PathBuf, SkillRootKind)>,
    seen: &mut HashSet<PathBuf>,
    path: PathBuf,
    kind: SkillRootKind,
) {
    if seen.insert(path.clone()) {
        roots.push((path, kind));
    }
}

/// List roots in discovery order, keeping the first kind for duplicate paths.
pub(crate) fn skill_roots(
    runtime_root: Option<PathBuf>,
    home: Option<PathBuf>,
) -> Vec<(PathBuf, SkillRootKind)> {
    skill_roots_with_source(runtime_root, home, configured_obsidian_skill_root())
}

fn configured_obsidian_skill_root() -> Option<PathBuf> {
    std::env::var_os("AGENTDESK_OBSIDIAN_SKILL_ROOT")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn skill_roots_with_source(
    runtime_root: Option<PathBuf>,
    home: Option<PathBuf>,
    obsidian_source: Option<PathBuf>,
) -> Vec<(PathBuf, SkillRootKind)> {
    let mut roots = Vec::new();
    let mut seen_roots = HashSet::new();
    if let Some(runtime_root) = runtime_root {
        push_skill_root(
            &mut roots,
            &mut seen_roots,
            crate::runtime_layout::managed_skills_root(&runtime_root),
            SkillRootKind::CachedDirectory,
        );
    }
    if let Some(source) = obsidian_source {
        push_skill_root(
            &mut roots,
            &mut seen_roots,
            source,
            SkillRootKind::ManagedDirectory,
        );
    }
    if let Some(home) = home {
        push_skill_root(
            &mut roots,
            &mut seen_roots,
            home.join(".adk").join("release").join("skills"),
            SkillRootKind::CachedDirectory,
        );
        push_skill_root(
            &mut roots,
            &mut seen_roots,
            home.join(".codex").join("skills"),
            SkillRootKind::Directory,
        );
        push_skill_root(
            &mut roots,
            &mut seen_roots,
            home.join(".claude").join("commands"),
            SkillRootKind::MarkdownFile,
        );
    }
    roots
}

/// Only directory roots carry a `manifest.json`; the markdown-file root must not.
/// The runtime manifest is required; an installed vault source also needs its manifest.
pub(crate) fn skill_manifest_paths(
    runtime_root: Option<PathBuf>,
    home: Option<PathBuf>,
    obsidian_source: Option<PathBuf>,
) -> Vec<(PathBuf, DirectoryScope)> {
    let required = runtime_root
        .as_ref()
        .map(|root| crate::runtime_layout::managed_skills_manifest_path(root));
    skill_roots_with_source(runtime_root, home, obsidian_source)
        .into_iter()
        .filter(|(_, kind)| *kind != SkillRootKind::MarkdownFile)
        .filter_map(|(root, kind)| {
            let path = root.join("manifest.json");
            (Some(&path) == required.as_ref()
                || path.try_exists().unwrap_or(true)
                || (kind == SkillRootKind::ManagedDirectory && root.try_exists().unwrap_or(true)))
            .then_some((
                path,
                if kind == SkillRootKind::CachedDirectory {
                    DirectoryScope::AnyManifest
                } else {
                    DirectoryScope::OwnManifest
                },
            ))
        })
        .collect()
}

/// Both manifest path sources, read together: the home half carries three of the four
/// directory roots, so a dropped home would silently shrink the audit to the runtime root.
fn manifest_path_sources() -> (Option<PathBuf>, Option<PathBuf>) {
    (crate::config::runtime_root(), dirs::home_dir())
}

fn default_manifest_paths() -> Vec<(PathBuf, DirectoryScope)> {
    let (runtime_root, home) = manifest_path_sources();
    skill_manifest_paths(runtime_root, home, configured_obsidian_skill_root())
}

/// Union of both "an agent by this id exists" authorities, split from the async
/// caller so it is testable without a database.
pub(crate) fn build_manifest_audit_request(
    config_agent_ids: BTreeSet<String>,
    db_agent_ids: Option<BTreeSet<String>>,
    distributed_workspaces: Option<BTreeSet<String>>,
    manifests: Vec<(PathBuf, DirectoryScope)>,
) -> ManifestAuditRequest {
    ManifestAuditRequest {
        roster: db_agent_ids.map(|db| config_agent_ids.union(&db).cloned().collect()),
        distributed_workspaces,
        manifests,
    }
}

/// The distributor's own enumeration - the walk `skill_deployment_plan` resolves
/// manifest workspace names against - rather than a directory guess made here.
fn distributed_workspaces() -> Option<BTreeSet<String>> {
    let root = crate::config::runtime_root()?;
    crate::runtime_layout::distributed_workspace_names(&root)
        .ok()
        .map(|names| names.into_iter().collect())
}

pub(crate) async fn manifest_audit_request(
    config: &crate::config::Config,
    pool: &PgPool,
) -> ManifestAuditRequest {
    let db_agent_ids = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        crate::db::agents::load_all_agent_channel_bindings_pg(pool),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .map(|bindings| bindings.into_keys().collect());
    let config_agent_ids = config.agents.iter().map(|agent| agent.id.clone()).collect();
    tokio::task::spawn_blocking(move || {
        runtime_manifest_audit_request(config_agent_ids, db_agent_ids)
    })
    .await
    .unwrap_or_default()
}

fn runtime_manifest_audit_request(
    config_agent_ids: BTreeSet<String>,
    db_agent_ids: Option<BTreeSet<String>>,
) -> ManifestAuditRequest {
    build_manifest_audit_request(
        config_agent_ids,
        db_agent_ids,
        distributed_workspaces(),
        default_manifest_paths(),
    )
}

pub(crate) fn unavailable_manifest_audit_request(
    config: &crate::config::Config,
) -> ManifestAuditRequest {
    runtime_manifest_audit_request(
        config.agents.iter().map(|agent| agent.id.clone()).collect(),
        None,
    )
}

pub(crate) fn audit_skill_manifest_agents(request: ManifestAuditRequest) -> ManifestAuditReport {
    let mut report = ManifestAuditReport::default();
    match request.roster.as_ref() {
        None => report.skipped.insert(ROSTER_SOURCE_UNAVAILABLE),
        Some(roster) if roster.is_empty() => report.skipped.insert(EMPTY_ROSTER),
        Some(_) => false,
    };
    let roster = request.roster.as_ref().filter(|roster| !roster.is_empty());
    if request.manifests.is_empty() {
        report.skipped.insert(NO_MANIFEST);
    }
    let mut parsed = Vec::new();
    let mut listed_anywhere = BTreeSet::new();
    for (path, scope) in &request.manifests {
        let Ok(raw) = std::fs::read_to_string(path) else {
            report.unavailable(
                if matches!(path.try_exists(), Ok(false)) {
                    NO_MANIFEST
                } else {
                    UNREADABLE_MANIFEST
                },
                path,
            );
            continue;
        };
        let Ok(manifest) = serde_json::from_str::<AuditManifest>(&raw) else {
            report.unavailable(UNPARSABLE_MANIFEST, path);
            continue;
        };
        listed_anywhere.extend(manifest.skill_names());
        parsed.push((path, scope, manifest));
    }
    for (path, scope, manifest) in parsed {
        let own_names = manifest.skill_names();
        let listed = match scope {
            DirectoryScope::OwnManifest => &own_names,
            DirectoryScope::AnyManifest => &listed_anywhere,
        };
        audit_skill_directories(path, listed, &mut report);
        for (skill, entry) in manifest.skills.iter().chain(manifest.legacy.iter()) {
            if let Some(roster) = roster {
                for selector in entry
                    .agents
                    .iter()
                    .filter(|id| !id.trim().is_empty() && id.as_str() != "*")
                {
                    let matches = glob::Pattern::new(selector)
                        .ok()
                        .is_some_and(|pattern| roster.iter().any(|id| pattern.matches(id)));
                    if !matches {
                        report.findings.push(json!({
                            "kind": "unknown_agent", "manifest": path.display().to_string(),
                            "skill": skill, "agent_id": selector,
                        }));
                    }
                }
            }
            for agent_id in pinned_agent_ids(&entry.workspaces) {
                let walked = request
                    .distributed_workspaces
                    .as_ref()
                    .is_some_and(|dirs| dirs.contains(&agent_id));
                if !walked {
                    report.skipped.insert(NESTED_ID_MISMATCH);
                }
            }
        }
    }
    report
}

fn audit_skill_directories(
    path: &std::path::Path,
    listed: &BTreeSet<String>,
    report: &mut ManifestAuditReport,
) {
    let Some(root) = path.parent() else { return };
    let Ok(entries) = std::fs::read_dir(root) else {
        report.unavailable(UNREADABLE_SKILL_DIRECTORY, root);
        return;
    };
    let mut paths = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => paths.push(entry.path()),
            Err(_) => report.unavailable(UNREADABLE_SKILL_DIRECTORY, root),
        }
    }
    paths.sort();
    for dir in paths {
        let Some(name) = dir.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name == "_shared" || name.starts_with('.') {
            continue;
        }
        match std::fs::metadata(dir.join("SKILL.md")) {
            Ok(metadata) if metadata.is_file() && !listed.contains(name) => {
                report.findings.push(
                    json!({"kind": "unlisted_skill", "manifest": path.display().to_string(),
                    "skill": name, "path": dir.display().to_string()}),
                );
            }
            Err(error)
                if !matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                report.unavailable(UNREADABLE_SKILL_DIRECTORY, &dir)
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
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
}
