# 입력 owner drive 자가 재판정 설계

기준은 #8422 m2 `c7ad3ff2e1f550c4a050067d4c0131257bf668a6`이다. [진입점 전수표와 TLC](drive-recheck.report.md).

## 부작용 전수표

기준 HEAD에서 drive의 grant, handoff, 신호·deadline, settled callback을 따라갔다. 화면 판독 열은 기존 경로의 호출을 나타낸다. 타이머가 호출하는 판정에는 화면 probe를 연결하지 않는다.

| 경로 | 기준 코드 | 반복 호출 시 부작용 | 화면 판독 호출 여부 | 처리 |
| --- | --- | --- | --- | --- |
| lane wake, timing Front/finish, 실패 로그 | `src/services/discord/queue_io/input_owner/drive.rs:64-128`, `src/logging/intake_timing.rs:443,499` | 있음. task, again와 timing/attempt 로그 | 없음 | 타이머는 동일 task에 읽기 pass를 요청한다. 실제 grant에만 timing을 기록하고 보류 로그는 원본과 사유별로 합친다. |
| mailbox 상태 및 grant/claim | `src/services/discord/queue_io/input_owner/drive.rs:173-205`, `src/services/turn_orchestrator/queued_head/v2.rs:417-425,465-506,548-570` | 있음. 읽기 자체는 없음. grant/claim 번호 증가, held 소비, follower와 권리 변경 | 없음 | 비어 있음·막힘·read error를 actor에서 구별한다. 실제 handoff에서만 같은 원본과 fence를 확인하여 grant/claim한다. |
| context·target·lineage·prompt 판정 | `src/services/discord/queue_io/input_owner/target.rs:18-32,63-102`, `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:70-151,382-405,813-837,1571-1617` | 없음. context·라우팅·파일 metadata 조회. 영구 refusal은 별도 효과 | pane 존재 metadata 조회 있음, 캡처 없음 | origin, execution, actor gate로 route를 판단한다. remote placement, unsupported, invalid prompt는 기존 terminal 경계에 맡긴다. |
| restart gate, boot custody, writer placement | `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:190-222,1071-1084,1125-1167`, `src/services/discord/queue_io/input_owner/restart_gate.rs:122-134` | 있음. hold 상태, probe arm, 조건부 self-wake, 실패 로그 | writer 관측에는 없음, bootstrap probe는 별도 | actor/placement 값의 전이에서만 hold·arm한다. 기존 wake와 timer를 합친다. |
| synthetic busy 대기, active holder, session transition, 복구·uploads | `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:249-289,301-325,765-810,841-928,952-969`, `src/services/discord/queue_io/input_owner/ingress.rs:192-199`, `src/services/discord/router/message_handler/intake_turn/runtime_transition.rs:36-77`, `src/services/turn_orchestrator/queued_head/v2.rs:152-177` | 있음. lock 획득, 조건부 원본 회전/queue commit, watch arm·실패 로그. holder 조회만은 없음 | native host 판정은 존재·transcript·hook | 현행 입력 순서를 유지한다. 막힌 입력은 관측에서 멈추고 실제 기존 우선순위 전이만 actor에서 처리한다. |
| #8422 bound presence·dead-Bound, busy reobserve | `src/services/discord/router/message_handler/provider_dispatch/owner_input_start_wait.rs:39-129,141-165`, `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:204-259,524-545` | 있음. observe가 recovery를 호출할 수 있다. lease·행/큐·로그 변경. DB 조회도 있음 | endpoint 생존과 transcript 근거 | 관측 부분을 재사용한다. 기존 회복 권한이 확인된 전이에서만 정리한다. Unknown 자체로 반복 정리하지 않는다. |
| presence/activity와 불충분한 관측 | `src/services/discord/turn_presence/activity.rs:38-48,149-162,465-527,752-768`, `src/services/discord/turn_presence/supervisor.rs:836-876` | 있음. 전체 호출은 watch/revision, hold leaf와 effect-read guard를 만질 수 있음 | binding, host/activity, transcript. 타이머 콜백에는 캡처 없음 | 호스트 값 출처와 캐시를 재사용하고 publish/rearm은 전이에서만. 다른 세대나 Unknown은 보류한다. |
| Claude handoff journal, 전환 lock, close·refusal budget | `src/services/discord/queue_io/input_owner/claude_handoff.rs:55-237,261-320,347-480,484-518`, `src/services/turn_orchestrator/queued_head/v2/claude_handoff.rs:179-237` | 있음. journal 생성·핀·종료·포기, 보류 횟수·retain·outbox·로그·timer, 기존 권한의 pane close | 기존 close pin 확인 있음, readiness 캡처 없음 | 재판정에는 journal/대상/기존 due만 읽는다. 기존 적격 lifecycle edge만 close·계수·저장한다. |
| Person busy source·identity·lineage hold, late register | `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:29-91,95-202,224-267,320-390,454-510`, `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:1190-1289` | 있음. hold/identity/readiness 저장, 전이 로그, bind clear, register·watch·oneshot | host source/transcript/존재 확인, 기존 fast probe 별도 | 같은 front·episode·원인 유지. expected unwind가 끝난 실제 실행 경계에서만 register한다. |
| PendingUnplaced/Unstarted/Unproven, OwnLaunchTimeout, RootRecoveryHeld | `src/services/discord/router/message_handler/provider_dispatch/owner_input/preclaim_wait.rs:27-45`, `src/services/discord/router/message_handler/provider_dispatch/start_failure.rs:401-447,471-510`, `src/services/turn_orchestrator/queued_head/v2/retry_wait.rs:19-124,126-169`, `src/domain/retry_wait.rs:6-58`, `src/services/discord/queue_io/input_owner/pending_recovery.rs:24-50`, `src/services/discord/recovery_engine/herdr_reader.rs:319-326` | 있음. durable wait/seq, revoke, due budget, 기존 probe의 exact release commit 및 자격 있는 close | 기존 호스트·cause probe, 타이머 경로에는 화면 판독 없음 | Pending은 기존 exact host 증거로 조기 해제한다. Root는 기존 recovery retirement 권한에 맡기고 due·attempt 예산을 앞당기지 않는다. |
| 시작 준비 실패·권한 refusal 및 실제 start | `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:931-1069,1099-1113,1454-1565,1582-1624,1636-1755`, `src/services/discord/router/message_handler/provider_dispatch/start_failure.rs:20-70,120-201,213-381` | 있음. create/launch, 행과 토큰, rollback, 실패 횟수·terminal notice, 후속 wake | 기존 실제 TUI effect의 안전 확인 있음 | 확증된 terminal은 원래 1회 경계에서 처리한다. 실제 handoff에만 attempt budget과 권리 적용. |
| Decision event, terminal 및 receipt | `src/services/discord/queue_io/decision_drain.rs:89-118,136-208,210-285,307-383,386-426` | 있음. unapproved drop, PG 승인·진행·receipt/outbox, 재시도·로그 | 없음 | 재판정은 custody gate를 읽는다. event 진행과 receipt는 기존 identity로 실제 실행 또는 settlement에 붙인다. |
| reserve / intent, first-key fence, Submitted/uncertain/stop | `src/services/discord/queue_io/input_owner/pump.rs:54-109`, `src/services/discord/queue_io/input_owner/effect.rs:96-172`, `src/services/turn_orchestrator/queued_head/v2.rs:288-341,525-543`, `src/services/turn_orchestrator/queued_head/v2/retained.rs:96-153`, `src/services/claude_tui/owner_input.rs:108-185,215-250` | 있음. durable reserve와 intent·attempt receipt·writer lease·키 effect·settlement | 기존 실제 TUI guard 있음 | 같은 actor와 현재 writer epoch에서만 승인한다. head가 권리를 보유할 때는 해당 settlement만 기다린다. uncertain/cancelled/terminal은 기존 lifecycle의 책임이다. |
| Claude idle/cold 준비, modal, idle evidence, draft/deadline | `src/services/discord/queue_io/input_owner/effect.rs:184-218,223-265,273-283`, `src/services/claude_tui/hosting/warm_followup.rs:239-345`, `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:29-154` | 있음. arm, notice/로그, pre-key proof와 rollback, original due/terminal 저장 | 있음. 기존 일반 준비 경계에서 composer/modal/draft | 재판정은 호스트 evidence를 사용한다. 허가된 handoff 안의 기존 안전 확인을 효과 전 경계로 묶어 같은 보류에서 reserve/rollback/receipt의 재생을 억제한다. |
| Claude busy Veto, draft, stopped/uncertain | `src/services/discord/queue_io/input_owner/effect.rs:42-47`, `src/services/discord/queue_io/input_owner/effect/claude.rs:46-113`, `src/services/claude_tui/host_input/busy.rs:44-54,122-125,206-239,264-279`, `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:1763-1777` | 있음. modal/copy, draft/lock/source/load/ledger 사유의 arm, 안내, 로그·불확실 이벤트 | 있음. 기존 writer/fast watch | 기존 waits 분류와 NoKeyYet 권한을 유지한다. 보류 edge만 arm·안내, 불확실은 재전송 금지. |
| Codex busy tmux/Herdr/idle와 InvalidInput | `src/services/discord/queue_io/input_owner/effect.rs:51-74`, `src/services/discord/queue_io/input_owner/effect/codex.rs:29-77,108-153,159-245,250-283` | 있음. lease/stash/ledger, payload·veto/uncertain event, composer probe arm | 있음. 기존 composer·draft 판독과 probe | lock/pane/modal, draft 계열, steering/turn/source/load/ledger, 모호한 중복의 이유를 typed tag로 기록한다. InvalidInput은 기존 terminal 경계다. |
| ingress hold 안내, follower와 claim | `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:318-343`, `src/services/discord/queue_io/input_owner/ingress.rs:148-188,203-246,262-288` | 있음. follower 조회·queue notice claim 저장·Discord 게시. claim 뒤 HTTP 실패 가능 | 없음 | 사유가 바뀔 때만 후보를 만든다. ticket의 기존 영속 1회 claim이 추가 후보를 차단할 수 있다. |
| NotSent handback marker, 확인/불확실 view | `src/services/discord/router/intake_gate/busy_inject.rs:164-194`, `src/services/discord/router/message_handler/busy_retry.rs:179-186,203-313` | 있음. 대기 읽기, reaction/marker·view 상태·outbox | 없음 | handback 또는 보류 사유 변화에서만 요청한다. 원본 generation과 기존 view dedupe 유지. |
| busy retry, 기존 placeholder cleanup 및 release | `src/services/discord/router/message_handler/busy_retry.rs:32-107,110-175`, `src/services/discord/router/message_handler/intake_turn.rs:1668-1707`, `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:432-451` | 있음. requeue, placeholder delete, mailbox release, 로그 | 없음 | 기존 정상 실행의 취소·cleanup 경계에서만 실행한다. |
| settled callback, owed notice·receipt | `src/services/discord/queue_io/input_owner/drive.rs:120-122`, `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:350-369`, `src/services/discord/queue_io/input_owner/notice.rs:8-35,40-115`, `src/services/queue/cancel_effects.rs:456`, `src/services/discord/queue_io/decision_drain.rs:386-426` | 있음. restart kick, detached notice, PG/outbox/ack, receipt, 실패 warn | 없음 | 기존 의무 전이에서 실행한다. 재시도는 기존 durable dedupe 및 due에 맡긴다. 단순 dry pass에서 settled 효과를 반복하지 않는다. |
| held_watch arm, probe, wake, generation | `src/services/discord/queue_io/input_owner/held_watch.rs:65-70,92-112,113-168`, `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:475-499`, `src/services/discord/queue_io/input_owner/drive.rs:113-116` | 있음. armed 슬롯, generation·task, probe, wake. 기존 조기 release의 exact commit 가능 | 있음. TUI fast path만. cause/transcript probe 종류도 있음 | 같은 front/사유/binding에 한 세대. 타이머에서는 arm·read를 호출하지 않는다. moved/empty 때 취소하고 비동기 결과에 exact fence를 적용한다. |
| deadline arm·tick / 확인·retention | `src/services/discord/queue_io/input_owner/drive.rs:132-170`, `src/services/discord/queue_io/input_owner/recovery.rs:49-52`, `src/services/turn_orchestrator/queued_head/v2/retained.rs:44-93`, `src/services/turn_orchestrator/queued_head/v2/retry_wait.rs:166-169,189-209` | 있음. detached sleep과 tick, due 소비·보존·저장·경고 | 없음 | 미리 읽은 due는 actor에서 재확인 후 기존 tick을 실행한다. 큐가 비거나 세대가 끝나면 대기를 해제한다. 보존·확인 시각을 앞당기지 않는다. |

