use super::*;
use crate::domain::provider::ProviderKind;
use crate::services::discord::router::HeadlessTurnStartError;
use std::future::ready;

#[tokio::test(start_paused = true)]
async fn busy_seed_retries_once_then_reports_busy() {
    use HeadlessTurnStartError::{Conflict, Internal, InvalidTarget};
    use RestartSeedStatus::{Busy, Failed, RetryFailed, Started};

    let busy = || Err(Conflict("busy".into()));
    let launch = Internal("launch refused".into());
    let internal = Internal("internal".into());
    let target = InvalidTarget("target".into());
    for (case, submissions, expected, notice) in [
        (
            "busy",
            vec![busy(), busy()],
            Busy,
            Some("1회 재시도 후에도"),
        ),
        ("accepted", vec![Ok(())], Started, Some("시작됐습니다")),
        ("retry accepted", vec![busy(), Ok(())], Started, None),
        (
            "retry failed",
            vec![busy(), Err(launch.clone())],
            RetryFailed("내부 오류가 발생했어요. 잠시 후 다시 시도해 주세요.".into()),
            None,
        ),
        (
            "internal",
            vec![Err(internal.clone())],
            Failed("내부 오류가 발생했어요. 잠시 후 다시 시도해 주세요.".into()),
            None,
        ),
        (
            "invalid target",
            vec![Err(target.clone())],
            Failed("대상 채널을 확인해 주세요.".into()),
            None,
        ),
    ] {
        let mut submissions = submissions.into_iter();
        let status = retry_restart_seed(|| ready(submissions.next().expect(case))).await;
        assert!(
            submissions.next().is_none(),
            "not all submissions made for {case}"
        );
        assert_eq!(status, expected, "{case}");
        if let Some(notice) = notice {
            assert!(restart_seed_note(&status).contains(notice), "{case}");
        }
        if case == "retry failed" {
            let response = build_restart_response(
                &ProviderKind::Claude,
                &RestartAction::NoActiveSession,
                &status,
            );
            assert!(
                response.contains("1회 재시도 후 실패: 내부 오류")
                    && !response.contains("launch refused"),
                "{response}"
            );
            assert!(!response.contains("세션 재시작됨"), "{response}");
        }
    }
}
