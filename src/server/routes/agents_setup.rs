use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::{AppState, respond};
use crate::config::Config;
use crate::services::discord::agentdesk_config::{
    AgentSetupConfigInput, AgentSetupConfigMutation, ensure_agent_setup_config,
    load_agent_setup_config,
};
use crate::services::provider::ProviderKind;
use crate::utils::input_validation::{
    canonicalize_under_root, normalize_lexical_path, validate_agent_id,
};

#[derive(Debug, Deserialize)]
pub(super) struct AgentSetupBody {
    pub(super) agent_id: String,
    pub(super) channel_id: String,
    pub(super) provider: String,
    pub(super) prompt_template_path: String,
    #[serde(default)]
    pub(super) skills: Vec<String>,
    #[serde(default)]
    pub(super) dry_run: bool,
}

#[cfg_attr(test, derive(ts_rs::TS), ts(rename = "AgentSetupRecord"))]
#[derive(Clone, Debug, Serialize)]
struct MutationRecord {
    step: String,
    idempotency_key: String,
    target: String,
    action: String,
    status: String,
    rollback_available: bool,
    validation: String,
}

#[cfg_attr(test, derive(ts_rs::TS), ts(rename = "AgentSetupError"))]
#[derive(Clone, Debug, Serialize)]
struct SetupError {
    step: String,
    message: String,
    kind: String,
}

#[derive(Clone, Debug)]
struct SetupContext {
    agent_id: String,
    channel_id: String,
    provider: String,
    prompt_template_path: PathBuf,
    prompt_dest_path: PathBuf,
    workspace_path: PathBuf,
    runtime_root: PathBuf,
    config_path: PathBuf,
    original_config_bytes: Option<Vec<u8>>,
    config: Config,
    skills: Vec<String>,
    dry_run: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PlannedStatus {
    Planned,
    Skipped,
    Conflict(String),
}

#[derive(Default)]
struct SetupPlan {
    records: Vec<MutationRecord>,
    errors: Vec<SetupError>,
}

enum RollbackAction {
    Restore(PathBuf, Option<Vec<u8>>),
    RemovePath(PathBuf),
    DeleteAgent,
}

struct Rollback {
    action: RollbackAction,
    records: Vec<MutationRecord>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Default, Serialize)]
pub(super) struct AgentSetupResponse {
    ok: bool,
    dry_run: bool,
    created: Vec<MutationRecord>,
    skipped: Vec<MutationRecord>,
    rolled_back: Vec<MutationRecord>,
    errors: Vec<SetupError>,
    planned: Vec<MutationRecord>,
    transaction: SetupTransaction,
}

#[cfg_attr(test, derive(ts_rs::TS), ts(rename = "AgentSetupTransaction"))]
#[derive(Default, Serialize)]
struct SetupTransaction {
    audit_log: Option<String>,
}

#[derive(Clone, Copy)]
enum Operation {
    Config,
    Prompt,
    Workspace,
    Db,
    Skills,
}

struct StepSpec {
    operation: Operation,
    record: RecordSpec,
}

impl StepSpec {
    const fn new(
        operation: Operation,
        name: &'static str,
        action: &'static str,
        created: &'static str,
    ) -> Self {
        Self {
            operation,
            record: RecordSpec::new(name, action, created),
        }
    }
}

struct RecordSpec {
    name: &'static str,
    action: &'static str,
    created: &'static str,
    skipped: &'static str,
}

impl RecordSpec {
    const fn new(name: &'static str, action: &'static str, created: &'static str) -> Self {
        Self {
            name,
            action,
            created,
            skipped: "already present",
        }
    }

    fn record(
        &self,
        ctx: &SetupContext,
        target: String,
        status: &str,
        validation: &str,
    ) -> MutationRecord {
        MutationRecord {
            step: self.name.into(),
            idempotency_key: idempotency_key(ctx, self.name, &target),
            target,
            action: self.action.into(),
            status: status.into(),
            rollback_available: true,
            validation: validation.into(),
        }
    }
}

