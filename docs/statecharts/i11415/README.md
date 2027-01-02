# agy 화면의 턴과 연결 해제

[상태도](AgyAcpScreen.chart.mmd)와 [모델](AgyAcpScreen.tla)은 창에서 직접 시작한 턴과 Discord에서 시작한 턴을 나눈다. 직접 입력의 경우 `typed`는 공개할 입력을 발견한 상태다. `awaiting`은 입력 표시를 보낸 뒤 답을 기다리는 상태다. `ack`는 중단 또는 실패 기록을, `fresh`는 도중에 받은 내용을 나타낸다. `quiet`는 직접 턴을 정산할 수 있는 일반 경계를 나타낸다. 외부 창에서는 도구 호출이 없는 완료 답이 그 경계다. 관리 화면에서는 호스트의 휴지도 확인한다.

스레드 번호로 다른 노드에서 해제를 요청해도 공유 저장소의 기존 `release_requested`로 전달한다. 모델의 `boundary`는 `open`에서 `requested`를 거쳐 `fixed`로 바뀐다. 소유 노드의 감시자나 정산 작업이 요청을 확인하고 대화 파일의 마지막 완성 줄을 기존 `agy_window.edges`에 저장한다. 다른 노드의 파일은 열지 않는다. 원격 요청이 접수된 시각과 소유 노드가 파일을 읽는 시각은 다를 수 있다.

화면 전환과 해제 처리 모두 스레드 행과 창 설정을 같은 순서로 잠근다. 파일을 읽기 전 트랜잭션을 끝내며, 다시 잠근 값과 해제 여부가 달라졌으면 측정값을 버린다. 해제를 요청한 구간은 다시 열지 않는다. 이미 시작한 답은 다음 입력 전까지 읽는다. 게시 중 경계가 바뀌면 같은 감시자가 다시 읽는다. 감시가 종료돼 배달을 보류한 경우에는 기존 정산 작업이 채널 복구를 깨운다.

처음부터 대화 파일이 없던 창을 해제하거나 화면 모드를 끄면 공개 구간을 빈 구간으로 닫고 감시자에게 알린다. 이후 생긴 파일은 그 구간에 포함되지 않는다. 구버전 기록에 읽기 위치가 없으면 열린 구간의 시작점 또는 닫힌 구간의 끝점에서 복구한다. 기존 파일이 사라졌다면 배달 중인 답이 없는지 확인하고 해제할 때 마지막으로 저장한 위치에서 닫는다. 파일이 짧아졌다면 위치를 되돌리지 않는다.

## 진입점

표의 이름은 파일명과 함수명으로 찾는다. 채팅 처리의 기준 경로는 `src/services/chat/`이고,
아래 표에서 `binding`은 [세션 연결](../../../src/services/chat/session/adopt/binding.rs),
`external`은 [외부 스레드 저장소](../../../src/db/dispatched_sessions/hosted_execution/external.rs)를 가리킨다.

- [화면 감시](../../../src/services/chat/answer/agy/autonomous/screens.rs)의 `restore`가 읽기와 게시를 반복한다.
  [게시](../../../src/services/chat/answer/agy/autonomous.rs)는 `post`와 `show`,
  [답 확정](../../../src/services/chat/answer/agy/live.rs)은 `seal`과 `save_seal`에서 찾는다.
- [화면 턴](../../../src/services/agy_acp/relay/screen.rs)의 `ScreenTurn::scan`이 합류 입력과 후속 알림을 구분한다. 직접 입력과 Discord 실시간 처리, 복구가 모두 `judge_screen_turn`으로 종료 이유를 정한다.
- [기존 저널](../../../src/services/tui_o/store/agy_delivery.rs)의 `Live.screen_decision`은 종료 이유, 마지막 바이트 위치, 다음 순번, 미처리 입력과 중단 요청 위치를 담는다. 판정을 저장하면 버전 13으로 기록한다. 버전 1~12는 기존대로 읽는다. 배달 계획이 있으면 그 계획을 복원하고, 판정만 저장됐으면 해당 경계까지만 읽는다.

