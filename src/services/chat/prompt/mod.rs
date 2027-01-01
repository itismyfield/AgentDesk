use super::settings::{
    load_role_prompt_with_status, load_shared_prompt_with_bindings, render_secretary_delegation,
};
use super::*;
use crate::config::SecretaryScope;
use crate::db::prompt_manifests::{PromptContentVisibility, PromptManifest};
use crate::domain::memory::ResolvedMemorySettings;
use response_sanitizer::PromptSection;
use runtime_guide::render_section;

pub mod audit;
mod channel_recent_context;
mod channel_vm;
mod layer_rendering;
mod manifest;
mod memory_guidance;
pub(super) mod runtime_guide;
mod session_anchors;
pub mod system_prompt_audit;
pub mod text_trim;

pub use channel_recent_context::{
    ChannelRecentContextManifestInput, load_bound_channel_recent_context,
    load_channel_recent_context,
};
pub use channel_vm::ChannelContext;

use layer_rendering::{
    api_friction_guidance, context_compression_guidance, shared_agent_rules_lookup,
};
use manifest::{
    build_prompt_manifest, channel_recent_context_manifest_layer, prompt_manifest_layer,
    role_prompt_manifest_layer,
};
use memory_guidance::proactive_memory_guidance;

pub fn session_guide(
    registry: Option<Arc<status::HealthRegistry>>,
) -> crate::services::claude_tui::hook_server::SessionGuide {
    use crate::db::prompt_manifests::fetch_prompt_manifest;
    use crate::db::provider_session_prompts::{fetch, replace_discord_guide};
    use crate::services::claude_tui::hook_server::HookEventKind;
    use settings::{SettingsChannel, resolve_dispatch_profile, resolve_role_binding};
    use sha2::{Digest, Sha256};
    use std::sync::Arc;
    let seen_since_boot = Arc::new(dashmap::DashMap::new());
    Arc::new(move |id, event, deadline| {
        let registry = registry.clone();
        let seen_since_boot = seen_since_boot.clone();
        Box::pin(async move {
            let provider = ProviderKind::from_str(&event.provider)?;
            let session = event.payload["session_id"].as_str()?;
            let channel = ChannelId::new(id);
            let shared = registry?
                .shared_for_provider_on_channel(&provider, channel)
                .await?;
            let token = shared.http.cached_bot_token.get()?;
            let pool = shared.pg_pool.as_ref()?;
            let row = fetch(pool, provider.as_str(), &id.to_string(), session)
                .await
                .ok()??;
            let (base, runtime) = row
                .system_prompt
                .strip_prefix("<adk:base>\n")?
                .split_once("\n</adk:base>\n\n<adk:runtime-guide>\n")?;
            if base.contains("</adk:base>") {
                return None;
            }
            let (_, rest) = runtime.split_once("\n</adk:runtime-guide>")?;
            let (context, roster, path) = ChannelContext::from_base(base, &provider);
            let settings = SettingsChannel::of(channel, context.name.as_deref());
            let role = resolve_role_binding(&settings);
            let agent = role.as_ref().map(|r| r.role_id.as_str());
            let profile = resolve_dispatch_profile(&settings).unwrap_or(DispatchProfile::Full);
            let docs = layer_rendering::workspace_has_agentdesk_docs(path);
            let name = manifest::prompt_manifest_profile(profile);
            let base = context
                .render(channel, roster.into_iter(), path, name, docs)?
                .text;
            let view = runtime_guide::PromptViewModel::new(channel, agent, token);
            let runtime =
                runtime_guide::render(SharedPromptProfile::for_dispatch(profile), &view)?.text;
            let hash = |text: &str| hex::encode(Sha256::digest(text));
            let key = (provider, id);
            let current = (session.to_owned(), hash(&base), hash(&runtime));
            let submit = event.kind == HookEventKind::UserPromptSubmit;
            if submit && seen_since_boot.get(&key).as_deref() == Some(&current) {
                return None;
            }
            let manifest = fetch_prompt_manifest(Some(pool), &row.source_turn_id)
                .await
                .ok()?
                .filter(|m| m.channel_id == row.channel_id);
            let original = |name: &str| {
                let layers = &manifest.as_ref()?.layers;
                let layer = layers.iter().find(|l| l.enabled && l.layer_name == name)?;
                Some(layer.content_sha256.as_str())
            };
            let launch = original("base_discord").zip(original("agentdesk_runtime_guide"));
            let guide = format!("{base}\n\n{runtime}");
            let updated = format!("{guide}{rest}");
            let changed = updated != row.system_prompt;
            if changed
                && launch.is_some()
                && !replace_discord_guide(pool, &row, &updated, deadline)
                    .await
                    .ok()?
            {
                return None;
            }
            if chrono::Utc::now() >= deadline {
                return None;
            }
            let stale = launch.map_or(changed, |(base, runtime)| {
                base != current.1 || runtime != current.2
            });
            let previous = seen_since_boot.insert(key, current.clone());
            if !stale || submit && previous == Some(current) {
                return None;
            }
            tracing::info!(id, session, "refreshed Discord session guide");
            Some(format!(
                "아래가 지금의 안내이고 시작할 때 받은 같은 안내를 대신한다.\n{guide}"
            ))
        })
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltSystemPrompt {
    pub system_prompt: String,
    pub manifest: Option<PromptManifest>,
    pub anchor_count: usize,
    anchors: Vec<crate::domain::memory::AnchorRecord>,
    inspection: bool,
}

struct PromptManifestLayerHash<'a> {
    name: &'a str,
    sha256: &'a str,
}

impl std::fmt::Debug for PromptManifestLayerHash<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PromptManifestLayerHash")
            .field("name", &self.name)
            .field("sha256", &self.sha256)
            .finish()
    }
}

