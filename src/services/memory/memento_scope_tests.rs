use crate::domain::ids::ChannelId;
use crate::domain::memory::MemoryBackendKind;
use crate::domain::memory::ResolvedMemorySettings;
use crate::runtime_layout;
use crate::services::channel_roles::{RoleProjection, direct_role_binding};
use crate::services::memory::*;
use axum::{Json, Router, extract::State, routing::post};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};

fn fixture(root: &Path, group: Option<&str>) -> RoleProjection {
    let mut config = serde_yaml::to_value(crate::config::Config::default()).unwrap();
    config["agents"] = serde_yaml::from_str(&format!(
        "- id: ch-td\n  name: Test\n  channels:\n    claude:\n      id: '4242'\n      workspace: /fixture/ch-td\n{}",
        group.map(|g| format!("  memory_group: '{g}'\n")).unwrap_or_default(),
    )).unwrap();
    let path = runtime_layout::config_file_path(root);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_yaml::to_string(&config).unwrap()).unwrap();
    direct_role_binding(ChannelId::new(4242), None).unwrap()
}

async fn scoped_calls(
    group: Option<&str>,
    anchor: bool,
    workspace_override: Option<&str>,
) -> Vec<Value> {
    scoped_calls_with_agent(group, anchor, workspace_override, Some("ch-td")).await
}

async fn scoped_calls_with_agent(
    group: Option<&str>,
    anchor: bool,
    workspace_override: Option<&str>,
    agent_id: Option<&str>,
) -> Vec<Value> {
    scoped_calls_with_workspace(group, anchor, workspace_override, agent_id, None).await
}

async fn scoped_calls_with_workspace(
    group: Option<&str>,
    anchor: bool,
    workspace_override: Option<&str>,
    agent_id: Option<&str>,
    workspace: Option<&str>,
) -> Vec<Value> {
    scoped_calls_with_group_change(
        group,
        anchor,
        workspace_override,
        agent_id,
        workspace,
        false,
        None,
    )
    .await
}

async fn scoped_calls_with_global(
    group: Option<&str>,
    workspace_override: Option<&str>,
    agent_id: Option<&str>,
    global: bool,
) -> Vec<Value> {
    scoped_calls_with_group_change(
        group,
        false,
        workspace_override,
        agent_id,
        None,
        global,
        None,
    )
    .await
}

async fn scoped_calls_with_group_change(
    group: Option<&str>,
    anchor: bool,
    workspace_override: Option<&str>,
    agent_id: Option<&str>,
    workspace: Option<&str>,
    global: bool,
    changed_group: Option<&str>,
) -> Vec<Value> {
    let root = tempfile::tempdir().unwrap();
    let _guard = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
    let _key = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "I7131_FIXTURE_KEY",
        Path::new("fixture-only"),
    );
    let _override = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "MEMENTO_WORKSPACE",
        std::ffi::OsStr::new(workspace_override.unwrap_or("")),
    );
    let mut binding = fixture(root.path(), group);
    binding.memory.backend = MemoryBackendKind::Memento;
    let calls = Arc::new(Mutex::new(Vec::<Value>::new()));
    let app = Router::new().route("/mcp", post(
        |State(calls): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
            let result = if body["method"] == "initialize" { json!({}) } else {
                calls.lock().unwrap_or_else(|p| p.into_inner()).push(body["params"].clone());
                json!({"content": [{"type": "text", "text": json!({"success":true,"anchorCount":0,"anchors":{"permanent":[]}}).to_string()}]})
            };
            ([("mcp-session-id", "scope-fixture")], Json(json!({"jsonrpc":"2.0","id":body["id"],"result":result})))
        },
    )).with_state(calls.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let path = runtime_layout::memory_backend_path(root.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, json!({"version":2,"backend":"memento","mcp":{"endpoint":endpoint,"access_key_env":"I7131_FIXTURE_KEY"}}).to_string()).unwrap();
    let backend = MementoBackend::new(ResolvedMemorySettings {
        memory_group: None,
        ..binding.memory.clone()
    });
    backend
        .remember(MementoRememberRequest {
            content: "confirmed fixture fact".into(),
            topic: "scope".into(),
            kind: "fact".into(),
            channel_id: Some(4242),
            agent_id: agent_id.map(str::to_owned),
            workspace: workspace.map(str::to_owned),
            global,
            ..Default::default()
        })
        .await
        .unwrap();
    if anchor {
        let repo = root.path().join("legacy-project");
        std::fs::create_dir(&repo).unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(&repo)
                .status()
                .unwrap()
                .success()
        );
        let request = |fresh| SessionAnchorRequest {
            settings: &binding.memory,
            provider: &crate::domain::provider::ProviderKind::Claude,
            current_path: repo.to_str().unwrap(),
            channel_id: 4242,
            memory_scope_channel_id: 4242,
            role_id: Some(binding.role_id.as_str()),
            session_id: Some("scope-anchor-session"),
            fresh,
        };
        load_session_anchor_prompt(request(true)).await;
        load_session_anchor_prompt(request(false)).await;
        if let Some(group) = changed_group {
            let mut changed_memory = binding.memory.clone();
            changed_memory.memory_group = Some(group.to_owned());
            load_session_anchor_prompt(SessionAnchorRequest {
                settings: &changed_memory,
                ..request(false)
            })
            .await;
        }
    }
    let captured = calls.lock().unwrap_or_else(|p| p.into_inner()).clone();
    server.abort();
    captured
}

