use crate::services::stale_turn_reconciler::{maintain_policy_sessions, policy_io::PolicyPg};
use rquickjs::{Ctx, Function, Object, Result as JsResult};
use serde_json::json;
use sqlx::PgPool;

mod host_repair;

const UNAVAILABLE: &str = "postgres backend is required for agentdesk.timeouts";

pub(super) fn register_timeouts_ops<'js>(ctx: &Ctx<'js>, pg_pool: Option<PgPool>) -> JsResult<()> {
    let ad: Object<'js> = ctx.globals().get("agentdesk")?;
    let obj = Object::new(ctx.clone())?;

    let pg_maintenance = pg_pool.clone();
    obj.set(
        "__maintainStaleSessionsRaw",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> String {
            let Some(pool) = pg_maintenance.as_ref() else {
                return json!({"error": UNAVAILABLE}).to_string();
            };
            let js = PolicyIo { ctx };
            let mut io = PolicyPg {
                pool,
                observe: &|key| js.projected("timeouts", "observeSessionHost", (key,)),
                inflights: &|| {
                    Ok(js
                        .projected("inflight", "list", ())?
                        .as_array()
                        .cloned()
                        .unwrap_or_default())
                },
                delete: &|key| js.call("kv", "delete", (key,)),
                log: &|level, message| js.call("log", level, (message,)),
            };
            match maintain_policy_sessions(&mut io) {
                Ok(()) => json!({"ok": true}).to_string(),
                Err(error) => json!({"error": error}).to_string(),
            }
        })?,
    )?;

    let pg_observe = pg_pool.clone();
    obj.set(
        "__observeSessionHostRaw",
        Function::new(ctx.clone(), move |session_key: String| -> String {
            host_repair::observe_session_host_raw(pg_observe.as_ref(), &session_key)
        })?,
    )?;

    ad.set("timeouts", obj)?;
    super::exec_ops::register_session_command_ops(ctx, pg_pool)?;

    ctx.eval::<(), _>(
        r#"
        (function() {
            function unwrap(result) {
                if (result.error) throw new Error(result.error);
                return result;
            }
            agentdesk.timeouts.maintainStaleSessions = function() {
                return unwrap(JSON.parse(agentdesk.timeouts.__maintainStaleSessionsRaw()));
            };
            agentdesk.timeouts.observeSessionHost = function(sessionKey) {
                return unwrap(JSON.parse(agentdesk.timeouts.__observeSessionHostRaw(sessionKey || "")));
            };
        })();
        "#,
    )?;

    Ok(())
}

struct PolicyIo<'js> {
    ctx: Ctx<'js>,
}

impl<'js> PolicyIo<'js> {
    // Keep the existing JS JSON projection, including its number representation.
    fn projected<A: rquickjs::function::IntoArgs<'js>>(
        &self,
        object: &str,
        method: &str,
        args: A,
    ) -> Result<serde_json::Value, String> {
        let value: rquickjs::Value = self.call(object, method, args)?;
        let raw = self
            .ctx
            .json_stringify(value)
            .map_err(|error| error.to_string())?;
        match raw {
            Some(raw) => policy_result(&raw.to_string().map_err(|error| error.to_string())?),
            None => Ok(serde_json::Value::Null),
        }
    }

    fn call<A: rquickjs::function::IntoArgs<'js>, R: rquickjs::FromJs<'js>>(
        &self,
        object: &str,
        method: &str,
        args: A,
    ) -> Result<R, String> {
        let result = (|| -> JsResult<R> {
            let ad: Object = self.ctx.globals().get("agentdesk")?;
            let object: Object = ad.get(object)?;
            let function: Function = object.get(method)?;
            function.call(args)
        })();
        result.map_err(|error| {
            if matches!(error, rquickjs::Error::Exception) {
                let thrown = self.ctx.catch();
                let text: JsResult<String> = self
                    .ctx
                    .globals()
                    .get::<_, Function>("String")
                    .and_then(|string| string.call((thrown,)));
                text.unwrap_or_else(|_| "Error: unknown".to_string())
            } else {
                error.to_string()
            }
        })
    }
}

fn policy_result(raw: &str) -> Result<serde_json::Value, String> {
    let value: serde_json::Value = serde_json::from_str(raw).map_err(|error| error.to_string())?;
    if let Some(error) = value["error"].as_str().filter(|error| !error.is_empty()) {
        return Err(error.to_string());
    }
    Ok(value)
}
