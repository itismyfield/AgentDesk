use super::*;
use crate::services::session_host::surface_policy::{Relation, relation};

pub(super) fn verify_parent(
    owner: &HostedOwner, endpoint: &HerdrLaunchEndpoint, parent: u64,
) -> Result<(), String> {
    let channel = owner.channel_id.parse::<u64>().map_err(|e| e.to_string())?;
    if owner.provider != "claude"
        || parent == 0 || channel == parent
        || relation(channel) != (Relation::Child { parent })
        || crate::config::session_hosts::has_herdr_endpoint(channel)
        || !crate::config::session_hosts::has_herdr_endpoint(parent)
        || endpoint.execution_node != owner.owner_node
        || crate::config::session_hosts::local_node().as_ref() != Some(&owner.owner_node)
        || runtime_root().as_deref() != Some(Path::new(&owner.runtime_root))
    {
        return Err("child execution owner or parent changed".into());
    }
    Ok(())
}

pub async fn parent_execution(
    pool: &PgPool, owner: &HostedOwner, endpoint: &HerdrLaunchEndpoint, parent: u64,
) -> Result<HostedExecution, String> {
    verify_parent(owner, endpoint, parent)?;
    let mut expected = owner.clone();
    expected.channel_id = parent.to_string();
    let row = load_row(pool, &expected, CHANNEL_OWNER).await.map_err(|e| format!("{e:?}"))?;
    let key = row.session_key().and_then(crate::domain::session_identity::SessionIdentity::parse)
        .ok_or("parent key missing")?;
    expected.logical_key = key.tmux_name;
    let HostedRecord::Known(record) = row.record else {
        return Err("parent execution unknown".into());
    };
    if key.token_hash.as_ref() != Some(&owner.discord_token_hash)
        || record.owner != expected || record.state != HostedState::Bound
        || record.expected.is_none()
        || record.location.as_ref().is_none_or(|at| {
            at.host != "herdr" || at.pane_id.trim().is_empty()
                || *at != pane_location(endpoint, at.pane_id.clone())
        }) {
        return Err("parent does not name a Bound pane at this endpoint".into());
    }
    Ok(record)
}

pub(super) async fn checked(
    pool: &PgPool, owner: &HostedOwner, endpoint: &HerdrLaunchEndpoint,
    host: &Arc<dyn HerdrLaunchHost>, parent: u64, witness: &ServerWitness,
) -> Result<(HerdrPlacement, HostedExecution), String> {
    let record = parent_execution(pool, owner, endpoint, parent).await?;
    let parent_pane_id = record.location.as_ref().ok_or("parent pane missing")?.pane_id.clone();
    let (at, peer, pane) = (endpoint.clone(), witness.clone(), parent_pane_id.clone());
    let workspace_id = on_blocking_thread(host, move |host| host.parent_workspace(&at, &pane, &peer))
        .await.ok_or("parent workspace read panicked")??;
    Ok((HerdrPlacement::ParentTab { workspace_id, parent_pane_id }, record))
}