fn scopes(calls: &[Value]) -> Vec<(&str, &str, &str)> {
    let mut effects = calls
        .iter()
        .map(|call| {
            (
                call["name"].as_str().unwrap(),
                call["arguments"]["workspace"].as_str().unwrap(),
                call["arguments"]["agentId"].as_str().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    effects.sort_unstable();
    effects
}

#[tokio::test]
async fn memory_group_anchor_uses_shared_group_and_keeps_session_cache() {
    let calls = scoped_calls(Some("cookingheart"), true, None).await;
    assert_eq!(
        scopes(&calls),
        [
            ("context", "cookingheart", "default"),
            ("remember", "cookingheart", "ch-td"),
        ]
    );
}

#[tokio::test]
async fn memory_group_override_stays_first_for_automatic_and_anchor_paths() {
    let calls = scoped_calls(Some("cookingheart"), true, Some("explicit-scope")).await;
    assert_eq!(
        scopes(&calls),
        [
            ("context", "explicit-scope", "default"),
            ("remember", "explicit-scope", "ch-td"),
        ]
    );
}

#[tokio::test]
async fn memory_group_api_shape_implicit_remember_defaults_to_private_role() {
    let calls = scoped_calls_with_agent(Some("cookingheart"), false, None, None).await;
    assert_eq!(scopes(&calls), [("remember", "cookingheart", "ch-td")]);
}

#[tokio::test]
async fn memory_group_api_shape_explicit_shared_agent_id_stays_default() {
    let calls = scoped_calls_with_agent(Some("cookingheart"), false, None, Some("default")).await;
    assert_eq!(scopes(&calls), [("remember", "cookingheart", "default")]);
}

#[tokio::test]
async fn global_remember_sends_empty_workspace_with_default_agent() {
    let calls = scoped_calls_with_global(Some("cookingheart"), None, Some("default"), true).await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["name"], "remember");
    assert_eq!(calls[0]["arguments"].get("workspace"), Some(&json!("")));
    assert_eq!(
        calls[0]["arguments"].get("agentId"),
        Some(&json!("default"))
    );
}

#[tokio::test]
async fn memory_group_anchor_cache_tracks_group_changes() {
    let calls = scoped_calls_with_group_change(
        Some("cookingheart"),
        true,
        None,
        Some("ch-td"),
        None,
        false,
        Some("family-counsel"),
    )
    .await;
    assert_eq!(
        scopes(&calls),
        [
            ("context", "cookingheart", "default"),
            ("context", "family-counsel", "default"),
            ("remember", "cookingheart", "ch-td"),
        ]
    );
}

#[tokio::test]
async fn a_thread_remembers_in_its_parents_scope_unless_another_role_speaks() {
    let root = tempfile::tempdir().unwrap();
    let _guard = crate::config::set_agentdesk_root_for_test(root.path());
    let thread = 1_489_000_000_010_926_039;
    crate::services::channel_roles::config_projection::remember_thread_parent(
        ChannelId::new(thread),
        ChannelId::new(4242),
    );
    for (group, scope) in [
        (Some("cookingheart"), "cookingheart"),
        (None, "agentdesk-ch-td"),
    ] {
        fixture(root.path(), group);
        assert_eq!(
            resolve_memento_workspace(UNBOUND_MEMORY_ROLE_ID, thread, None),
            scope
        );
    }
    assert_eq!(
        resolve_memento_workspace("other-agent", thread, None),
        "agentdesk-other-agent"
    );
}
