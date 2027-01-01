use super::*;
use crate::config::snapshot_reader_support::{Fixture, isolated};
use crate::services::chat::prompt::runtime_guide::template_fixtures::install_prompt_templates;

#[test]
fn peer_guidance_reloads_snapshot_even_when_disk_mtime_already_matches_cache() {
    isolated(|| {
        let fixture = Fixture::new();
        install_prompt_templates(fixture.root());
        fixture.install(
            "agents:\n  - {id: self, name: Self, provider: claude}\n  - {id: peer-a, name: Snapshot Peer, provider: claude, peer_keywords: ['호칭:달연못', first, second, third, snapshot-domain]}\n",
            "agents:\n  - {id: self, name: Self, provider: claude}\n  - {id: peer-b, name: Disk Peer, provider: claude, peer_keywords: [disk-domain]}\n",
        );
        let modified = fs::metadata(&fixture.path).unwrap().modified().unwrap();
        let render = || Some(peer_directory("self", true)?.render()?.text);
        let first = render().unwrap();
        assert!(
            first.contains("Snapshot Peer") && first.contains("snapshot-domain"),
            "{first}"
        );
        assert!(
            !first.contains("호칭:") && !first.contains("Disk Peer"),
            "{first}"
        );
        assert_eq!(render().as_deref(), Some(first.as_str()));
        let config =
            crate::runtime_layout::config_dir(fixture.root()).join("peer-agent-directory.md");
        let replacement =
            "[새 목록]\n새 안내{{#each peers}}\n{{peer.name}}: {{peer.label}}{{/each}}";
        fs::write(&config, replacement).unwrap();
        let edited = render().unwrap();
        assert!(edited.contains("[새 목록]\n새 안내\nSnapshot Peer: peer-a"));
        assert!(!edited.contains("[Peer Agent Directory]"));
        let peer = PeerDirectoryVm {
            peers: vec![PeerAgentInfo {
                role_id: "peer".to_owned(),
                display_name: "{{peer.label}}".to_owned(),
                identity_label: String::new(),
                keywords: Vec::new(),
                provider: None,
            }],
        };
        assert!(peer.render().unwrap().text.contains("{{peer.label}}: peer"));
        fs::write(&config, "{{#each peers}}{{peer.unregistered}}{{/each}}").unwrap();
        assert!(render().is_none());
        fs::write(&config, replacement).unwrap();
        assert_eq!(render().unwrap(), edited);
        assert_eq!(
            peer_directory("self", false)
                .unwrap()
                .render()
                .unwrap()
                .text,
            edited
        );
        fs::copy(
            Path::new(crate::runtime_layout::REPO_ROOT).join("prompts/peer-agent-directory.md"),
            &config,
        )
        .unwrap();
        assert_eq!(render().unwrap(), first);
        fixture.reload();
        assert_eq!(
            fs::metadata(&fixture.path).unwrap().modified().unwrap(),
            modified
        );
        let second = render().unwrap();
        assert!(
            second.contains("Disk Peer") && second.contains("disk-domain"),
            "{second}"
        );
        assert!(!second.contains("Snapshot Peer"), "{second}");
        assert_eq!(
            peer_directory("self", false)
                .unwrap()
                .render()
                .unwrap()
                .text,
            second
        );
    });
}
