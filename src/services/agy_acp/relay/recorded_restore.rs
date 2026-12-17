use super::{Driver, RecordedObserver, Value, protocol, rpc, session_files, wire};
use crate::services::agy_acp::support::{advertises_resume, session_missing};

pub(super) fn confirm(reply: &Value, selector: &str) -> Result<(), String> {
    protocol::parse_resume(reply)?;
    if reply
        .get("sessionId")
        .is_some_and(|id| id.as_str() != Some(selector))
    {
        return Err("agy restored a different recorded selector".into());
    }
    Ok(())
}

pub(super) fn rejected(
    method: &str,
    error: &rpc::RpcError,
    selector: &str,
    version: Option<&str>,
) -> bool {
    error.exact
        && (session_missing(method, error.code, version)
            || (error.code == -32603
                && error.message.trim()
                    == format!(
                        "Failed to read session {selector}; retry, or load it with session/load"
                    )))
}

pub(super) async fn open(
    driver: &mut Driver<'_>,
    observer: &mut impl RecordedObserver,
    selector: Option<&str>,
    init: &Value,
    version: Option<&str>,
    cwd: &str,
    append: Option<&str>,
) -> Result<(String, Value, bool), String> {
    if let Some(old) = selector {
        if !session_files::is_native_session_id(old) {
            return Err("agy recorded resume selector is invalid".into());
        }
        let load = init
            .pointer("/agentCapabilities/loadSession")
            .and_then(Value::as_bool)
            == Some(true);
        let methods = [
            load.then_some("session/load"),
            advertises_resume(init).then_some("session/resume"),
        ];
        'attach: for method in methods.into_iter().flatten() {
            for attempt in 0..2 {
                let params = protocol::resume_session_params(old, cwd, append);
                let error = match driver.call_reply(method, params).await? {
                    Ok(reply) => {
                        confirm(&reply, old)?;
                        return Ok((old.to_owned(), reply, false));
                    }
                    Err(error) => error,
                };
                if rejected(method, &error, old, version) {
                    observer.reject_selector(old).await?;
                    break 'attach;
                }
                if error.exact {
                    if error.code == rpc::METHOD_NOT_FOUND {
                        continue 'attach;
                    }
                    if error.code == -32603 {
                        if attempt == 0 {
                            continue;
                        }
                        break 'attach;
                    }
                }
                return Err(rpc::rpc_message(&error, method));
            }
        }
    }
    let reply = driver
        .call("session/new", wire::new_session_params(cwd, append))
        .await?;
    let id = wire::parse_session_id(&reply)?;
    if selector == Some(id.as_str()) {
        return Err("agy fresh session returned the rejected selector".into());
    }
    Ok((id, reply, selector.is_some()))
}
