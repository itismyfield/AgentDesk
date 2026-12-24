use super::settings::{
    load_review_tuning_guidance_with_status, load_role_prompt_with_status,
    load_shared_prompt_with_bindings, render_secretary_delegation,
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

pub use channel_recent_context::{ChannelRecentContextManifestInput, load_channel_recent_context};
pub use channel_vm::ChannelContext;
pub use manifest::RecoveryContextManifestInput;

use layer_rendering::{
    api_friction_guidance, context_compression_guidance, shared_agent_rules_lookup,
};
use manifest::{
    build_prompt_manifest, channel_recent_context_manifest_layer, prompt_manifest_layer,
    recovery_context_manifest_layer, role_prompt_manifest_layer,
};
use memory_guidance::proactive_memory_guidance;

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

/// Dispatch prompt profile — controls which system prompt sections are injected.
/// `Full` includes the normal Discord contract plus compact lookup indexes
/// (used for implementation dispatches and normal turns).
/// `Lite` is an opt-in channel profile for low-frequency general channels.
/// `ReviewLite` strips peer agents, long-term memory, and skills to reduce token cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchProfile {
    /// Full system prompt — normal turns with compact shared-rule indexes.
    Full,
    /// Lightweight general-channel prompt. Keeps the base Discord/tooling
    /// context but skips shared prompt files, role prompts, and heavy memory.
    Lite,
    /// Minimal prompt for review/review-decision dispatches.
    /// Includes: base context, review rules.
    /// Excludes: skills, peer agent directory, long-term memory.
    ReviewLite,
}