## 설계

### Queue와 timer의 소유권

1. `src/services/discord/queue_io/input_owner/drive.rs:113-116`의 Held 처리와 `src/services/discord/queue_io/input_owner/drive.rs:184-205`의 no-grant/stalled 종료를 하나의 판정 루프로 연결한다. actor에서 `items`, `head_injection`, 현재 원본과 세대, grant blocker, 기존 due를 함께 읽는다. `front() == None`이어도 head·close/effort·retry wait에 가려진 일이 남을 수 있다. head가 실행권을 갖는 동안 정산 상태를 관찰한다. active/unknown head를 다시 보내거나 retained-only 원본을 재큐잉하는 경로는 추가하지 않는다.
2. 채널별 단일 drive task가 판정, monotonic timer, coalesced wake를 다룬다. 계속 막히면 1→2→5→10→10초 간격이다. 새 입력 및 turn boundary의 기존 wake는 `again`을 세우고 `Notify` permit을 남긴다. 대기 전에 notification을 등록하고 flag를 재확인한다. wake가 들어오면 즉시 판정하고 다음 기다림을 1초로 되돌린다. timer expiry는 wake reset을 일으키지 않는다. 현재 pass가 실행 중이면 기존 권리를 유지하고 끝난 직후 한 번 더 본다.
3. 기존 수락과 boot 채택이 drive를 시작한다. actor가 첫 work snapshot과 queue 활동 구독을 함께 넘긴다. queue commit은 empty/nonempty 및 현재 원본 세대의 변경만 알린다. 외부 cancel/clear/terminal commit가 빈 큐를 만들면 이 신호가 대기를 종료시킨다. actor 종료나 대체는 해당 세대의 task를 끝낸다. 빈 큐 판정과 새 수락이 겹치면 기존 running/again release·reacquire 순서로 wake를 넘긴다. transient read error는 빈 큐와 구별하고 actor가 살아 있는 pending episode에서만 retry한다.
4. 기존 `arm_deadline` 신호와 detached deadline sleep을 같은 lane에 통합한다. `min(next_recheck, exact_owner_due)` 하나만 기다린다. 기존 wall-clock due는 actor에서 현재 milestone과 시각을 확인한 뒤 소비한다. 빈 큐면 sleep을 drop하고 별도 TUI watch를 정확한 세대로 취소한다. 이미 실행 중인 bounded blocking probe는 결과를 폐기한다. 독립 restart/handoff journal 작업과 이미 청구된 영속 의무는 기존 lifecycle에서 정산한다. 빈 큐 판정은 채널의 입력 재판정 작업을 대상으로 한다.
5. TUI `held_watch`는 화면 회복을 먼저 감지할 수 있다. 같은 원본/사유/binding의 세대를 유지하고 새 probe로 교체하지 않는다. watch wake, turn boundary, 새 입력과 timer가 겹치면 같은 실행권에 합친다. 이전 watch의 결과는 세대와 현재 front가 모두 일치할 때만 wake를 보낸다. watch 생존이나 결과는 재판정의 진입 조건에 없다.