fn prompt_manifest_layer_hashes(manifest: &PromptManifest) -> Vec<PromptManifestLayerHash<'_>> {
    manifest
        .layers
        .iter()
        .map(|layer| PromptManifestLayerHash {
            name: layer.layer_name.as_str(),
            sha256: layer.content_sha256.as_str(),
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchProfile {
    Full,
    Lite,
    ReviewLite,
}

enum_labels!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum SharedPromptProfile {
        Full => "full",
        ReviewLite => "review-lite",
    }
    const fn as_str(self) -> &'static str
);

impl SharedPromptProfile {
    const fn for_dispatch(profile: DispatchProfile) -> Self {
        match profile {
            DispatchProfile::ReviewLite => Self::ReviewLite,
            DispatchProfile::Full | DispatchProfile::Lite => Self::Full,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptProfiles {
    dispatch: DispatchProfile,
    shared: SharedPromptProfile,
    inspection: bool,
    delegation_worker: Option<bool>,
    human_origin: bool,
    suppress_delegation: bool,
}

impl PromptProfiles {
    const fn new(dispatch: DispatchProfile, shared: SharedPromptProfile) -> Self {
        Self {
            dispatch,
            shared,
            inspection: false,
            delegation_worker: Some(false),
            human_origin: false,
            suppress_delegation: false,
        }
    }

    pub async fn in_thread(self, pool: Option<&sqlx::PgPool>, thread: Option<ChannelId>) -> Self {
        use crate::services::agents::delegation::thread_worker::is_thread_worker;
        let Some(thread) = thread else {
            return self;
        };
        let delegation_worker = match pool {
            Some(pool) => is_thread_worker(pool, thread.get())
                .await
                .inspect_err(|error| tracing::warn!(%thread, %error, "delegation worker could not be checked"))
                .ok(),
            None => None,
        };
        Self {
            delegation_worker,
            ..self
        }
    }

    pub(in crate::services::chat) const fn with_human_origin(self, human_origin: bool) -> Self {
        Self {
            human_origin,
            ..self
        }
    }

    pub fn for_intake(
        dispatch: DispatchProfile,
        message: crate::domain::ids::MessageId,
        human: bool,
    ) -> Self {
        Self {
            suppress_delegation:
                crate::services::tui_input::input_key::is_synthetic_headless_message_id_raw(
                    message.get(),
                ),
            ..Self::foreground(dispatch).with_human_origin(human)
        }
    }

    pub fn with_delegation_origin(self, metadata: Option<&serde_json::Value>) -> Self {
        use crate::services::agents::delegation::DelegationOrigin;
        use crate::services::agents::origin_metadata::{
            is_receipt_reference, metadata_receipt_origins,
        };
        let suppress_delegation = self.suppress_delegation
            || metadata_receipt_origins(metadata).any(|origin| {
                DelegationOrigin::parse(&origin).is_some() || is_receipt_reference(&origin)
            });
        Self {
            suppress_delegation,
            ..self
        }
    }

    pub const fn foreground(dispatch: DispatchProfile) -> Self {
        Self::new(dispatch, SharedPromptProfile::for_dispatch(dispatch))
    }

    pub const fn inspection(dispatch: DispatchProfile) -> Self {
        Self {
            inspection: true,
            ..Self::foreground(dispatch)
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[allow(clippy::too_many_arguments)]
pub fn build_system_prompt(
    discord_context: &str,
    channel_participants: &[UserRecord],
    current_path: &str,
    channel_id: ChannelId,
    token: &str,
    role_binding: Option<&RoleBinding>,
    profile: DispatchProfile,
    shared_knowledge: Option<&str>,
    longterm_catalog: Option<&str>,
    memory_settings: Option<&ResolvedMemorySettings>,
    memento_mcp_available: bool,
    is_claude_harness: bool,
) -> String {
    build_system_prompt_with_manifest(
        discord_context,
        channel_participants,
        current_path,
        channel_id,
        channel_id,
        token,
        role_binding,
        PromptProfiles::foreground(profile),
        shared_knowledge,
        longterm_catalog,
        memory_settings,
        memento_mcp_available,
        is_claude_harness,
        None,
        None,
    )
    .system_prompt
}

#[allow(clippy::too_many_arguments)]
pub fn build_system_prompt_with_manifest(
    discord_context: impl Into<ChannelContext>,
    channel_participants: &[UserRecord],
    current_path: &str,
    channel_id: ChannelId,
    memory_scope_channel_id: ChannelId,
    token: &str,
    role_binding: Option<&RoleBinding>,
    profiles: PromptProfiles,
    shared_knowledge: Option<&str>,
    longterm_catalog: Option<&str>,
    memory_settings: Option<&ResolvedMemorySettings>,
    memento_mcp_available: bool,
    is_claude_harness: bool,
    channel_recent_context: Option<&ChannelRecentContextManifestInput>,
    turn_id: Option<&str>,
) -> BuiltSystemPrompt {
    let PromptProfiles {
        dispatch: profile,
        shared: shared_prompt_profile,
        inspection,
        delegation_worker,
        human_origin,
        suppress_delegation,
    } = profiles;
    let role_id = role_binding.map(|binding| binding.role_id.as_str());
    let config = crate::config::snapshot();
    let secretary = config
        .as_ref()
        .and_then(|config| config.secretary_scope(channel_id.get(), role_id));
    let agent_secretary = secretary == Some(SecretaryScope::Agent);
    let view_model = runtime_guide::PromptViewModel::new(channel_id, role_id, token);
    let mut prompt_manifest_layers = Vec::new();
    let mut dedupe_tracker = section_dedupe::PromptSectionTracker::new();
    let docs = layer_rendering::workspace_has_agentdesk_docs(current_path);
    let profile_name = manifest::prompt_manifest_profile(profile);
    let base = discord_context.into().render(
        channel_id,
        channel_participants.iter().map(UserRecord::label),
        current_path,
        profile_name,
        docs,
    );
    let mut system_prompt_owned = String::new();
    if let Some(base) = base.filter(|base| !base.text.is_empty()) {
        let mut layer = prompt_manifest_layer(
            "base_discord",
            &base.source,
            Some(format!("profile={profile_name}")),
            PromptContentVisibility::UserDerived,
            &base.text,
        );
        if base.visibility == PromptContentVisibility::UserDerived {
            layer.redacted_preview = Some("[redacted]".to_owned());
        }
        prompt_manifest_layers.push(layer);
        system_prompt_owned = base.text;
    }
    if let Some(guide) = runtime_guide::render(shared_prompt_profile, &view_model) {
        guide.append_to(
            &mut system_prompt_owned,
            &mut prompt_manifest_layers,
            "agentdesk_runtime_guide",
            Some(format!("profile={}", shared_prompt_profile.as_str())),
        );
    }
    runtime_guide::append_tool_output_efficiency(
        &mut system_prompt_owned,
        &mut prompt_manifest_layers,
    );

    let rule = match profile {
        DispatchProfile::Full => {
            context_compression_guidance().map(|rule| (rule, "context_compression"))
        }
        DispatchProfile::ReviewLite if role_binding.is_some() => {
            render_section(PromptSection::ReviewRules, view_model.bindings())
                .map(|rule| (rule, "review_rules"))
        }
        DispatchProfile::Lite if role_binding.is_some() => {
            render_section(PromptSection::LiteChannelRules, view_model.bindings())
                .map(|rule| (rule, "lite_channel_rules"))
        }
        _ => None,
    };
    if let Some((rule, name)) = rule {
        rule.append_to(
            &mut system_prompt_owned,
            &mut prompt_manifest_layers,
            name,
            None,
        );
    }

    if let Some(binding) = role_binding {
        if profile != DispatchProfile::Lite {
            let shared_profile = shared_prompt_profile.as_str();
            if let Some(shared_prompt) =
                load_shared_prompt_with_bindings(shared_profile, |section| {
                    view_model.render(&section)
                })
            {
                let values = view_model
                    .bindings()
                    .clone()
                    .value("rules", Some(shared_prompt.text));
                if let Some(mut rule) =
                    runtime_guide::render_section_body(PromptSection::SharedAgentRules, &values)
                    && dedupe_tracker.record("shared_agent_rules", &format!("\n\n{}", rule.text))
                {
                    let shared_rules =
                        format!("\n\n{}", PromptSection::SharedAgentRules.frame(&rule.text));
                    tracing::info!(
                        "  [role-map] Injected {} shared agent rules ({} chars) for channel {}",
                        shared_profile,
                        shared_rules.len(),
                        channel_id.get()
                    );
                    system_prompt_owned.push_str(&shared_rules);
                    rule.truncated = shared_prompt.truncated;
                    prompt_manifest_layers.push(rule.manifest_layer(
                        "shared_agent_rules",
                        Some(format!("profile={shared_profile}")),
                        &shared_rules,
                    ));
                }
            } else if let Some(shared_rules) = shared_agent_rules_lookup(docs) {
                shared_rules.append_to(
                    &mut system_prompt_owned,
                    &mut prompt_manifest_layers,
                    "shared_agent_rules",
                    Some(format!("workspace={current_path}")),
                );
            }
        }

        if profile != DispatchProfile::Lite || agent_secretary {
            match if inspection {
                binding.inspection_prompt()
            } else {
                load_role_prompt_with_status(binding)
            } {
                Some(loaded) => {
                    let role_prompt = view_model.render(&loaded.text);
                    let mut layer = role_prompt_manifest_layer(binding, Some(&role_prompt));
                    layer.is_truncated = loaded.truncated;
                    prompt_manifest_layers.push(layer);
                    if let Some(rule) =
                        render_section(PromptSection::RoleBinding, view_model.bindings())
                    {
                        rule.append_to(
                            &mut system_prompt_owned,
                            &mut prompt_manifest_layers,
                            "role_binding_contract",
                            Some(format!("agent_id={}", binding.role_id)),
                        );
                    }
                    system_prompt_owned.push_str("\n\n");
                    system_prompt_owned.push_str(&role_prompt);
                    tracing::info!(
                        "  [role-map] Applied role '{}' for channel {}",
                        binding.role_id,
                        channel_id.get()
                    );
                }
                None => {
                    prompt_manifest_layers.push(role_prompt_manifest_layer(binding, None));
                    tracing::warn!(
                        "  [role-map] Failed to load prompt file '{}' for role '{}' (channel {})",
                        binding.prompt_file,
                        binding.role_id,
                        channel_id.get()
                    );
                }
            }
        } else {
            prompt_manifest_layers.push(role_prompt_manifest_layer(binding, None));
        }
    }

    if profile == DispatchProfile::Full {
        if let Some(sak) = shared_knowledge
            && dedupe_tracker.record("shared_knowledge", sak)
        {
            system_prompt_owned.push_str("\n\n");
            system_prompt_owned.push_str(sak);
            prompt_manifest_layers.push(prompt_manifest_layer(
                "shared_knowledge",
                "memory.shared_knowledge",
                role_binding.is_none().then(|| "unbound_channel".to_owned()),
                PromptContentVisibility::AdkProvided,
                sak,
            ));
        }
        if role_binding.is_some()
            && let Some(catalog) = longterm_catalog
            && dedupe_tracker.record("longterm_catalog", catalog)
        {
            if let Some(rule) = render_section(PromptSection::LongtermMemory, view_model.bindings())
            {
                rule.append_to(
                    &mut system_prompt_owned,
                    &mut prompt_manifest_layers,
                    "longterm_memory_contract",
                    None,
                );
                system_prompt_owned.push('\n');
            } else {
                system_prompt_owned.push_str("\n\n");
            }
            system_prompt_owned.push_str(catalog);
            prompt_manifest_layers.push(prompt_manifest_layer(
                "longterm_catalog",
                "memory.longterm_catalog",
                None,
                PromptContentVisibility::AdkProvided,
                catalog,
            ));
        }
    }

    let may_delegate = if agent_secretary {
        delegation_worker == Some(false) && !suppress_delegation
    } else {
        delegation_worker != Some(true)
    };
    let acknowledge = human_origin && !inspection && may_delegate;
    if agent_secretary {
        runtime_guide::render_secretary_policy(acknowledge).append_to(
            &mut system_prompt_owned,
            &mut prompt_manifest_layers,
            "secretary_policy",
            Some(format!("human_ack={acknowledge}")),
        );
    }
    if profile == DispatchProfile::Full && may_delegate {
        let delegation = if let Some((scope, config)) = secretary.zip(config.as_deref()) {
            render_secretary_delegation(config, scope, channel_id, role_id)
                .map(|section| (section, "secretary_delegation"))
        } else {
            role_binding
                .filter(|binding| binding.peer_agents_enabled)
                .and_then(|binding| binding.peer_directory(inspection))
                .map(|section| (section, "peer_agent_directory"))
        };
        if let Some((section, name)) = delegation {
            section.append_to(
                &mut system_prompt_owned,
                &mut prompt_manifest_layers,
                name,
                role_id.map(|id| format!("agent_id={id}")),
            );
        }
    }

    if let Some(memory_guidance) = proactive_memory_guidance(
        memory_settings,
        (current_path, docs),
        memory_scope_channel_id,
        role_binding,
        profile,
        memento_mcp_available,
        is_claude_harness,
    ) {
        memory_guidance.append_to(
            &mut system_prompt_owned,
            &mut prompt_manifest_layers,
            "memory_guidance",
            None,
        );
    }
    if let Some(api_friction_guidance) = api_friction_guidance(profile) {
        api_friction_guidance.append_to(
            &mut system_prompt_owned,
            &mut prompt_manifest_layers,
            "api_friction_guidance",
            None,
        );
    }
    let recent = channel_recent_context_manifest_layer(channel_recent_context);
    let external_context_bytes = recent.original_bytes;
    prompt_manifest_layers.push(recent);

    if profile != DispatchProfile::Full {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] 📉 {:?} prompt: {} chars (channel {})",
            profile,
            system_prompt_owned.len(),
            channel_id.get()
        );
    }
    tracing::debug!(
        target: "agentdesk.prompt_section_dedupe",
        profile = ?profile,
        channel_id = channel_id.get(),
        prompt_bytes = system_prompt_owned.len(),
        tracked_section_bytes = dedupe_tracker.appended_bytes(),
        "prompt build complete"
    );

    let mut manifest =
        build_prompt_manifest(turn_id, channel_id, profile_name, prompt_manifest_layers);
    if let Some(prompt_manifest) = manifest.as_mut() {
        prompt_manifest.total_input_bytes = i64::try_from(system_prompt_owned.len())
            .unwrap_or(i64::MAX)
            .saturating_add(external_context_bytes);
        let layer_hashes = prompt_manifest_layer_hashes(prompt_manifest);
        tracing::info!(
            target: "agentdesk.prompt_manifest",
            turn_id = %prompt_manifest.turn_id,
            channel_id = %prompt_manifest.channel_id,
            layer_count = prompt_manifest.layer_count,
            total_input_bytes = prompt_manifest.total_input_bytes,
            total_input_tokens_est = prompt_manifest.total_input_tokens_est,
            layer_hashes = ?layer_hashes,
            "recorded prompt manifest"
        );
        crate::logging::intake_stage::mark_turn(&prompt_manifest.turn_id, "prompt_manifest");
    }

    BuiltSystemPrompt {
        system_prompt: system_prompt_owned,
        manifest,
        anchor_count: 0,
        anchors: Vec::new(),
        inspection,
    }
}

pub mod section_dedupe;

#[cfg(test)]
mod dispatch_contract_tests;
