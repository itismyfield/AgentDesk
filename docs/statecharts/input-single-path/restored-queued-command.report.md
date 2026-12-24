# #8691 유형 A 부팅 게이트 복원

<!-- doc-path-refs: removed src/services/tui_input/human_frame/history/native_row.rs -->

기존 `NativeInputTerminal`은 terminal 증거의 저장·재시도·삭제 순서를, `NativeNoKeyCustody`는 이전 실행의 종료를 증명할 수 있을 때의 게이트 우회를 다룬다. `RestoredQueuedCommand`는 둘 사이에서 빠졌던, 같은 실행의 passive ticket에 대한 명령 영수증 복원을 모델링한다.

| 상태 전이 | 실제 경로 |
| --- | --- |
| 영수증 복원 | `native/projection/fold.rs`가 인증된 부모 transcript에서 유일한 enqueue와 바로 이어지는 bare remove·prompt command의 본문을 대조한다. `native_supply.rs::receipt_input`은 binding·execution·ticket을 재대조하고 영수증을 저장한다. |
| 종료 승인 | `fold.rs`가 assistant opener에 명령 영수증을 귀속하고 strict closer가 해당 run을 끝내면 Executed 증거를 만든다. |
| 게이트 해제 | `native_supply.rs`의 boot 작업이 결과를 저장한다. `[native_restore (묶음 A 기록)](https://github.com/itismyfield/AgentDesk/blob/b6f5f0a28ba37156e77c5035eb7f0cba80b88ceb/src/services/discord/turn_finalizer/native_restore.rs)::RestoredInput::drive`가 cleanup을 승인하고 게이트의 해당 레코드를 정산한다. |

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

## 입력 진입점과 보류 분기

아래 좌표는 이 변경을 적용한 나무에서 `git grep -n`으로 확인한 진입점과 보류 분기다. 경로는 저장소 루트 기준이다. 화면 판독에는 실제 pane/composer 화면을 쓰는 분기를 포함하고, `Screen`이라는 값으로 표현하는 DB·transcript·소유권 판정은 따로 표시했다.

