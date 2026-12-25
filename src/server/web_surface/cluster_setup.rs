pub(in crate::server) fn matches_path(path: &str) -> bool {
    let path = path
        .strip_prefix("/api")
        .filter(|rest| rest.starts_with('/'))
        .unwrap_or(path);
    path == "/cluster/join-instructions"
        || path
            .strip_prefix("/cluster/nodes/")
            .and_then(|rest| rest.split_once('/'))
            .is_some_and(|(id, action)| !id.is_empty() && action == "probe")
}

#[derive(Clone, Copy)]
pub(in crate::server) struct GuardedClusterSetup;
#[derive(Clone, Copy)]
pub(super) struct TrustedSetupPeer;
