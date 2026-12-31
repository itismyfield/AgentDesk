use std::collections::HashMap;

use crate::domain::ids::ChannelId;
use crate::domain::pipeline::WaitReason;

use super::runtime_store::org_schema_path;
use crate::domain::provider::ProviderKind;
use crate::domain::provider_auth_profile::FallbackPolicy;
use crate::domain::session_identity::naming::parse_provider_and_channel_from_tmux_name;
use crate::services::agent_identity::{self, identity_from_parts, identity_label};
use crate::services::channel_roles::RegisteredChannelBinding;
use crate::services::channel_roles::config_projection::org_role_binding;
use crate::services::provider_auth_profile::{
    AuthProfileError, ProviderAuthOverlay, ProviderAuthProfileDef, resolve,
};
use crate::utils::format::expand_tilde_string as expand_tilde;

use crate::services::org_catalog::configured_auth_profile;
use crate::services::org_catalog::{AuthCatalogSnapshot, OrgSchema, fallback_candidates};

use crate::services::cswap::{ClaudeAccountsResponse, CswapService};
pub use crate::services::org_catalog::parse_org_schema;

pub(crate) fn load_org_schema() -> Option<OrgSchema> {
    crate::services::org_catalog::load_runtime_document_at(org_schema_path().as_deref())
}

fn load_org_schema_for_auth() -> Result<Option<AuthCatalogSnapshot>, String> {
    let Some(path) = org_schema_path() else {
        return Ok(None);
    };
    crate::services::org_catalog::read_auth_catalog_at(&path)
}

pub(crate) fn provider_primary_profile(schema: &OrgSchema, provider: Option<&str>) -> String {
    crate::services::org_catalog::provider_primary_profile(
        schema.provider_auth_primary_profiles.as_ref(),
        provider,
    )
}

#[cfg(test)]
fn list_profile_bindings_from_schema(
    schema: OrgSchema,
) -> Vec<crate::domain::provider_auth_profile::ProfileBinding> {
    crate::services::provider_auth_profile::queries::list_profile_bindings_from_snapshot(
        schema.into(),
    )
}
#[cfg(any(test, feature = "test-support"))]
pub use crate::services::provider_auth_profile::queries::provider_auth_catalog;

pub fn spawn_auth_overlay(
    provider: ProviderKind,
    channel_id: Option<u64>,
) -> Result<ProviderAuthOverlay, String> {
    let context = crate::services::platform::active_provider_context(provider.as_str());
    let channel_id = channel_id.or_else(|| {
        context
            .as_ref()
            .and_then(|context| context.channel_id.as_deref())
            .and_then(|id| id.parse().ok())
    });
    let agent_id = context
        .as_ref()
        .and_then(|context| context.agent_id.clone())
        .or_else(|| {
            channel_id.and_then(|id| {
                org_role_binding(ChannelId::new(id), None).map(|binding| binding.role_id)
            })
        });
    spawn_auth_overlay_for_context(provider, channel_id, agent_id.as_deref())
}

pub(crate) fn configured_launch_profile(
    schema: Option<&AuthCatalogSnapshot>,
    provider: &ProviderKind,
    channel_id: Option<u64>,
    agent_id: Option<&str>,
) -> Result<Option<String>, AuthProfileError> {
    let Some(snapshot) = schema else {
        return Ok(None);
    };
    let channel = channel_id.and_then(|id| {
        let channel = std::num::NonZeroU64::new(id)
            .and_then(|id| {
                crate::services::channel_roles::SettingsChannel::of(id.into(), None)
                    .inherited_parent()
            })
            .map_or(id, ChannelId::get)
            .to_string();
        snapshot.bindings.iter().find(|input| {
            input.channel_id.as_deref() == Some(channel.as_str())
                && agent_id.is_none_or(|agent| agent == input.agent_id)
                && snapshot
                    .bindings
                    .iter()
                    .any(|agent| agent.channel_id.is_none() && agent.agent_id == input.agent_id)
        })
    });
    let agent = agent_id.and_then(|id| {
        snapshot
            .bindings
            .iter()
            .find(|input| input.channel_id.is_none() && input.agent_id == id)
    });
    let pin = crate::domain::provider_auth_profile::ProfileOverrides::new(
        channel.and_then(|input| input.channel_profile.as_deref()),
        agent.and_then(|input| input.agent_profile.as_deref()),
    );
    let declared = if pin.channel.is_some() {
        channel
    } else {
        agent
    };
    crate::services::org_catalog::validate_pin(
        declared.and_then(|input| input.provider.as_deref()),
        pin.channel.or(pin.agent),
        &snapshot.profiles,
    )?;
    let profile = configured_auth_profile(
        pin.channel,
        pin.agent,
        Some(provider.as_str()),
        Some(&snapshot.profiles),
    )
    .map(str::to_string)
    .unwrap_or_else(|| {
        crate::services::org_catalog::provider_primary_profile(
            Some(&snapshot.primary_profiles),
            Some(provider.as_str()),
        )
    });
    Ok(Some(profile))
}

type LaunchParts = (ProviderAuthOverlay, Option<(u64, FallbackPolicy)>);

fn launch_overlay_parts(
    schema: Option<&AuthCatalogSnapshot>,
    provider: &ProviderKind,
    channel_id: Option<u64>,
    agent_id: Option<&str>,
    catalog: &HashMap<String, ProviderAuthProfileDef>,
) -> Result<LaunchParts, String> {
    let profile = configured_launch_profile(schema, provider, channel_id, agent_id)
        .map_err(|error| error.to_string())?;
    let primary = resolve(provider.clone(), profile.as_deref(), None, catalog)
        .map_err(|error| error.to_string())?;
    let route = channel_id.map(|channel| {
        let policy = schema
            .and_then(|schema| schema.fallback_policies.get(provider.as_str()))
            .cloned()
            .unwrap_or_default();
        (channel, policy)
    });
    Ok((primary, route))
}

