use chrono::Utc;

use super::RoutineRecord;

pub fn routine_with_thread(
    execution_strategy: &str,
    discord_thread_id: Option<&str>,
) -> RoutineRecord {
    RoutineRecord {
        description: None,
        is_test: false,
        id: "routine-1".to_string(),
        agent_id: Some("agent-1".to_string()),
        fallback_agent_id: None,
        max_retries: 0,
        script_ref: Some("script".to_string()),
        name: "Routine".to_string(),
        status: "enabled".to_string(),
        execution_strategy: execution_strategy.to_string(),
        post_prompt: true,
        source_message_url: None,
        schedule: None,
        user_stopped_until: None,
        next_due_at: None,
        last_run_at: None,
        last_result: None,
        checkpoint: None,
        discord_thread_id: discord_thread_id.map(ToOwned::to_owned),
        resume_channel_id: None,
        requester_thread_id: None,
        execution_mode: None,
        timeout_secs: None,
        in_flight_run_id: None,
        pause_reason: None,
        wake_on_check: false,
        one_shot: false,
        expires_at: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use anyhow::Result;
    use futures::future::BoxFuture;

    use crate::services::routines::discord_port::{
        RoutineBotHttpResult, RoutineInputTarget, RoutineNotice, RoutineTurnStartOutcome,
        RoutineTurnStartRequest,
    };

    use super::super::{
        RoutineBotHttpPort, resolve_available_log_bot, resolve_routine_thread_http,
        routine_log_bot_candidates,
    };

    #[tokio::test]
    async fn bot_http_port_preserves_thread_and_log_fallbacks() {
        struct NotifyOnly(std::sync::Mutex<Vec<String>>);

        impl RoutineBotHttpPort for NotifyOnly {
            fn input_target<'a>(
                &'a self,
                _: &'a str,
                _: u64,
                _: bool,
            ) -> BoxFuture<'a, Result<RoutineInputTarget>> {
                panic!("log fallback must not resolve a routine input target")
            }

            fn post_notice<'a>(
                &'a self,
                _: &'a RoutineInputTarget,
                _: u64,
                _: RoutineNotice,
            ) -> BoxFuture<'a, Result<u64>> {
                panic!("log fallback must not post a routine input notice")
            }

            fn start_agent_turn<'a>(
                &'a self,
                _: &'a RoutineInputTarget,
                _: RoutineTurnStartRequest,
            ) -> BoxFuture<'a, Result<RoutineTurnStartOutcome>> {
                panic!("log fallback must not start an agent turn")
            }

            fn resolve<'a>(
                &'a self,
                bot: &'a str,
                _channel: u64,
            ) -> BoxFuture<'a, RoutineBotHttpResult> {
                Box::pin(async move {
                    self.0.lock().unwrap().push(bot.to_string());
                    if bot == "notify" {
                        Ok(RoutineInputTarget::new(
                            Arc::new(()),
                            |_, _, _, _| panic!("no thread creation expected"),
                            |_| panic!("no parent read expected"),
                            |_, _| panic!("no thread edit expected"),
                            |_| panic!("no category check expected"),
                            |_, _| panic!("no notice expected"),
                        ))
                    } else {
                        Err(("400 Bad Request", "unknown bot".to_string()))
                    }
                })
            }
        }

        let bot_http = NotifyOnly(Default::default());
        let candidates = routine_log_bot_candidates(Some("codex"), Some("maker"));
        assert_eq!(
            resolve_available_log_bot(None, &candidates, 101)
                .await
                .unwrap(),
            "codex"
        );
        assert_eq!(
            resolve_available_log_bot(None, &[], 101).await.unwrap_err(),
            "no routine discord log bot candidates"
        );
        assert!(bot_http.0.lock().unwrap().is_empty());

        assert_eq!(
            resolve_available_log_bot(Some(&bot_http), &candidates, 101)
                .await
                .unwrap(),
            "notify"
        );
        assert_eq!(*bot_http.0.lock().unwrap(), ["codex", "maker", "notify"]);

        bot_http.0.lock().unwrap().clear();
        let thread_http = resolve_routine_thread_http(&bot_http, "codex", "codex", 101)
            .await
            .unwrap();
        assert_eq!(thread_http.bot, "notify");
        assert_eq!(*bot_http.0.lock().unwrap(), ["codex", "notify"]);

        let error = resolve_available_log_bot(Some(&bot_http), &candidates[..2], 101)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            "no routine discord log bot available (codex: 400 Bad Request unknown bot; maker: 400 Bad Request unknown bot)"
        );
    }
}
