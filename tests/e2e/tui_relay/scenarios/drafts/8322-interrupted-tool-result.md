# 초안: #8322 중단 자리표시 뒤 실제 결과가 와도 tui_o writer가 멈추지 않는다

상태: **E-8322로 승격**. 실행 정본은 [상위 YAML](../8322-interrupted-tool-result.yaml)이다.
이 문서는 이전 관측과 승격 근거를 보존한다. 수정 배포 전 라이브 실행은 시험 셀 writer를
SchemaBlocked로 정지시킬 수 있어 금지한다. 승격 자체는 라이브 통과 증거가 아니다.

## 재현할 transcript 모양

Claude Code가 같은 `tool_use_id`에 `tool_result`를 두 번 쓴다.

1. 세션이 끝날 때 남는 자리표시: `[Tool call interrupted: the session ended before this call's result was recorded…]`
2. 세션 재개 뒤 같은 호출의 실제 결과(예: `Exit code 137 …`)

첫 결과는 ledger에 excluded(`tool_result_internal`)로만 남고 게시되지 않는다. 운영 관측(11-22 09:54 KST,
900000000000008322)에서는 두 번째 결과가 `SealOutcome::Conflict` → `WriterAlarm::SchemaBlocked`로 이어져
writer가 약 20초 간격으로 다시 멈췄다.

## 초안 절차 기록

- 셀: Claude TUI O 채널 시험 셀(canary 셀 제외). `isolation: required`, `destructive: true`.
- 1. Discord 입력에 `[E2E:E8322:{run_id}:START]`를 넣고 긴 Bash 호출을 시킨다: `python3 -c "import time; time.sleep(60); print('E8322_DONE')"`,
  끝나면 `[E2E:E8322:{run_id}:BODY]` 한 줄.
- 2. Bash가 도는 동안 해당 Claude 프로세스만 종료한다. 승격 YAML은 격리 및 소유 증거를 확인하는
  `kill_tui_process`를 호출하고, dcserver를 재시작하지 않는다.
- 3. 같은 세션을 재개시켜(같은 채널의 다음 Discord 입력) transcript에 실제 결과가 같은 `tool_use_id`로 붙게 한다.
  두 결과가 모두 기록됐는지 transcript에서 확인하지 못하면 UNEVALUABLE로 남긴다.
- 4. 재개 뒤 짧은 턴 `[E2E:E8322:{run_id}:AFTER]`를 보낸다.

전사 증거는 격리 시험 셀의 API와 채널을 지정해 확인한다.

```bash
python3 -m scripts.e2e.tui_relay.source_compare --interrupted-tool-result-witness \
  --api-base "$E2E_BASE_URL" --channel-id "$CHANNEL_ID" --run-id "$RUN_ID"
```

`WITNESSED`(종료 코드 0)는 두 결과가 기록됐다는 전사 증거다. 출력에 1부터 시작하는 JSONL 행 번호를 남긴다.
`UNEVALUABLE`의 종료 코드는 1이다. 시나리오 판정에는 아래 조건을 별도로 확인한다.

## 판정

- `/api/health/detail`의 `tui_o_writer_readiness`가 대상 채널에서 `accepts: true`, `hold_reason: null`로 돌아온다.
- dcserver 로그에 대상 채널의 `SchemaBlocked`·"writer actor stopped"가 0건이다.
- `[E2E:E8322:{run_id}:AFTER]`가 provider 본문으로 정확히 한 번 게시된다.
- 게시된 단위(도구 카드·본문)의 내용 변경은 여전히 막힌다는 점은 이 라이브 시나리오가 아니라 #8322의 단위 시험이 지킨다.

## 실제 실행 조건

- #8322 수정 배포, 시험 셀 writer 준비 상태 확인.
- 비canary Claude Herdr 시험 셀과 유효한 lease, `--filter E-8322` 단독 선택 및 파괴 단계 옵트인.
- continuous manifest에는 수동 실행으로만 기록하고 정기 실행과 배포 스모크에는 포함하지 않는다.
