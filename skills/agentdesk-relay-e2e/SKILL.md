---
name: agentdesk-relay-e2e
description: AgentDesk Discord 릴레이에서 TUI·pipe 입력, 응답 전달, 대기열과 세션 복구를 E2E 시나리오로 확인한다.
---

# Discord 릴레이 E2E

저장소 루트에서 실행한다. 대상 인스턴스의 `config/agentdesk.yaml`에 설정된 **전용 E2E 채널**을 사용한다. 운영 채널이나 현재 작업 중인 워커의 채널을 사용하지 않는다. 필요한 경우 `GET /api/docs`와 인증된 `GET /api/health/detail`로 대상 환경과 mailbox 상태를 확인한다.

## 셀과 매트릭스 선택

단일 셀의 기본 smoke 예시:

```bash
python3 scripts/e2e/run_tui_relay.py \
  --cell "${E2E_CELL:?}" --channel-id "${E2E_CHANNEL_ID:?}" \
  --base-url "${AGENTDESK_API_URL:-http://127.0.0.1:8791}" \
  --queue-runtime-root "${AGENTDESK_ROOT_DIR:?}/runtime" \
  --filter E-1 --no-reset-before-each --required-coverage-class live
```

- 드라이버 셀: `claude-pipe`, `codex-pipe`, `claude-herdr`, `codex-herdr`. Herdr은 셀별 endpoint(`--herdr-endpoint`)와 준비 조건이 추가되며 위 예시를 그대로 실행하지 않는다. 별도 격리 Antigravity 검증은 `docs/design/i8297/agy-e2e.md`를 따른다.
- 여러 셀은 `scripts/e2e/run_multi_provider_matrix.py`로 실행한다. `--config`에 전용 인스턴스 설정을 넘기고 `--base-url`과 `--queue-runtime-root`를 같은 인스턴스로 맞춘다. 기본 매트릭스는 네 셀을 모두 돌리므로 `--herdr-endpoint`도 넘긴다. 설치 환경에 오케스트레이터 채널이 설정돼 있으면 `docs/e2e/multi-provider-e2e.md`의 오케스트레이터 절차를 사용할 수 있다.
- 첫 검증에는 `--dry-run`으로 시나리오 선택을 확인한다. 실제 실행은 전용 셀의 유휴 상태를 확인한 뒤 한다. 초기화가 필요한 시나리오는 `--no-reset-before-each`를 빼기 전에 초기화 범위를 확인한다. 재시작·취소·세션 초기화 시나리오는 격리 환경과 명시적 승인이 없으면 실행하지 않는다.

## 실패를 분리하는 순서

1. 셀·시나리오·marker와 실제 Discord 응답 여부를 기록한다.
2. Discord 입출력 → 채널 큐 → Herdr·pipe 입력 → provider transcript → 최종 전송·편집 순으로 최초 실패 지점을 찾는다. 필요하면 `relay-gap-diagnose`를 사용한다.
3. pipe/fifo 래퍼를 검증하는 경우 실제 래퍼의 `--input-mode pipe` 또는 `--input-mode fifo`와 입력 도달을 확인한다. `ProcessBackend`나 pane 모양만으로 래퍼 사용을 판단하지 않는다. 최종 응답과 mailbox의 idle·큐 비움까지 확인한다.

보고: 실행한 셀/시나리오, pass/fail/skip 및 known gap, `report.<cell>.json` 또는 `matrix.json` 경로를 적는다. dry-run과 fixture 결과를 live 성공으로 세지 않는다. 결과를 공유하기 전 채널 ID와 로그를 가린다. 같은 실패가 반복되면 최초 실패 단계에 좁은 회귀 검증을 추가한다. API 문서 계약이 누락됐으면 `docs/source-of-truth.md`의 `API_FRICTION` 형식으로 남긴다.

저장소 대조: `scripts/e2e/run_tui_relay.py`, `scripts/e2e/run_multi_provider_matrix.py`, `docs/e2e/multi-provider-e2e.md`, `src/server/routes/domains/runtime.rs`.
