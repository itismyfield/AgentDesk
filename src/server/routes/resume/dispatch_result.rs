use serde_json::{Value, json};
use sqlx::PgPool;

use super::{Action, Resume, required_pg_pool};

pub(super) fn on_pg<F, T>(
    pool: &PgPool,
    work: impl FnOnce(PgPool) -> F + Send + 'static,
) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, String>> + Send + 'static,
    T: Send + 'static,
{
    crate::utils::async_bridge::block_on_pg_result(pool, work, std::convert::identity)
}

pub(super) enum Dispatch {
    Implementation,
    Review,
    Rework,
}

impl Resume<'_> {
    pub(super) fn implementation(&self, from: &str, action: &str) -> Action {
        self.dispatch(
            Dispatch::Implementation,
            json!({"resume": true, "resumed_from": from}),
            json!({"type": action, "from_status": self.card.status}),
        )
    }

    pub(super) fn decision_dispatch(
        &self,
        kind: Dispatch,
        from: &str,
        previous: Option<&str>,
        mut action: Value,
    ) -> Action {
        action["previous_dispatch_type"] = json!(previous);
        self.dispatch(
            kind,
            json!({"resume": true, "resumed_from": from, "previous_dispatch_type": previous}),
            action,
        )
    }

    pub(super) fn dispatch(&self, kind: Dispatch, context: Value, mut action: Value) -> Action {
        let pool = required_pg_pool(self.state)?;
        let card_id = self.id.to_owned();
        let agent_id = self.agent_id.to_owned();
        let title = &self.card.title;
        let (dispatch_type, title) = match kind {
            Dispatch::Implementation => ("implementation", title.clone()),
            Dispatch::Review => ("review", format!("[Review] {title}")),
            Dispatch::Rework => ("rework", format!("[Rework] {title}")),
        };
        let dispatch_id = on_pg(pool, move |bridge_pool| async move {
            crate::dispatch::create_dispatch_core(
                &bridge_pool,
                &card_id,
                &agent_id,
                dispatch_type,
                &title,
                &context,
            )
            .await
            .map(|(dispatch_id, _, _)| dispatch_id)
            .map_err(|error| format!("dispatch creation failed: {error}"))
        })?;
        let dispatch = on_pg(pool, move |bridge_pool| async move {
            crate::dispatch::query_dispatch_row_pg(&bridge_pool, &dispatch_id)
                .await
                .map_err(|error| format!("dispatch query failed: {error}"))
        })?;
        action["dispatch_id"] = dispatch["id"].clone();
        Ok(action)
    }
}
