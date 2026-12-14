# #8691/#8510: !clear 중 대기 입력 완료 반응 인수

최초 반례: `e7cd90cf22c13bb05f2e0e4e3fa630dfb843ed1f`. 추가 검토 기준: `4d28f9d5ca6b6e5e9b298f85d9d21916f078a307`.
이 모델은 [InputNoticeSettlement](InputNoticeSettlement.report.md)의 적용 범위를 대기 입력의 Discord 완료 반응으로 좁힌다. iMessage 접수 에코와 [native stop](native-stop.report.md)의 신호 권한은 변경하지 않는다.

| 사건 | 실제 경계 |
|---|---|
| A의 답 게시 또는 native 완료 근거 확정 | O writer의 게시와 native 제출은 별개다. `src/services/tui_o/writer/actor/publishing.rs:247–248,292–295`, `src/services/discord/turn_finalizer/actor_state.rs:321–328`. |
| !clear로 대기열과 기존 실행 분리 | `src/services/discord/commands/control.rs:676–714`와 `src/services/turn_orchestrator/clear_channel.rs:179–202`. 새 대화와 입력의 허용은 이전 Discord 반응 확인을 기다리지 않는다. |
| 기존 반례: 터미널 정산과 반응이 따로 진행됨 | [기준 코드의 native control](https://github.com/itismyfield/AgentDesk/blob/e7cd90cf22c13bb05f2e0e4e3fa630dfb843ed1f/src/services/discord/turn_finalizer/native_policy.rs#L217-L263)은 기존 outcome을 보더라도 반응 없이 row CAS와 cleanup ACK를 할 수 있다. [기준 코드의 native 기록](https://github.com/itismyfield/AgentDesk/blob/e7cd90cf22c13bb05f2e0e4e3fa630dfb843ed1f/src/services/discord/turn_finalizer/native_completion.rs#L45-L80)은 현재 row가 없어지면 반응을 기록하지 않는다. |
| 게시와 native 결과의 시간차 | [기준 코드의 제어 인수](https://github.com/itismyfield/AgentDesk/blob/e7cd90cf22c13bb05f2e0e4e3fa630dfb843ed1f/src/services/tui_input/human_frame/history/v2/native_control.rs#L320-L379)는 미확정 결과를 즉시 Cancelled로 만들었다. 수정은 원래 티켓과 행, clear 전 파일의 바이트 상한만 durable intent에 남기고 새 세션을 허용한다. |
| 상한이 확정된 경우에만 clear 인수 | `src/services/tui_input/human_frame/history/v2/native_control.rs`의 `ClearBoundary::capture`는 같은 파일·세션의 검증된 원본에 대해 `source.offset ≤ through ≤ PREFIX_CAP`을 요구한다. 상한을 알 수 없거나 범위를 벗어나면 대기 중인 clear intent를 저장하지 않는다. |
| O는 게시했지만 native 멤버십이 아직 없는 경우 | `src/services/discord/turn_finalizer/native_policy.rs`의 `resolve_clear_blocking`은 원 티켓·namespace·`membership_row`에 맞고 끝이 상한 이내인 실제 projection 후보를 `src/services/tui_input/human_frame/history/v2/native_receipt.rs:220–258`의 `try_scoped_native_receipt`로 먼저 확정한다. 등록을 다시 읽은 뒤 그 지문과 멤버십으로만 결과를 CAS한다. 이 영수증은 종료 뒤 기록하는 PG 영수증과 다르다. |
| 고정 범위의 취소와 늦은 결과 | `src/services/discord/outbound/completed_turn_ledger/o_pending.rs`의 `clear_projection`이 성공적으로 읽은 완전한 레코드에 종료와 정확한 Executed가 없다면 일부 본문이 게시됐거나 마지막 레코드가 잘렸어도 Cancelled로 정산한다. 그 뒤의 바이트나 본문·manifest로 판정을 바꾸지 않는다. 읽기 실패나 증거 충돌을 종료 부재로 간주하지 않는다. |
| 실행 중·재시작 공통 승인 | `src/services/tui_input/human_frame/history/v2/native.rs`의 `record_scoped_native_outcome_at_stamp`와 `src/services/discord/turn_finalizer/native_restore.rs`의 `validate_record`가 같은 `Settlement::admits_native_outcome`을 적용한다. clear의 native 증명은 Executed이고 끝이 저장한 상한 이하여야 한다. Cancelled는 별도의 원래 control 증명으로만 닫는다. |
| A의 의무와 B의 실행을 분리 | durable intent 저장 이후 clear teardown이 채널·이전 메시지·generation·턴/실행 nonce와 영수증에 필요한 필드 지문으로 기존 행을 확인해 떼어낸다. 후속 턴은 새 행을 생성할 수 있고, PG 영수증과 ⏳→✅는 보존한 이전 행으로만 정산한 뒤 ACK한다. 같은 메시지를 잘못 복구하는 시도는 기존 clear 폐기 경계가 거부한다. |

[수정 모델 차트](queued-clear-settlement.chart.mmd), [수정 전 반례 차트](queued-clear-settlement-before.chart.mmd), [검증 설정과 기대값](../expected/input-single-path/QueuedClearSettlement.tsv).

## 검증 범위

`prefix`는 완전한 레코드의 끝이다. 원본 시작 1, 입력 2, 부분 본문 3, 종료 4, 허용 상한 5로 바이트 순서만 추상화한다. `limit`은 `prefix` 또는 잘린 다음 레코드의 일부까지 읽은 `prefix + 1`이다. 모르는 길이·원본 미달(0), 상한 초과(6), 다른 파일도 탐색한다. `Clear`가 성공해야만 `through`가 고정되고 새 세션을 허용한다. 재시작은 이 값과 이미 쓴 멤버십을 유지한다.

- `Executed`: 기존 결과를 재사용한다. `Posted`: 완전한 종료는 있으나 멤버십이 없는 상태에서 시작한다. `ReplayMembership`이 다른 티켓·다른 행·상한 뒤 후보를 걸러 먼저 기록해야 `ResolveRetained`가 완료할 수 있다. 기존 그림은 이 내부 기록과 재시작을 동일 표시 상태로 합친다.
- `Running`: 종료 없는 입력 또는 부분 본문, 잘린 후속 레코드 유무, 멤버십 유무를 조합한다. `ProofEventuallySettles`는 이 경우에도 취소 영수증과 cleanup ACK까지 요구한다. `AdmitsNative`는 재시작 전후 모두 상한 다음 바이트에서 끝난 Executed와 범위 내의 다른 disposition을 거부한다. `NoUnprovenCheck`는 반응뿐 아니라 상한·멤버십·결과를 검사한다.
- `ExecutedBefore`와 `PostedBefore`: A의 의무를 먼저 지우면 `NoLostCompletionCustody`, `NoUnsatisfiedAck`, `ProofEventuallySettles`가 깨진다. Posted 직후 Cancelled로 바꾸면 `NoFalseCancellation`도 깨진다.
- `SuccessorMutant`: 현재 채널의 후속 메시지에 반응하면 `NoSuccessorEffects`, `ProofEventuallySettles`가 깨진다.

`python3 scripts/ci/statecharts_tlc.py --base origin/main --head HEAD --jobs 2`로 TLC 1.7.4에서 검증한 기존 설정 6개가 모두 기대값과 일치했다(24회, 미완료 0). 별도 임시 변이 11건도 모두 검출했다. 멤버십 재생 생략·부분 본문 대기·잘린 꼬리 대기 3건은 `ProofEventuallySettles`, 멤버십 선행 생략·다른 티켓/행·늦은 멤버십·원본 불일치·상한 미검증·실시간/부팅 각각의 상한 우회·Executed 이외 결과 허용 8건은 `NoUnprovenCheck`에서 실패했다. 저장소의 설정과 기대값은 바꾸지 않았다.

실제 Discord·PG·파일 I/O는 모형의 검증 대상이 아니다. `src/services/discord/turn_finalizer/native_completion_tests.rs`에서 선확정·O 선게시 후 자동 멤버십 재생·종료 없는 부분 게시·부팅 시 늦은 증명 거부와 후속 실행 보호를 확인한다. 이 작업에서 Rust 시험은 실행하지 않았다.
