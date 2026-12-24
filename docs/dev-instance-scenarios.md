# 시험 인스턴스 시나리오 목록

착지 묶음 head를 확인할 때 시험 인스턴스에서 돌리는 시나리오다. 인스턴스 기동·정리 절차는
`docs/dev-instance.md`를 따른다(`scripts/dev-instance.sh up` → 시나리오 → `down`).
시나리오마다 보고서에 `DEV_VERIFY <key> <head 앞 10자> OBSERVED in=<입력 msg id> out=<응답 msg id>`
한 줄을 쓴다. 인스턴스가 뜨지 않으면 `DEV_INSTANCE_DOWN <key> <사유>`를 쓴다.

새 행은 배포 뒤 확인에서 실패한 사례가 나올 때마다 하나씩 더한다. 추가 계기 열에 그 사례를 적는다.

| 시나리오 | 명령 | OBSERVED 판정 | 추가 계기 |
| --- | --- | --- | --- |
| Claude 셀 driver 턴 1회 | `python3 -m scripts.dev_instance.driver --instance <uuid> --provider claude` | 출력 JSON `status`가 `OBSERVED`이고 종료 코드 0. `UNEVALUABLE(*)`는 실패로 센다 | #8894: 빈 tmux server의 `has-session` `no current target`을 probe 실패로 읽어 턴이 `pane_unobserved`로 거절됐다(driver `UNEVALUABLE(admission)`) |
| E-50 `/clear` | 시험 인스턴스에서 돌리지 않는다 — `scripts/e2e/run_tui_relay.py`의 `cell_default_agent`가 운영 E2E agent `adk-claude-tui-e2e`를 가리킨다. 운영 배포 뒤 post-deploy smoke 전용 | 묶음 head 확인은 Claude 셀 driver 턴 1회 행으로 한다 | `/clear` 뒤 세션 교체·첫 턴 전달이 배포 뒤 확인 대상(`tests/e2e/tui_relay/scenarios/E-50-claude-clear-and-turns.yaml`) |
| agy 비홈 보관 → 홈 복귀 | 전용 `agy-acp` 프로필에 `features.preferred_node="test-home"`, `capacity_aware=true`를 선언하고 아래 네 단계를 실행 | 마지막 단계에서만 같은 대화의 원래 입력 ID·ACP 완료·봇 답 1건이 `OBSERVED` | #10203 |

`up --resources` 한 번의 admission과 stdin을 유지한다. `python3 -m scripts.dev_instance.driver --instance <uuid> --provider agy --home-phase <단계>`를 `baseline → post → release → verify` 순서로 사용한다. baseline·release에서 반환한 JSON의 `frame` 객체만 각각 한 줄로 같은 up의 stdin에 전달한다. 단계별로 같은 keeper·DB가 유지되며 별도 up은 기존 데이터를 인수하지 않는다.
`post`의 `SUBMITTED`는 발송만 뜻한다. `release`의 `HELD`는 비홈 게이트웨이의 보류 기록이며, 확인이 늦으면 같은 단계를 다시 조회해도 글을 다시 보내지 않는다. 인증된 시험 command 봇과 선언된 채널 하나만 사용한다.
