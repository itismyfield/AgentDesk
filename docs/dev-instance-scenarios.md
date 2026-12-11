# 시험 인스턴스 시나리오 목록

착지 묶음 head를 확인할 때 시험 인스턴스에서 돌리는 시나리오다. 인스턴스 기동·정리 절차는
`docs/dev-instance.md`를 따른다(`scripts/dev-instance.sh up` → 시나리오 → `down`).
시나리오마다 보고서에 `DEV_VERIFY <key> <head 앞 10자> OBSERVED in=<입력 msg id> out=<응답 msg id>`
한 줄을 쓴다. 인스턴스가 뜨지 않으면 `DEV_INSTANCE_DOWN <key> <사유>`를 쓴다.

새 행은 배포 뒤 확인에서 실패한 사례가 나올 때마다 하나씩 더한다. 추가 계기 열에 그 사례를 적는다.

| 시나리오 | 명령 | OBSERVED 판정 | 추가 계기 |
| --- | --- | --- | --- |
| Claude 셀 driver 턴 1회 | `python3 -m scripts.dev_instance.driver --instance <uuid> --provider claude` | 출력 JSON `status`가 `OBSERVED`이고 종료 코드 0. `UNEVALUABLE(*)`는 실패로 센다 | #8894: 빈 tmux server의 `has-session` `no current target`을 probe 실패로 읽어 턴이 `pane_unobserved`로 거절됐다(driver `UNEVALUABLE(admission)`) |
| E-50 `/clear` | 시험 인스턴스에서 실행 불가 — `scripts/e2e/run_tui_relay.py:477`·`:480`·`:1276`·`:3850`이 agent `adk-claude-tui-e2e`와 기본 socket의 `AgentDesk-*` tmux 이름을 고정한다. 운영 배포 뒤 post-deploy smoke 전용 | 묶음 head 확인은 Claude 셀 driver 턴 1회 행으로 한다 | `/clear` 뒤 세션 교체·첫 턴 전달이 배포 뒤 확인 대상(`tests/e2e/tui_relay/scenarios/E-50-claude-clear-and-turns.yaml`) |