| 경로 || 경로 | 최초 호출과 합류 지점 |
|---|---|
| 외부 창 등록 | `src/server/routes/session_termination.rs`의 `adopt` → `session/adopt.rs`의 `adopt` → `binding::bind` |
| 관리 화면 시작 또는 전환 | `answer/agy/producer.rs`의 `launch_bound`와 `bound_execution` → `binding::switch_window` 또는 `binding::screen_window` → `Window::update` |
| 서버 복구, 한 채널 깨우기, 재시작한 턴 인계 | `src/services/discord/answer_port/agy/recovery.rs`의 `recover_pending`, `wake_timer`, `adopt_restarted_turns` → `answer/agy/recovery_ports.rs`의 `recover_channels` → `restore` |
| 기록 폴더 변경, 상태 변경, 정산 신호, 미완료 재검사 | `restore`의 관찰 루프와 `answer/agy/projection.rs`의 `wake_queue`가 보내는 `signal_screen` → `Screen::read_window` |
| Discord 입력 및 복구 | `prompt_on` → `drive_screen`, `answer/agy/recovery.rs`의 `ScreenRecovery::read` → `Screen::recover`. 두 경로 모두 `Screen::follow`에서 이어진다. |
| 창에서 해제, 스레드 번호로 해제, 원래 창의 대화 전환 감지 | `src/server/routes/session_termination.rs`의 `unbind` → `binding::release_self` 또는 `binding::request`. 대화 전환은 `binding::settle_ended`에서 확인한다. |
| 스레드 삭제 | `src/services/discord/receive.rs`의 `handle_event` → `external::request_release_on_delete`. 삭제된 목적지는 `answer/agy/recovery_ports.rs`의 `settle_deleted_agy`에서 정산한다. |
| 직접 답 게시 완료, 주기적 정산 | `restore` 또는 `recovery/boot/owner_cleanup.rs`의 `settle_external` → `binding::settle_ended` → `binding::finish` → `src/services/cluster/intake_router_hook/owner_record/plan.rs`의 `release_thread` |
| 게시 중 경계 변경 | `restore`에서 `Window::update`로 확인한 경계가 바뀌면 다시 읽는다. |
| 감시가 끊긴 채 해제 보류 | `binding::settle_ended`에서 채널 복구를 깨운다. `recover_pending` → `recover_channels`로 이어진다. |

## Discord에서 시작한 관리 화면 턴의 완료

[완료 모델](AgyScreenFinish.tla)과 [검사 설정](AgyScreenFinish.cfg)은 같은 턴에 합류한 글 두 개까지를 다룬다. `Reply`는 도구 호출이 없고 게시할 본문이 있는 완료 답이다. `Rest`는 화면 휴지나 다음 독립 입력으로 확인한 경계다. `Read`는 온전한 기록 한 묶음을 읽고 중지 요청까지 대조하는 시점이다. 여기서 `child`는 명령의 백그라운드 작업이다. 번호 0은 앞선 중지로 되돌아왔다가 이 턴을 연 글이다. `later`는 완료 답 뒤에서 시스템 알림으로 시작한 일이다. `owned`는 세션 행이 이 턴의 번호를 들고 있는지다. 재시작을 거치며 비워질 수 있다. 위임 결과를 요청자에게 보내기 위한 별도 조건은 기존 모델의 `WaitForOwnJob`이 다룬다.

| 전이 | 구현 | 불변식과 진행 조건 |
|---|---|---|
| Join, Consume, Reply | `ScreenTurn::consume`, `ScreenTurn::apply` | 다음 글이 와도 앞선 답에 대응하는 번호는 보존한다. |
| Rest, ExitChild, Read | `Screen::follow` | `EndedSeals`, `NoEarlySeal`, `NoChildWait`로 모든 합류 글과 완료 경계를 확인한 뒤 명령 종료를 기다리지 않고 답을 확정하는지 검사한다. |
| Wake, Read | `ScreenTurn::scan`, `judge_screen_turn` | 합류한 글의 답이 끝난 뒤 오는 시스템 알림은 후속 턴으로 넘긴다. `SingleJudgeParity`는 실시간과 복구가 같은 경계를 쓰는지 확인한다. |
| LoseAuthority, Crash, Adopt | `prompt_on`, `adopt_restarted_turns`, `ResumedTurn::observed`, `AgyProjection::resume_turn` | 권한 변경으로 정산이 끊긴 턴도 재시작한 턴과 같은 복구를 거친다. `NoRevival`은 기록을 읽기 전에 메일함을 활성화하면 깨진다. |
| Crash, Adopt, LoseOwner, Expire | `ScreenRecovery::read`, `HostedExecution::claim_turn_pg`, `ResumedTurn::heartbeat`, `Screen::follow` | `OwnerKept`와 `FinishedCloses`는 복구가 비어 있는 턴 번호를 되찾지 않으면 깨진다. 번호 없이 따라가면 소유 확인에서 복구가 끊겨, 답이 끝났고 읽히지 않은 합류 글이 남은 턴을 닫지 못한다. |
| Deny, Retry | `ScreenRecovery::read` | `claim_turn_pg`가 소유권을 거절하면 메일함을 열지 않는다. `ClaimBlocksMailbox`가 이 조건을 검사한다. |
| Crash, Read | `LiveReplay::record_screen_decision` | `DecisionImmutable`은 전달 전 재시작해도 저장한 판정이 바뀌지 않는지 확인한다. |
| Read, Crash, Deliver | `LiveReplay::save_seal`, `Plan::restore`, `AgyProjection::confirm_delivery` | `OnlyUnanswered`는 취소 안내의 대상이 합류 글과 턴을 연 글 가운데 미응답 글과 정확히 일치하는지 검사한다. `Settles`와 `QueueReleased`는 전달이 계속 가능할 때 정산 뒤 대기열과 입력 표시가 풀리는지 검사한다. |