const CONFIG: &str = "agentdesk_yaml";
const SKILL: &str = "skill_mapping";
const DB: &str = "db_seed";
const BINDING: RecordSpec = RecordSpec {
    skipped: "already present through agentdesk.yaml",
    ..RecordSpec::new(
        "discord_binding",
        "register_existing_channel_binding",
        "channel binding added through agentdesk.yaml",
    )
};

const STEPS: &[StepSpec] = &[
    StepSpec::new(
        Operation::Config,
        CONFIG,
        "upsert_agent_config",
        "agent added to agentdesk.yaml",
    ),
    StepSpec::new(
        Operation::Prompt,
        "prompt_file",
        "copy_prompt_template",
        "prompt template copied",
    ),
    StepSpec::new(
        Operation::Workspace,
        "workspace_seed",
        "create_agent_workspace",
        "workspace created",
    ),
    StepSpec::new(Operation::Db, DB, "seed_agent_row", "agent row inserted"),
    StepSpec::new(
        Operation::Skills,
        SKILL,
        "map_skill_to_agent_workspace",
        "skill mapped to agent workspace",
    ),
];

/// POST /api/agents/setup
pub(super) async fn setup_agent(
    State(state): State<AppState>,
    Json(body): Json<AgentSetupBody>,
) -> (StatusCode, Json<AgentSetupResponse>) {
    let ctx = match SetupContext::from_body(body) {
        Ok(ctx) => ctx,
        Err(errors) => {
            let report = AgentSetupResponse {
                errors,
                ..AgentSetupResponse::default()
            };
            return setup_json_response(StatusCode::BAD_REQUEST, false, false, report);
        }
    };

    let plan = build_setup_plan(&state, &ctx).await;
    if ctx.dry_run || !plan.errors.is_empty() {
        let status = if ctx.dry_run {
            StatusCode::OK
        } else {
            StatusCode::CONFLICT
        };
        let ok = plan.errors.is_empty();
        let report = AgentSetupResponse {
            errors: plan.errors,
            planned: plan.records,
            ..AgentSetupResponse::default()
        };
        return setup_json_response(status, ok, ctx.dry_run, report);
    }

    let report = execute_setup(&state, ctx, plan.records).await;
    let ok = report.errors.is_empty();
    let status = if !ok {
        StatusCode::INTERNAL_SERVER_ERROR
    } else if report.created.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    setup_json_response(status, ok, false, report)
}

impl SetupContext {
    fn from_body(body: AgentSetupBody) -> Result<Self, Vec<SetupError>> {
        let mut errors = Vec::new();
        let agent_id = body.agent_id.trim().to_string();
        let channel_id = body.channel_id.trim().to_string();
        let provider = body.provider.trim().to_ascii_lowercase();
        let prompt_template = body.prompt_template_path.trim().to_string();

        if let Err(error) = validate_agent_id(&agent_id) {
            errors.push(invalid_request(error));
        }
        if channel_id.parse::<u64>().is_err() {
            errors.push(invalid_request(
                "channel_id must be a Discord snowflake string",
            ));
        }
        if ProviderKind::from_str(&provider).is_none() {
            errors.push(invalid_request(format!(
                "unsupported provider '{provider}'"
            )));
        }
        if prompt_template.is_empty() {
            errors.push(invalid_request("prompt_template_path is required"));
        }

        let skills = normalize_skill_list(body.skills, &mut errors);

        if !errors.is_empty() {
            return Err(errors);
        }

        let runtime_root = crate::config::runtime_root().ok_or_else(|| {
            vec![setup_error(
                "runtime_root",
                "AGENTDESK runtime root could not be resolved",
                "environment",
            )]
        })?;

        let prompt_template_path = resolve_setup_path(&runtime_root, &prompt_template)
            .map_err(|error| vec![invalid_request(error)])?;
        let prompt_dest_path = crate::runtime_layout::managed_agents_root(&runtime_root)
            .join(&agent_id)
            .join("IDENTITY.md");
        let workspace_path = runtime_root.join("workspaces").join(&agent_id);

        let (config, config_path, config_existed) = load_agent_setup_config(&runtime_root)
            .map_err(|error| vec![setup_error(CONFIG, error, "config")])?;
        let original_config_bytes = config_existed
            .then(|| std::fs::read(&config_path).ok())
            .flatten();

        Ok(Self {
            agent_id,
            channel_id,
            provider,
            prompt_template_path,
            prompt_dest_path,
            workspace_path,
            runtime_root,
            config_path,
            original_config_bytes,
            config,
            skills,
            dry_run: body.dry_run,
        })
    }