#[cfg(any(test, feature = "test-support"))]
pub fn configured_launch_profile_for_test(
    schema: Option<&AuthCatalogSnapshot>,
    provider: &ProviderKind,
    channel_id: Option<u64>,
    agent_id: Option<&str>,
) -> Option<String> {
    configured_launch_profile(schema, provider, channel_id, agent_id).unwrap()
}

#[cfg(any(test, feature = "test-support"))]
pub fn launch_overlay_parts_for_test(
    schema: Option<&AuthCatalogSnapshot>,
    provider: &ProviderKind,
    channel_id: Option<u64>,
    agent_id: Option<&str>,
    catalog: &HashMap<String, ProviderAuthProfileDef>,
) -> Result<LaunchParts, String> {
    launch_overlay_parts(schema, provider, channel_id, agent_id, catalog)
}

fn fallback_selects(provider: &ProviderKind, policy: &FallbackPolicy) -> bool {
    policy.enabled
        && crate::services::provider_auth_profile::extra_account_login_supported(provider)
}

pub fn channel_launch_profiles(
    channel: std::num::NonZeroU64,
) -> Option<(ProviderKind, Vec<String>)> {
    let channel = channel.get();
    let binding =
        crate::services::channel_roles::direct_role_binding(ChannelId::new(channel), None)?;
    let provider = binding.provider?;
    let schema = load_org_schema_for_auth().ok()?;
    let empty = HashMap::new();
    let catalog = schema
        .as_ref()
        .map_or(&empty, |snapshot| &snapshot.profiles);
    let (primary, route) = launch_overlay_parts(
        schema.as_ref(),
        &provider,
        Some(channel),
        Some(&binding.role_id),
        catalog,
    )
    .ok()?;
    let Some((_, policy)) = route else {
        return Some((provider, vec![primary.profile_id]));
    };
    let mut profiles = fallback_candidates(&policy, &provider, &primary.profile_id, catalog);
    profiles.retain(|id| {
        id == &primary.profile_id || resolve(provider.clone(), Some(id), None, catalog).is_ok()
    });
    Some((provider, profiles))
}

fn project_ids(schema: &AuthCatalogSnapshot) -> Option<&[String]> {
    let ids = &schema.fallback_policies.get("claude")?.project_profiles;
    (!ids.is_empty()).then_some(ids)
}

pub fn project_accounts_enabled() -> bool {
    let schema = load_org_schema_for_auth().ok().flatten();
    schema.as_ref().and_then(project_ids).is_some()
}

pub fn legacy_claude_profile(previous: Option<String>) -> Option<String> {
    let id = previous?;
    if id == "default" {
        return Some(id);
    }
    let schema = load_org_schema_for_auth().ok()??;
    let profile = schema.profiles.get(&id)?;
    profile.cswap_account.is_none().then_some(id)
}

pub async fn refresh_project_accounts() -> Option<ClaudeAccountsResponse> {
    if !project_accounts_enabled() {
        return None;
    }
    with_accounts(false, Some).await
}

async fn with_accounts<T>(
    held: bool,
    select: impl Fn(ClaudeAccountsResponse) -> Option<T>,
) -> Option<T> {
    if !cfg!(unix) || !crate::config::allows_host_defaults() {
        return None;
    }
    let service = CswapService::global();
    let list = || service.list_accounts(crate::services::platform::hostname_short(), None);
    let first = list().await.ok().and_then(&select);
    if held && first.is_none() {
        service.invalidate_list_cache().await;
        return list().await.ok().and_then(select);
    }
    first
}

pub async fn project_account(
    provider: &str,
    held: Option<&str>,
    makes: bool,
    danger: Option<u64>,
) -> Result<Option<String>, (i64, WaitReason)> {
    if provider != "claude" {
        return Ok(None);
    }
    let retry = || (chrono::Utc::now().timestamp() + 600, WaitReason::RetryAfter);
    let schema = load_org_schema_for_auth().map_err(|_| retry())?;
    let Some((schema, ids)) = schema.as_ref().and_then(|s| Some((s, project_ids(s)?))) else {
        return held.map_or(Ok(None), |_| Err(retry()));
    };
    let danger = danger.ok_or_else(retry)?;
    with_accounts(held.is_some(), |accounts| {
        let held = held.filter(|id| {
            !schema
                .profiles
                .get(*id)
                .and_then(|p| p.cswap_account.as_deref())
                .is_some_and(|alias| accounts.project_login_required(alias))
        });
        let candidates = ids.iter().filter_map(|id| {
            let alias = schema.profiles.get(id)?.cswap_account.as_deref()?;
            held.is_none_or(|h| h == id).then_some((id.as_str(), alias))
        });
        crate::services::provider_usage::auth_profiles::project_choice(
            &accounts, candidates, makes, danger,
        )
    })
    .await
    .ok_or_else(retry)?
    .map(Some)
}

pub async fn project_setup_failure(
    provider: &str,
    held: Option<&str>,
    makes: bool,
    danger: Option<u64>,
    login_required: bool,
) -> (i64, WaitReason) {
    let now = chrono::Utc::now().timestamp();
    if provider == "claude" && held.is_some() {
        CswapService::global().invalidate_list_cache().await;
        match project_account(provider, held, makes, danger).await {
            Ok(Some(id)) if Some(id.as_str()) != held => return (now, WaitReason::ProviderLogin),
            Err(wait @ (_, WaitReason::ProviderLogin | WaitReason::ProviderLimited)) => {
                return wait;
            }
            _ => {}
        }
    }
    let reason = if login_required {
        WaitReason::ProviderLogin
    } else {
        WaitReason::RetryAfter
    };
    (now + 600, reason)
}