### 호스트 중립 판정과 실제 effect

루프는 기존 판정이 호스트에서 읽는 `Idle / Busy / Unknown`과 현재 readiness, source·execution 세대만 전달 조건으로 받는다. tmux·Herdr TUI의 입력은 turn presence, transcript와 hook 근거다. 사람·합성 origin의 기존 route 규칙은 그대로 적용한다. 현재 helper가 읽기와 publish/recover를 함께 수행하는 곳은 기존 판정의 관측 부분을 분리한다. 호스트별 선택은 기존 값을 읽는 경계에 둔다. scheduler·backoff·queue lifecycle은 호스트 종류를 입력으로 받지 않는다.

기존 pane capture, draft와 composer 검사는 허가된 정상 TUI handoff의 safety fence 및 기존 `held_watch`에 있다. timer가 호출하는 준비도 판정에는 화면 판독을 추가하지 않는다. 반복되는 reserve→rollback·receipt·DB 쓰기는 기존 pre-key guard를 효과 전에 한 번 소비하도록 경계를 정리한다. 기존 writer lease, NoKeyYet, exact owner와 epoch의 유효성은 첫 키까지 보존한다. 그 사이에 실행 권한이 바뀌면 drop하고 다음 pass가 지금의 근거를 읽는다. 이 경계를 동일 lock에서 지킬 수 없는 기존 leaf는 구현 레그에서 따로 손볼 대상이다.

