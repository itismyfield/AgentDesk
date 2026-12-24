---
name: relay-gap-diagnose
description: AgentDesk Discord 릴레이에서 응답이 빠지거나 늦을 때 로그·턴·전달 기록을 대조하여 원인을 좁힌다.
---
<!-- doc-path-refs: removed src/services/discord/outbound/delivery_record.rs -->

# Discord 릴레이 누락 진단

채널 또는 스레드 ID와 발생 시각(시간대 포함)을 받는다. 빠진 값은 한 번만 묻는다. ID는 로컬 조회에만 사용한다.

## 읽기 전용 진단 순서

1. `$AGENTDESK_ROOT_DIR/logs/dcserver.stdout.log`와 `dcserver.stderr.log`의 발생 시각 전후 2분을 확인한다. 채널·스레드 기준으로 범위를 좁히되, 조사 범위 밖 메시지나 로그를 공개하지 않는다.
2. `GET /api/health/detail`의 `mailboxes`와 `GET /api/channels/{id}/watcher-state`로 대상 턴·큐·watcher를 확인한다. 전체 턴 카운터는 채널별 근거가 아니며 현재 API 스냅샷은 과거 사고의 증거가 아니다. watcher 응답의 `bound_output_path`와 `bound_session_id`가 있다면 해당 provider 출력만 읽는다. 없으면 설정과 로그의 세션 바인딩에서 찾고 경로를 추정하지 않는다. `unread_bytes: null`은 미측정이다.
3. 다음 단계에서 증거가 끊긴 곳을 찾는다.
   - `tmux_watcher`: 실제 턴 출력, watcher 부착·소유권, 최종화 신호.
   - `turn_bridge`: 응답 추출·전달 경로. `response_sanitizer`가 `No response requested.` 같은 제어 문구를 제거했는지, 정상 본문까지 걸러지지 않았는지 확인한다.
   - Discord 송신·편집과 receipt: 실제 채널/스레드에 도착한 응답, send/edit 실패, 전달 기록을 대조한다. 로그 한 줄이 없다는 이유만으로 실패로 확정하지 않는다.

## 활성 스트리밍 오탐 방지

`desynced=true`라도 `relay_stall_state=active_foreground_stream`이고, 응답의 `relay_health`에서 `queue_depth=0`, `watcher_owns_live_relay=true`, `watcher_attached_stale=false`라면 offset 차이만으로 장애로 판정하지 않는다. 확인한 pane 또는 스레드 대상으로 최신 실제 본문을 비교한다.

```bash
tmux capture-pane -p -t "${RELAY_PANE:?}"
agentdesk discord read "${RELAY_CHANNEL_ID:?}" --limit 20
```

최신 본문이 Discord에 반영됐으면 관측값 불일치로 기록한다. 스트리밍 중인 턴은 전달의 시간차를 감안하고, 본문이 계속 빠지거나 같은 시간대에 송신 실패가 확인되면 위 진단 순서로 돌아간다. 비교할 증거가 없으면 미확인으로 보고한다. 진단만을 위해 세션을 삭제·초기화하거나 턴을 종료하지 않는다.

보고: 발생 시각과 범위, 최초 실패 단계 또는 미확인 사유, 가린 근거 1~3줄, 재현 여부와 다음 조치.

저장소 대조: `src/server/routes/domains/runtime.rs`, `src/server/routes/queue_api.rs`, `src/services/discord/health/snapshot.rs`, `src/services/discord/relay_health.rs`, [T3 이전 tmux watcher](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher.rs), `src/services/discord/response_sanitizer.rs`, `src/services/discord/outbound/delivery_record.rs`, `src/cli/args.rs`.
