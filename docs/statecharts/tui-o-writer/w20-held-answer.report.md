# W20: 채택 보류 중 도착한 TUI 본문의 게시 책임

대상은 첫 채택 후보의 일반 TUI placeholder 답이다. 작업 카드의 W21, 원본을 특정할 수 없는 행 없는 알림, 이미 채택한 채널의 O 정산은 그대로 둔다. `TerminalNotDelivered`는 전송 영수증이 아니다. 이 응답만 돌려주면 활성화가 거절된 뒤 유실된다. 보류하기 전에 같은 에피소드의 출력 경로, 파일 식별자, 세대, 종료 범위와 본문을 저장하고 relay owner를 기존 복구 경로로 넘긴다. 새 저장소나 타이머는 없다.

| WriterAdoption.tla | 실행 지점 | 계약 |
|---|---|---|
| W20Pending:1512 | src/services/discord/session_relay_sink.rs:646, src/services/discord/session_relay_sink/task_notification_context.rs:169,344 | TUI 일반 답만 분기한다. 채택이 이미 끝났으면 기존 소유권 판정에 맡긴다. |
| waitMark 생성 | src/services/discord/session_relay_sink.rs:135, [`writer::deferred` L28 (historical)](https://github.com/itismyfield/AgentDesk/blob/390ec72ff5439faf0ea362b4fc0a1469e4af6f27/src/services/tui_o/writer/deferred.rs#L28), [L34](https://github.com/itismyfield/AgentDesk/blob/390ec72ff5439faf0ea362b4fc0a1469e4af6f27/src/services/tui_o/writer/deferred.rs#L34) | 전달 lease와 현재 에피소드, 후보 잠금 및 원본 권한 아래 저장을 다시 읽어 확인한다. 실패는 일시 오류이며 성공 영수증이나 전송 위치를 만들지 않는다. |
| Reject:236 | src/services/tui_o/writer/activation.rs:263,275, [`writer::deferred` L268 (historical)](https://github.com/itismyfield/AgentDesk/blob/390ec72ff5439faf0ea362b4fc0a1469e4af6f27/src/services/tui_o/writer/deferred.rs#L268), [L507](https://github.com/itismyfield/AgentDesk/blob/390ec72ff5439faf0ea362b4fc0a1469e4af6f27/src/services/tui_o/writer/deferred.rs#L507), [L591](https://github.com/itismyfield/AgentDesk/blob/390ec72ff5439faf0ea362b4fc0a1469e4af6f27/src/services/tui_o/writer/deferred.rs#L591), [L770](https://github.com/itismyfield/AgentDesk/blob/390ec72ff5439faf0ea362b4fc0a1469e4af6f27/src/services/tui_o/writer/deferred.rs#L770) | Pending의 열린 입력 거절 시 Released. Deferred의 stall 시 미전송 pin이 남아 있으면 EOF로 넘겨 버리지 않고 Released. 읽기 오류는 재검사한다. |
| W20ReleasedLegacyAnswer:1514 | src/services/discord/session_relay_sink.rs:646 | Released 뒤 처음 도착한 답은 다시 보류하지 않는다. |
| W20Retained:1518, D08RetainedRecovery:1437 | src/services/discord/tui_prompt_relay/claude_idle_runtime.rs:110, src/services/discord/tui_prompt_relay/codex_idle_rollout.rs:126, src/services/discord/recovery_engine/idle_captured_response.rs:40,144,179, src/services/discord/recovery_engine/completion_delivery.rs:231, src/services/discord/turn_bridge/stream_loop/types.rs:160 | 원본 재검증, 복구 actor, 전달 lease, 실제 영수증을 재사용한다. |
| D08LateAdopt:1447, OPost:245 | [`writer::deferred` L397 (historical)](https://github.com/itismyfield/AgentDesk/blob/390ec72ff5439faf0ea362b4fc0a1469e4af6f27/src/services/tui_o/writer/deferred.rs#L397), src/services/discord/session_relay_sink/task_notification_context.rs:344 | 복구 완료 뒤에는 전달된 범위 끝에서 시작한다. O 소유 답은 기존 O 경로만 쓴다. |

## 모델 검사

`waitMark`는 미게시 의무, `attempts`는 retained 게시, `lp`와 `op`는 각각 직접 Legacy·O 게시 횟수다. Head는 게이트만 있는 반례이며 기존 main 전체의 실패가 아니다. After는 활성화 실패와 미전송 핀을 만난 stall 반환을 Reject로 함께 나타낸다. 실제 40분 지연은 모델이 아니라 아래 E2E의 대상이다. 유효한 원본과 전송이 가능한 동안 복구가 계속 실행된다는 약한 공정성을 전제한다. 원본 교체·전송 장애를 통과한다는 뜻이 아니다.

TLC 2.19, 1 worker. WriterAdoption.tla만 임시 디렉터리에 복사하여 실행했다.

| 구성 | 생성 / 고유 | 종료 | 결과 |
|---|---:|---:|---|
| W20Head | 787 / 219 | 13 | Pending에서 보류, Released, attempts=0으로 정지. W20ReleasedAnswered 위반 |
| W20After | 3,791 / 828 | 0 | 보류 답 게시, 단일 게시 및 정산 증거 확인 |
| W20After의 D08RetainedRecovery가 두 번 게시하는 대조군 | 해당 없음 | 12 | W20AnswerAtMostOnce 위반 |
| WriterAdoptionD08LongAfter | 2,945 / 648 | 0 | 기존 계약 유지 |
| WriterAdoptionW21After | 3,505 / 759 | 0 | 기존 계약 유지 |

재현은 저장소 루트에서 `TLA_JAR`에 tla2tools 1.7.4 경로를 지정한다. 아래 두 cfg는 이 실험에서만 사용하는 입력이다.

```sh
unset TMUX TMUX_PANE
work=$(mktemp -d)
cp docs/statecharts/tui-o-writer/WriterAdoption.tla "$work/"
cat > "$work/W20Head.cfg" <<'CFG'
CONSTANTS Fix = "main"
          Mut = "none"
SPECIFICATION W20HeadSpec
INVARIANTS W20AnswerAtMostOnce W20LegacyBodyOnlyReleased W21PendingRetainsResponse D08SettledHasReceipt
PROPERTIES W20ReleasedAnswered
CFG
cat > "$work/W20After.cfg" <<'CFG'
CONSTANTS Fix = "main"
          Mut = "none"
SPECIFICATION W20AfterSpec
INVARIANTS W20AnswerAtMostOnce W20LegacyBodyOnlyReleased W21PendingRetainsResponse D08SettledHasReceipt
PROPERTIES W20ReleasedAnswered W20DeferredAnswered W20AnswerEventuallyPosted
CFG
for spec in W20Head W20After; do
    (cd "$work" && java -Xmx768m -XX:+UseParallelGC -cp "$TLA_JAR" tlc2.TLC -workers 1 -config "$spec.cfg" WriterAdoption.tla)
    printf '%s exit=%s\n' "$spec" "$?"
done
```

## E2E 판정 지점

[`session_relay_sink::o_adoption_e2e_tests` (historical)](https://github.com/itismyfield/AgentDesk/blob/390ec72ff5439faf0ea362b4fc0a1469e4af6f27/src/services/discord/session_relay_sink/o_adoption_e2e_tests.rs)의 `hold_answer`(110), `recover_once`(116)에서 즉시 게시 0, 저장 본문 일치, 실제 복구 1회, 같은 행 재시도 0회와 행 제거를 확인한다. `open_intake_releases`(137)는 실제 activation에 열린 행을 전달해 거절 사유를 확인한다. `legacy_body_first`(168)는 복구가 활성화보다 먼저인 순서, `undelivered_closed_turn`(561)은 39분 복구와 40분 stall 이후 복구를 구분한다. `tail_left_by_a_restart_drain`(951)은 둘째 턴을 확인한다. 핀 없는 폐기 대상과 달리 보류된 본문에는 복구 주인이 있어야 한다. Rust E2E는 별도 실행 대상이며 위 TLC 결과에 포함하지 않았다.