    fn config_input(&self) -> AgentSetupConfigInput {
        AgentSetupConfigInput {
            agent_id: self.agent_id.clone(),
            provider: self.provider.clone(),
            channel_id: self.channel_id.clone(),
            prompt_file: self.prompt_dest_path.display().to_string(),
            workspace: self.workspace_path.display().to_string(),
        }
    }
}

async fn build_setup_plan(state: &AppState, ctx: &SetupContext) -> SetupPlan {
    let mut plan = SetupPlan::default();
    let mut config = ctx.config.clone();
    for step in STEPS {
        match step.operation {
            Operation::Skills => {
                for (skill, status) in skill_planned_statuses(ctx) {
                    plan.push(ctx, &step.record, format!("skills:{skill}"), &status);
                }
            }
            _ => {
                let status = step
                    .check(state, ctx, &mut config)
                    .await
                    .unwrap_or_else(PlannedStatus::Conflict);
                for (record, target) in step.targets(ctx) {
                    plan.push(ctx, record, target, &status);
                }
            }
        }
    }
    plan
}

impl SetupPlan {
    fn push(
        &mut self,
        ctx: &SetupContext,
        record: &RecordSpec,
        target: String,
        status: &PlannedStatus,
    ) {
        let (status, validation) = match status {
            PlannedStatus::Planned => ("planned", "validated"),
            PlannedStatus::Skipped => ("skipped", "idempotent match"),
            PlannedStatus::Conflict(error) => {
                self.errors
                    .push(setup_error(record.name, error, "conflict"));
                ("conflict", error.as_str())
            }
        };
        self.records
            .push(record.record(ctx, target, status, validation));
    }
}

impl StepSpec {
    fn targets(&self, ctx: &SetupContext) -> impl Iterator<Item = (&RecordSpec, String)> {
        let target = match self.operation {
            Operation::Config => ctx.config_path.display().to_string(),
            Operation::Prompt => ctx.prompt_dest_path.display().to_string(),
            Operation::Workspace => ctx.workspace_path.display().to_string(),
            Operation::Db => format!("agents:{}", ctx.agent_id),
            Operation::Skills => unreachable!(),
        };
        let binding = matches!(self.operation, Operation::Config)
            .then(|| (&BINDING, format!("discord_channel:{}", ctx.channel_id)));
        std::iter::once((&self.record, target)).chain(binding)
    }

    async fn check(
        &self,
        state: &AppState,
        ctx: &SetupContext,
        config: &mut Config,
    ) -> Result<PlannedStatus, String> {
        Ok(match self.operation {
            Operation::Config => config_planned_status(ctx, config),
            Operation::Prompt => prompt_planned_status(ctx),
            Operation::Workspace => workspace_planned_status(ctx),
            Operation::Db => return db_planned_status(state, ctx).await,
            Operation::Skills => unreachable!(),
        })
    }
}

fn config_planned_status(ctx: &SetupContext, config: &mut Config) -> PlannedStatus {
    match ensure_agent_setup_config(config, &ctx.config_input()) {
        AgentSetupConfigMutation::Created => PlannedStatus::Planned,
        AgentSetupConfigMutation::Unchanged => PlannedStatus::Skipped,
        AgentSetupConfigMutation::Conflict(error) => PlannedStatus::Conflict(error),
    }
}