fn project_launch(
    schema: Option<&AuthCatalogSnapshot>,
    held: Option<&str>,
) -> Option<Result<ProviderAuthOverlay, String>> {
    use crate::services::provider_auth_profile::{overlay_for_home, validate_instance_overlay};
    use tokio::runtime::{Builder, Handle};
    let id = held?;
    let saved = schema.and_then(|s| s.profiles.get(id));
    if id == "default" || saved.is_some_and(|p| p.cswap_account.is_none()) {
        return None;
    }
    let find = async {
        let alias = saved?.cswap_account.as_deref()?;
        if !project_ids(schema?)?.iter().any(|p| p == id) {
            return None;
        }
        let session = with_accounts(true, |a| {
            if a.project_login_required(alias) {
                return Some(Err(WaitReason::ProviderLogin.label().to_owned()));
            }
            Some(Ok(a.project_session(alias)?.0))
        })
        .await?;
        let home = match session {
            Ok(home) => home,
            Err(why) => return Some(Err(why)),
        };
        let mut overlay = overlay_for_home(ProviderKind::Claude, id, &home);
        overlay.cswap_account = Some(alias.to_owned());
        validate_instance_overlay(&overlay).ok()?;
        Some(Ok(overlay))
    };
    let selected = match Handle::try_current() {
        Ok(runtime) => runtime.block_on(find),
        Err(_) => Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()
            .and_then(|runtime| runtime.block_on(find)),
    };
    Some(selected.unwrap_or_else(|| Err("프로젝트 계정 한도를 기다립니다.".to_owned())))
}

enum AccountLookup {
    Launch,
    Preview(Option<(u64, Option<String>)>),
}

fn routed_launch_overlay(
    provider: &ProviderKind,
    channel_id: Option<u64>,
    agent_id: Option<&str>,
    lookup: AccountLookup,
) -> Result<ProviderAuthOverlay, String> {
    let schema = load_org_schema_for_auth()?;
    let empty = HashMap::new();
    let catalog = schema.as_ref().map_or(&empty, |s| &s.profiles);
    let preview = matches!(lookup, AccountLookup::Preview(_));
    let project = match lookup {
        AccountLookup::Preview(project) => project,
        AccountLookup::Launch => {
            crate::services::platform::active_provider_context(provider.as_str())
                .filter(|ctx| {
                    ctx.channel_id.as_deref().and_then(|id| id.parse().ok()) == channel_id
                })
                .and_then(|ctx| ctx.project_account)
        }
    };
    if provider == &ProviderKind::Claude
        && let Some((_, held)) = &project
        && let Some(choice) = project_launch(schema.as_ref(), held.as_deref())
    {
        return choice;
    }
    let (primary_overlay, fallback_route) = launch_overlay_parts(
        schema.as_ref(),
        provider,
        project.as_ref().map(|p| p.0).or(channel_id),
        agent_id,
        catalog,
    )?;
    let Some((channel, policy)) = fallback_route else {
        return Ok(primary_overlay);
    };
    let selected = if fallback_selects(provider, &policy) {
        let candidates =
            fallback_candidates(&policy, provider, &primary_overlay.profile_id, catalog);
        let valid = |id: &str| {
            use crate::services::provider_auth::{
                ProviderAuthSpec, detect_provider_credentials_with_overlay,
            };
            use crate::services::provider_auth_profile::{
                detect_relative_paths, provider_credential_env_keys,
            };
            let Ok(overlay) = resolve(provider.clone(), Some(id), None, catalog) else {
                return false;
            };
            if project.is_none() {
                return true;
            }
            let spec = ProviderAuthSpec {
                credential_paths: detect_relative_paths(provider),
                env_keys: provider_credential_env_keys(provider),
                auth_check_argv: None,
            };
            detect_provider_credentials_with_overlay(provider.as_str(), &spec, Some(&overlay))
                .credential_present
        };
        crate::services::provider_auth_profile::fallback::launch_account(
            provider,
            channel_id.unwrap_or(channel),
            &candidates,
            project.as_ref(),
            valid,
            preview,
        )
        .ok_or_else(|| format!("no configured {} auth profile", provider.as_str()))?
    } else {
        primary_overlay.profile_id
    };
    resolve(provider.clone(), Some(&selected), None, catalog).map_err(|error| error.to_string())
}