화면에만 드러나는 조건에는 관측 한계가 있다. modal이 닫혀도 호스트가 같은 근거만 발행하면 timer는 그 차이를 관측할 수 없다. 기존 TUI watch가 그 회복을 빠르게 읽을 수 있다. 상태 차트 liveness는 호스트가 제공하는 전달 조건과 owner gate가 풀리는 경우를 검증한다. 허가된 정상 handoff는 기존 writer guard를 통과해야 한다. 화면 변화만 있는 상태에 대한 독립적인 10초 전달 보장은 이 호스트 계약만으로 성립하지 않는다.

영속 retry wait의 30~300초 정책과 never-started close authority는 `src/services/turn_orchestrator/queued_head/v2/retry_wait.rs:5-9,126-147`에 있다. timer는 Pending의 기존 exact cause 해제 근거만 사용한다. `wait_seq`, ticket/front 신원, 실행 nonce와 actor 세대가 일치할 때 기존 disarm을 호출한다. RootRecoveryHeld는 원래 retirement의 해제를 관측한다. 새 recheck가 기존 due나 attempts를 소비하거나 닫기 권한을 새로 얻는 경로는 없다.

#7583 HerdrCoreHost도 동일한 호스트 값 계약을 사용한다. `hc events`와 connect의 현재 snapshot이 준비도·working을 제공하고, 실제 제출 경계에서 기존 `send --if idle|working`의 수락·조건 불일치·불확실을 해석한다. interrupt는 기존 host effect 경계에 두고, reconnect 때 이전 event sequence의 준비도를 폐기한다. 수락이 불확실하면 기존 head/receipt를 정산한다. scheduler에는 초안, composer, 화면 watch가 필요하지 않다. 이 기준 HEAD에는 구현이 없으므로 boot·reconnect 계약은 #7583 설계 §11에 있다. [Herdr Core와 F4](https://github.com/itismyfield/AgentDesk/blob/e6d6e69af38e74ce4b69b00d2ae051ab514ce6a6/docs/design/i7583-session-host.design.md#L572-L581)