fn prompt_planned_status(ctx: &SetupContext) -> PlannedStatus {
    let template = &ctx.prompt_template_path;
    let path = &ctx.prompt_dest_path;
    let dest = path.display();
    let conflict = if !template.is_file() {
        format!("prompt template '{}' does not exist", template.display())
    } else if !parent_can_be_created(path) {
        format!("prompt destination parent for '{dest}' is not a directory")
    } else if path.is_dir() {
        format!("prompt destination '{dest}' is a directory")
    } else if !path.exists() {
        return PlannedStatus::Planned;
    } else if files_have_same_bytes(template, path) {
        return PlannedStatus::Skipped;
    } else {
        format!("prompt destination '{dest}' already exists with different content")
    };
    PlannedStatus::Conflict(conflict)
}

fn workspace_planned_status(ctx: &SetupContext) -> PlannedStatus {
    let path = &ctx.workspace_path;
    let dest = path.display();
    if path.is_dir() {
        PlannedStatus::Skipped
    } else if path.exists() {
        PlannedStatus::Conflict(format!(
            "workspace target '{dest}' exists and is not a directory"
        ))
    } else if !parent_can_be_created(path) {
        PlannedStatus::Conflict(format!("workspace parent for '{dest}' is not a directory"))
    } else {
        PlannedStatus::Planned
    }
}

fn skill_planned_statuses(ctx: &SetupContext) -> Vec<(&str, PlannedStatus)> {
    let root = crate::runtime_layout::managed_skills_root(&ctx.runtime_root);
    ctx.skills
        .iter()
        .map(|skill| {
            let status = if root.join(skill).is_dir() {
                match skill_manifest_contains(ctx, skill) {
                    Ok(true) => PlannedStatus::Skipped,
                    Ok(false) => PlannedStatus::Planned,
                    Err(error) => PlannedStatus::Conflict(error),
                }
            } else {
                PlannedStatus::Conflict(format!(
                    "skill '{skill}' does not exist under '{}'",
                    root.display()
                ))
            };
            (skill.as_str(), status)
        })
        .collect()
}

async fn execute_setup(
    state: &AppState,
    ctx: SetupContext,
    planned: Vec<MutationRecord>,
) -> AgentSetupResponse {
    let mut report = AgentSetupResponse {
        planned,
        ..AgentSetupResponse::default()
    };
    let mut rollback = Vec::new();
    let mut config = ctx.config.clone();
    for step in STEPS {
        match step.apply(state, &ctx, &mut config, &mut report).await {
            Ok(Some(entry)) => rollback.push(entry),
            Ok(None) => {}
            Err(error) => {
                report.errors.push(error);
                for entry in rollback.into_iter().rev() {
                    if entry.action.apply(state, &ctx).await {
                        report
                            .rolled_back
                            .extend(entry.records.into_iter().map(mark_rolled_back));
                    }
                }
                break;
            }
        }
    }
    match write_audit_log(&ctx, report.errors.is_empty(), &report) {
        Ok(path) => report.transaction.audit_log = Some(path.display().to_string()),
        Err(error) => report.errors.push(setup_error("audit_log", error, "audit")),
    }
    report
}

