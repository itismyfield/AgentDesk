use super::*;
use crate::config::snapshot_reader_support::{Fixture, isolated};
use crate::services::discord::prompt_builder::runtime_guide::template_fixtures::install_prompt_templates;

#[test]
fn peer_guidance_reloads_snapshot_even_when_disk_mtime_already_matches_cache() {
    isolated(|| {
        let fixture = Fixture::new();
        install_prompt_templates(fixture.root());
        fixture.install(
            "agents:\n  - {id: self, name: Self, provider: claude}\n  - {id: peer-a, name: Snapshot Peer, provider: claude, peer_keywords: [snapshot-domain]}\n",
            "agents:\n  - {id: self, name: Self, provider: claude}\n  - {id: peer-b, name: Disk Peer, provider: claude, peer_keywords: [disk-domain]}\n",
        );
        let modified = fs::metadata(&fixture.path).unwrap().modified().unwrap();
        let first = render_peer_agent_guidance("self").unwrap();
        assert!(
            first.contains("Snapshot Peer") && first.contains("snapshot-domain"),
            "{first}"
        );
        assert!(!first.contains("Disk Peer"), "{first}");
        assert_eq!(
            render_peer_agent_guidance("self").as_deref(),
            Some(first.as_str())
        );
        let config =
            crate::runtime_layout::config_dir(fixture.root()).join("peer-agent-directory.md");
        let replacement =
            "[새 목록]\n새 안내{{#each peers}}\n{{peer.name}}: {{peer.label}}{{/each}}";
        fs::write(&config, replacement).unwrap();
        let edited = render_peer_agent_guidance("self").unwrap();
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
        assert!(render_peer_agent_guidance("self").is_none());
        fs::write(&config, replacement).unwrap();
        assert_eq!(render_peer_agent_guidance("self").unwrap(), edited);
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
        assert_eq!(render_peer_agent_guidance("self").unwrap(), first);
        fixture.reload();
        assert_eq!(
            fs::metadata(&fixture.path).unwrap().modified().unwrap(),
            modified
        );
        let second = render_peer_agent_guidance("self").unwrap();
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