### 보류 부작용의 한 번 경계

같은 원본의 기존 routing identity와 host/actor 세대에 최근 typed hold reason을 연결한다. 오류 문자열의 경로·nonce·시각·상세 문구 변화는 reason에 포함하지 않는다. A→B→A 또는 원본 세대 변경은 새 보류로 처리한다. 단순 재판정은 grant stage, 동일 로그·안내 후보, marker, watch arm, retry count, durable hold commit을 반복하지 않는다. 기존 ticket의 영속 notice claim과 outbox dedupe를 사용한다. 사용자 notice 실패의 정산은 기존 영속 의무 경계에 맡긴다. 로그용 메모리는 프로세스 재시작에서 새로 시작한다.

조각 3 구현(#8458)은 `input_owner/hold_once.rs`에서 보류의 관측과 안내·marker 처리 완료를 따로 기록한다. 조기 반환으로 관측만 기록한 보류는 이후 효과 처리에 도달하면 한 번 처리한다.

| 부작용 | 단순 재판정의 계약 | 증명 |
| --- | --- | --- |
| 보류 WARN | 같은 보류에서는 1회 | `drive_tests/retry_wait_tests.rs` `repeated_wakes_of_one_typed_hold_warn_and_arm_once_until_its_hold_changes` |
| watch arm | 살아 있는 watch를 유지하고 새 probe는 예비로 둔다. watch가 끝나면 예비를 읽는다 | 같은 시험 |
| 안내 후보·marker | 새 보류마다 1회 | `handoff_retry_tests.rs` `held_once_tests::re_judging_one_hold_reaches_its_notice_and_marker_once` |
| 보류 안내 게시 | ticket의 영속 claim을 먼저 쓰고 한 번만 게시한다(`ingress.rs` `held_once`). 이 안내에는 outbox가 없고 게시 실패를 다시 시도하지 않는다. 재판정은 실패한 게시를 다시 보내지 않는다 | 같은 시험(첫 게시 500 뒤 POST 추가 0) |
| owed notice outbox | 재시도는 settled callback의 `notice::drain`이 PG due와 dedupe로 계속한다. 이 조각은 settled를 바꾸지 않는다 | `owed_drop_tests.rs` `a_failed_notice_post_still_settles_what_a_removal_owes_pg`, `notice_tests.rs` `owed_notices_post_once_by_kind_and_a_local_submit_owes_none_pg` |
| 영속 쓰기 | 같은 보류의 재판정은 큐 파일을 다시 publish하지 않는다(같은 바이트 commit은 `v2/commit.rs`에서 쓰지 않는다) | `held_once_tests`의 inode·바이트 고정 |
| grant stage | timing의 Front stage는 첫 grant 값을 유지한다. grant 번호는 메모리에만 있다 | `intake_timing_tests.rs` `one_line_per_message_follows_the_trace_across_tasks_and_threads` |
| retry count | Claude handoff 예산은 기존 backoff due가 지난 판정에서만 쓴다. due 전 재판정은 시작도 계수도 하지 않는다 | `claude_handoff/tests/custody_tests.rs` `a_reboot_mid_backoff_resumes_the_same_budget` |

## 수용 시험과 위험

| 이슈 DoD | 구현 레그 수용 시험 |
| --- | --- |
| Wake·arm 누락, 조건 해제 뒤 10초 안에 전달 | `a_held_front_is_delivered_without_a_wake_or_an_armed_probe`는 가짜 호스트로 첫 Held 뒤 상태만 바꾼다. 실제 전달 1회, 추가 wake/arm 0. 별도 가상 시간 시험에서 1/2/5/10/10초 및 capped interval 경계를 확인한다. |
| 빈 큐에 timer/작업 없음 | 초기 empty, 성공, 외부 cancel/clear, exact head settlement와 actor 종료에서 timer/watch task 종료. 가상 시간 진행 후 관측·handoff 호출 수 고정. 마지막 empty와 새 수락의 경합에서 lost wake와 parallel grant 0. |
| 동일 보류 로그·안내 반복 없음 | 같은 typed reason으로 다섯 번 timer/wake 뒤 로그 1, notice claim/게시 최대 1, marker·write·arm 횟수 고정. A→B→A, 원본 세대 교체, 실패한 outbox retry 및 stale watch도 검사한다. |
| 상태 차트 RED/GREEN | 바뀐 cfg 8건에서 `QueueEventuallyDelivered` 확인. 구현의 timer→판정 전이만 끈 뮤턴트는 runtime RED를 내야 한다. 이후 원복 바이트 확인. |
| #8422·#8323 회귀 | #8422 m2의 `owner_input_start_wait_tests.rs`, `provider_dispatch_herdr_dead_bound_tests.rs`, `provider_dispatch_herdr_missing_input_tests.rs`, `provider_dispatch_herdr_missing_success_tests.rs`. #8323의 tmux busy 및 직접/백그라운드 turn 종료 fixture와 #8324 E-68을 실제 선택해 검증한다. |
| 배포 관측 | 배포 후 첫 1시간에 Herdr·tmux 검증 채널에서 각각 원본을 하나만 보류한다. 같은 사유로 5회 이상 재판정된 구간의 `owner front not delivered` WARN을 채널·사유로 집계하고, 해당 원본을 참조한 Discord 보류 안내를 메시지 ID로 센다. 사유가 안내 대상이고 게시가 성공한 구간에서 합격선은 WARN 1건, 안내 1건이다. 조건 해제 뒤 tick 회복 여부와 보류 지속 시간, 재판정 수도 배포 기록에 남긴다. |
| 호스트 중립 | 가짜 HC에서 idle·working·unknown, conditional mismatch, reconnect, 제출 불확실을 검사한다. 자동 판정 화면 probe 0, 불확실 뒤 resend 0, 기존 TUI watch fast path를 별도 검증한다. |

TLC의 초 단위는 스케줄링, mailbox와 실제 transport 지연을 추상화한다. 현재 warm readiness는 오래 기다릴 수 있다(`src/services/claude_tui/hosting/warm_followup.rs:248-334`). 따라서 읽기 경계를 짧게 하고 host 준비도가 관측되는 시각과 실제 완료 시각을 각각 시험한다. 명세가 보여 주는 것은 최대 10초 간격의 재판정과 eventual delivery다. 무제한 transport/actor 지연이나 화면에만 드러나는 변화를 포함한 10초 완료 보장은 잔여 한계다.

- 경계 시각. monotonic recheck와 실제 due 각각 직전·동시·직후에 조건 변경과 wake를 배치해 정확히 한 권리만 소비하는지 본다.
- 동시성. cancel/reopen/새 epoch와 timer/old watch를 경합시켜 exact owner·watch key와 한 lane을 검증한다.
- 옛 형식. 영속 포맷을 그대로 사용한다. restored retry wait 및 active/uncertain head를 옛 snapshot에서 복원한다.
- 실행 가능한 가드. spy로 반복 로그, notice, PG writer, writer safety guard, screen probe 호출을 관측한다.
- 잘못된 0/PASS. 선택 수, RED 실패 이름과 exit, GREEN 및 mutation 결과를 기록한다. E-68 known-gap/skip은 미통과다.
- 같은 파일의 타 레그. #8422 파일은 이미 기준 HEAD에 있다. #8323 tmux idle evidence의 설계 접점은 `src/services/discord/queue_io/input_owner/effect.rs:253-264`, `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:772-809` 및 turn boundary·안내다. 로컬·원격 리뷰 ref에서 #8323 구현 diff가 조회되지 않아 실제 파일 중첩은 미확정이다. 연결된 E-68 재현은 `03bf6ec3ab`, `docs/e2e/multi-provider-e2e.md:143-149`에 있다.
- main에 이미 있는 동작. `a0f46b03165bf3d37eccadbebc0d62eb47464b21`의 `src/services/discord/queue_io/input_owner/drive.rs:87-128,132-170`와 `src/services/discord/queue_io/input_owner/held_watch.rs:98-112`에 admission wake, single drive 및 deadline/probe가 있다. 기존 보류 뒤 wake 소실과 stale deadline sleep을 같은 범위에서 다룬다. 기존 종료 권한은 `src/services/turn_orchestrator/queued_head/v2/retry_wait.rs:126-147`의 due와 exact claim으로 한정된다.

예상 prod 16파일 / +830줄. scheduler·queue 상태와 취소 5파일 +280, host 관측·exact retry 5파일 +260, handoff 효과와 안내 억제 4파일 +210, TUI fast-watch lifecycle 2파일 +80. giant `owner_input.rs` 및 `intake_turn.rs`에는 호출 교체와 블록 이동만 한다. 독립 관측, timer 및 보류 전이는 child에 둔다. pre-key 권한을 합치는 범위가 늘면 scheduler와 효과 경계 작업을 별도 조각으로 검산한다. 사람·기계 차선 분리와 pre-key 10초 퇴출 정책은 이 설계의 변경 범위 밖이다.
