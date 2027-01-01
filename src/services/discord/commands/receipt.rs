use super::super::a2ui::command::reply;
use super::super::{Error, formatting::Context};
use crate::receipt;
use crate::services::chat::prompt::text_trim::command_reason;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, poise::ChoiceParameter)]
enum UsagePeriod {
    #[default]
    #[name = "한도 기간"]
    Ratelimit,
    #[name = "최근 30일"]
    Month,
}

#[doc = "토큰 사용량과 한도를 확인합니다"]
#[poise::command(slash_command, rename = "usage")]
pub(in crate::services::chat) async fn cmd_usage(
    ctx: Context<'_>,
    #[description = "집계 기간 · 한도 기간 또는 최근 30일"] period: Option<UsagePeriod>,
) -> Result<(), Error> {
    authorize_command!(ctx, "/usage");

    ctx.defer().await?;

    let now = chrono::Utc::now();
    let (start, label) = match period.unwrap_or_default() {
        UsagePeriod::Month => (now - chrono::Duration::days(30), "최근 30일"),
        UsagePeriod::Ratelimit => {
            let window_start = match ctx.data().shared.pg_pool.as_ref() {
                Some(pg_pool) => receipt::ratelimit_window_start_pg(pg_pool).await,
                None => None,
            };
            (
                window_start.unwrap_or_else(|| now - chrono::Duration::days(7)),
                if window_start.is_some() {
                    "현재 한도 기간"
                } else {
                    "최근 7일 · 한도 기간 확인 불가"
                },
            )
        }
    };

    let label_owned = label.to_string();
    let data = tokio::task::spawn_blocking(move || receipt::collect(start, now, &label_owned))
        .await
        .map_err(|e| format!("사용량을 집계하지 못했어요. {}", command_reason(e)))?;

    reply(ctx, &build_usage_report(&data), None, vec![]).await?;
    Ok(())
}

fn receipt_fmt_cost(c: f64) -> String {
    if c >= 1.0 {
        format!("${:.2}", c)
    } else {
        format!("${:.4}", c)
    }
}

fn usage_fmt_tokens(tokens: u64) -> String {
    let value = tokens as f64;
    if tokens >= 1_000_000 {
        format!("{:.2}M", value / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}K", value / 1_000.0)
    } else {
        tokens.to_string()
    }
}

fn build_usage_report(data: &receipt::ReceiptData) -> String {
    let total_tokens: u64 = data.models.iter().map(|model| model.total_tokens).sum();
    let priced = data
        .models
        .iter()
        .filter(|model| model.cost.is_some())
        .count();
    let estimated = if priced == 0 && !data.models.is_empty() {
        "예상 비용 · 가격 미공개".to_owned()
    } else {
        let note = if priced < data.models.len() {
            " (가격 미공개 모델 제외)"
        } else {
            ""
        };
        format!(
            "예상 비용 {}{note} · 캐시 절감액 {}",
            receipt_fmt_cost(data.total),
            receipt_fmt_cost(data.cache_discount)
        )
    };
    let mut lines = vec![
        format!(
            "## 사용량 · {}\n{} ~ {}",
            data.period_label, data.period_start, data.period_end
        ),
        format!(
            "**{} 토큰** · 글 {}개 · 세션 {}개",
            usage_fmt_tokens(total_tokens),
            data.stats.total_messages,
            data.stats.total_sessions
        ),
        estimated,
    ];

    if !data.providers.is_empty() {
        lines.push("**AI별 사용량**".to_string());
        for provider in data.providers.iter() {
            lines.push(format!(
                "- {}: {} 토큰 ({:.1}%)",
                provider.provider,
                usage_fmt_tokens(provider.tokens),
                provider.percentage
            ));
        }
    }

    if !data.models.is_empty() {
        lines.push("**모델별 사용량**".to_string());
        for model in data.models.iter() {
            lines.push(format!(
                "- {} ({}): {} 토큰, {}",
                model.display_name,
                model.provider,
                usage_fmt_tokens(model.total_tokens),
                model
                    .cost
                    .map_or_else(|| "가격 미공개".to_string(), receipt_fmt_cost)
            ));
        }
    }

    lines.join("\n")
}

#[cfg(test)]
#[path = "receipt/tests"]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn usage_period_choices_are_korean_and_answer_for_the_same_periods() {
        use crate::domain::ids::{ChannelId, UserId};
        use crate::services::chat::actions::cancel_backstop_tests::{
            ActionTransport, invoke_real_slash_action_with_options,
        };
        use crate::services::chat::actions::registration::slash_commands;
        use crate::services::chat::terminal::relay_e2e::discord_mock;
        use serde_json::json;

        let usage = || {
            let mut commands = slash_commands().into_iter();
            commands.find(|command| command.name == "usage").unwrap()
        };
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _home = root.set_value("HOME", root.path().to_str().unwrap());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let shared =
                crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
                    None,
                );
            shared.settings.write().await.owner_user_id = Some(42);
            let data = crate::services::chat::Data {
                shared,
                token: "test-token".into(),
                provider: crate::domain::provider::ProviderKind::Claude,
            };
            let choice = |index: u8| json!([{"name": "period", "type": 4, "value": index}]);
            for (options, period) in [
                (json!([]), "최근 7일 · 한도 기간 확인 불가"),
                (choice(0), "최근 7일 · 한도 기간 확인 불가"),
                (choice(1), "최근 30일"),
            ] {
                let api = ActionTransport::new(discord_mock::DiscordMockState::new()).await;
                let channel = ChannelId::new(discord_mock::CHANNEL_ID);
                let author = UserId::new(42);
                assert!(
                    invoke_real_slash_action_with_options(
                        &api.ctx,
                        &data,
                        channel,
                        author,
                        usage(),
                        "usage",
                        options,
                    )
                    .await
                );
                let answer = api.followup_contents().join("\n");
                let heading = format!("## 사용량 · {period}\n");
                assert!(
                    answer.starts_with(&heading),
                    "{heading} missing in {answer}"
                );
            }
        });
        let command = usage();
        let choices = command.parameters[0].choices.iter();
        let names: Vec<&str> = choices.map(|choice| choice.name.as_ref()).collect();
        assert_eq!(names, ["한도 기간", "최근 30일"]);
    }

    #[test]
    fn usage_report_shows_antigravity_tokens_as_unpriced_instead_of_free() {
        let home = tempfile::tempdir().unwrap();
        let logs = home
            .path()
            .join(".gemini/antigravity-acp/brain/a/.system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(
            logs.join("transcript.jsonl"),
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-10-04T00:00:01Z","model":"gemini-4-neon-high","input_tokens":1200,"cache_read_tokens":0,"output_tokens":300}"#,
        )
        .unwrap();
        let data = receipt::collect_from_home(
            home.path(),
            "2026-10-01T00:00:00Z".parse().unwrap(),
            "2026-10-30T00:00:00Z".parse().unwrap(),
            "최근 30일",
        );

        let report = build_usage_report(&data);
        for line in [
            "예상 비용 · 가격 미공개",
            "- Antigravity: 1.5K 토큰 (100.0%)",
            "- Gemini 4 Neon High (Antigravity): 1.5K 토큰, 가격 미공개",
        ] {
            assert!(report.contains(line), "{line} missing in {report}");
        }
    }
}
