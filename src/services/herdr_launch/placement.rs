use super::{
    Arc, BindingContext, CHANNEL_OWNER, ChildLaunchPlan, HerdrLaunchEndpoint, HerdrLaunchError,
    HerdrLaunchHost, HerdrPlacement, HostKind, HostedExecution, HostedLocation, HostedOwner,
    HostedRecord, HostedState, Path, PgPool, ServerWitness, SourceRef, load_row,
    on_blocking_thread, runtime_root,
};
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
