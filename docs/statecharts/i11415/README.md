# agy 화면의 턴과 연결 해제

[상태도](AgyAcpScreen.chart.mmd)와 [모델](AgyAcpScreen.tla)은 창에서 직접 시작한 턴과 Discord에서 시작한 턴을 나눈다. 직접 입력의 경우 `typed`는 공개할 입력을 발견한 상태다. `awaiting`은 입력 표시를 보낸 뒤 답을 기다리는 상태다. `ack`는 중단 또는 실패 기록을, `fresh`는 도중에 받은 내용을 나타낸다. `quiet`는 직접 턴을 정산할 수 있는 일반 경계를 나타낸다. 외부 창에서는 도구 호출이 없는 완료 답이 그 경계다. 관리 화면에서는 호스트의 휴지도 확인한다.

스레드 번호로 다른 노드에서 해제를 요청해도 공유 저장소의 기존 `release_requested`로 전달한다. 모델의 `boundary`는 `open`에서 `requested`를 거쳐 `fixed`로 바뀐다. 소유 노드의 감시자나 정산 작업이 요청을 확인하고 대화 파일의 마지막 완성 줄을 기존 `agy_window.edges`에 저장한다. 다른 노드의 파일은 열지 않는다. 원격 요청이 접수된 시각과 소유 노드가 파일을 읽는 시각은 다를 수 있다.

화면 전환과 해제 처리 모두 스레드 행과 창 설정을 같은 순서로 잠근다. 파일을 읽기 전 트랜잭션을 끝내며, 다시 잠근 값과 해제 여부가 달라졌으면 측정값을 버린다. 해제를 요청한 구간은 다시 열지 않는다. 이미 시작한 답은 다음 입력 전까지 읽는다. 게시 중 경계가 바뀌면 같은 감시자가 다시 읽는다. 감시가 종료돼 배달을 보류한 경우에는 기존 정산 작업이 채널 복구를 깨운다.

처음부터 대화 파일이 없던 창을 해제하거나 화면 모드를 끄면 공개 구간을 빈 구간으로 닫고 감시자에게 알린다. 이후 생긴 파일은 그 구간에 포함되지 않는다. 구버전 기록에 읽기 위치가 없으면 열린 구간의 시작점 또는 닫힌 구간의 끝점에서 복구한다. 기존 파일이 사라졌다면 배달 중인 답이 없는지 확인하고 해제할 때 마지막으로 저장한 위치에서 닫는다. 파일이 짧아졌다면 위치를 되돌리지 않는다.

## 진입점

아래 위치는 저장소 루트 기준이다. 표에서 R은 `src/services/agy_acp/relay`, D는 `src/services`, A는 `src/services/chat/answer/agy`다.

| 경로 | 최초 호출과 합류 지점 |
|---|---|
| 외부 창 등록 | `src/server/routes/session_termination.rs:165` → `D/chat/session/adopt.rs:276` → `D/chat/session/adopt/binding.rs:269,309,336` |
| 관리 화면 시작 또는 전환 | `A/producer.rs:1093,1046` → `D/chat/session/adopt/binding.rs:163,174,87` |
| 서버 복구, 한 채널 깨우기, 재시작한 턴 인계 | `D/discord/answer_port/agy/recovery.rs:37,68,150` → `A/recovery_ports.rs:138` → `A/autonomous/screens.rs:19,49,53` |
| 기록 폴더 변경, 상태 변경, 정산 신호, 미완료 재검사 | `A/autonomous/screens.rs:69,91,179`, `A/projection.rs:521`, `A/autonomous.rs:47` → `A/autonomous/screens.rs:151` → `R/recorded_turn.rs:907` |
| Discord 입력 및 복구 | `R/recorded_turn.rs:174,803`, `A/recovery.rs:478` → `R/recorded_turn.rs:1013,1017` |
| 창에서 해제, 스레드 번호로 해제, 원래 창의 대화 전환 감지 | `src/server/routes/session_termination.rs:235,246`, `D/chat/session/adopt/binding.rs:351,391` → `D/chat/session/adopt/binding.rs:354` |
| 스레드 삭제 | `D/discord/receive.rs:140` → `src/db/dispatched_sessions/hosted_execution/external.rs:190,210`. 삭제된 목적지는 `A/recovery_ports.rs:160`에서 별도 정산한다. |
| 직접 답 게시 완료, 주기적 정산 | `A/autonomous/screens.rs:165`, `D/chat/recovery/boot/owner_cleanup.rs:131` → `D/chat/session/adopt/binding.rs:365,447` → `src/services/cluster/intake_router_hook/owner_record/plan.rs:325` |
| 게시 중 경계 변경 | `A/autonomous/screens.rs:157-161` → `D/chat/session/adopt/binding.rs:109-115` → `A/autonomous/screens.rs:146` |
| 감시가 끊긴 채 해제 보류 | `D/chat/session/adopt/binding.rs:425-431` → `A/autonomous.rs:59` → `D/discord/answer_port/agy/recovery.rs:32,37,68` → `A/recovery_ports.rs:138` |

