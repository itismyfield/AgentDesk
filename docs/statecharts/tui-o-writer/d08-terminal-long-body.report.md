# D08 W10c·W10d 상태 차트 보고서

확인된 Claude·Codex TUI 장문 응답에서 W10c와 W10d를 건너뛴다. W10e의 pinned 경로, 짧은 답, 실패·빈 응답 안내, 비TUI 및 Antigravity 전달은 기존 경로를 따른다.

O가 게시 책임을 가진 경우 `bridge_o_body_peek_decision`이 기존 O 위임 분기를 선택한다. W10e에서도 처리되지 않았고 O가 게시 책임을 갖지 않은 장문은 `run_terminal_outcome_delivery`에서 `preserve_inflight_for_cleanup_retry`를 설정한다. 기존 postlude가 응답을 복구할 수 있도록 동일 턴의 inflight 행을 보존한다. 이 경우 placeholder와 프리픽스 정리, work dispatch 및 예약 발송 완료, 다음 대기 입력의 디스패치는 전달 증거가 생길 때까지 보류된다.

| 모델 전이 | 코드 경계 | 의미 |
|---|---|---|
| `D08CohortInit`, `D08FreshAdopt` | `channel_policy.rs`, `writer/activation.rs` | 기존 O store 또는 응답 발생 전의 fresh activation을 사용한다. |
| `D08TerminalLong(FALSE)` | `apply_bridge_long_chunks_controller`, `apply_bridge_long_chunks_legacy` | Before에서 미채택 턴은 W10c 또는 W10d로 게시한다. |
| `D08TerminalLong(TRUE)` | `run_terminal_outcome_delivery`, `run_completion_postlude` | After에서 O가 게시 책임을 가진 경우 완료 전이를 허용한다. 미채택 턴은 행과 dispatch를 보존한다. |
| `HeadlessTerminal` | `run_terminal_outcome_delivery`의 W10c·W10d 분기 | 비TUI 장문은 기존 전송 경로를 따른다. |

Before의 `NoLegacyBodyOnTui` 위반은 W10c·W10d의 Legacy 게시를 보여 준다. After는 `RowClearedHasEvidence`, `NoEarlyDispatch` 및 `NoLegacyBodyOnTui`를 검사한다. `D08OwnedTurnSettles`는 모델에서 O가 게시 책임을 확보한 턴의 행 정리와 dispatch 정산을 검사한다. 미채택 턴의 자동 인수나 대기 입력의 진행 시간은 이 단일 턴 모델의 보장 범위에서 제외된다. `AdoptionSettles`의 기존 반례는 Before와 After에 남는다.