impl StepSpec {
    async fn apply(
        &self,
        state: &AppState,
        ctx: &SetupContext,
        config: &mut Config,
        report: &mut AgentSetupResponse,
    ) -> Result<Option<Rollback>, SetupError> {
        if matches!(self.operation, Operation::Skills) {
            return apply_skills(ctx, report, &self.record);
        }
        let name = self.record.name;
        let status = self
            .check(state, ctx, config)
            .await
            .map_err(|error| setup_error(name, error, "db"))?;
        let action = match status {
            PlannedStatus::Skipped => {
                report.skipped.extend(
                    self.targets(ctx)
                        .map(|(spec, target)| spec.record(ctx, target, "skipped", spec.skipped)),
                );
                return Ok(None);
            }
            PlannedStatus::Conflict(error) => return Err(setup_error(name, error, "conflict")),
            PlannedStatus::Planned => match self.operation {
                Operation::Config => apply_config_step(ctx, config)?,
                Operation::Prompt => {
                    let dest = &ctx.prompt_dest_path;
                    create_parent(dest, name, "create prompt dir")?;
                    std::fs::copy(&ctx.prompt_template_path, dest).map_err(|error| {
                        setup_error(
                            name,
                            format!(
                                "copy '{}' to '{}': {error}",
                                ctx.prompt_template_path.display(),
                                dest.display()
                            ),
                            "io",
                        )
                    })?;
                    RollbackAction::RemovePath(dest.clone())
                }
                Operation::Workspace => {
                    let path = &ctx.workspace_path;
                    std::fs::create_dir_all(path)
                        .map_err(|error| io_error(name, "create workspace", path, error))?;
                    RollbackAction::RemovePath(path.clone())
                }
                Operation::Db => {
                    insert_db_agent(state, ctx).await?;
                    RollbackAction::DeleteAgent
                }
                Operation::Skills => unreachable!(),
            },
        };
        let records: Vec<_> = self
            .targets(ctx)
            .map(|(spec, target)| spec.record(ctx, target, "created", spec.created))
            .collect();
        report.created.extend(records.iter().cloned());
        Ok(Some(Rollback {
            action,
            // Undo the binding before the config record for the shared write.
            records: records.into_iter().rev().collect(),
        }))
    }
}

fn io_error(step: &str, action: &str, path: &Path, error: impl std::fmt::Display) -> SetupError {
    setup_error(
        step,
        format!("{action} '{}': {error}", path.display()),
        "io",
    )
}

fn create_parent(path: &Path, step: &str, action: &str) -> Result<(), SetupError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| io_error(step, action, parent, error))?;
    }
    Ok(())
}

fn apply_config_step(ctx: &SetupContext, config: &Config) -> Result<RollbackAction, SetupError> {
    let path = &ctx.config_path;
    create_parent(path, CONFIG, "create config dir")?;
    crate::config::save_to_path(path, config)
        .map_err(|error| io_error(CONFIG, "write", path, error))?;
    Ok(RollbackAction::Restore(
        path.clone(),
        ctx.original_config_bytes.clone(),
    ))
}

fn apply_skills(
    ctx: &SetupContext,
    report: &mut AgentSetupResponse,
    spec: &RecordSpec,
) -> Result<Option<Rollback>, SetupError> {
    if ctx.skills.is_empty() {
        return Ok(None);
    }
    let path = crate::runtime_layout::managed_skills_manifest_path(&ctx.runtime_root);
    let original = std::fs::read(&path).ok();
    let mut manifest = load_skill_manifest_value(&path)?;
    let mut records = Vec::new();
    for (skill, status) in skill_planned_statuses(ctx) {
        let target = format!("skills:{skill}");
        match status {
            PlannedStatus::Skipped => {
                report
                    .skipped
                    .push(spec.record(ctx, target, "skipped", spec.skipped))
            }
            PlannedStatus::Conflict(error) => {
                return Err(setup_error(spec.name, error, "conflict"));
            }
            PlannedStatus::Planned => {
                upsert_skill_manifest_mapping(&mut manifest, skill, ctx)?;
                let record = spec.record(ctx, target, "created", spec.created);
                // Report each mapping as it is staged, before writing the manifest.
                report.created.push(record.clone());
                records.push(record);
            }
        }
    }

    if records.is_empty() {
        return Ok(None);
    }
    create_parent(&path, spec.name, "create skills manifest dir")?;
    let rendered = serde_json::to_vec_pretty(&manifest)
        .map_err(|error| setup_error(spec.name, error, "serialize"))?;
    std::fs::write(&path, rendered).map_err(|error| io_error(spec.name, "write", &path, error))?;
    Ok(Some(Rollback {
        action: RollbackAction::Restore(path, original),
        records,
    }))
}

