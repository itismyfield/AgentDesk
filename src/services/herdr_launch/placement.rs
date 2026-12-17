use super::*;
use crate::services::session_host::thread_host::{PolicyHost, parent_policy};

pub(super) fn verify_parent(
    owner: &HostedOwner,
    endpoint: &HerdrLaunchEndpoint,
    parent: u64,
) -> Result<(), String> {
    let channel = owner.channel_id.parse::<u64>().map_err(|e| e.to_string())?;
    if owner.provider != "claude"
        || parent == 0
        || channel == parent
        || !matches!(parent_policy(channel),
            PolicyHost::Herdr { via_parent: Some(id), endpoint: current }
                if id == parent && current.key == endpoint.config_key
                    && current.execution_node == endpoint.execution_node
                    && current.herdr_session == endpoint.herdr_session
                    && current.socket_path == Path::new(&endpoint.socket_addr))
        || endpoint.execution_node != owner.owner_node
        || crate::config::session_hosts::local_node().as_ref() != Some(&owner.owner_node)
        || runtime_root().as_deref() != Some(Path::new(&owner.runtime_root))
    {
        return Err("child execution owner or parent changed".into());
    }
    Ok(())
}

pub async fn parent_execution(
    pool: &PgPool,
    owner: &HostedOwner,
    endpoint: &HerdrLaunchEndpoint,
    parent: u64,
) -> Result<HostedExecution, String> {
    verify_parent(owner, endpoint, parent)?;
    let mut expected = owner.clone();
    expected.channel_id = parent.to_string();
    let row = load_row(pool, &expected, CHANNEL_OWNER)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let key = row
        .session_key()
        .and_then(crate::domain::session_identity::SessionIdentity::parse)
        .ok_or("parent key missing")?;
    expected.logical_key = key.tmux_name;
    let HostedRecord::Known(record) = row.record else {
        return Err("parent execution unknown".into());
    };
    if key.token_hash.as_ref() != Some(&owner.discord_token_hash)
        || key.provider_from_key.as_ref() != Some(&owner.provider)
        || expected.logical_key == owner.logical_key
        || record.owner != expected
        || record.state != HostedState::Bound
        || record.expected.is_none()
        || record.location.as_ref().is_none_or(|at| {
            at.host != "herdr"
                || at.pane_id.trim().is_empty()
                || *at != pane_location(endpoint, at.pane_id.clone())
        })
    {
        return Err("parent does not name a Bound pane at this endpoint".into());
    }
    Ok(record)
}

pub(super) async fn checked(
    pool: &PgPool,
    owner: &HostedOwner,
    endpoint: &HerdrLaunchEndpoint,
    host: &Arc<dyn HerdrLaunchHost>,
    parent: u64,
    witness: &ServerWitness,
) -> Result<(HerdrPlacement, HostedExecution), String> {
    let record = parent_execution(pool, owner, endpoint, parent).await?;
    let parent_pane_id = record
        .location
        .as_ref()
        .ok_or("parent pane missing")?
        .pane_id
        .clone();
    let (at, peer, pane) = (endpoint.clone(), witness.clone(), parent_pane_id.clone());
    let workspace_id =
        on_blocking_thread(host, move |host| host.parent_workspace(&at, &pane, &peer))
            .await
            .ok_or("parent workspace read panicked")??;
    Ok((
        HerdrPlacement::ParentTab {
            workspace_id,
            parent_pane_id,
        },
        record,
    ))
}

pub(super) async fn for_launch(
    pool: &PgPool,
    (owner, endpoint): (&HostedOwner, &HerdrLaunchEndpoint),
    host: &Arc<dyn HerdrLaunchHost>,
    child: Option<&ChildLaunchPlan>,
    peer: Option<&ServerWitness>,
    (resume, channel_id, recorded, has_native): (bool, Option<u64>, bool, bool),
) -> Result<
    (
        HerdrPlacement,
        Option<(HostedExecution, ServerWitness)>,
        Option<String>,
    ),
    HerdrLaunchError,
> {
    let Some(child) = child else {
        return Ok((HerdrPlacement::Workspace, None, None));
    };
    let parent = child
        .check(owner, endpoint)
        .map_err(HerdrLaunchError::Prepare)?;
    if resume
        || channel_id.map(|channel| channel.to_string()).as_ref() != Some(&owner.channel_id)
        || recorded
        || !has_native
    {
        return Err(HerdrLaunchError::Prepare("invalid child launch".into()));
    }
    let witness = peer.ok_or_else(|| HerdrLaunchError::Prepare("no parent peer".into()))?;
    let (placement, record) = checked(pool, owner, endpoint, host, parent, witness)
        .await
        .map_err(HerdrLaunchError::Prepare)?;
    Ok((
        placement,
        Some((record, witness.clone())),
        Some(BindingContext::claude_thread_writer_policy(parent)),
    ))
}

pub(super) fn herdr_incarnation(
    owner: &HostedOwner,
    channel_id: Option<u64>,
    expected_native_session_id: Option<&str>,
    resume: bool,
    provider_root: Option<PathBuf>,
    (resume_start, preset_nonce, source_policy): (
        Option<crate::services::tui_prompt_dedupe::binding_context::ResumeStart>,
        Option<String>,
        Option<String>,
    ),
) -> Result<PreparedIncarnation, String> {
    let context = BindingContext {
        schema: 1,
        provider: owner.provider.clone(),
        created_at: chrono::Utc::now(),
        execution_nonce: preset_nonce.unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string()),
        tmux_session: owner.logical_key.clone(),
        channel_id,
        owner_runtime_root: session_host::current_tmux_owner_marker(),
        host: stable_host_identity(),
        expected_native_session_id: expected_native_session_id.map(str::to_owned),
        launch_mode: if resume { "resume" } else { "fresh" }.to_owned(),
        provider_root: match owner.provider.as_str() {
            "claude" => provider_root.or_else(configured_claude_projects_root),
            _ => provider_root,
        },
        first_prompt_digest: None,
        source_policy,
        resume_start,
    };
    PreparedIncarnation::create(context).map_err(|error| format!("create binding context: {error}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HerdrPlacement {
    Workspace,
    ParentTab {
        workspace_id: String,
        parent_pane_id: String,
    },
}


pub(super) fn pane_location(endpoint: &HerdrLaunchEndpoint, pane_id: String) -> HostedLocation {
    HostedLocation {
        host: HostKind::Herdr.as_str().to_string(),
        execution_node: endpoint.execution_node.clone(),
        endpoint_config_key: endpoint.config_key.clone(),
        socket_addr: endpoint.socket_addr.clone(),
        named_session: endpoint.herdr_session.clone(),
        pane_id,
    }
}


pub(super) fn source_ref(owner: &HostedOwner, nonce: &str) -> SourceRef {
    SourceRef {
        runtime_root: owner.runtime_root.clone(),
        channel: owner.channel_id.clone(),
        provider: owner.provider.clone(),
        logical_key: owner.logical_key.clone(),
        execution_nonce: nonce.to_string(),
        initial_source: None,
        baseline_event_seq: None,
    }
}
