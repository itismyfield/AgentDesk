# 시험 인스턴스 시나리오 목록

착지 묶음 head를 확인할 때 시험 인스턴스에서 돌리는 시나리오다. 인스턴스 기동·정리 절차는
`docs/dev-instance.md`를 따른다(`scripts/dev-instance.sh up` → 시나리오 → `down`).
시나리오마다 보고서에 `DEV_VERIFY <key> <head 앞 10자> OBSERVED in=<입력 msg id> out=<응답 msg id>`
한 줄을 쓴다. 인스턴스가 뜨지 않으면 `DEV_INSTANCE_DOWN <key> <사유>`를 쓴다.

새 행은 배포 뒤 확인에서 실패한 사례가 나올 때마다 하나씩 더한다. 추가 계기 열에 그 사례를 적는다.

| 시나리오 | 명령 | OBSERVED 판정 | 추가 계기 |
| --- | --- | --- | --- |
| Claude 셀 driver 턴 1회 | `python3 -m scripts.dev_instance.driver --instance <uuid> --provider claude` | 출력 JSON `status`가 `OBSERVED`이고 종료 코드 0. `UNEVALUABLE(*)`는 실패로 센다 | #8894: 빈 tmux server의 `has-session` `no current target`을 probe 실패로 읽어 턴이 `pane_unobserved`로 거절됐다(driver `UNEVALUABLE(admission)`) |
| E-50 `/clear` | 시험 인스턴스에서 돌리지 않고 운영 셀에 시험 메시지를 보내지 않는다 — `scripts/e2e/run_tui_relay.py`의 `cell_default_agent`가 운영 E2E agent `adk-claude-tui-e2e`를 가리키므로 운영 배포 뒤 `scripts/e2e/post_deploy_smoke.sh` 전용이다. 준비 기한(`POST_DEPLOY_SMOKE_GATEWAY_READY_S`, 기본 120초)은 초기 `/api/health`·`/api/health/detail` 점검, `run_tui_relay.py --health-ready-deadline-s <초>`, `post_deploy_turn_smoke.py preflight --deadline-s <초>`, `cell-reset --deadline-s <초>`에 전달한다. 옵션 확인은 `python3 scripts/e2e/run_tui_relay.py --help`와 `python3 scripts/e2e/post_deploy_turn_smoke.py preflight --help`로 한다 | 묶음 head 확인은 Claude 셀 driver 턴 1회 행으로 한다. 배포 전용 스모크에서 일시적 HTTP 503이 기한 내 200으로 회복하면 실패 0건·정상 200 본문으로 진행하고, 기한 초과 지속 503은 초기 API 점검에서 1회 `FAIL`(지속 시간·시도 수 표시) 및 `preflight` `rc=2`(미준비)로 구분하며, 500 등 비-503은 재시도 없이 즉시 실패한다 | `/clear` 뒤 세션 교체·첫 턴 전달(`tests/e2e/tui_relay/scenarios/E-50-claude-clear-and-turns.yaml`)과 #10158 배포 직후 일시적 HTTP 503(`db_slow`) 거짓 실패 방지 |