impl RollbackAction {
    async fn apply(self, state: &AppState, ctx: &SetupContext) -> bool {
        match self {
            Self::Restore(path, Some(bytes)) => std::fs::write(path, bytes).is_ok(),
            Self::Restore(path, None) => remove_file_if_exists(&path),
            Self::RemovePath(path) => remove_path_if_exists(&path),
            Self::DeleteAgent => delete_db_agent(state, &ctx.agent_id).await,
        }
    }
}

async fn db_planned_status(state: &AppState, ctx: &SetupContext) -> Result<PlannedStatus, String> {
    let pool = state.pg_pool_ref().ok_or(respond::POOL_UNAVAILABLE)?;
    let row = sqlx::query(
        "SELECT provider, discord_channel_id, discord_channel_alt, discord_channel_cc, discord_channel_cdx
             FROM agents
             WHERE id = $1",
    )
    .bind(&ctx.agent_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("query agent '{}': {error}", ctx.agent_id))?;

    let Some(row) = row else {
        return Ok(PlannedStatus::Planned);
    };
    let bindings = crate::db::agents::AgentChannelBindings {
        provider: row.try_get("provider").ok().flatten(),
        discord_channel_id: row.try_get("discord_channel_id").ok().flatten(),
        discord_channel_alt: row.try_get("discord_channel_alt").ok().flatten(),
        discord_channel_cc: row.try_get("discord_channel_cc").ok().flatten(),
        discord_channel_cdx: row.try_get("discord_channel_cdx").ok().flatten(),
    };
    let provider_matches = bindings.provider.as_deref().unwrap_or("claude") == ctx.provider;
    let channel = bindings.channel_for_provider(Some(&ctx.provider));
    Ok(
        if provider_matches && channel.as_deref() == Some(ctx.channel_id.as_str()) {
            PlannedStatus::Skipped
        } else {
            PlannedStatus::Conflict(format!(
                "agent '{}' already exists in DB with different setup data",
                ctx.agent_id
            ))
        },
    )
}

async fn insert_db_agent(state: &AppState, ctx: &SetupContext) -> Result<(), SetupError> {
    let pool = state
        .pg_pool_ref()
        .ok_or_else(|| setup_error(DB, respond::POOL_UNAVAILABLE, "db"))?;
    let channel = Some(ctx.channel_id.as_str());
    let (primary, alt, claude, codex) = match ctx.provider.as_str() {
        "claude" => (channel, None, channel, None),
        "codex" => (None, channel, None, channel),
        _ => (channel, None, None, None),
    };
    sqlx::query(
        "INSERT INTO agents (
                id, name, provider,
                discord_channel_id, discord_channel_alt, discord_channel_cc, discord_channel_cdx
             ) VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(&ctx.agent_id)
    .bind(&ctx.agent_id)
    .bind(&ctx.provider)
    .bind(primary)
    .bind(alt)
    .bind(claude)
    .bind(codex)
    .execute(pool)
    .await
    .map_err(|error| setup_error(DB, format!("insert agent: {error}"), "db"))?;
    Ok(())
}

async fn delete_db_agent(state: &AppState, agent_id: &str) -> bool {
    let Some(pool) = state.pg_pool_ref() else {
        return false;
    };
    sqlx::query("DELETE FROM agents WHERE id = $1")
        .bind(agent_id)
        .execute(pool)
        .await
        .is_ok_and(|result| result.rows_affected() > 0)
}

fn setup_json_response(
    status: StatusCode,
    ok: bool,
    dry_run: bool,
    report: AgentSetupResponse,
) -> (StatusCode, Json<AgentSetupResponse>) {
    (
        status,
        Json(AgentSetupResponse {
            ok,
            dry_run,
            ..report
        }),
    )
}

fn setup_error(step: &str, message: impl ToString, kind: &str) -> SetupError {
    SetupError {
        step: step.to_string(),
        message: message.to_string(),
        kind: kind.to_string(),
    }
}