| 입력 진입점 | 보류 생성·유지 분기와 근거 | 화면 판독으로 보류 |
| --- | --- | --- |
| 부팅 큐 복원 | `src/services/discord/runtime_bootstrap/queued_recovery.rs:63` → `src/services/discord/router/message_handler/provider_dispatch/owner_input/native_input.rs:214`. `boot_ready`가 false면 owner wake를 생략한다. [native_restore (묶음 A 기록 L600–642)](https://github.com/itismyfield/AgentDesk/blob/b6f5f0a28ba37156e77c5035eb7f0cba80b88ceb/src/services/discord/turn_finalizer/native_restore.rs#L600-L642)에서 거절된 기록, 미정산 레코드 및 이전 실행 증거를 확인한다. | 아니오 |
| HTTP·예약·라우틴·스레드의 headless 시작, Discord 재시작·effort 재개 | `src/services/discord/health/headless_turn.rs` (`start_reserved_headless_agent_turn_with_shared`), `src/services/discord/commands/restart.rs:161`, [T3 이전 tmux](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/commands/effort_restart/tmux.rs)의 `admit`, `src/services/discord/router/message_handler/headless_turn/entrypoints.rs:4,39,170,196`, `src/services/discord/router/message_handler/headless_turn/replay_start.rs` → `src/services/discord/router/message_handler/headless_turn/admission.rs`. `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:798–827,885–894,997–1018`에서 boot gate·기존 durable row·pane 이름 미확정으로 보류를 생성하고 watch 또는 다음 event로 유지한다. `src/services/discord/router/message_handler/provider_dispatch/owner_input_start_wait.rs:137–145,326–357`도 해당 관측을 보류로 전달한다. | 아니오 |
| 같은 headless 시작의 pane 준비 및 기존 턴 확인 | `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:835–853,900–970,1260–1281`. activity 및 transcript·pane 생존 증거가 Busy/Unknown일 때 보류하고, Claude transcript가 Unknown이면 composer 준비 상태가 false일 때 보류를 유지한다. `src/services/discord/router/message_handler/provider_dispatch/owner_input_start_wait.rs:224–270`은 Herdr 바인딩과 실행 생존을 재확인하고 Ready가 아니면 watch 경로로 보낸다. | 예. Claude composer fallback은 `owner_input.rs:945–948`. DB·transcript·생존 판단 자체는 아니오. |
| Discord 사람 입력 및 HTTP turn-deliver의 owner 입력 | `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:447,1290,1697–1803`, `src/services/discord/health/turn_deliver.rs:447–453`. `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:48–99,142–181,245–277,332–406,479–513`에서 완료 대기·소스/경계/권한 미증명·재관측을 보류한다. `src/services/claude_tui/host_input/busy/herdr/observation.rs:4–61`의 실행·pane·output·source 증거, `src/services/claude_tui/host_input/busy/herdr.rs:54–80,94–101`의 pane 미증명·모달·transcript·소스 거절이 준비 보류로 전달된다. | 예. Herdr 모달은 `busy/herdr.rs:66–74`에서 만들고 같은 모달을 재관측하는 동안 유지한다. 소유·실행·transcript 판단은 아니오. |
| tmux 입력 및 새 Claude pane의 초기 제출 | [T3 이전 cold pane](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/owner_input/cold_pane.rs)의 `with_first_prompt`와 `hold`가 pane 정체성을 확인한다. [T3 이전 submission](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/input/submission.rs)의 `send_inner`와 `run`은 준비 증거를 기다리고 붙여넣기 전에 모달과 예약을 확인한다. busy 입력은 [T3 이전 tmux](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/host_input/busy/tmux.rs)의 `Adapter::submit`에서 영수증을 확인한다. | 예. 모달은 화면으로 판정한다. #9791에서 초안 보류와 정리를 제거했다. pane 소유권과 영수증은 별도 증거로 확인한다. |
| 공통 owner queue 진입과 이미 보류된 입력 | `src/services/discord/queue_io/input_owner/ingress.rs:187–196,297–303`에서 재시작 중 접수를 보류한다. `src/services/discord/queue_io/input_owner/drive.rs:460–477`이 보류를 다시 관측하도록 유지하고 `src/services/discord/queue_io/input_owner/held_watch.rs:162–164`이 Ready만 wake하고 Blocked/Unknown이면 유지한다. [당시 보류 상한](https://github.com/itismyfield/AgentDesk/blob/2c03f9c0b4f7b373ebafbfae7f8bbfa90bf11fe1/src/services/discord/queue_io/input_owner/hold_bound.rs#L317-L341)과 [판독기](https://github.com/itismyfield/AgentDesk/blob/2c03f9c0b4f7b373ebafbfae7f8bbfa90bf11fe1/src/services/discord/queue_io/input_owner/hold_bound/witness.rs#L263-L306)는 해제 근거가 부족하면 보류를 유지했다. 두 경로는 #8705에서 제거됐다. | 예. 등록된 probe가 실제 화면을 읽는 경우에 한한다. 재시작·소유권·DB·transcript 증거에 의한 보류는 아니오. |
| 이번 조각의 bare remove prefix | `src/services/tui_o/writer/input_facts/native.rs:305–322`. 다음 사실과 검증된 raw closer가 모두 없으면 writer의 정산 제안에서 그 철회 후보를 제외한다. 인덱스·선형 batch 분류는 같은 후보를 반환한다. 이미 읽은 다음 사실이 명령의 귀속을 증명하면 같은 ticket의 턴 종료를 기다린다. | 아니오 |

화면 판독을 쓰는 기존 분기가 있다. 위 표에 기록한 분기는 수정하지 않았으며 이 조각에 추가된 화면 판독→보류 분기는 0개다.
