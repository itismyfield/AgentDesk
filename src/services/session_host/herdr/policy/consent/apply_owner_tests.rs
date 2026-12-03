use super::super::preview::{self, test_support::fixture};
use super::*;
use std::fs;

#[tokio::test]
async fn consent_apply_owner_refuses_missing_and_symlink_replacement_cas() {
    for missing in [true, false] {
        let (dir, source) = fixture("printf 'config: ok\\n'");
        let config = dir.path().join("config.toml");
        fs::remove_file(&config).unwrap();
        if !missing {
            let target = dir.path().join("target.toml");
            fs::write(&target, "[session]\nresume_agents_on_restore=true\n").unwrap();
            std::os::unix::fs::symlink(&target, &config).unwrap();
        }
        let prepared = preview::prepare(source.clone(), 1).await.unwrap();
        let expected = prepared.token.clone();
        if !missing {
            fs::remove_file(&config).unwrap();
        }
        fs::write(
            &config,
            "# replacement\n[session]\nresume_agents_on_restore=true\n",
        )
        .unwrap();
        let before = fs::read(&config).unwrap();
        let result = apply(prepared, &expected, source).await;
        assert!(
            result.as_ref().is_err_and(|failure| !failure.published),
            "apply_owner_missing_or_chain_cas_contract: {missing} {result:?}"
        );
        assert_eq!(fs::read(&config).unwrap(), before);
    }
}

#[tokio::test]
async fn consent_apply_owner_refuses_peer_replacement_during_checker() {
    struct ReplacedSource {
        source: Arc<preview::test_support::Source>,
        marker: std::path::PathBuf,
    }
    impl PeerSource for ReplacedSource {
        fn snapshot(
            &self,
        ) -> Result<super::super::super::peer::PeerSnapshot, super::super::super::Unverified>
        {
            let mut peer = self.source.snapshot()?;
            if self.marker.exists() {
                peer.witness.pid += 1;
            }
            Ok(peer)
        }
    }
    let (dir, source) = fixture(
        "if [ -f \"$HOME/apply\" ]; then printf 'changed' > \"$HOME/peer-replaced\"; fi; printf 'config: ok\\n'",
    );
    let source = Arc::new(ReplacedSource {
        source,
        marker: dir.path().join("peer-replaced"),
    });
    let prepared = preview::prepare(source.clone(), 1).await.unwrap();
    let expected = prepared.token.clone();
    fs::write(dir.path().join("apply"), "apply").unwrap();
    let result = apply(prepared, &expected, source).await;
    assert!(
        result
            .as_ref()
            .is_err_and(|failure| !failure.published && failure.detail.contains("peer changed")),
        "apply_owner_after_checker_peer_fence_contract: {result:?}"
    );
    assert!(
        fs::read_to_string(dir.path().join("config.toml"))
            .unwrap()
            .contains("=true")
    );
}