fn invalid_request(message: impl ToString) -> SetupError {
    setup_error("request", message, "validation")
}

fn idempotency_key(ctx: &SetupContext, step: &str, target: &str) -> String {
    format!(
        "agent-setup:{}:{}:{}:{}",
        ctx.agent_id,
        ctx.provider,
        step,
        sanitize_key(target)
    )
}

fn sanitize_key(value: &str) -> String {
    value.replace(
        |ch: char| !ch.is_ascii_alphanumeric() && !"-_:.".contains(ch),
        "_",
    )
}

fn normalize_skill_list(raw: Vec<String>, errors: &mut Vec<SetupError>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut skills = Vec::new();
    for skill in raw.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if matches!(skill, "." | "..") || skill.contains(['/', '\\']) {
            errors.push(invalid_request(format!(
                "skill '{skill}' must be a path-safe skill id"
            )));
        } else if seen.insert(skill) {
            skills.push(skill.to_owned());
        }
    }
    skills
}

fn resolve_setup_path(root: &Path, raw: &str) -> Result<PathBuf, String> {
    let root = std::path::absolute(root)
        .map_err(|error| format!("resolve runtime root '{}': {error}", root.display()))?;
    let expanded = crate::utils::format::expand_tilde_string(raw);
    let candidate = normalize_lexical_path(Path::new(&expanded))?;
    let candidate = if candidate.is_absolute() {
        candidate
    } else {
        let root_candidate = root.join(&candidate);
        if root_candidate.exists() {
            root_candidate
        } else {
            crate::runtime_layout::config_dir(&root).join(candidate)
        }
    };
    canonicalize_under_root(&root, &candidate)
}

fn parent_can_be_created(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return true;
    };
    if parent.exists() {
        return parent.is_dir();
    }
    parent_can_be_created(parent)
}

