use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::board::DONE;
use super::error::Result;
use super::events::{Place, record};
use super::{conflict, fresh, invalid, missing, share};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Hold {
    pub reason: String,
    pub text: String,
}

type HeldRow = (Uuid, i64, String, Option<String>, Option<String>);

pub async fn hold(
    pool: &PgPool,
    (project, item): (&str, &str),
    expected: i64,
    mut wanted: Option<Hold>,
    actor: &str,
) -> Result<()> {
    if let Some(hold) = &mut wanted {
        hold.text = hold.text.trim().to_owned();
        if !["blocked", "failed"].contains(&&*hold.reason) {
            let rule = "blocked나 failed만 적습니다. approval은 열린 결정에서 나옵니다.";
            return Err(invalid("waiting_reason_invalid", rule));
        }
        if !(1..=300).contains(&hold.text.chars().count()) {
            return Err(invalid("waiting_text_length", "이유는 1~300자로 적으세요."));
        }
    }
    let mut tx = pool.begin().await?;
    share(&mut tx, project).await?;
    let row: Option<HeldRow> = sqlx::query_as(
        "SELECT uid, revision, board_stage, hold_reason, hold_text FROM project_items
         WHERE project_id = $1 AND id = $2 AND eval IS NULL FOR UPDATE",
    )
    .bind(project)
    .bind(item)
    .fetch_optional(&mut *tx)
    .await?;
    let (uid, revision, stage, reason, text) = row.ok_or_else(|| missing("item", item))?;
    let held = reason.zip(text).map(|(reason, text)| Hold { reason, text });
    if held == wanted {
        return Ok(());
    }
    if stage == DONE {
        return Err(conflict("item_finished", "끝난 일감에는 적지 않습니다."));
    }
    fresh("item", expected, revision)?;
    let change = json!({"from": held, "to": wanted});
    let (reason, text) = wanted.map(|hold| (hold.reason, hold.text)).unzip();
    sqlx::query(
        "UPDATE project_items SET hold_reason = $2, hold_text = $3, revision = revision + 1
         WHERE uid = $1",
    )
    .bind(uid)
    .bind(reason)
    .bind(text)
    .execute(&mut *tx)
    .await?;
    let at = Place {
        project,
        item: Some(uid),
        run: None,
    };
    record(&mut tx, at, "item_waiting", actor, change).await?;
    Ok(tx.commit().await?)
}
