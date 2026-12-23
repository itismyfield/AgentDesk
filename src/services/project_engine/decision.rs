use futures::future::BoxFuture;
use uuid::Uuid;

use super::{ACTOR, Engine, agent, end, work};
use crate::config::Config;
use crate::db::decisions::discussion::{Ending, end_if_decided};
use crate::db::projects::runs::{self, Open};
use crate::domain::bot_role::UtilityBotRole;
use crate::domain::decision_options::{self, AskOption};
use crate::domain::outbound::alert_origin::prepend_operational_alert_origin;
use crate::domain::outbound::outbox::OutboxMessage;
use crate::domain::pipeline::{Artifact, Draft, Outcome, Run};
use crate::error::{AppError, AppResult};
use crate::services::discord::internal_api;
use crate::services::message_outbox::enqueue_outbox_pg_returning_id_with_ttl;

const IMAGES: usize = 4;
const IMAGE_BYTES: usize = 2 << 20;
const ALERT_EVERY_S: i64 = 24 * 60 * 60;

pub struct Question {
    pub run_id: Uuid,
    pub agent_id: String,
    pub channel_id: u64,
    pub title: String,
    pub context: String,
    pub options: Vec<AskOption>,
    pub images: Vec<(String, Vec<u8>)>,
}

pub type PostDecision =
    Box<dyn Fn(Question) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

fn asker<'a>(config: &'a Config, open: &'a Open) -> &'a str {
    let workspace = config.workspaces.get(&open.project.workspace_id);
    let own = open.project.decision_agent.as_deref();
    own.or(workspace.map(|by| &*by.decision_agent))
        .unwrap_or_default()
}

fn draft<'a>(open: &'a Open, run: &Run, key: &str) -> Option<&'a Draft> {
    let ask = run.input.ask.as_ref()?;
    let (made, name) = match ask.accepts.get(key) {
        Some((id, name)) => (vec![*id], &**name),
        None => {
            let seen = run.input.refs.iter().map(|by| by.run_id);
            (seen.collect(), key.strip_prefix("pick-")?)
        }
    };
    let made = open.case.runs.iter().filter(|by| made.contains(&by.id));
    let mut drafts = made.flat_map(|by| by.outputs.iter().flatten());
    drafts.find(|draft| draft.name == name)
}

impl Engine {
    pub(super) async fn tend_decision(
        &self,
        config: &Config,
        open: &Open,
        run: &Run,
    ) -> AppResult<()> {
        let bound: Option<Uuid> =
            sqlx::query_scalar("SELECT request_id FROM decision_requests WHERE stage_run_id = $1")
                .bind(run.id)
                .fetch_optional(&self.pool)
                .await?;
        let Some(request) = bound else {
            return self.ask(config, open, run).await;
        };
        let mut tx = self.pool.begin().await?;
        let ending = end_if_decided(&mut tx, request).await?;
        let note: Option<String> = sqlx::query_scalar(
            "SELECT string_agg(pending_text, E'\\n' ORDER BY admission_sequence)
             FROM decision_input_events WHERE request_id = $1 AND kind = 'opinion'",
        )
        .bind(request)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        let (outcome, why) = match ending {
            None | Some(Ending::Expired) => return Ok(()),
            Some(Ending::Chosen { key, label }) => {
                let (workspaces, choice) = (&config.workspaces, key.unwrap_or(label));
                let note = note.as_deref();
                let chosen = runs::choose(&self.pool, workspaces, run.id, &choice, note, ACTOR);
                return chosen.await.map(drop);
            }
            Some(Ending::PostFailed) => (Outcome::Errored, "결정 글을 올리지 못했습니다."),
            Some(Ending::Closed) => (Outcome::Stopped, "고르지 않고 닫았습니다."),
        };
        end(&self.pool, config, run, outcome, why).await
    }

    async fn ask(&self, config: &Config, open: &Open, run: &Run) -> AppResult<()> {
        let ask = run.input.ask.clone().unwrap_or_default();
        let agent_id = asker(config, open).to_owned();
        let (_, channel_id) = agent::parent_of(&self.pool, &agent_id, None).await?;
        let title = work::title(open, run);
        let mut reasons = work::reasons(&open.case, run);
        let mut question = ask.question;
        let context = loop {
            let listed: String = reasons.iter().map(|by| format!("- {by}\n")).collect();
            let context = format!("{question}\n\n{listed}{}", work::link(open));
            let reference = run.id.to_string();
            if decision_options::fits([&title, &context, &agent_id, &reference], &ask.options) {
                break context;
            }
            if reasons.pop().is_none() && question.pop().is_none() {
                let long = "선택지가 길어 결정 글에 들어가지 않습니다.";
                return end(&self.pool, config, run, Outcome::Errored, long).await;
            }
        };
        let mut images = Vec::new();
        for key in ask.options.iter().filter_map(|option| option.key.as_ref()) {
            let Some(draft) = draft(open, run, key).filter(|_| images.len() < IMAGES) else {
                continue;
            };
            let whole = draft.outputs.values().next().map(|by: &Artifact| &by.hash);
            if let Some(hash) = draft.preview.as_ref().or(whole) {
                match internal_api::artifact(hash, IMAGE_BYTES).await {
                    Ok(bytes) => images.push((key.clone(), bytes)),
                    Err(error) => tracing::warn!(run = %run.id, hash, %error, "preview left out"),
                }
            }
        }
        let options = ask.options;
        let question = Question {
            run_id: run.id,
            agent_id,
            channel_id,
            title,
            context,
            options,
            images,
        };
        (self.post)(question).await.map_err(AppError::internal)
    }

    pub(super) async fn alert(&self, config: &Config, open: &Open, about: &str, text: &str) {
        let item = &open.item;
        tracing::error!(project = %item.project_id, item = %item.id, about, "{text}");
        let target = agent::parent_of(&self.pool, asker(config, open), None).await;
        let Ok((_, channel)) = target else {
            return;
        };
        let content = format!("{} / {}: {text}", item.project_id, item.id);
        let session = format!("project:{}:{about}", item.uid);
        let message = OutboxMessage {
            target: &format!("channel:{channel}"),
            content: &prepend_operational_alert_origin(&content),
            bot: UtilityBotRole::Notify.alias(),
            source: "system",
            reason_code: Some("project_engine"),
            session_key: Some(&session),
        };
        let queued = enqueue_outbox_pg_returning_id_with_ttl(&self.pool, message, ALERT_EVERY_S);
        if let Err(error) = queued.await {
            tracing::error!(%error, "project alert not queued");
        }
    }
}

pub(super) async fn close_ended(pool: &sqlx::PgPool) -> AppResult<()> {
    sqlx::query(
        "WITH ended AS (
             UPDATE decision_requests q
             SET closed_at = NOW(), uploads = '{}', conclusion = '일감이 먼저 끝나 닫음'
             FROM stage_runs r
             WHERE r.id = q.stage_run_id AND r.state = 'settled' AND q.closed_at IS NULL
               AND NOT EXISTS (SELECT 1 FROM decision_input_events e
                               WHERE e.request_id = q.request_id AND e.kind = 'selection')
             RETURNING q.request_id)
         UPDATE decision_publications SET moderated_at = NULL, moderation_tried_at = NULL
         WHERE request_id IN (SELECT request_id FROM ended)",
    )
    .execute(pool)
    .await?;
    Ok(())
}
