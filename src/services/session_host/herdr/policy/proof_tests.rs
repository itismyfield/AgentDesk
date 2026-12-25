use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use super::*;
use crate::services::session_host::herdr::contract::ServerWitness;

const FALSE: &str = "[session]\nresume_agents_on_restore = false\n";

struct Source(Mutex<peer::PeerSnapshot>);
impl PeerSource for Source {
    fn snapshot(&self) -> Result<peer::PeerSnapshot, Unverified> {
        Ok(self.0.lock().unwrap().clone())
    }
}

struct FixtureChecker {
    result: Result<(), Unverified>,
}
impl Default for FixtureChecker {
    fn default() -> Self {
        Self { result: Ok(()) }
    }
}
#[async_trait::async_trait]
impl ConfigChecker for FixtureChecker {
    async fn check(&self, _: &peer::PeerSnapshot) -> Result<(), Unverified> {
        self.result
    }
}

fn fixture() -> (tempfile::TempDir, Arc<Source>) {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    fs::write(&config, FALSE).unwrap();
    let checker = dir.path().join("checker");
    fs::write(&checker, "#!/bin/sh\nprintf 'config: ok\\n'\n").unwrap();
    fs::set_permissions(&checker, fs::Permissions::from_mode(0o700)).unwrap();
    let source = Arc::new(Source(Mutex::new(peer::PeerSnapshot {
        witness: ServerWitness::for_test(1),
        started: SystemTime::now() + Duration::from_secs(60),
        home: dir.path().into(),
        socket_dir: file::directory_identity(config.parent().unwrap()).unwrap(),
        config,
        image: file::image(&checker).unwrap(),
        checker,
    })));
    (dir, source)
}

#[tokio::test]
async fn semantic_false_and_whole_checker_are_both_required() {
    for text in [
        FALSE,
        "session.resume_agents_on_restore=false\n",
        "session={resume_agents_on_restore=false}\n",
    ] {
        let (_dir, source) = fixture();
        fs::write(&source.snapshot().unwrap().config, text).unwrap();
        let checker = FixtureChecker::default();
        assert!(
            ProofCache::default()
                .next_restart(source.clone(), &checker)
                .await
                .is_ok(),
            "semantic boolean false must pass: {text}"
        );
        let failed = FixtureChecker {
            result: Err(Unverified::Diagnostics),
        };
        assert_eq!(
            ProofCache::default()
                .next_restart(source.clone(), &failed)
                .await,
            Err(Unverified::Diagnostics),
            "a semantic false alone cannot establish startup proof: {text}"
        );
    }
    for (text, reason) in [
        (
            "[session]\nresume_agents_on_restore='false'",
            Unverified::ConfigInvalid,
        ),
        (
            "[session]\nresume_agents_on_restore=true",
            Unverified::ResumeEnabled,
        ),
        (
            "[session]\nresume_agents_on_restore=false\nresume_agents_on_restore=false",
            Unverified::ConfigInvalid,
        ),
        (
            "[session]\nresume_agents_on_restore=false\n[invalid",
            Unverified::ConfigInvalid,
        ),
        ("[theme]\ncolor='blue'", Unverified::ConfigInvalid),
    ] {
        let (_dir, source) = fixture();
        fs::write(&source.snapshot().unwrap().config, text).unwrap();
        assert_eq!(
            ProofCache::default()
                .next_restart(source.clone(), &FixtureChecker::default())
                .await,
            Err(reason),
            "semantic policy refusal: {text}"
        );
    }
    let (_dir, source) = fixture();
    fs::write(
        &source.snapshot().unwrap().config,
        format!("{FALSE}unknown=true\n"),
    )
    .unwrap();
    let checker = FixtureChecker {
        result: Err(Unverified::Diagnostics),
    };
    assert_eq!(
        ProofCache::default()
            .next_restart(source.clone(), &checker)
            .await,
        Err(Unverified::Diagnostics),
        "whole-config diagnostics must refuse even with false key"
    );
}

struct ChangedDuringCheck<'a>(&'a Source);
#[async_trait::async_trait]
impl ConfigChecker for ChangedDuringCheck<'_> {
    async fn check(&self, _: &peer::PeerSnapshot) -> Result<(), Unverified> {
        self.0.0.lock().unwrap().witness.pid += 1;
        Ok(())
    }
}

#[tokio::test]
async fn checker_cannot_span_two_server_witnesses() {
    let (_dir, source) = fixture();
    let cache = ProofCache::default();
    assert_eq!(
        cache
            .next_restart(source.clone(), &ChangedDuringCheck(&source))
            .await,
        Err(Unverified::Changed),
        "peer change during checker must refuse"
    );
    assert!(
        cache
            .startup_for(&ServerWitness::for_test(1))
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn startup_requires_config_and_live_socket_to_share_directory() {
    let (_dir, source) = fixture();
    source.0.lock().unwrap().socket_dir = (0, 0);
    let cache = ProofCache::default();
    let next = cache
        .next_restart(source, &FixtureChecker::default())
        .await
        .unwrap();
    assert!(
        cache.startup_for(next.witness()).unwrap().is_none(),
        "startup_socket_directory_contract"
    );
}

struct ClockSteppedBackDuringCheck<'a>(&'a Source);
#[async_trait::async_trait]
impl ConfigChecker for ClockSteppedBackDuringCheck<'_> {
    async fn check(&self, _: &peer::PeerSnapshot) -> Result<(), Unverified> {
        self.0.0.lock().unwrap().started -= Duration::from_secs(70);
        Ok(())
    }
}

#[tokio::test]
async fn a_clock_step_back_during_check_cannot_mint_startup_proof() {
    let (_dir, source) = fixture();
    let cache = ProofCache::default();
    let next = cache
        .next_restart(source.clone(), &ClockSteppedBackDuringCheck(&source))
        .await
        .unwrap();
    assert!(cache.startup_for(next.witness()).unwrap().is_none());
}
