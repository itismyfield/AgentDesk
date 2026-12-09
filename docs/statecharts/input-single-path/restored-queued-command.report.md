# #8691 유형 A 부팅 게이트 복원

기존 `NativeInputTerminal`은 terminal 증거의 저장·재시도·삭제 순서를, `NativeNoKeyCustody`는 이전 실행의 종료를 증명할 수 있을 때의 게이트 우회를 다룬다. `RestoredQueuedCommand`는 둘 사이에서 빠졌던, 같은 실행의 passive ticket에 대한 명령 영수증 복원을 모델링한다.

| 상태 전이 | 실제 경로 |
| --- | --- |
| 영수증 복원 | `native/projection/fold.rs`가 인증된 부모 transcript에서 유일한 enqueue와 바로 이어지는 bare remove·prompt command의 본문을 대조한다. `native_supply.rs::receipt_input`은 binding·execution·ticket을 재대조하고 영수증을 저장한다. |
| 종료 승인 | `fold.rs`가 assistant opener에 명령 영수증을 귀속하고 strict closer가 해당 run을 끝내면 Executed 증거를 만든다. |
| 게이트 해제 | `native_supply.rs`의 boot 작업이 결과를 저장한다. `native_restore.rs::RestoredInput::drive`가 cleanup을 승인하고 게이트의 해당 레코드를 정산한다. |

`NoEarlyRelease`는 명령 영수증과 종료 전에는 정산할 수 없음을 확인한다. `EndedInputSettles`는 관측과 cleanup이 공정하게 진행되는 조건에서 증거가 있는 종료 레코드의 정산을 확인한다. 고정된 초 단위 운영 상한은 모델의 범위 밖이다. TLC 1.7.4에서 Before는 `EndedInputSettles`를 위반했고 After는 두 규칙을 통과했다. 예상 결과를 비교한 도구 종료 코드는 0이다.

## 재시작 원인과 입력 경로

| 경계 | 확인 결과 |
| --- | --- |
| 스캔 시작 | `native.rs::Projection::reopen`은 저장된 prefix를 검증하면서 바이트 0부터 사실을 복원한다. `fold.rs`는 ticket의 source offset 이전 enqueue를 해당 등록의 후보에서 제외한다. |
| receipt 형식 | `history/native_row.rs::native_prompt`는 세션과 uuid를 확인한 뒤 prompt mode 및 입력 헤더로 행을 읽는다. writer의 `native/receipt.rs`는 본문 해시를 비교한다. origin이 없는 prompt는 유일한 기존 enqueue와 바로 앞 bare remove까지 일치해야 영수증 후보가 된다. 명시적인 task-notification origin·mode, 잘못된 source, 혼합 본문은 이 경로를 증명하지 못한다. |
| 정산과 abstain | `native_supply.rs`는 현재 binding과 등록 집합으로 관측을 재검증한다. 외부 prompt barrier에 기반한 abstain은 기존 경로를 사용한다. |
| 새 턴과 시작 요청 | `owner_input.rs::admit_start`의 `start_waits`는 부팅 게이트를 확인하고 게이트가 열린 뒤 기존 readiness 검사를 수행한다. 재검사도 같은 게이트를 읽는다. |
| 복구된 큐 | `owner_input/native_input.rs::recover`는 큐를 복구한 뒤 게이트가 열린 채널을 깨운다. |
| 이미 실행 중인 턴의 후속 입력 | `owner_input.rs`의 follower 경로는 기존 소유자 주입을 사용한다. 이 변경은 Claude writer의 transcript 정산에만 적용되며 새 화면 판독 분기를 추가하지 않는다. |

배포 시 한 Herdr Claude 채널에서 재시작 전후의 입력·응답 메시지 ID와 ticket 식별자를 대조한다. 해당 입력의 Executed 및 cleanup, 채널 gate 해제, 다음 입력의 단일 전달을 확인하고 E-50에서 T1·T2·AFTER_CLEAR가 각각 한 번 도착했는지 기록한다. 후속 시도의 정산으로 앞 시도를 정리하는 유형 B는 별도 범위다.