fn files_have_same_bytes(left: &Path, right: &Path) -> bool {
    match (std::fs::read(left), std::fs::read(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn remove_path_if_exists(path: &Path) -> bool {
    if path.is_dir() {
        std::fs::remove_dir_all(path).is_ok()
    } else {
        remove_file_if_exists(path)
    }
}

fn remove_file_if_exists(path: &Path) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

fn mark_rolled_back(mut record: MutationRecord) -> MutationRecord {
    record.status = "rolled_back".into();
    record.validation = "rollback applied".into();
    record
}

fn load_skill_manifest_value(path: &Path) -> Result<Value, SetupError> {
    if !path.exists() {
        return Ok(json!({"version": 1, "global_core_skills": [], "skills": {}}));
    }
    let bytes = std::fs::read(path).map_err(|error| io_error(SKILL, "read", path, error))?;
    serde_json::from_slice(&bytes).map_err(|error| {
        setup_error(
            SKILL,
            format!("parse '{}': {error}", path.display()),
            "parse",
        )
    })
}

fn skill_manifest_contains(ctx: &SetupContext, skill: &str) -> Result<bool, String> {
    let path = crate::runtime_layout::managed_skills_manifest_path(&ctx.runtime_root);
    let manifest = load_skill_manifest_value(&path).map_err(|error| error.message)?;
    let entry = &manifest["skills"][skill];
    let contains = |key: &str, expected: &str| {
        entry[key]
            .as_array()
            .is_some_and(|values| values.iter().any(|value| value.as_str() == Some(expected)))
    };
    Ok(contains("providers", &ctx.provider) && contains("workspaces", &ctx.agent_id))
}

fn upsert_skill_manifest_mapping(
    manifest: &mut Value,
    skill: &str,
    ctx: &SetupContext,
) -> Result<(), SetupError> {
    if !manifest.is_object() {
        *manifest = json!({});
    }
    let root = manifest.as_object_mut().expect("manifest object");
    root.entry("version").or_insert_with(|| json!(1));
    root.entry("global_core_skills")
        .or_insert_with(|| json!([]));
    let skills = root.entry("skills").or_insert_with(|| json!({}));
    let skills = skills.as_object_mut().ok_or_else(|| {
        setup_error(
            SKILL,
            "skills manifest 'skills' field is not an object",
            "parse",
        )
    })?;
    let empty_skill = || json!({"providers": [], "workspaces": [], "global": false});
    let entry = skills.entry(skill).or_insert_with(empty_skill);
    if !entry.is_object() {
        *entry = empty_skill();
    }
    let entry = entry.as_object_mut().expect("skill entry object");
    entry.entry("global").or_insert_with(|| json!(false));
    push_json_array_string(entry, "providers", &ctx.provider);
    push_json_array_string(entry, "workspaces", &ctx.agent_id);
    Ok(())
}

fn push_json_array_string(object: &mut serde_json::Map<String, Value>, key: &str, value: &str) {
    if !object.get(key).is_some_and(Value::is_array) {
        object.insert(key.to_string(), json!([]));
    }
    if let Some(array) = object.get_mut(key).and_then(Value::as_array_mut)
        && !array.iter().any(|item| item.as_str() == Some(value))
    {
        array.push(json!(value));
    }
}

fn write_audit_log(
    ctx: &SetupContext,
    ok: bool,
    report: &AgentSetupResponse,
) -> Result<PathBuf, String> {
    let audit_dir = crate::runtime_layout::config_dir(&ctx.runtime_root).join(".audit");
    std::fs::create_dir_all(&audit_dir)
        .map_err(|error| format!("create audit dir '{}': {error}", audit_dir.display()))?;
    let now = chrono::Utc::now().format("%Y%m%dT%H%M%S%9fZ");
    let audit_path = audit_dir.join(format!("agent-setup-{}-{now}.json", ctx.agent_id));
    let payload = json!({
        "kind": "agent_setup",
        "ok": ok,
        "agent_id": ctx.agent_id,
        "provider": ctx.provider,
        "channel_id": ctx.channel_id,
        "created": report.created,
        "skipped": report.skipped,
        "rolled_back": report.rolled_back,
        "errors": report.errors,
        "planned": report.planned,
    });
    let rendered = serde_json::to_vec_pretty(&payload)
        .map_err(|error| format!("serialize audit log '{}': {error}", audit_path.display()))?;
    std::fs::write(&audit_path, rendered)
        .map_err(|error| format!("write audit log '{}': {error}", audit_path.display()))?;
    Ok(audit_path)
}

#[cfg(test)]
#[path = "agents_setup_validation_tests.rs"]
mod validation_tests;

#[cfg(test)]
mod config_secret_tests {
    use super::*;
    use crate::config::disk_write::test_support::*;

    #[test]
    fn apply_config_step_keeps_disk_secrets() {
        let root = tempfile::tempdir().unwrap();
        let path = crate::runtime_layout::config_file_path(root.path());
        write_secret_config(&path, "");
        let (config, config_path, _) = load_agent_setup_config(root.path()).unwrap();
        let ctx = SetupContext {
            agent_id: "setup-agent".to_string(),
            channel_id: "123456789012345678".to_string(),
            provider: "claude".to_string(),
            prompt_template_path: root.path().join("template.md"),
            prompt_dest_path: root.path().join("IDENTITY.md"),
            workspace_path: root.path().join("workspace"),
            runtime_root: root.path().to_path_buf(),
            config_path,
            original_config_bytes: None,
            config,
            skills: Vec::new(),
            dry_run: false,
        };
        let mut config = ctx.config.clone();
        assert_eq!(
            config_planned_status(&ctx, &mut config),
            PlannedStatus::Planned
        );
        apply_config_step(&ctx, &config).unwrap();

        assert_secrets_on_disk(&path);
        let saved = crate::config::load_from_path(&path).unwrap();
        assert!(saved.agents.iter().any(|agent| agent.id == "setup-agent"));
    }
}