pub fn preview_channel_launch_overlay(
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<ProviderAuthOverlay, String> {
    let agent = org_role_binding(channel, None).map(|binding| binding.role_id);
    preview_resume_launch_overlay(provider, channel.get(), agent.as_deref(), None)
}

pub fn preview_resume_launch_overlay(
    provider: &ProviderKind,
    channel: u64,
    agent_id: Option<&str>,
    project: Option<(u64, Option<String>)>,
) -> Result<ProviderAuthOverlay, String> {
    routed_launch_overlay(
        provider,
        Some(channel),
        agent_id,
        AccountLookup::Preview(project),
    )
}

fn spawn_auth_overlay_for_context(
    provider: ProviderKind,
    channel_id: Option<u64>,
    agent_id: Option<&str>,
) -> Result<ProviderAuthOverlay, String> {
    let overlay = routed_launch_overlay(&provider, channel_id, agent_id, AccountLookup::Launch)?;
    if let Some(binding) = channel_id.and_then(|id| org_role_binding(ChannelId::new(id), None)) {
        if let Some(bound_provider) = binding.provider.clone() {
            let identity = identity_from_parts(
                &binding.role_id,
                &binding.role_id,
                bound_provider,
                binding.model.clone(),
                Some(binding.auth_profile.as_str()),
            );
            tracing::info!(
                identity = %identity_label(&identity),
                profile_id = %overlay.profile_id,
                home = overlay.home.as_ref().map(|path| path.display().to_string()),
                "provider spawn identity"
            );
        }
    }
    crate::services::turn_summary_line::quota::record_launch(channel_id, overlay)
}

pub fn overlay_from_tmux_session(
    provider: ProviderKind,
    session_name: &str,
) -> Result<ProviderAuthOverlay, String> {
    let context = crate::services::platform::active_provider_context(provider.as_str());
    let channel_id = context
        .as_ref()
        .and_then(|context| context.channel_id.as_deref())
        .and_then(|channel_id| channel_id.parse().ok())
        .or_else(|| {
            parse_provider_and_channel_from_tmux_name(session_name)
                .and_then(|(_, channel)| channel.parse().ok())
        });
    use crate::config::test_instance::environment;
    use crate::services::provider_auth_profile::overlay_for_home;
    use crate::services::session_host::terminal_choice::registration;
    if let Some(at) = channel_id.and_then(registration).and_then(|m| m.original) {
        if provider == ProviderKind::Claude
            && let Some((_, held)) = context.as_ref().and_then(|c| c.project_account.as_ref())
            && let Some(choice) =
                project_launch(load_org_schema_for_auth()?.as_ref(), held.as_deref())
        {
            return choice;
        }
        let Some(home) = at.home else {
            return resolve(provider, None, None, &Default::default())
                .map_err(|error| error.to_string());
        };
        let name = provider.as_str();
        if matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
            && environment::provider_home(name)?.as_ref() == Some(&home)
        {
            let profile = format!("test-{name}");
            if let Some(overlay) = environment::resolve_profile(name, Some(&profile))? {
                return Ok(overlay);
            }
            if provider == ProviderKind::Codex {
                return Ok(overlay_for_home(provider, &profile, &home));
            }
        }
        return Ok(overlay_for_home(provider, "default", &home));
    }
    spawn_auth_overlay_for_context(
        provider,
        channel_id,
        context
            .as_ref()
            .and_then(|context| context.agent_id.as_deref()),
    )
}

pub fn predicted_launch_home(
    provider: ProviderKind,
    channel_id: Option<u64>,
    session_name: &str,
) -> Result<Option<std::path::PathBuf>, String> {
    let name = provider.as_str();
    let (homes, routed) = launch_accounts(&provider, channel_id, session_name)?;
    if routed {
        return Err(format!("{name} auth fallback picks the launch account"));
    }
    match homes.as_slice() {
        [home] => Ok(home.clone()),
        many => Err(format!(
            "the next {name} account depends on which agent the channel resolves to ({} homes)",
            many.len()
        )),
    }
}

pub fn launch_homes(
    provider: ProviderKind,
    channel_id: Option<u64>,
    session_name: &str,
) -> Result<Vec<Option<std::path::PathBuf>>, String> {
    launch_accounts(&provider, channel_id, session_name).map(|(homes, _)| homes)
}

fn launch_accounts(
    provider: &ProviderKind,
    channel_id: Option<u64>,
    session_name: &str,
) -> Result<(Vec<Option<std::path::PathBuf>>, bool), String> {
    let channel_id = channel_id.or_else(|| {
        parse_provider_and_channel_from_tmux_name(session_name)
            .and_then(|(_, channel)| channel.parse().ok())
    });
    let loaded = load_org_schema_for_auth()?;
    let schema = loaded.as_ref();
    let empty = HashMap::new();
    let catalog = schema.map_or(&empty, |schema| &schema.profiles);
    let agents = [None, Some("\0unbound")]
        .into_iter()
        .chain(schema.into_iter().flat_map(|schema| {
            schema
                .bindings
                .iter()
                .filter(|input| input.channel_id.is_none())
                .map(|input| Some(input.agent_id.as_str()))
        }));
    let mut homes = Vec::new();
    let mut routed = false;
    for agent in agents {
        let (primary, route) =
            match launch_overlay_parts(schema, provider, channel_id, agent, catalog) {
                Ok(resolved) => resolved,
                Err(_) if agent.is_some() => continue,
                Err(error) => return Err(error),
            };
        homes.push(primary.home);
        if let Some((_, policy)) = route {
            for id in fallback_candidates(&policy, provider, &primary.profile_id, catalog)
                .into_iter()
                .skip(1)
            {
                routed = true;
                if let Ok(overlay) = resolve(provider.clone(), Some(&id), None, catalog) {
                    homes.push(overlay.home);
                }
            }
        }
    }
    homes.sort();
    homes.dedup();
    Ok((homes, routed))
}

pub fn api_agent_identity(
    agent_id: &str,
    db_provider: Option<&str>,
    db_name: Option<&str>,
) -> agent_identity::AgentRuntimeIdentity {
    let schema = load_org_schema();
    let def = schema
        .as_ref()
        .and_then(|schema| schema.agents.get(agent_id));
    let provider = def
        .and_then(|def| def.provider.as_deref())
        .or(db_provider)
        .and_then(ProviderKind::from_str)
        .unwrap_or_else(|| ProviderKind::Unsupported(db_provider.unwrap_or("unknown").to_string()));
    let effective_profile = configured_auth_profile(
        None,
        def.and_then(|def| def.auth_profile.as_deref()),
        Some(provider.as_str()),
        schema
            .as_ref()
            .and_then(|s| s.provider_auth_profiles.as_ref()),
    )
    .map(str::to_string)
    .unwrap_or_else(|| {
        schema
            .as_ref()
            .map(|schema| provider_primary_profile(schema, Some(provider.as_str())))
            .unwrap_or_else(|| "default".to_string())
    });
    identity_from_parts(
        agent_id,
        def.map(|def| def.display_name.clone())
            .or_else(|| db_name.map(str::to_string))
            .unwrap_or_else(|| agent_id.to_string()),
        provider,
        def.and_then(|def| def.model.clone()),
        Some(&effective_profile),
    )
}

pub fn org_schema_exists() -> bool {
    org_schema_path().map(|p| p.exists()).unwrap_or(false)
}

pub(crate) fn is_known_agent(role_id: &str) -> Option<bool> {
    let schema = load_org_schema()?;
    Some(schema.agents.contains_key(role_id))
}

pub fn load_shared_prompt_path() -> Option<String> {
    let schema = load_org_schema()?;
    schema
        ._shared_prompt
        .as_deref()
        .map(expand_tilde)
        .or_else(|| {
            let root = expand_tilde(schema.prompts_root.as_deref()?);
            let root = std::path::Path::new(&root);
            let canonical = root.join("agents").join("_shared.prompt.md");
            if canonical.exists() {
                return Some(canonical.display().to_string());
            }
            let legacy = root.join("_shared.md");
            legacy.exists().then(|| legacy.display().to_string())
        })
}

pub fn org_binds_provider(provider: &ProviderKind) -> bool {
    let Some(schema) = load_org_schema() else {
        return false;
    };
    let matches =
        |raw: Option<&str>| raw.and_then(ProviderKind::from_str).as_ref() == Some(provider);
    let channels = schema.channels.as_ref();
    let by_id = channels.and_then(|c| c.by_id.as_ref());
    let by_name = channels.and_then(|c| c.by_name.as_ref()?.mappings.as_ref());
    schema
        .agents
        .values()
        .any(|agent| matches(agent.provider.as_deref()))
        || by_id
            .into_iter()
            .chain(by_name)
            .flat_map(|bindings| bindings.values())
            .any(|binding| matches(binding.provider.as_deref()))
}

pub(crate) fn try_registered_channel_bindings() -> Option<Vec<RegisteredChannelBinding>> {
    let path = org_schema_path()?;
    if path
        .symlink_metadata()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return Some(Vec::new());
    }
    let schema = crate::services::org_catalog::load_runtime_document_at(Some(&path))?;

    let mut bindings = Vec::new();
    if let Some(by_id) = schema
        .channels
        .as_ref()
        .and_then(|channels| channels.by_id.as_ref())
    {
        for (channel_id_raw, binding) in by_id {
            let Ok(channel_id) = channel_id_raw.parse::<u64>() else {
                continue;
            };
            let owner_provider = binding
                .provider
                .as_deref()
                .or_else(|| {
                    schema
                        .agents
                        .get(&binding.agent)
                        .and_then(|agent| agent.provider.as_deref())
                })
                .and_then(ProviderKind::from_str);
            let Some(owner_provider) = owner_provider.filter(ProviderKind::is_supported) else {
                continue;
            };
            bindings.push(RegisteredChannelBinding {
                channel_id,
                owner_provider,
                fallback_name: None,
            });
        }
    }

    bindings.sort_by_key(|binding| binding.channel_id);
    Some(bindings)
}

