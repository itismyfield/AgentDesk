use super::*;
use crate::db::postgres;
use serde_json::Value;

pub type Reply = (i32, Value);

fn issue(code: i32, field: &str, action: &str) -> Reply {
    let state = match code {
        1 => "check_failed",
        2 => "invalid_input",
        _ => "waiting",
    };
    (code, json!({"state":state,"field":field,"action":action}))
}

pub fn invalid(field: &str, action: &str) -> Reply {
    issue(2, field, action)
}
pub fn failed(field: &str, action: &str) -> Reply {
    issue(1, field, action)
}
pub fn waiting(field: &str, action: &str) -> Reply {
    issue(3, field, action)
}

const DISCORD: &str = "Create one to three AI bots and a command bot at https://discord.com/developers/applications, enable Message Content and invite them to the guild. Resubmit distinct tokens via --input";
const RETRY: &str = "Check the runtime directory and retry the same input";
const STORAGE: &str = "Check the existing PostgreSQL host, port, database and user, or manually start a dedicated local PostgreSQL service and create its database and role, then retry";

fn database_error(error: postgres::PgConnectFailure) -> Reply {
    use postgres::PgConnectFailureKind::*;
    let reason = match error.kind() {
        Authentication => "Authentication failed",
        MissingDatabase => "Database does not exist",
        ConnectionRefused => "Connection refused",
        PoolTimedOut => "Connection timed out",
        SchemaAhead => "Database schema is newer than this binary",
        Other => "Connection failed",
    };
    failed("database", &format!("{reason}. {STORAGE}"))
}

impl OnboardingDraft {
    pub(super) fn required(&self) -> Vec<&'static str> {
        let bots = &self.provider_bots;
        let agents = &self.agents;
        let channels = &self.channel_assignments;
        let mut fields = Vec::new();
        if bots.is_empty()
            || bots.len() > MAX_ONBOARDING_DRAFT_PROVIDER_BOTS
            || bots
                .iter()
                .any(|b| b.token.trim().is_empty() || ProviderKind::from_str(&b.provider).is_none())
        {
            fields.push("provider_bots");
        }
        if self.command_token.trim().is_empty() {
            fields.push("command_token");
        }
        if agents.len() != 1
            || agents.iter().any(|a| {
                crate::utils::input_validation::validate_agent_id(&a.id).is_err()
                    || a.prompt.trim().is_empty()
                    || a.secretary_answers
                        .as_ref()
                        .is_some_and(|v| v.len() > secretary::QUESTIONS.len())
            })
        {
            fields.push("agents");
        }
        if agents
            .iter()
            .any(|a| a.custom && a.description.trim().is_empty())
        {
            fields.push("description");
        }
        if self.selected_guild.parse::<std::num::NonZeroU64>().is_err() {
            fields.push("selected_guild");
        }
        if channels.len() != 1
            || agents.len() != 1
            || channels.iter().any(|c| {
                c.agent_id != agents[0].id
                    || if c.channel_id.is_empty() {
                        c.channel_name.trim().is_empty()
                    } else {
                        c.channel_id.parse::<std::num::NonZeroU64>().is_err()
                    }
            })
        {
            fields.push("channel_assignments");
        }
        if self.has_existing_setup && !self.confirm_rerun_overwrite {
            fields.push("confirm_rerun_overwrite");
        }
        fields
    }

    fn body(&self) -> CompleteBody {
        let bot = &self.provider_bots[0];
        let second = self.provider_bots.get(1);
        let third = self.provider_bots.get(2);
        CompleteBody {
            token: bot.token.trim().into(),
            provider: Some(bot.provider.clone()),
            command_token: normalized_optional_text(Some(&self.command_token)),
            notify_token: normalized_optional_text(Some(&self.notify_token)),
            provider_token_2: second.map(|b| b.token.trim().into()),
            provider_provider_2: second.map(|b| b.provider.clone()),
            provider_token_3: third.map(|b| b.token.trim().into()),
            provider_provider_3: third.map(|b| b.provider.clone()),
            guild_id: self.selected_guild.clone(),
            runtime_guild_id: None,
            owner_id: normalized_optional_text(Some(&self.owner_id)),
            engine: self.engine.clone(),
            rerun_policy: self
                .confirm_rerun_overwrite
                .then(|| "replace_existing".into()),
            template: self.selected_template.clone(),
            database: None,
            channels: self
                .channel_assignments
                .iter()
                .map(|c| {
                    let a = self.agents.iter().find(|a| a.id == c.agent_id).unwrap();
                    ChannelMapping {
                        channel_id: c.channel_id.clone(),
                        channel_name: c.channel_name.clone(),
                        role_id: a.id.clone(),
                        kind: a.kind,
                        description: normalized_optional_text(Some(&a.description)),
                        system_prompt: Some(a.prompt.clone()),
                        secretary_answers: a.secretary_answers.clone(),
                        category: None,
                    }
                })
                .collect(),
        }
    }
}