## 모델 전이와 구현

| 전이 | 구현 | 판정 |
|---|---|---|
| Init | `A/autonomous/screens.rs:38-62`, `R/recorded_turn.rs:707,985` | 소유권과 대화 확인 |
| Consume | `R/recorded_turn.rs:535-558,592-602` | 합친 입력과 단건 입력 대조 |
| Stop | `R/recorded_turn.rs:1053,1087,878` | 요청 확인 후 호스트에 중단 전달 |
| Observe | `R/recorded_turn.rs:619-680,1033-1051,1075` | 도구, 발신자, 휴지와 종료 관측 |
| Boundary | `R/recorded_turn.rs:595,849` | 다른 입력에서 원래 작업 구분 |
| Retry | `R/recorded_turn.rs:864-880` | 복구 중인 화면에 중단 재요청 |
| Close | `R/recorded_turn.rs:871-876` | 일반 턴의 소유한 화면 종료 확인 |
| Seal | `R/recorded_turn.rs:823-863,1090-1102,1133` | 중지 성공과 거절 구분 |
| Discover | `R/screen.rs:187-192`, `R/recorded_turn.rs:917-939` | 새 입력의 완성 줄 위치와 게시 이력 대조 |
| PostInput | `R/recorded_turn.rs:939-941`, `A/autonomous.rs:339-377` | 직접 입력 안내 게시 |
| Restart | `D/chat/session/adopt/binding.rs:55-64`, `A/autonomous/screens.rs:61,129-151`, `A/autonomous.rs:358-373` | 저장된 경계와 영수증 복원, 구버전의 연결 전 기록 제외 |
| TypedExit | `A/autonomous/screens.rs:107-125,157-167` | 호스트 또는 원래 프로세스 종료 |
| Provisional | `R/recorded_turn.rs:958-969`, `A/autonomous/screens.rs:153-156` | 중간 답과 활동 전달 |
| TypedReady | `R/recorded_turn.rs:615,971-980`, `A/autonomous/screens.rs:107-127` | 답 완료, 다음 입력 또는 끝을 모를 때의 기존 만료 |
| TypedTerminal | `R/screen.rs:108`, `R/recorded_turn.rs:951-966` | 중단된 답의 본문 보존, 연속된 도구 취소 반영과 실패 구분 |
| FinishTyped | `R/recorded_turn.rs:976-980`, `A/autonomous.rs:379-382`, `A/live.rs:683-709,814-817` | 끝 표시와 입력 번호를 함께 확정 |
| Admit | `A/autonomous/screens.rs:103`, `D/chat/session/adopt/wait.rs:12-29`, `R/recorded_turn.rs:769` | Discord 턴 인계 |
| IdleAgain | `A/autonomous/screens.rs:169-171` | 다음 읽기 위치 이동 |
| RequestUnbind | `D/chat/session/adopt/binding.rs:354-362`, `src/db/dispatched_sessions/hosted_execution/external.rs:182-188` | 해제 요청을 기록 |
| Freeze | `D/chat/session/adopt/binding.rs:87-158,188,358`, `A/autonomous/screens.rs:146` | 소유 노드에서 경계 확정, 측정 중 변경된 값은 다시 읽음 |
| Unbind | `A/autonomous/screens.rs:157-167`, `D/chat/session/adopt/binding.rs:179-201,447,512-531` | 게시 완료 확인 뒤 연결 종료 |
| LateReply | `R/recorded_turn.rs:922-937,949` | 경계 안의 시스템 알림 뒤 새 답을 별도 처리 |

`Advance`와 `Next`는 위 전이의 합이다. [검사 설정](AgyAcpScreen.cfg)의 `DirectEvidence`는 확정 전후 중단·실패 판정과 부분 답 보존을, `NoNewInput`은 해제 뒤 신규 턴 차단을 검사한다. `ReleaseWaits`와 `Released`는 요청 시 턴 보존과 최종 해제를 검사한다. `NoReopen`은 소유 노드가 확정한 경계를 다시 열지 않는지 검사한다. 원격 요청과 측정 사이에 파일에 쓰인 줄의 구분, 구버전 저장 형식, 파일 삭제, 개별 도구 카드, 실제 시간, 공급자가 기록하지 않은 글, Discord 전송 성공 여부는 이 모델의 검사 범위에서 제외한다.