enum_labels!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum SharedPromptProfile {
        Full => "full",
        ReviewLite => "review-lite",
        Headless => "headless",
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

    pub(in crate::services::discord) const fn with_human_origin(self, human_origin: bool) -> Self {
        Self {
            human_origin,
            ..self
        }
    }

    pub(in crate::services::discord) fn for_intake(
        dispatch: DispatchProfile,
        message: poise::serenity_prelude::MessageId,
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

    pub(in crate::services::discord) fn with_delegation_origin(
        self,
        metadata: Option<&serde_json::Value>,
    ) -> Self {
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

    pub const fn headless(dispatch: DispatchProfile) -> Self {
        Self::new(dispatch, SharedPromptProfile::Headless)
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
    recovery_context: Option<&RecoveryContextManifestInput<'_>>,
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
    // Issue #2659: track per-build appendages so identical large content
    // (SAK / longterm_catalog / future skill listings) is never pushed
    // twice into the same system prompt. Static prelude blocks (the
    // "You are chatting..." preamble, Discord rules, etc.) are *not*
    // routed through the tracker because they are unique by construction
    // and don't benefit from a hash check.
    let mut dedupe_tracker = section_dedupe::PromptSectionTracker::new();
    let docs = layer_rendering::workspace_has_agentdesk_docs_with(current_path, |path| {
        std::path::Path::new(path).exists()
    });
    let profile_name = manifest::prompt_manifest_profile(profile);
    let base = channel_vm::ChannelVm {
        context: discord_context.into(),
        participants: channel_participants,
        current_path,
        id: channel_id,
        profile: profile_name,
        headless: shared_prompt_profile == SharedPromptProfile::Headless,
        docs,
    }
    .render(view_model.cards);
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
    runtime_guide::append(
        &mut system_prompt_owned,
        &mut prompt_manifest_layers,
        shared_prompt_profile,
        &view_model,
    );
    runtime_guide::append_tool_output_efficiency(
        &mut system_prompt_owned,
        &mut prompt_manifest_layers,
    );

    if profile == DispatchProfile::Full
        && let Some(compression) = context_compression_guidance()
    {
        compression.append_to(
            &mut system_prompt_owned,
            &mut prompt_manifest_layers,
            "context_compression",
            None,
        );
    }

    if let Some(binding) = role_binding {
        // ReviewLite: inject minimal review rules instead of full shared prompt.
        if profile == DispatchProfile::ReviewLite {
            if let Some(rule) = render_section(PromptSection::ReviewRules, view_model.bindings()) {
                rule.append_to(
                    &mut system_prompt_owned,
                    &mut prompt_manifest_layers,
                    "review_rules",
                    None,
                );
            }
            if let Some(guidance) = load_review_tuning_guidance_with_status()
                && let Some(mut rule) = render_section(
                    PromptSection::ReviewTuning,
                    &view_model
                        .bindings()
                        .clone()
                        .value("guidance", Some(guidance.text)),
                )
            {
                rule.truncated = guidance.truncated;
                rule.append_to(
                    &mut system_prompt_owned,
                    &mut prompt_manifest_layers,
                    "review_tuning",
                    None,
                );
            }
        } else if profile == DispatchProfile::Lite
            && let Some(rule) =
                render_section(PromptSection::LiteChannelRules, view_model.bindings())
        {
            rule.append_to(
                &mut system_prompt_owned,
                &mut prompt_manifest_layers,
                "lite_channel_rules",
                None,
            );
        }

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
                    let mut layer =
                        role_prompt_manifest_layer(binding, true, Some(role_prompt.clone()));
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
                    prompt_manifest_layers.push(role_prompt_manifest_layer(binding, false, None));
                    tracing::warn!(
                        "  [role-map] Failed to load prompt file '{}' for role '{}' (channel {})",
                        binding.prompt_file,
                        binding.role_id,
                        channel_id.get()
                    );
                }
            }
        } else {
            prompt_manifest_layers.push(role_prompt_manifest_layer(binding, false, None));
        }

        // SAK before LTM: placed here for cache prefix stability — SAK and
        // everything above it rarely changes, maximising Anthropic prefix cache hits.
        //
        // Issue #2659: route every large externally-sourced section through
        // `dedupe_tracker.record(...)` so the same SHA-256-identical block
        // is never appended twice in one build. Behavior is preserved on
        // the happy path (first-time appendage always records); duplicate
        // attempts only trip a WARN log and skip the push. SAK remains Full-only:
        // ReviewLite retains its review contract without the broad operational context.
        if profile == DispatchProfile::Full {
            if let Some(sak) = shared_knowledge
                && dedupe_tracker.record("shared_knowledge", sak)
            {
                system_prompt_owned.push_str("\n\n");
                system_prompt_owned.push_str(sak);
                prompt_manifest_layers.push(prompt_manifest_layer(
                    "shared_knowledge",
                    "memory.shared_knowledge",
                    None,
                    PromptContentVisibility::AdkProvided,
                    sak,
                ));
            }
        }

        // ReviewLite/Lite skip long-term memory.
        if profile == DispatchProfile::Full {
            if let Some(catalog) = longterm_catalog
                && dedupe_tracker.record("longterm_catalog", catalog)
            {
                if let Some(rule) =
                    render_section(PromptSection::LongtermMemory, view_model.bindings())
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
    } else if profile == DispatchProfile::Full {
        if let Some(sak) = shared_knowledge
            && dedupe_tracker.record("shared_knowledge", sak)
        {
            // Full still injects SAK for an unbound channel.
            system_prompt_owned.push_str("\n\n");
            system_prompt_owned.push_str(sak);
            prompt_manifest_layers.push(prompt_manifest_layer(
                "shared_knowledge",
                "memory.shared_knowledge",
                Some("unbound_channel".to_string()),
                PromptContentVisibility::AdkProvided,
                sak,
            ));
        }
    }

    let may_delegate = if agent_secretary {
        delegation_worker == Some(false) && !suppress_delegation
    } else {
        delegation_worker != Some(true)
    };
    let acknowledge = human_origin
        && !inspection
        && shared_prompt_profile != SharedPromptProfile::Headless
        && may_delegate;
    if agent_secretary {
        runtime_guide::render_secretary_policy(acknowledge).append_to(
            &mut system_prompt_owned,
            &mut prompt_manifest_layers,
            "secretary_policy",
            Some(format!("human_ack={acknowledge}")),
        );
    }
    if profile == DispatchProfile::Full && may_delegate {
        let reason = role_id.map(|id| format!("agent_id={id}"));
        if let Some((scope, config)) = secretary.zip(config.as_deref()) {
            if let Some(section) = render_secretary_delegation(config, scope, channel_id, role_id) {
                section.append_to(
                    &mut system_prompt_owned,
                    &mut prompt_manifest_layers,
                    "secretary_delegation",
                    reason,
                );
            }
        } else if let Some(directory) = role_binding
            .filter(|binding| binding.peer_agents_enabled)
            .and_then(|binding| binding.peer_directory(inspection))
        {
            directory.append_to(
                &mut system_prompt_owned,
                &mut prompt_manifest_layers,
                "peer_agent_directory",
                reason,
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
    match recovery_context_manifest_layer(recovery_context) {
        Ok(layer) => prompt_manifest_layers.push(layer),
        Err(error) => {
            tracing::warn!(
                target: "agentdesk.prompt_manifest",
                "failed to record recovery_context prompt manifest layer: {error}"
            );
            prompt_manifest_layers
                .push(recovery_context_manifest_layer(None).expect("disabled recovery layer"));
        }
    }
    prompt_manifest_layers.push(channel_recent_context_manifest_layer(
        channel_recent_context,
    ));

    if profile != DispatchProfile::Full {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] 📉 {:?} prompt: {} chars (channel {})",
            profile,
            system_prompt_owned.len(),
            channel_id.get()
        );
    }
    // Issue #2659: always-on structured telemetry — captures the final
    // build size + dedup tracker's accounting so log scrapers can spot a
    // regression where the prompt grew by ~25KB unexpectedly.
    tracing::debug!(
        target: "agentdesk.prompt_section_dedupe",
        profile = ?profile,
        channel_id = channel_id.get(),
        prompt_bytes = system_prompt_owned.len(),
        tracked_section_bytes = dedupe_tracker.appended_bytes(),
        "prompt build complete"
    );

    let mut manifest = build_prompt_manifest(turn_id, channel_id, profile, prompt_manifest_layers);
    if let Some(prompt_manifest) = manifest.as_mut() {
        let external_context_bytes = prompt_manifest
            .layers
            .iter()
            .filter(|layer| {
                layer.enabled
                    && matches!(
                        layer.layer_name.as_str(),
                        manifest::RECOVERY_CONTEXT_LAYER_NAME
                            | manifest::CHANNEL_RECENT_CONTEXT_LAYER_NAME
                    )
            })
            .fold(0_i64, |sum, layer| {
                sum.saturating_add(layer.original_bytes.max(0))
            });
        prompt_manifest.total_input_bytes = i64::try_from(system_prompt_owned.len())
            .unwrap_or(i64::MAX)
            .saturating_add(external_context_bytes);
    }
    if let Some(prompt_manifest) = manifest.as_ref() {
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
