use super::*;

#[test]
fn managed_profile_root_respects_instance_and_injected_home_boundaries() {
    use AuthProfileError::{Io, UserHomeUnavailable};

    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let fake_home = root.join("user-home");
    std::fs::create_dir_all(&fake_home).unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root,
    );
    let _home =
        crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &fake_home);
    assert_eq!(
        extra_accounts_root(),
        Ok(root.join("user-home/.adk/profiles"))
    );

    let managed = root.join("instance/home/.adk/profiles");
    let home = root.join("injected-home");
    let profiles = home.join(".adk/profiles");
    let error = "invalid manifest";
    for (instance, fallback, expected, lookups) in [
        (Ok(None), None, Err(UserHomeUnavailable), 1),
        (Ok(Some(managed.clone())), None, Ok(managed), 0),
        (Err(error.into()), None, Err(Io(error.into())), 0),
        (Ok(None), Some(home), Ok(profiles), 1),
    ] {
        let mut calls = 0;
        let result = profile_root::resolve(instance, || {
            calls += 1;
            fallback
        });
        assert_eq!(result, expected);
        assert_eq!(calls, lookups);
    }
}
