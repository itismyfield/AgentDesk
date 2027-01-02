use serde_json::Value;
use sqlx::PgConnection;

use super::error::Result;
use super::events::{Place, record};
use super::invalid;
use crate::domain::pipeline::Hold;

pub(super) enum Progress {
    Pending,
    Satisfied,
    Impossible(String),
}

impl Progress {
    pub(super) fn from_status(result: Option<String>) -> Self {
        match result.as_deref() {
            Some("ready") => Progress::Satisfied,
            Some("pending") => Progress::Pending,
            _ => Progress::Impossible(
                result.unwrap_or_else(|| "기다리던 조건을 더는 확인할 수 없어요.".to_owned()),
            ),
        }
    }

    pub(super) fn needs_hold(self) -> Result<bool> {
        match self {
            Self::Pending => Ok(true),
            Self::Satisfied => Ok(false),
            Self::Impossible(why) => Err(invalid("waiting_condition_invalid", &why)),
        }
    }
}

pub(super) async fn issue_progress(
    conn: &mut PgConnection,
    repo: &str,
    issue_number: i64,
) -> Result<Progress> {
    if issue_number <= 0 || !crate::config::GitHubConfig::is_repo_slug(repo) {
        return Ok(Progress::Impossible(
            "저장소는 owner/repo, 이슈 번호는 양수로 적으세요.".into(),
        ));
    }
    let status = sqlx::query_scalar("SELECT CASE
                WHEN NOT EXISTS (SELECT FROM github_repos g WHERE lower(g.id)=r.repo AND g.sync_enabled IS NOT FALSE)
                    THEN '연결되어 동기화 중인 저장소가 아니에요: ' || $1::text
                WHEN o.issue_number IS NOT NULL OR s.state='OPEN' THEN 'pending'
                WHEN s.state='CLOSED' AND UPPER(COALESCE(s.state_reason,'COMPLETED'))='COMPLETED' THEN 'ready'
                WHEN s.state='CLOSED' THEN '기다리던 이슈가 계획에서 빠지며 닫혔어요: ' || $1::text || '#' || $2::bigint
                ELSE '연결된 저장소의 동기화된 이슈를 확인하세요: ' || $1::text || '#' || $2::bigint END
                FROM (SELECT lower($1::text) AS repo) r
                LEFT JOIN github_open_issues o ON o.repo_id=r.repo AND o.issue_number=$2
                LEFT JOIN github_issue_states s ON s.repo_id=r.repo AND s.issue_number=$2")
                .bind(repo).bind(issue_number).fetch_one(conn).await?;
    Ok(Progress::from_status(Some(status)))
}

pub(super) fn normalize_hold(hold: &mut Hold) -> Result<()> {
    hold.text = hold.text.trim().to_owned();
    if !["blocked", "failed"].contains(&hold.reason.as_str()) {
        return Err(invalid(
            "waiting_reason_invalid",
            "blocked나 failed만 적습니다. approval은 열린 결정에서 나옵니다.",
        ));
    }
    if !(1..=300).contains(&hold.text.chars().count()) {
        return Err(invalid("waiting_text_length", "이유는 1~300자로 적으세요."));
    }
    Ok(())
}

pub(super) async fn write_hold(
    conn: &mut PgConnection,
    place: Place<'_>,
    change: Value,
    actor: &str,
) -> Result<()> {
    sqlx::query(
        "UPDATE project_items SET hold_reason = $2::jsonb->>'reason', hold_text = $2->>'text', hold_condition=$2->'condition',
           stage_entered_at = CASE WHEN (hold_reason,hold_condition) IS DISTINCT FROM ($2->>'reason',$2->'condition')
               THEN NOW() ELSE stage_entered_at END,
           revision = revision + 1 WHERE uid = $1",
    )
    .bind(place.item)
    .bind(&change["to"])
    .execute(&mut *conn)
    .await?;
    record(conn, place, "item_waiting", actor, change).await
}
