# #8691/#8510: !clear 중 대기 입력 완료 반응 인수

기준 코드: `e7cd90cf22c13bb05f2e0e4e3fa630dfb843ed1f`.
이 모델은 [InputNoticeSettlement](InputNoticeSettlement.report.md)의 적용 범위를 대기 입력의 Discord 완료 반응으로 좁힌다. iMessage 접수 에코와 [native stop](native-stop.report.md)의 신호 권한은 변경하지 않는다.

| 사건 | 실제 경계 |
|---|---|
| A의 답 게시 또는 native 완료 근거 확정 | O writer의 게시와 native 제출은 별개다. `src/services/tui_o/writer/actor/publishing.rs:247–248,292–295`, `src/services/discord/turn_finalizer/actor_state.rs:321–328`. |
| !clear로 대기열과 기존 실행 분리 | `src/services/discord/commands/control.rs:676–714`와 `src/services/turn_orchestrator/clear_channel.rs:178–186,217–222`. 새 대화와 입력의 허용은 이전 Discord 반응 확인을 기다리지 않는다. |
| 기존 반례: 터미널 정산과 반응이 따로 진행됨 | [기준 코드의 native control](https://github.com/itismyfield/AgentDesk/blob/e7cd90cf22c13bb05f2e0e4e3fa630dfb843ed1f/src/services/discord/turn_finalizer/native_policy.rs#L217-L263)은 기존 outcome을 보더라도 반응 없이 row CAS와 cleanup ACK를 할 수 있다. [기준 코드의 native 기록](https://github.com/itismyfield/AgentDesk/blob/e7cd90cf22c13bb05f2e0e4e3fa630dfb843ed1f/src/services/discord/turn_finalizer/native_completion.rs#L45-L80)은 현재 row가 없어지면 반응을 기록하지 않는다. |
| 게시와 native 결과의 시간차 | [기준 코드의 제어 인수](https://github.com/itismyfield/AgentDesk/blob/e7cd90cf22c13bb05f2e0e4e3fa630dfb843ed1f/src/services/tui_input/human_frame/history/v2/native_control.rs#L320-L379)는 미확정 결과를 즉시 Cancelled로 만들었다. 수정은 원래 티켓과 행, clear 전 파일의 바이트 상한만 durable intent에 남기고 새 세션을 허용한다. |
| 고정 범위에서 완료 확정 | O의 저장 커서와 이전 소스의 완전한 레코드를 기존 native projection으로 읽는다. 멤버십 영수증과 정확한 종료를 확인한 경우에만 native Executed를 CAS한다. 잘린 레코드 뒤는 읽지 않으며, 일부 본문 게시 또는 읽기 실패만으로 취소나 완료를 확정하지 않는다. |
| A의 의무와 B의 실행을 분리 | durable intent 저장 이후 clear teardown이 채널·이전 메시지·generation·턴/실행 nonce와 영수증에 필요한 필드 지문으로 기존 행을 확인해 떼어낸다. 후속 턴은 새 행을 생성할 수 있고, PG 영수증과 ⏳→✅는 보존한 이전 행으로만 정산한 뒤 ACK한다. 같은 메시지를 잘못 복구하는 시도는 기존 clear 폐기 경계가 거부한다. |

[수정 모델 차트](queued-clear-settlement.chart.mmd), [수정 전 반례 차트](queued-clear-settlement-before.chart.mmd), [검증 설정과 기대값](../expected/input-single-path/QueuedClearSettlement.tsv).

- `ExecutedBefore`와 `PostedBefore`: A에 완료 근거가 생긴 다음 !clear로 custody를 놓치면 `NoLostCompletionCustody`, `NoUnsatisfiedAck`, `ProofEventuallySettles`가 깨진다. Posted 직후 미확정 receipt를 Cancelled로 바꾸면 `NoFalseCancellation`도 깨진다.
- `Executed`와 `Posted`: A의 정산은 원래 그 메시지에만 적용되고 B는 독립적으로 시작한다. 이미 Executed면 다시 만들지 않고 O Posted가 앞섰으면 같은 native 결과를 재현한다. 재시작은 저장된 의무와 결과를 보존하는 전이라 두 차트에서 같은 상태로 합쳐 표시한다. `Running`에는 증명되지 않은 ✅가 생기지 않는다.
- `SuccessorMutant`: 저장한 원본을 무시하고 현재 채널의 입력에 반응하면 `NoSuccessorEffects`, `ProofEventuallySettles`가 깨진다.
- TLC는 6/6 설정을 기대대로 검사했다. Rust 회귀는 native Executed 대기, 실제 O Posted 뒤 미확정 native·잘린 후속 레코드, 재시작 복구, 소유 불명인 부분 게시를 구분한다. Rust 시험은 이 작업에서 실행하지 않았다.

`TLA2TOOLS=… JAVA=… python3 scripts/ci/statecharts_tlc.py --base origin/main --head HEAD`는 이 조각에서 변경한 모델과 설정만 선택한다.