pub fn lookup_suffix_provider(channel_name: &str) -> Option<ProviderKind> {
    let schema = load_org_schema()?;
    let suffix_map = schema.suffix_map.as_ref()?;
    for (suffix, provider_str) in suffix_map {
        if channel_name.ends_with(suffix.as_str()) {
            return Some(ProviderKind::from_str_or_unsupported(provider_str));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::agent_identity::identity_label;
    use crate::services::dashboard_response::AgentIdentityResponse;

    #[test]
    fn mismatched_profiles_allow_independent_repairs_and_isolate_runtime_launch_errors() {
        use crate::services::org_catalog::{
            RegistrationDocument, load_runtime_document_at, read_auth_catalog_at,
        };
        use crate::services::provider_auth_profile::queries::list_profile_bindings_from_snapshot;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("org.yaml");
        let doc = r#"
version: 1
provider_auth_profiles:
  foreign: {provider: claude, cswap_account: fixture}
agents:
  good: {display_name: Good, provider: codex}
  bad: {display_name: Bad, provider: codex, auth_profile: foreign}
channels:
  by_id:
    '61018514': {agent: good}
    '61018515': {agent: good, auth_profile: foreign}
    '61018516': {agent: bad}
"#;
        for raw in [
            doc.replacen(", auth_profile: foreign", "", 1),
            doc.replace("{agent: good, auth_profile: foreign}", "{agent: good}"),
        ] {
            assert!(parse_org_schema(&raw).is_err());
            assert!(
                RegistrationDocument::decode(&raw)
                    .unwrap()
                    .validated_channels()
                    .is_err()
            );
        }
        std::fs::write(&path, doc).unwrap();
        let save = crate::services::provider_auth_profile::repository::set_agent_auth_profile_at;
        save(&path, "good", Some("default")).unwrap();
        let runtime = load_runtime_document_at(Some(&path)).unwrap();
        assert_eq!(
            runtime.channels.unwrap().by_id.unwrap()["61018514"].agent,
            "good"
        );
        let catalog = read_auth_catalog_at(&path).unwrap().unwrap();
        let launch = |id, agent| {
            launch_overlay_parts(
                Some(&catalog),
                &ProviderKind::Codex,
                Some(id),
                Some(agent),
                &catalog.profiles,
            )
        };
        assert_eq!(launch(61018514, "good").unwrap().0.profile_id, "default");
        for (id, agent) in [(61018515, "good"), (61018516, "bad")] {
            assert!(launch(id, agent).unwrap_err().contains("foreign"));
        }
        let bindings = list_profile_bindings_from_snapshot(catalog);
        assert!(bindings.iter().any(|b| {
            b.channel_id.is_none()
                && b.agent_id == "bad"
                && b.is_explicit
                && b.profile_id == "foreign"
        }));
        save(&path, "bad", None).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(parse_org_schema(&text).unwrap_err().contains("61018515"));
        let invalid = crate::services::org_catalog::validate_org_edit(&path, doc).unwrap_err();
        assert!(
            invalid.contains("bad") && invalid.contains("foreign"),
            "{invalid}"
        );
    }

    #[test]
    fn cswap_profiles_require_exclusive_claude_aliases() {
        let org = "version: 1\nagents: {}\nprovider_auth_profiles:\n  p: {provider: claude, cswap_account: fixture}\nprovider_auth_fallbacks:\n  claude: {project_profiles: [p]}\n";
        parse_org_schema(org).unwrap();
        for invalid in [
            org.replace("fixture", "fixture, home: ~/tmp"),
            org.replace("fixture", "fixture, env: {ANTHROPIC_API_KEY: x}"),
            org.replace("fixture", &uuid::Uuid::new_v4().as_u128().to_string()),
            org.replace("fixture", "--help"),
            org.replace("claude", "codex"),
            org.replace("project_profiles", "priority"),
            org.replace("[p]", "[default]"),
        ] {
            assert!(parse_org_schema(&invalid).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn project_launch_keeps_its_cswap_account_and_waits_for_quota() {
        crate::config::snapshot_reader_support::isolated(|| {
            use crate::services::agy_acp::{CLAUDE_CLI, ProviderTurnRequest, installed};
            use crate::services::claude::tui_session_launch::prepare_claude_hosted_launch;
            use crate::services::claude_command::ClaudeBinary;
            use crate::services::platform::with_provider_execution_context;
            use crate::services::provider_cli::ProviderExecutionContext;
            use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
            use serde_json::json;
            use std::{fs, os::unix::fs::PermissionsExt, process::Command};
            let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
            let cwd = root.path().canonicalize().unwrap();
            let executable = |name: &str, body: &str| {
                let path = cwd.join(name);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, format!("#!/bin/bash\nset -eu\n{body}\n")).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
                path
            };
            let fake = executable(
                "bin/cswap",
                r#"
[[ "$1" = --switch-to || -z "${CLAUDE_CONFIG_DIR+x}" ]]
case "$1" in
  --list)
    if [[ -s "$0.once" ]]; then cat "$0.once"; : > "$0.once"; else cat "$0.list"; fi;;
  --switch-to) echo '{"switched":true}';;
  run) [[ "$3" = --require-session && "$4" = -- ]]; export SELECTED="$2"; shift 4; exec claude "$@";;
  *) exit 1;;
esac"#,
            );
            let claude = executable(
                "chosen cli/claude",
                r#"
if [[ $1 = --version ]]; then echo '2.1.346 (Claude Code)'; exit; fi
printf '%s\n' "$SELECTED" "$@""#,
            );
            let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
            let _env = [
                set("HOME", &cwd),
                set("XDG_DATA_HOME", &cwd),
                set("CLAUDE_CONFIG_DIR", &cwd),
                set("AGENTDESK_CSWAP_PATH", &fake),
                set("AGENTDESK_CLAUDE_PATH", &claude),
            ];
            let org = org_schema_path().unwrap();
            fs::create_dir_all(org.parent().unwrap()).unwrap();
            let ids = [(); 4].map(|_| format!("p{}", uuid::Uuid::new_v4().simple()));
            let aliases = ids.each_ref().map(|id| format!("alias-{id}"));
            let mut schema = json!({"version":1,"agents":{}});
            for (id, alias) in ids.iter().zip(&aliases) {
                schema["provider_auth_profiles"][id] =
                    json!({"provider":"claude","cswap_account":alias});
            }
            let rt = tokio::runtime::Runtime::new().unwrap();
            fs::write(&org, schema.to_string()).unwrap();
            assert!(rt.block_on(refresh_project_accounts()).is_none());
            let choose =
                |held: Option<&str>| rt.block_on(project_account("claude", held, true, Some(100)));
            assert!(choose(None).unwrap().is_none());
            schema["provider_auth_fallbacks"]["claude"]["project_profiles"] = json!(ids);
            fs::write(&org, schema.to_string()).unwrap();
            let base = uuid::Uuid::new_v4().as_fields().0 as u64;
            let slots: [u64; 4] = std::array::from_fn(|i| base + i as u64);
            let sample = |five_hour: [u8; 4], active: usize| {
                let rows = five_hour.into_iter().enumerate().map(|(i, pct)| json!({
                    "alias":aliases[i],"email":format!("{}+x",ids[i]),"number":slots[i],"active":i==active,
                    "usageStatus":if i==1 {"unavailable"} else {"ok"},"usageAgeSeconds":0,
                    "usage":{"fiveHour":{"pct":pct},"sevenDay":{"pct":10}}
                })).collect::<Vec<_>>();
                let list = json!({"activeAccountNumber":slots[active],"accounts":rows});
                fs::write(fake.with_extension("list"), list.to_string()).unwrap();
                rt.block_on(CswapService::global().switch_account(&aliases[active]))
                    .unwrap();
            };
            sample([0, 0, 80, 30], 0);
            let preview = |held| {
                preview_resume_launch_overlay(&ProviderKind::Claude, 42, None, Some((41, held)))
            };
            let chosen = choose(None).unwrap();
            assert_eq!(chosen.as_ref(), Some(&ids[3]));
            assert!(
                spawn_auth_overlay(ProviderKind::Claude, Some(42))
                    .unwrap()
                    .is_default()
            );
            let ctx = ProviderExecutionContext {
                provider: "claude".into(),
                channel_id: Some("42".into()),
                project_account: Some((41, chosen.clone())),
                ..Default::default()
            };
            let overlay = with_provider_execution_context(ctx, || {
                overlay_from_tmux_session(ProviderKind::Claude, "project")
            })
            .unwrap();
            assert!(
                overlay
                    .home
                    .as_ref()
                    .unwrap()
                    .ends_with(format!("sessions/{}-{}_x", slots[3], ids[3]))
            );
            let auth =
                crate::services::provider_auth_profile::overlay_shell_env_lines(&overlay).unwrap();
            let id = uuid::Uuid::new_v4().to_string();
            let binding = PreparedIncarnation::prepare_at(
                "claude",
                "project",
                Some(42),
                Some(&id),
                false,
                None,
            )
            .unwrap();
            let hosted = prepare_claude_hosted_launch(
                &binding,
                &cwd,
                (&id, None),
                None,
                (None, None, None),
                "http://localhost/unused".into(),
                (
                    &auth,
                    overlay.home.as_deref(),
                    overlay.cswap_account.as_deref(),
                ),
            )
            .unwrap();
            let output = Command::new("bash")
                .args(["-c", &hosted.command])
                .output()
                .unwrap();
            assert!(output.status.success(), "{:?}", output.stderr);
            let text = String::from_utf8(output.stdout).unwrap();
            assert_eq!(text.lines().next(), Some(aliases[3].as_str()));
            assert!(text.lines().any(|arg| arg == id));
            let args = text.lines().skip(1).collect::<Vec<_>>();
            assert!(
                args.windows(2)
                    .any(|pair| pair == ["--permission-mode", "auto"])
            );
            assert!(!args.contains(&"--dangerously-skip-permissions"));
            let settings = args
                .windows(2)
                .find_map(|pair| (pair[0] == "--settings").then_some(pair[1]))
                .unwrap();
            let settings: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(settings).unwrap()).unwrap();
            assert_eq!(settings["env"]["CLAUDE_CODE_EXPERIMENTAL_CODE_MODE"], "0");
            executable(
                "acp-agents/node_modules/.bin/claude-agent-acp",
                r#"exec "$CLAUDE_CODE_EXECUTABLE" "$@""#,
            );
            CLAUDE_CLI.get_or_init(|| || ClaudeBinary::resolve().map(|(_, r)| r));
            let request = ProviderTurnRequest {
                provider: ProviderKind::Claude,
                auth_overlay: overlay,
                working_directory: cwd,
                prompt: String::new(),
                system_prompt: None,
                tool_policy: Default::default(),
                model: None,
                effort: None,
                fast: None,
                compact_percent: None,
                env: vec![],
                code_mode: None,
                timeout: std::time::Duration::from_secs(10),
            };
            let launch = installed(&request, 42).unwrap();
            sample([0, 0, 20, 70], 1);
            assert_eq!(choose(None).unwrap().as_ref(), Some(&ids[0]));
            let result = Command::new(launch.program)
                .envs(launch.env)
                .arg("two words")
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8(result.stdout).unwrap(),
                format!("{}\ntwo words\n", aliases[3])
            );
            rt.block_on(CswapService::global().switch_account(&aliases[1]))
                .unwrap();
            fs::write(fake.with_extension("once"), r#"{"accounts":[]}"#).unwrap();
            assert_eq!(preview(chosen.clone()).unwrap().profile_id, ids[3]);
            assert!(preview(Some("default".into())).unwrap().is_default());
            let check_retry = |id: &str| {
                let earliest = chrono::Utc::now().timestamp() + 600;
                let (until, _) = choose(Some(id)).unwrap_err();
                assert!((earliest..=chrono::Utc::now().timestamp() + 600).contains(&until));
            };
            sample([80, 0, 70, 5], 3);
            check_retry(&ids[3]);
            assert!(preview(chosen.clone()).unwrap_err().contains("한도"));
            assert_eq!(choose(None).unwrap().as_ref(), Some(&ids[2]));
            assert!(preview(None).unwrap().is_default());
            sample([0, 0, 10, 100], 0);
            check_retry(&ids[1]);
            assert!(choose(chosen.as_deref()).is_err());
            assert_eq!(preview(chosen).unwrap().profile_id, ids[3]);
            assert_eq!(choose(None).unwrap().as_ref(), Some(&ids[2]));
            sample([0, 0, 100, 100], 0);
            assert!(
                rt.block_on(project_account("claude", None, false, Some(100)))
                    .is_err()
            );
            assert!(choose(None).is_err());
            schema["provider_auth_fallbacks"]["claude"]["project_profiles"] = json!([]);
            fs::write(&org, schema.to_string()).unwrap();
            assert!(preview(Some(ids[3].clone())).unwrap_err().contains("한도"));
            assert!(preview(None).unwrap().is_default());
            assert!(
                preview(legacy_claude_profile(Some("removed".into())))
                    .unwrap()
                    .is_default()
            );
            fs::rename(&org, org.with_extension("saved")).unwrap();
            assert!(preview(Some(ids[3].clone())).unwrap_err().contains("한도"));
            assert!(preview(Some("default".into())).unwrap().is_default());
        });
    }

    #[test]
    fn predicted_launch_home_is_promised_only_when_every_launch_agent_reads_the_same_home() {
        let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
        let home = tempfile::tempdir().unwrap();
        let home_path = std::fs::canonicalize(home.path()).unwrap();
        let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
        let _home = set("HOME", &home_path);
        let accounts = home_path.join(".adk/profiles");
        let profile = accounts.join("claude/acct-b");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::create_dir_all(accounts.join("codex/acct-x")).unwrap();
        let root = crate::config::runtime_root().unwrap();
        let org = super::super::runtime_store::org_schema_path_for_root(&root);
        std::fs::create_dir_all(org.parent().unwrap()).unwrap();
        let catalog = format!(
            "version: 1\nprovider_auth_profiles:\n  acct-b:\n    provider: claude\n    home: {}\n  acct-x:\n    provider: codex\n    home: {}\n",
            profile.display(),
            accounts.join("codex/acct-x").display()
        );
        let org_with = |coder: &str, extra: &str| {
            let yaml = format!(
                "{catalog}agents:\n  coder:\n    display_name: Coder\n{coder}  reviewer:\n    display_name: Reviewer\n    auth_profile: acct-x\nchannels:\n  by_name:\n    enabled: true\n    mappings:\n      coder-room:\n        agent: coder\n{extra}"
            );
            std::fs::write(&org, yaml).unwrap();
            predicted_launch_home(ProviderKind::Claude, Some(42), "")
        };
        let off = "provider_auth_fallbacks:\n  claude:\n    enabled: false\n";
        let named = org_with("    auth_profile: acct-b\n", off).unwrap_err();
        assert!(named.contains("depends on which agent"), "{named}");
        assert_eq!(org_with("", off).unwrap(), None);
        let primary = format!("{off}provider_auth_primary_profiles:\n  claude: acct-b\n");
        assert_eq!(org_with("", &primary).unwrap(), Some(profile));
        assert_eq!(org_with("", "").unwrap(), None);
        let listed = "provider_auth_fallbacks:\n  claude:\n    fallback_profile: acct-b\n";
        assert!(org_with("", listed).unwrap_err().contains("fallback"));
    }

    #[test]
    fn channel_launch_profiles_respect_fallback_policy_for_quota() {
        let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
        let home = tempfile::tempdir().unwrap();
        let home_path = home.path().canonicalize().unwrap();
        let _home =
            crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &home_path);
        let backup = home_path.join(".adk/profiles/codex/backup");
        std::fs::create_dir_all(&backup).unwrap();
        let org = org_schema_path().unwrap();
        std::fs::create_dir_all(org.parent().unwrap()).unwrap();
        let mut schema = serde_json::json!({
            "version": 1, "agents": {"coder": {"display_name": "Coder", "provider": "codex"}},
            "channels": {"by_id": {"61019075": {"agent": "coder"}}},
            "provider_auth_profiles": {"backup": {"provider": "codex", "home": backup}},
            "provider_auth_fallbacks": {"codex": {"enabled": false, "fallback_profile": "backup"}}
        });
        let profiles = |schema: &serde_json::Value| {
            std::fs::write(&org, serde_yaml::to_string(schema).unwrap()).unwrap();
            channel_launch_profiles(std::num::NonZeroU64::new(61019075).unwrap())
                .unwrap()
                .1
        };
        assert_eq!(profiles(&schema), ["default"]);
        schema["provider_auth_fallbacks"]["codex"]["enabled"] = true.into();
        assert_eq!(profiles(&schema), ["default", "backup"]);
        schema["channels"]["by_id"]["61019075"]["auth_profile"] = "backup".into();
        assert_eq!(profiles(&schema), ["backup"]);
    }

    #[test]
    fn profile_fallback_configuration_validates_and_defaults_to_auto() {
        let yaml = "version: 1\nagents: {}\nprovider_auth_fallbacks:\n  codex:\n    fallback_profile: default\n";
        let schema = parse_org_schema(yaml).unwrap();
        let policy = &schema.provider_auth_fallbacks["codex"];
        assert!(policy.enabled);
        let invalid = yaml.replace("fallback_profile: default", "fallback_profile: missing");
        assert!(parse_org_schema(&invalid).is_err());
        assert!(parse_org_schema(&yaml.replace("codex:", "future-cli:")).is_err());
        let defaults = parse_org_schema("version: 1\nagents: {}\n").unwrap();
        assert!(defaults.provider_auth_fallbacks.is_empty());
    }

    #[test]
    fn test_010_peer_identity_label_uses_formatter() {
        let yaml = r#"
version: 1
agents:
  coder:
    display_name: Coder
    provider: codex
    model: gpt-5.6-terra
    keywords: [code]
"#;
        let schema = parse_org_schema(yaml).expect("schema");
        let def = schema.agents.get("coder").expect("coder");
        let provider = ProviderKind::from_str(def.provider.as_deref().unwrap()).unwrap();
        let identity = identity_from_parts(
            "coder",
            def.display_name.clone(),
            provider,
            def.model.clone(),
            def.auth_profile.as_deref(),
        );
        assert_eq!(identity_label(&identity), "coder · codex terra · default");
        let json = serde_json::to_value(AgentIdentityResponse::from(identity)).unwrap();
        assert_eq!(json["label"], "coder · codex terra · default");
        assert!(json.get("token").is_none());
    }

    #[test]
    fn unknown_catalog_id_fails_org_load() {
        let yaml = r#"
version: 1
provider_auth_profiles:
  default:
    provider: codex
    home: ~/.adk/profiles/codex/default
agents:
  coder:
    display_name: Coder
    provider: codex
"#;
        let err = parse_org_schema(yaml).unwrap_err();
        assert!(err.contains("reserved") || err.contains("default"));
    }

    #[test]
    fn retired_provider_auth_entries_are_dropped_and_the_rest_still_loads() {
        for retired in ["gemini", "grok", "opencode", "qwen"] {
            let schema = parse_org_schema(&format!(
                r#"
version: 1
provider_auth_profiles:
  old-account:
    provider: {retired}
    home: ~/.adk/profiles/{retired}/old-account
  codex-work:
    provider: codex
    home: ~/.adk/profiles/codex/codex-work
provider_auth_primary_profiles:
  {retired}: old-account
  codex: codex-work
provider_auth_fallbacks:
  {retired}:
    fallback_profile: old-account
agents:
  old:
    display_name: Old
    provider: {retired}
"#
            ))
            .expect(retired);
            assert_eq!(
                schema
                    .provider_auth_profiles
                    .unwrap()
                    .into_keys()
                    .collect::<Vec<_>>(),
                ["codex-work"]
            );
            assert_eq!(
                schema
                    .provider_auth_primary_profiles
                    .unwrap()
                    .into_keys()
                    .collect::<Vec<_>>(),
                ["codex"]
            );
            assert!(schema.provider_auth_fallbacks.is_empty());
        }
    }

    #[test]
    fn primary_profile_is_inherited_until_agent_or_channel_explicitly_overrides_it() {
        let yaml = r#"
version: 1
provider_auth_profiles:
  codex-work:
    provider: codex
    home: ~/.adk/profiles/codex/codex-work
  codex-personal:
    provider: codex
    home: ~/.adk/profiles/codex/codex-personal
provider_auth_primary_profiles:
  codex: codex-work
agents:
  coder:
    display_name: Coder
    provider: codex
channels:
  by_id:
    "123":
      agent: coder
      auth_profile: codex-personal
"#;
        let schema = parse_org_schema(yaml).expect("schema");
        let bindings = list_profile_bindings_from_schema(schema);
        let agent = bindings
            .iter()
            .find(|binding| binding.channel_id.is_none())
            .expect("agent binding");
        assert_eq!(agent.profile_id, "codex-work");
        assert!(!agent.is_explicit);

        let channel = bindings
            .iter()
            .find(|binding| binding.channel_id.as_deref() == Some("123"))
            .expect("channel binding");
        assert_eq!(channel.profile_id, "codex-personal");
        assert!(channel.is_explicit);
    }

    #[test]
    fn provider_primary_rejects_profile_from_another_provider() {
        let yaml = r#"
version: 1
provider_auth_profiles:
  claude-work:
    provider: claude
    home: ~/.adk/profiles/claude/claude-work
provider_auth_primary_profiles:
  codex: claude-work
agents: {}
"#;
        let error = parse_org_schema(yaml).expect_err("provider mismatch must fail");
        assert!(error.contains("belongs to"));
    }
}
