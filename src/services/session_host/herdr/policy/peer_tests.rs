use super::super::file;
use super::*;
use std::time::{Duration, UNIX_EPOCH};

#[cfg(unix)]
struct Fixture {
    root: tempfile::TempDir,
    checker: PathBuf,
}

#[cfg(unix)]
impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let checker = root.path().join("herdr");
        std::fs::write(&checker, b"fixture executable image").unwrap();
        Self { root, checker }
    }

    fn observation(&self) -> PeerObservation {
        let witness = ServerWitness::for_test(23);
        let started = UNIX_EPOCH + Duration::from_secs(1000);
        let token = file::image(&self.checker).unwrap();
        PeerObservation {
            expected_socket: witness.socket.clone(),
            socket_dir: file::directory_identity(self.root.path()).unwrap(),
            hello: ServerHello {
                witness: witness.clone(),
                started,
                version: "0.9.3".into(),
                protocol: 22,
                connected_at: started + Duration::from_secs(5),
            },
            current: witness.clone(),
            process: ProcessStart {
                identity: witness.start,
                wall_clock: started,
            },
            environment: PeerEnvironment {
                home: vec![self.root.path().to_str().unwrap().into()],
                ..PeerEnvironment::default()
            },
            executable: ExecutableImage {
                checker: self.checker.clone(),
                checker_token: token.clone(),
                loaded: Ok(loaded_image::fixture(token.dev_ino())),
            },
        }
    }
}

#[cfg(unix)]
#[test]
fn policy_peer_accepts_only_the_peers_default_config() {
    let fixture = Fixture::new();
    for explicit in [false, true] {
        let mut observed = fixture.observation();
        if explicit {
            observed.environment.xdg_config_home =
                vec![fixture.root.path().join(".config").to_str().unwrap().into()];
            observed.environment.herdr_config_path = vec![
                fixture
                    .root
                    .path()
                    .join(".config/herdr/config.toml")
                    .to_str()
                    .unwrap()
                    .into(),
            ];
        }
        let peer = validate(observed).unwrap();
        assert_eq!(peer.home, fixture.root.path());
        assert_eq!(
            peer.config,
            fixture.root.path().join(".config/herdr/config.toml")
        );
        assert_eq!(peer.checker, fixture.checker);
        peer.image.unchanged().unwrap();
    }
}

#[cfg(unix)]
#[test]
fn policy_peer_checks_version_protocol_start_and_current_witness() {
    let fixture = Fixture::new();
    type Edit = fn(&mut PeerObservation);
    let edits: [(Edit, Unverified); 7] = [
        (|peer| peer.hello.protocol = 23, Unverified::Unsupported),
        (
            |peer| peer.hello.version = "0.9.2".into(),
            Unverified::Unsupported,
        ),
        (|peer| peer.current.pid += 1, Unverified::Peer),
        (
            |peer| peer.process.identity = StartIdentity::LinuxTicks(2),
            Unverified::Peer,
        ),
        (
            |peer| peer.hello.connected_at = UNIX_EPOCH,
            Unverified::Peer,
        ),
        (
            |peer| peer.expected_socket = "/other/herdr.sock".into(),
            Unverified::Peer,
        ),
        (
            |peer| peer.executable.loaded = Ok(loaded_image::fixture((0, 0))),
            Unverified::Identity,
        ),
    ];
    for (edit, expected) in edits {
        let mut observed = fixture.observation();
        edit(&mut observed);
        assert_eq!(
            validate(observed),
            Err(expected),
            "peer observation source contract"
        );
    }
    let mut clock_stepped = fixture.observation();
    clock_stepped.hello.started += Duration::from_secs(1);
    let peer = validate(fixture.observation());
    assert!(peer.is_ok());
    assert_eq!(validate(clock_stepped), peer);
    let mut stepped_back = fixture.observation();
    stepped_back.process.wall_clock -= Duration::from_secs(60);
    let earlier = stepped_back.process.wall_clock;
    assert_eq!(validate(stepped_back).unwrap().started, earlier);
}

// Newer stable releases of our protocol pass; another protocol, an older release or any
// version that is not a plain `MAJOR.MINOR.PATCH` is refused rather than guessed.
#[cfg(unix)]
#[test]
fn policy_peer_admits_newer_stable_releases_of_its_protocol_only() {
    let fixture = Fixture::new();
    let judged = |version: &str, protocol| {
        let mut observed = fixture.observation();
        observed.hello.version = version.into();
        observed.hello.protocol = protocol;
        validate(observed).map(|_| ())
    };
    for version in ["0.9.3", "0.9.4", "0.9.5", "0.10.0", "1.0.0"] {
        assert_eq!(judged(version, 22), Ok(()), "{version}");
    }
    for (version, protocol) in [
        ("0.9.5", 23),
        ("0.9.5", 21),
        ("0.9.2", 22),
        ("0.8.10", 22),
        ("", 22),
        ("0.9", 22),
        ("0.9.5.1", 22),
        ("0..5", 22),
        ("0.9.5-preview.2026-10-14-fbd2ae23927f", 22),
        ("0.9.5+build", 22),
        ("v0.9.5", 22),
        (" 0.9.5", 22),
        ("0.9.05", 22),
        ("0.9.18446744073709551616", 22),
    ] {
        assert_eq!(
            judged(version, protocol),
            Err(Unverified::Unsupported),
            "{version:?} / {protocol}"
        );
    }
}

#[cfg(unix)]
#[test]
fn policy_peer_path_stat_alone_or_another_loaded_image_never_passes() {
    let fixture = Fixture::new();
    let other = fixture.root.path().join("another-image");
    std::fs::write(&other, b"fixture executable image").unwrap();
    for loaded in [None, Some(file::image(&other).unwrap())] {
        let mut observed = fixture.observation();
        observed.executable.loaded = loaded
            .map(|token| loaded_image::fixture(token.dev_ino()))
            .ok_or(Unverified::Identity);
        assert!(
            matches!(validate(observed), Err(Unverified::Identity)),
            "loaded-image identity contract"
        );
    }
    let mut observed = fixture.observation();
    observed.executable.checker = other;
    assert!(matches!(validate(observed), Err(Unverified::Identity)));
}

#[cfg(unix)]
#[test]
fn policy_peer_checker_replacement_invalidates_its_observed_image() {
    let fixture = Fixture::new();
    let observed = fixture.observation();
    let replacement = fixture.root.path().join("replacement");
    std::fs::write(&replacement, b"fixture executable image").unwrap();
    std::fs::rename(replacement, &fixture.checker).unwrap();
    assert!(matches!(validate(observed), Err(Unverified::Changed)));
}