`Fixed = FALSE`로 바꾸면 위임 턴의 명령 대기, 읽기 전 메일함 재활성화, 턴 번호를 잃은 복구의 반복 중단, 답 뒤의 일이 끝난 턴에 합쳐지는 문제, 취소 시 전체 글 안내가 재현된다. 소유권 재시도와 전송 기회가 반복되면 결국 한 번은 성공한다고 가정한다. 실제 전송 실패, 불완전한 파일과 강제 중단의 타이밍은 이 모델에서 제외한다.

## 모델 전이와 구현

| 전이 | 구현 | 판정 |
|---|---|---|
| Init | `restore`, `ScreenTurn::default`, `Screen::recover` | 소유권과 대화 확인 |
| Consume | `ScreenTurn::consume`, `ScreenTurn::apply` | 합친 입력과 단건 입력 대조 |
| Stop | `Screen::follow`, `ScreenTurn::interrupt` | 요청 확인 후 호스트에 중단 전달 |
| Observe | `ScreenTurn::apply`, `TurnProgress::observe`, `Screen::follow` | 도구, 발신자, 휴지와 종료 관측 |
| Boundary | `ScreenTurn::consume`, `Screen::follow` | 다른 입력에서 원래 작업 구분 |
| Retry | `Screen::recover`, `ScreenTurn::interrupt` | 복구 중인 화면에 중단 재요청 |
| Close | `ScreenTurn::interrupt`, `Screen::close` | 일반 턴의 소유한 화면 종료 확인 |
| Seal | `ScreenTurn::interrupt`, `Screen::follow` | 중지 성공과 거절 구분 |
| Discover | `Log::take`, `Screen::read_window` | 새 입력의 완성 줄 위치와 게시 이력 대조 |
| PostInput | `Screen::read_window`, `post`, `show` | 직접 입력 안내 게시 |
| Restart | `Window::cursor`, `restore`, `show` | 저장된 경계와 영수증 복원, 구버전의 연결 전 기록 제외 |
| TypedExit | `restore`, `Screen::read_window` | 호스트 또는 원래 프로세스 종료 |
| Provisional | `Screen::read_window`, `TurnProgress::observe` | 중간 답과 활동 전달 |
| TypedReady | `Screen::read_window`, `restore` | 답 완료, 다음 입력 또는 끝을 모를 때의 기존 만료 |
| TypedTerminal | `Step::cancelled`, `Screen::read_window` | 중단된 답의 본문 보존, 연속된 도구 취소 반영과 실패 구분 |
| FinishTyped | `Screen::read_window`, `show`, `seal`, `save_seal` | 끝 표시와 입력 번호를 함께 확정 |
| Admit | `restore`, `session/adopt/wait.rs`의 `waiting`과 `window_wait`, `drive_screen` | Discord 턴 인계 |
| IdleAgain | `restore`, `Log::position` | 다음 읽기 위치 이동 |
| RequestUnbind | `binding::request`, `external::request_release` | 해제 요청을 기록 |
| Freeze | `Window::update`, `binding::screen_window`, `restore` | 소유 노드에서 경계 확정, 측정 중 변경된 값은 다시 읽음 |
| Unbind | `restore`, `binding::delivered`, `binding::settle_ended`, `binding::finish` | 게시 완료 확인 뒤 연결 종료 |
| LateReply | `Screen::read_window`, `ScreenTurn::apply` | 경계 안의 시스템 알림 뒤 새 답을 별도 처리 |

`Advance`와 `Next`는 위 전이의 합이다. [검사 설정](AgyAcpScreen.cfg)의 `DirectEvidence`는 확정 전후 중단·실패 판정과 부분 답 보존을, `NoNewInput`은 해제 뒤 신규 턴 차단을 검사한다. `ReleaseWaits`와 `Released`는 요청 시 턴 보존과 최종 해제를 검사한다. `NoReopen`은 소유 노드가 확정한 경계를 다시 열지 않는지 검사한다. 원격 요청과 측정 사이에 파일에 쓰인 줄의 구분, 구버전 저장 형식, 파일 삭제, 개별 도구 카드, 실제 시간, 공급자가 기록하지 않은 글, Discord 전송 성공 여부는 이 모델의 검사 범위에서 제외한다.