pub async fn environment(
    pool: Option<&sqlx::PgPool>,
) -> Result<engine::OnboardingEnginesResponse, String> {
    let mut found = tokio::task::spawn_blocking(engine_status)
        .await
        .map_err(|_| "Check engine installation")?;
    found.programs.push(dependencies::postgres_program(
        dependencies::postgres_ready(pool).await,
    ));
    #[cfg(windows)]
    found
        .programs
        .extend(dependencies::windows_programs().await);
    Ok(found)
}

pub(super) async fn check(
    plan: &mut CompletionPlan,
    pool: Option<&sqlx::PgPool>,
    apply: bool,
) -> Result<(Option<fs::File>, Vec<ResolvedChannelMapping>), Reply> {
    let found = environment(pool).await.map_err(|e| failed("engine", &e))?;
    if let Some(program) = found
        .programs
        .iter()
        .find(|p| p.required && p.state != dependencies::ProgramState::Ready)
    {
        if program.id == "postgres" {
            return Err(failed("database", &dependencies::postgres_guidance()));
        }
        return Err(failed(
            "engine",
            &format!("{}: {}", program.name, program.manual),
        ));
    }
    let body = &mut plan.body;
    if body.channels.is_empty() {
        return Err(invalid("channel_assignments", "Select a text channel"));
    }
    for (provider, _) in body.provider_bots(&plan.ctx.provider).into_iter().flatten() {
        require_provider(provider)
            .await
            .map_err(|e| waiting("provider", &e))?;
    }
    if found.step == engine::EngineStep::Ask && body.engine.is_none() {
        let mut reply = waiting("engine", "Select an engine for new channels");
        reply.1["choices"] = json!(
            found
                .engines
                .iter()
                .filter(|e| e.usability
                    == crate::services::session_host::registry::CoreEngineUsability::Usable)
                .map(|e| e.engine)
                .collect::<Vec<_>>()
        );
        return Err(reply);
    }
    body.engine = engine::require_ready(&found, body.engine.as_deref())
        .map_err(|e| waiting("engine", &e))?
        .map(str::to_owned);
    let root = crate::config::runtime_root().ok_or_else(|| failed("root", RETRY))?;
    let lease = if apply {
        let dir = crate::runtime_layout::config_dir(&root);
        Some(
            tokio::task::spawn_blocking(move || -> std::io::Result<fs::File> {
                fs::create_dir_all(&dir)?;
                let file = fs::OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .read(true)
                    .write(true)
                    .open(dir.join("onboarding.lock"))?;
                file.lock()?;
                Ok(file)
            })
            .await
            .map_err(|_| failed("root", RETRY))?
            .map_err(|_| failed("root", RETRY))?,
        )
    } else {
        None
    };
    let state = load_existing_completion_for_request(
        &plan.ctx,
        &root,
        &plan.request_fingerprint,
        body,
    )
    .map_err(|_| {
        failed(
            "checkpoint",
            "Restore the interrupted channel plan, select unconfirmed channels by ID and recheck",
        )
    })?;
    let prior = state
        .as_ref()
        .filter(|s| s.partial_apply || s.request_fingerprint == plan.request_fingerprint);
    let targets = channel::targets(body, prior)
        .await
        .map_err(|e| failed("discord", &e))?;
    Ok((lease, targets))
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Input {
    diagnose: Option<String>,
    draft: Option<serde_json::Map<String, Value>>,
    database: Option<crate::config::DatabaseConfig>,
    install: Option<String>,
    memory: Option<memory::MemoryBody>,
    apply: bool,
    start: bool,
}

fn resume(
    config: &crate::config::Config,
    state: &OnboardingCompletionState,
) -> Option<CompleteBody> {
    let slots = DiscordConfig::PROVIDER_SLOTS.map(|key| config.discord.bots.get(key));
    let [Some(bot), second, third] = slots else {
        return None;
    };
    if bot.provider.as_ref() != Some(&state.provider)
        || (config.onboarding.effective_guild_id(&config.discord) != Some(state.guild_id.as_str())
            && config.discord.guild_id.as_ref() != Some(&state.guild_id))
    {
        return None;
    }
    for slot in slots.into_iter().flatten() {
        slot.token.as_ref()?;
        let allowed = slot.auth.allowed_channel_ids.as_deref().unwrap_or_default();
        for c in &state.channels {
            let id = c.channel_id.parse().ok()?;
            (allowed.is_empty() || allowed.contains(&id)).then_some(())?;
        }
    }
    let utility = crate::credential::read_utility_bot_token;
    Some(CompleteBody {
        token: bot.token.clone()?,
        provider: bot.provider.clone(),
        command_token: Some(utility(UtilityBotRole::Command)?),
        notify_token: utility(UtilityBotRole::Notify),
        provider_token_2: second.and_then(|b| b.token.clone()),
        provider_provider_2: second.and_then(|b| b.provider.clone()),
        provider_token_3: third.and_then(|b| b.token.clone()),
        provider_provider_3: third.and_then(|b| b.provider.clone()),
        guild_id: state.guild_id.clone(),
        runtime_guild_id: None,
        owner_id: config.discord.owner_id.map(|v| v.to_string()),
        engine: crate::config::session_hosts::onboarding_default(config).map(str::to_owned),
        database: None,
        rerun_policy: None,
        template: state
            .channels
            .iter()
            .all(|c| c.role_id == state.channels[0].role_id)
            .then(|| "solo".into()),
        channels: state
            .channels
            .iter()
            .map(|c| ChannelMapping {
                channel_id: c.channel_id.clone(),
                channel_name: c.channel_name.clone(),
                role_id: c.role_id.clone(),
                description: None,
                system_prompt: None,
                secretary_answers: None,
                kind: None,
                category: None,
            })
            .collect(),
    })
}

fn check_binding(
    config: &crate::config::Config,
    provider: &str,
    db: &OnboardingConnectionStatus,
    target: &ResolvedChannelMapping,
) -> Result<(), Reply> {
    use crate::services::channel_roles::config_projection::role_projection_from_channel;
    let missing = || failed("bindings", "Restore the role and channel mappings");
    let configured = config.agents.iter().find(|a| a.id == target.role_id);
    let agent = configured.ok_or_else(missing)?;
    let binding = agent.channels.get(provider).ok_or_else(missing)?;
    let role = role_projection_from_channel(agent, provider, binding);
    let stored = db.agents.iter().find(|a| a.agent_id == target.role_id);
    if !Path::new(&role.prompt_file).is_file()
        || binding.id.as_ref() != Some(&target.channel_id)
        || stored.and_then(|a| a.channel_id.as_ref()) != Some(&target.channel_id)
    {
        return Err(missing());
    }
    Ok(())
}

struct Progress {
    saved: Option<OnboardingCompletionState>,
    draft: Option<OnboardingDraft>,
    reusing: bool,
}

impl Progress {
    fn load(root: &Path) -> Result<Self, String> {
        let checkpoint = load_onboarding_completion_state(root)?;
        let reusing = checkpoint
            .as_ref()
            .is_some_and(|s| s.partial_apply && s.rerun_policy == "reuse_existing");
        let saved = checkpoint.filter(|s| s.stage == OnboardingCompletionStage::Completed);
        let draft = load_onboarding_draft(root)?.filter(|d| {
            saved
                .as_ref()
                .is_none_or(|s| d.updated_at_ms > s.updated_at_ms)
        });
        Ok(Self {
            saved,
            draft,
            reusing,
        })
    }
}

fn has_setup(config: &crate::config::Config) -> bool {
    !config.agents.is_empty() || !config.discord.bots.is_empty()
}

const FINISH_SETUP: &str = "Finish setup before choosing memory or starting the service";

pub async fn choose_memory(body: memory::MemoryBody) -> memory::OnboardingMemoryResponse {
    let error = match saved_config() {
        Ok(config) if has_setup(&config) => return memory::choose(body).await,
        Ok(_) => FINISH_SETUP,
        Err(_) => RETRY,
    };
    memory::OnboardingMemoryResponse {
        connected: false,
        first_message: None,
        error: Some(error.into()),
    }
}

async fn bootstrap(config: &crate::config::Config) -> Result<sqlx::PgPool, Reply> {
    if crate::services::settings::startup::database_summary(config) == "env:DATABASE_URL" {
        return Err(invalid(
            "database",
            "Unset DATABASE_URL before testing and applying the supplied database",
        ));
    }
    crate::services::settings::startup::connect_for_bootstrap(config)
        .await
        .map_err(database_error)?
        .ok_or_else(|| waiting("database", STORAGE))
}

pub async fn run(input: Option<Value>) -> Result<(Value, bool), Reply> {
    let executing = input.is_some();
    if input.as_ref().is_some_and(|v| !v.is_object()) {
        return Err(invalid("input", "Provide a JSON object"));
    }
    let Input {
        diagnose,
        draft: patch,
        database,
        install,
        memory,
        apply,
        start,
    } = serde_json::from_value(input.unwrap_or_else(|| json!({})))
        .map_err(|_| invalid("input", "Check JSON types with agentdesk guide onboarding"))?;
    let root = crate::config::runtime_root().ok_or_else(|| failed("root", RETRY))?;
    let disk = |_: String| failed("config", RETRY);
    let mut config = saved_config().map_err(disk)?;
    if let Some(check) = diagnose {
        if patch.is_some()
            || install.is_some()
            || memory.is_some()
            || apply
            || start
            || (database.is_some() && check != "database")
        {
            return Err(invalid("diagnose", "Run diagnostics separately from setup"));
        }
        if check == "database" {
            if let Some(db) = database {
                config.database = db;
                config.database.enabled = true;
            }
            let pool = bootstrap(&config).await?;
            pool.close().await;
        } else {
            provider::diagnose(&check)
                .await
                .map_err(|action| waiting("provider", &action))?;
        }
        return Err((
            0,
            json!({"state":"ready","field":check,"action":"Continue setup"}),
        ));
    }
    let memory_only = memory.is_some()
        && !(start || apply || install.is_some() || patch.is_some() || database.is_some());
    if memory_only && has_setup(&config) {
        let mut channels = config.agents.iter().flat_map(|a| a.channels.iter());
        let channel = channels.find_map(|(_, c)| c.channel_id());
        let channel = channel.as_deref().unwrap_or("<CHANNEL_ID>");
        return Ok((first_reply(channel, memory, None).await?, false));
    }
    let progress = Progress::load(&root).map_err(disk)?;
    if let Some(ref id) = install {
        if apply || start || memory.is_some() || patch.is_some() || database.is_some() {
            return Err(invalid("install", "Submit only one installation request"));
        }
        if let Some(error) = engine::install(id).error {
            return Err(failed("install", &error));
        }
    }
    let saved = progress
        .saved
        .as_ref()
        .filter(|_| progress.draft.is_none() && patch.is_none());
    let restoring = saved.is_some();
    if let Some(db) = database.as_ref() {
        if db.pool_max < 2
            || db.port == 0
            || [&db.dbname, &db.host, &db.user]
                .iter()
                .any(|s| s.trim().is_empty())
        {
            return Err(invalid(
                "database",
                "Provide a host, nonzero port, dbname, user and pool_max >= 2",
            ));
        }
    }
    let mut body = if let Some(saved) = saved {
        if database.is_some() || apply {
            return Err(invalid(
                "draft",
                "Supply a new draft before replacing settings",
            ));
        }
        resume(&config, saved).ok_or_else(|| {
            failed(
                "config",
                "Restore the saved configuration or submit a new draft",
            )
        })?
    } else {
        if memory.is_some() || start {
            return Err(invalid("draft", FINISH_SETUP));
        }
        let mut data = json!(progress.draft.unwrap_or_default().redact_secrets());
        data["version"] = json!(ONBOARDING_DRAFT_VERSION);
        data["updated_at_ms"] = json!(now_unix_ms());

        for (key, value) in patch.unwrap_or_default() {
            if !matches!(
                key.as_str(),
                "provider_bots"
                    | "command_token"
                    | "notify_token"
                    | "engine"
                    | "selected_template"
                    | "agents"
                    | "selected_guild"
                    | "channel_assignments"
                    | "owner_id"
                    | "confirm_rerun_overwrite"
            ) {
                return Err(invalid("draft", "Use fields in agentdesk guide onboarding"));
            }
            data[key] = value;
        }
        let mut draft: OnboardingDraft =
            serde_json::from_value(data).map_err(|_| invalid("draft", "Check field types"))?;
        draft.has_existing_setup = !progress.reusing && has_setup(&config);
        if parse_owner_id(Some(&draft.owner_id)).is_err() {
            return Err(invalid(
                "owner_id",
                "Provide a Discord user ID with 17–20 digits",
            ));
        }
        let draft = draft
            .normalize()
            .map_err(|_| invalid("draft", "Check owner_id (17–20 digits), counts and size"))?;
        let mut required = draft.required();
        if database.is_none() && !config.database.enabled {
            required.push("database");
        }
        if executing && install.is_none() && (!apply || required.is_empty()) {
            save_onboarding_draft(&root, &draft.clone().redact_secrets()).map_err(disk)?;
        }
        if let Some(field) = required.first() {
            let guidance = match *field {
                "provider_bots" | "command_token" => DISCORD,
                "database" => STORAGE,
                "selected_guild" => "Use a numeric Discord server ID",
                "agents" => "Provide one agent with a valid ID and a non-empty prompt",
                "description" => "Describe each custom agent",
                "channel_assignments" => {
                    "Choose one shared text channel ID or a new channel name for the first setup"
                }
                _ => "Review the change and explicitly approve confirm_rerun_overwrite",
            };
            let mut reply = if executing && install.is_none() {
                invalid(field, guidance)
            } else {
                waiting(field, guidance)
            };
            if !executing {
                reply.1["stage"] = json!(if onboarding_draft_path(&root).exists() {
                    "checking"
                } else {
                    "none"
                });
            }
            if !draft.command_token.trim().is_empty()
                && (required.contains(&"selected_guild")
                    || required.contains(&"channel_assignments"))
            {
                let token = Some(draft.command_token);
                let (_, Json(list)) = channels_post(ChannelsBody { token })
                    .await
                    .map_err(|_| failed("command_token", DISCORD))?;
                if list.error.is_some() {
                    return Err(failed("command_token", DISCORD));
                }
                reply.1["discord"] = json!(list);
            }
            reply.1["reason"] = json!("Required input missing or invalid");
            reply.1["required"] = json!(required);
            let programs = dependencies::optional_statuses().await;
            #[cfg(windows)]
            let programs = [dependencies::windows_programs().await, programs].concat();
            reply.1["programs"] = json!(programs);
            return Err(reply);
        }
        draft.body()
    };
    if let Some(db) = database {
        config.database = db;
        config.database.enabled = true;
    }
    if !restoring {
        body.database = Some(config.database.clone());
    }
    let mut plan = if restoring {
        prepare_plan(&config, &body)
    } else {
        plan_completion(&config, &body)
    }
    .map_err(|_| {
        invalid(
            "channel_assignments",
            "Choose one agent, one channel and a different AI service for each bot",
        )
    })?;
    let pool = bootstrap(&config).await?;
    let (_lease, targets) = check(&mut plan, Some(&pool), apply).await?;
    let channel = if restoring {
        let db = status_pg(&pool)
            .await
            .map_err(|_| failed("database", STORAGE))?;
        if db.guild_id.as_deref() != Some(body.guild_id.as_str())
            || db.bot_providers.provider != body.provider
            || db.owner_id != body.owner_id
            || db.bot_providers.provider2 != body.provider_provider_2
            || db.bot_providers.provider3 != body.provider_provider_3
            || !bindings_intact(&root, &targets)
        {
            return Err(failed(
                "config",
                "Restore the saved guild, owner, prompts and channel bindings",
            ));
        }
        for target in &targets {
            check_binding(&config, &plan.ctx.provider, &db, target)?;
        }
        targets[0].channel_id.clone()
    } else {
        if !apply {
            return Err(waiting(
                "apply",
                "Checks passed. Resubmit secrets with apply=true",
            ));
        }
        postgres::with_startup_advisory_lock(&pool, || postgres::migrate(&pool))
            .await
            .map_err(|_| failed("database", STORAGE))?;
        let (_, saved) = save_completion(&pool, plan, targets)
            .await
            .map_err(|(code, _)| {
                if code == StatusCode::CONFLICT {
                    invalid(
                        "channel_assignments",
                        "Check existing owners and explicitly select the channel by ID before retrying",
                    )
                } else {
                    failed("save", RETRY)
                }
            })?;
        saved.completion_state.as_ref().unwrap().channels[0]
            .channel_id
            .clone()
    };
    Ok((first_reply(&channel, memory, config.memory).await?, start))
}

pub(super) async fn first_reply(
    channel: &str,
    memory: Option<memory::MemoryBody>,
    saved: Option<crate::config::MemoryConfig>,
) -> Result<Value, Reply> {
    let memory_error = || failed("memory", "Verify memory URL, key and tools or choose skip");
    let skipped = if let Some(choice) = memory {
        let result = memory::choose(choice).await;
        if result.error.is_some() {
            return Err(memory_error());
        }
        if let Some(message) = result.first_message {
            return Err(waiting("first_message", message));
        }
        !result.connected
    } else if let Some(memory) = saved {
        if memory.backend == "memento" && !memory::status().await.connected {
            return Err(memory_error());
        }
        memory.backend == "file"
    } else {
        let mut reply = waiting("memory", "Choose connect, agent or skip");
        reply.1["stage"] = json!("saved");
        return Err(reply);
    };
    let mut action =
        format!("Send a message, then verify the bot reply with agentdesk discord read {channel}");
    if skipped {
        action.push_str(r#". To connect memory later, run agentdesk onboarding --input - and submit {"memory":{"choice":"connect","url":"<URL>","key":"<KEY>"}} via stdin."#);
    }
    Ok(json!({"state":"saved","next":"first_reply","action":action}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn cli_init_postgres_failure_explains_the_cause_without_credentials() {
        let secret = format!("private-{}", now_unix_ms());
        for (cause, expected) in [
            (
                sqlx::Error::Io(std::io::ErrorKind::ConnectionRefused.into()),
                "Connection refused",
            ),
            (sqlx::Error::PoolTimedOut, "Connection timed out"),
        ] {
            let (code, reply) =
                database_error(postgres::PgConnectFailure::from_sqlx(&secret, cause));
            assert_eq!(code, 1);
            assert!(reply["action"].as_str().unwrap().contains(expected));
            assert!(!reply.to_string().contains(&secret));
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;
            let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
            let curl = root.path().join("curl");
            let reason = "Failed to connect to bus";
            let script = format!("#!/bin/sh\necho '{reason} TOKEN={secret}' >&2\nexit 1");
            fs::write(&curl, script).unwrap();
            fs::set_permissions(&curl, fs::Permissions::from_mode(0o700)).unwrap();
            let _path = root.set_value("PATH", root.path().to_str().unwrap());
            let (code, reply) = run(Some(json!({"install":"rex"}))).await.unwrap_err();
            let action = reply["action"].as_str().unwrap();
            assert!(!action.contains(&secret));
            assert_eq!(code, 1);
            assert!(action.contains(reason));
            assert!(action.contains("curl -fsSL") && action.ends_with("--user"));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn completion_recheck_preserves_provider_channel_after_startup_sync_pg() {
        for provider in ["agy", "codex"] {
            let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
            let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
            let pool = fixture.connect_and_migrate().await;
            let body = serde_json::from_value(json!({
                "token":"bot", "command_token":"utility", "guild_id":"123", "provider":provider,
                "channels":[{"role_id":"assistant","channel_id":"101","channel_name":"help","system_prompt":"Help"}]
            })).unwrap();
            let plan = plan_completion(&saved_config().unwrap(), &body)
                .unwrap_or_else(|_| panic!("invalid {provider} request"));
            save_existing_for_test(&pool, plan)
                .await
                .unwrap_or_else(|(_, reply)| panic!("{:?}", reply.error));
            let config = saved_config().unwrap();
            crate::services::settings::startup::sync_agents_from_config_pg(&pool, &config.agents)
                .await
                .unwrap();
            let state = load_onboarding_completion_state(root.path())
                .unwrap()
                .unwrap();
            let resumed = resume(&config, &state).unwrap();
            let db = status_pg(&pool).await.unwrap();
            pool.close().await;
            fixture.drop().await;
            assert!(db.completed && !db.partial_apply);
            let target = &resumed.channels[0];
            let mapping = target
                .resolved(
                    &target.channel_id,
                    &target.channel_name,
                    ChannelResolutionKind::Checkpoint,
                )
                .unwrap();
            check_binding(&config, &state.provider, &db, &mapping).unwrap();
            let skip = serde_json::from_value(json!({"choice":"skip"})).unwrap();
            assert!(choose_memory(skip).await.error.is_none());
            assert_eq!(saved_config().unwrap().memory.unwrap().backend, "file");
            let draft: OnboardingDraft = serde_json::from_value(json!({
                "version": ONBOARDING_DRAFT_VERSION,
                "updated_at_ms": state.updated_at_ms + 1,
                "step": 2
            }))
            .unwrap();
            save_onboarding_draft(root.path(), &draft).unwrap();
            let skip = json!({"choice":"skip"});
            let web = choose_memory(serde_json::from_value(skip.clone()).unwrap()).await;
            assert_eq!(web.error, None, "{provider}");
            let (cli, start) = run(Some(json!({"memory":skip}))).await.unwrap();
            assert_eq!((&cli["state"], start), (&json!("saved"), false));
            assert!(cli["action"].as_str().unwrap().contains("read 101"));
            let (_, reply) = run(Some(json!({"draft":{}, "apply":true})))
                .await
                .unwrap_err();
            assert!(
                reply["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("confirm_rerun_overwrite"))
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn replacing_a_synced_channel_keeps_the_new_primary_before_restart_pg() {
        for provider in ["claude", "codex", "agy"] {
            let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
            let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
            let pool = fixture.connect_and_migrate().await;
            for channel in ["101", "202"] {
                let body = serde_json::from_value(json!({
                    "token":"bot", "command_token":"utility", "guild_id":"123", "provider":provider,
                    "rerun_policy":"replace_existing",
                    "channels":[{"role_id":"assistant","channel_id":channel,"channel_name":"help","system_prompt":"Help"}]
                })).unwrap();
                let plan = plan_completion(&saved_config().unwrap(), &body)
                    .unwrap_or_else(|_| panic!("invalid {provider} request"));
                save_existing_for_test(&pool, plan)
                    .await
                    .unwrap_or_else(|(_, reply)| panic!("{:?}", reply.error));
                let agents = status_pg(&pool).await.unwrap().agents;
                assert_eq!(agents[0].channel_id.as_deref(), Some(channel), "{provider}");
                crate::services::settings::startup::sync_agents_from_config_pg(
                    &pool,
                    &saved_config().unwrap().agents,
                )
                .await
                .unwrap();
            }
            pool.close().await;
            fixture.drop().await;
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cli_and_web_share_one_channel_for_three_bots_and_reuse_it_pg() {
        use std::fs;
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let mut draft: OnboardingDraft = serde_json::from_value(json!({
            "version":1,"provider_bots":[
                {"provider":"codex","token":"bot"},
                {"provider":"antigravity","token":"second"},
                {"provider":"claude","token":"third"}
            ],"command_token":"utility",
            "agents":[{"id":"assistant","prompt":"Help"}],"selected_guild":"123","selected_template":"solo",
            "channel_assignments":[{"agent_id":"assistant","channel_id":"101","channel_name":"help"},{"agent_id":"assistant","channel_id":"102","channel_name":"more"}]
        })).unwrap();
        assert!(draft.required().contains(&"channel_assignments"));
        draft.channel_assignments.truncate(1);
        assert!(draft.required().is_empty());
        let mut cli = draft.body();
        let mut web: CompleteBody = serde_json::from_value(json!({
            "token":"bot","command_token":"utility","guild_id":"123","provider":"codex","template":"delivery",
            "provider_token_2":"second","provider_provider_2":"antigravity",
            "provider_token_3":"third","provider_provider_3":"claude",
            "channels":[
                {"role_id":"other","channel_id":"","channel_name":"more","system_prompt":"Help"},
                {"role_id":"assistant","channel_id":"101","channel_name":"help","system_prompt":"Help"}
            ]
        })).unwrap();
        assert!(matches!(
            plan_completion(&saved_config().unwrap(), &web),
            Err((StatusCode::BAD_REQUEST, _))
        ));
        web.channels.remove(0);
        web.template = Some("solo".into());
        let database = crate::config::DatabaseConfig {
            enabled: true,
            ..Default::default()
        };
        cli.database = Some(database);
        let config_path = onboarding_config_path(root.path());
        let paths = [
            crate::runtime_layout::org_schema_path(root.path()),
            crate::runtime_layout::shared_prompt_path(root.path()),
            root.path().join("docker-compose.postgres.yml"),
            crate::runtime_layout::credential_token_path(root.path(), "command"),
            crate::runtime_layout::managed_agents_root(root.path()).join("assistant/IDENTITY.md"),
        ];
        let snapshot = || {
            let settings: serde_yaml::Value =
                serde_yaml::from_slice(&fs::read(&config_path).unwrap()).unwrap();
            let permissions = fs::metadata(&config_path).unwrap().permissions();
            let artifacts = paths
                .each_ref()
                .map(|p| (fs::read(p).unwrap(), fs::metadata(p).unwrap().permissions()));
            (settings, permissions, artifacts)
        };
        let mut first = None;
        for body in [cli, web] {
            let plan = plan_completion(&saved_config().unwrap(), &body)
                .unwrap_or_else(|_| panic!("valid solo request"));
            let (_, reply) = save_existing_for_test(&pool, plan)
                .await
                .unwrap_or_else(|(_, reply)| panic!("{:?}", reply.error));
            assert_eq!(reply.agents_created, Some(usize::from(first.is_none())));
            assert_eq!(reply.channels_created, Some(0));
            let config = saved_config().unwrap();
            assert_eq!(config.agents[0].channels.iter().count(), 1);
            for slot in DiscordConfig::PROVIDER_SLOTS {
                assert_eq!(config.discord.bots[slot].auth.allowed_channel_ids, None);
            }
            let state = load_onboarding_completion_state(root.path())
                .unwrap()
                .unwrap();
            assert_eq!(state.channels.len(), 1);
            let restored = resume(&config, &state).unwrap();
            assert_eq!(restored.provider_token_2.as_deref(), Some("second"));
            assert_eq!(restored.provider_token_3.as_deref(), Some("third"));
            let role = crate::services::channel_roles::direct_role_binding(
                crate::domain::ids::ChannelId::new(101),
                None,
            )
            .unwrap();
            assert_eq!(role.role_id, "assistant");
            assert_eq!(role.provider, Some(ProviderKind::Codex));
            assert!(Path::new(&role.prompt_file).is_file());
            let status = status_pg(&pool).await.unwrap();
            assert_eq!(status.bot_providers.provider3.as_deref(), Some("claude"));
            let agents = status.agents;
            assert_eq!(agents.len(), 1);
            assert_eq!(agents[0].channel_id.as_deref(), Some("101"));
            if let Some(before) = &first {
                assert_eq!(&snapshot(), before);
            } else {
                first = Some(snapshot());
            }
        }
        pool.close().await;
        fixture.drop().await;
    }
}
