use std::path::PathBuf;

use super::*;
use crate::domain::campaign::definition::DefinitionHashes;
use crate::domain::campaign::profile::{Candidate, ReviewExtent};
use crate::services::campaign_execution::adk_observe::observe_main;
use crate::services::campaign_execution::adk_observe::tests::{at, commit, sh_git};
use crate::services::campaign_execution::adk_workspace::repository_identity;

fn artifact(node: &str, base: &str, head: &str) -> NodeArtifact {
    NodeArtifact {
        node_id: node.into(),
        candidate: Candidate {
            repository: Repository::Adk,
            base_sha: base.into(),
            head_sha: head.into(),
        },
        hashes: DefinitionHashes {
            requirements: "r".into(),
            acceptance: "a".into(),
            profile: "p".into(),
        },
        review: ReviewRange {
            base_sha: base.into(),
            head_sha: head.into(),
            extent: ReviewExtent::Full,
        },
    }
}

struct Graph {
    _temp: tempfile::TempDir,
    work: PathBuf,
    identity: String,
    base: String,
}

impl Graph {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let bare = temp.path().join("origin.git");
        let work = temp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        sh_git(
            temp.path(),
            &["init", "-q", "--bare", "-b", "main", "origin.git"],
        );
        sh_git(&work, &["init", "-q", "-b", "main"]);
        sh_git(&work, &["remote", "add", "origin", &bare.to_string_lossy()]);
        let base = commit(&work, "base.txt", "base");
        sh_git(&work, &["push", "-q", "origin", "main"]);
        let identity = repository_identity(&work).unwrap();
        Self {
            _temp: temp,
            work,
            identity,
            base,
        }
    }

    fn git(&self, args: &[&str]) -> String {
        sh_git(&self.work, args)
    }

    // A branch from `from` with one commit per file; returns each commit.
    fn branch(&self, name: &str, from: &str, files: &[&str]) -> Vec<String> {
        self.git(&["checkout", "-q", "-B", name, from]);
        let commits = files.iter().map(|f| commit(&self.work, f, f)).collect();
        self.git(&["checkout", "-q", "main"]);
        commits
    }

    fn pr(&self, head: &str, merge: Option<&str>) -> PrObservation {
        PrObservation {
            repository: Repository::Adk,
            repository_identity: self.identity.clone(),
            number: 77,
            state: if merge.is_some() { "closed" } else { "open" }.into(),
            head_sha: head.into(),
            head_ref: "feat/x".into(),
            base_ref: "main".into(),
            base_sha: self.base.clone(),
            merged: merge.is_some(),
            merge_sha: merge.map(str::to_owned),
            merged_at: merge.map(|_| at(5)),
            updated_at: at(5),
        }
    }

    fn main(&self) -> MainObservation {
        observe_main(&self.work, &self.identity, "main", at(10))
            .observed_evidence()
            .cloned()
            .expect("main observed")
    }

    fn judge(
        &self,
        requested: &[NodeArtifact],
        integration: &IntegrationCandidate,
        pr: &PrObservation,
    ) -> Observation<MainAdoption> {
        let main = self.main();
        judge_main_adoption(&AdoptionRequest {
            repo: &self.work,
            target_branch: "main",
            requested,
            integration,
            pr,
            main: &main,
        })
    }
}

fn integration(base: &str, head: &str, members: &[NodeArtifact]) -> IntegrationCandidate {
    IntegrationCandidate {
        repository: Repository::Adk,
        base_sha: base.into(),
        head_sha: head.into(),
        members: members.to_vec(),
        integration_review: None,
        integration_verified_sha: None,
    }
}

#[test]
fn merged_pr_alone_is_not_main_adoption() {
    let g = Graph::new();
    let h1 = g.branch("n1", &g.base, &["a.txt"]).pop().unwrap();
    let n1 = artifact("n1", &g.base, &h1);
    let candidate = integration(&g.base, &h1, std::slice::from_ref(&n1));
    // Closed without merge.
    assert!(matches!(
        g.judge(std::slice::from_ref(&n1), &candidate, &g.pr(&h1, None)),
        Observation::NotYet { .. }
    ));
    // GitHub says merged, but the merge commit never reached the fetched remote main.
    g.git(&["checkout", "-q", "-b", "elsewhere"]);
    g.git(&["merge", "-q", "--no-ff", "-m", "merge", &h1]);
    let unpublished = g.git(&["rev-parse", "HEAD"]);
    g.git(&["checkout", "-q", "main"]);
    assert!(matches!(
        g.judge(
            std::slice::from_ref(&n1),
            &candidate,
            &g.pr(&h1, Some(&unpublished))
        ),
        Observation::NotYet { .. }
    ));
}
