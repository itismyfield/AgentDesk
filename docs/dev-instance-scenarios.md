# 시험 인스턴스 시나리오 목록

착지 묶음 head를 확인할 때 시험 인스턴스에서 돌리는 시나리오다. 인스턴스 기동·정리 절차는
`docs/dev-instance.md`를 따른다(`scripts/dev-instance.sh up` → 시나리오 → `down`).
시나리오마다 보고서에 `DEV_VERIFY <key> <head 앞 10자> OBSERVED in=<입력 msg id> out=<응답 msg id>`
한 줄을 쓴다. 인스턴스가 뜨지 않으면 `DEV_INSTANCE_DOWN <key> <사유>`를 쓴다.

새 행은 배포 뒤 확인에서 실패한 사례가 나올 때마다 하나씩 더한다. 추가 계기 열에 그 사례를 적는다.

| 시나리오 | 명령 | OBSERVED 판정 | 추가 계기 |
| --- | --- | --- | --- |
| Claude 셀 driver 턴 1회 | `python3 -m scripts.dev_instance.driver --instance <uuid> --provider claude` | 출력 JSON `status`가 `OBSERVED`이고 종료 코드 0. `UNEVALUABLE(*)`는 실패로 센다 | #8894: 빈 tmux server의 `has-session` `no current target`을 probe 실패로 읽어 턴이 `pane_unobserved`로 거절됐다(driver `UNEVALUABLE(admission)`) |
| E-50 `/clear` | `CLAUDE_CONFIG_DIR=<manifest claude_login.config_dir> python3 scripts/e2e/run_tui_relay.py --cell claude-tui --base-url http://127.0.0.1:<manifest api.port> --channel-id <claude 시험 채널> --queue-runtime-root <instance root>/runtime --scenarios tests/e2e/tui_relay/scenarios --filter E-50 --no-reset-before-each --run-id <고유> --output <고유>` 뒤 `python3 scripts/e2e/post_deploy_turn_smoke.py judge --config <instance root>/config/agentdesk.yaml --run-id <같은 run id> --report <output>/report.claude-tui.json --scenarios tests/e2e/tui_relay/scenarios --scenario E-50 --cell claude-tui --channel-id <claude 시험 채널> --driver-rc <run_tui_relay 종료 코드> --log-excerpt <E-50 실행 구간의 <instance root>/logs/dcserver.stdout.log 발췌>` | judge 출력 `result=pass`와 종료 코드 0. T1·T2·AFTER_CLEAR 표식이 각각 정확히 한 번, clear 뒤 새 native 세션. 시험 인스턴스는 Herdr 채널 바인딩이 없으므로 `claude-herdr` 셀은 쓰지 않는다. 지금 하네스는 agent `adk-claude-tui-e2e`와 기본 socket의 `AgentDesk-*` tmux 이름을 고정하므로 시험 인스턴스(agent `claude`, 전용 socket의 `AdkTest-<uuid>`)에서는 실행하지 않는다 — 하네스가 인스턴스 이름을 받을 때까지 `DEV_INSTANCE_DOWN E-50 harness-fixed-names` | `/clear` 뒤 세션 교체·첫 턴 전달이 배포 뒤 확인 대상(`tests/e2e/tui_relay/scenarios/E-50-claude-clear-and-turns.yaml`) |
