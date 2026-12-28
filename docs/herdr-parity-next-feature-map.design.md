# 사용자 동작 전수표: Herdr, hc, rex

기준은 이 문서를 마지막으로 고친 커밋의 소스다(2026-12-28). 표의 줄은 [사용자 기능 지도](user-feature-map.md)의 현재 48줄 전부와, 지도에 없는 전환·종료·외부 세션 묶기 및 은퇴 확인 29줄이다. 예전 표는 tmux와 Herdr를 견줬고 [옛 커밋](https://github.com/itismyfield/AgentDesk/blob/31658ab9369708197ce6f0cfa0d90ff681abce33/docs/herdr-parity-next-feature-map.design.md)에 있다.

**결론: #7583의 "다름 0, 또는 남은 줄마다 불가피한 이유와 사용자 확인" 기준은 아직 채워지지 않았다.** hc와 rex에서 다르거나 확인하지 못한 줄은 4절에 모았다. 사용자가 확인한 차이는 10·56번이고, 다른 차이와 미확인 항목은 남는다. 61번의 결함은 #11572로 고쳤다. 68–71번은 별도 확인 조각의 범위다.

| 판정 | 근거 | hc | rex |
|---|---|---:|---:|
| 같음 | 실측 | 14 | 12 |
| 같음 | 시험 | 13 | 16 |
| 같음 | 코드 | 29 | 30 |
| 다름 | 실측 | 0 | 0 |
| 다름 | 시험 | 2 | 2 |
| 다름 | 코드 | 1 | 1 |
| 미확인 | - | 11 | 10 |
| 해당 없음 | - | 7 | 6 |
| 합계 | | 77 | 77 |

## 1. 읽는 법

| 판정 | 뜻 |
|---|---|
| 같음 | `기준 동작` 칸에 적은 대로 움직인다 |
| 다름 | 사용자에게 보이는 결과가 기준과 다르다 |
| 미확인 | 코드만으로 말할 수 없거나, 아직 돌려 보지 않았다. 63번의 부분(코드)도 실물 미확인으로 집계한다 |
| 해당 없음 | 그 호스트에 없는 기능이거나 은퇴한 기능이다 |

괄호 안은 근거의 세기다. **실측**은 실물 hc·rex에서 본 것, **시험**은 두 호스트를 흉내 낸 `FakeCore`로 도는 시험, **코드**는 호스트를 묻지 않는 같은 함수를 지난다는 뜻이며 따로 돌려 보지는 않았다. 시험은 이 문서에서 다시 돌리지 않았고, 통과 여부는 PR CI가 말한다. 두 호스트가 같은 길을 지나면 근거는 한 번만 적었다.

## 2. 실측과 사용자 결정

| 이름 | 언제, 무엇을 | 결과 |
|---|---|---|
| [M1](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8045070806) | 12-25 05:12, hc 0.1.23·rex 1.0.1, Discord 없이 첫 글 | hc·rex × Claude·Codex 각각 3번 중 3번 |
| [M2](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8057245760) | 12-25 14:27, hc Codex 새 세션 첫 글(격리 드라이버) | 3번 중 3번, 겹쳐 들어간 글 0 |
| [M3](https://github.com/itismyfield/AgentDesk/issues/7583) | 12-25 15:28부터, 시험 스레드 두 개를 hc로(이슈 본문 "hc 실기 1차") | 같은 대화 2/2, 새 대화 첫 글 Claude 3/3·Codex 3/3, 그림 1/1, 답 도중 중단 뒤 이어 묻기 2/2 |
| [M4](https://github.com/itismyfield/AgentDesk/issues/7583) | 12-25 16:07(hc)·17:14(rex), 14단계 답 도중 배포 재시작(이슈 본문) | Claude·Codex 모두 끝까지 마치고 답 1번씩 |
| [M5](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8060435659) | 12-25 16:47–16:52, 배포본 `9a1ad474d`, 쉬는 채널의 엔진 바꾸기 | Claude hc→rex→hc→rex, Codex hc→rex. 앞 대화를 기억함 2/2·1/1. rex 새 대화 첫 글 3/3씩 |
| [M6](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8069031695) | 12-25 23:33–23:40, 배포본 `462ba3ad3`, Claude가 답하는 도중 글 두 개를 보내고 바꾸기 | hc→rex, Herdr→hc 2번 중 2번. 이때 찾은 결함 둘은 #11325에서 고쳤고, 고친 뒤 실물로는 아직 보지 않았다 |
| [M7](https://github.com/itismyfield/AgentDesk/issues/8265) | 12-25 20:35, 배포본 `960ca2fac4`, **Herdr**의 외부 Claude 묶기 | 다른 노드 3번, 입력 6/6, 순서 3/3, 스레드마다 답 1번, 부모 채널 0건 |
| M8 | 12-26 오전, 답하는 도중 Discord 글 하나를 더 보내기(`i7583-rex-names-first` 지시서에 적힌 코디 실측, 고치기 전) | 글이 안내로 다시 올라온 수: rex 5번 중 5번, hc 1번 중 1번, Herdr 3번 중 0번 |
| M9 | 12-26 11:00쯤, 따로 띄운 rex 1.0.1과 1.1.0-preview.4, 서버를 SIGTERM과 SIGKILL로 끝내고 다시 띄우기(4가지) | 네 가지 모두 같다. 세션 2개 → 다시 뜬 뒤 2개, 2개를 더 만들고 다시 띄우면 4개. 남은 세션은 전부 빈 셸이고 처음에 띄운 프로그램은 없다. 세션·블록 번호와 라벨은 그대로다. 프로그램은 실제 Claude 대신 쓴 대역이다 |
| M10 | 12-26 11:44쯤, 따로 띄운 rex 1.0.1 | 프로그램이 스스로 끝나거나 블록만 닫으면 블록 없는 세션이 목록에 남는다. 서버를 다시 띄워도 남는다. 다시 띄운 뒤 남은 셸은 자식이 없고 전경이 자기 자신이다. `session.list_blocks`는 떼어 놓은 블록도 센다. `session.destroy`로 지우면 세션이 하나 준다 |

| [M11](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8137201039) | 12-28, 재시작과 답 도중 전환 | rex Claude `/restart` 5/5, hc Claude·Codex `!restart` 각 5/5. Codex의 두 글은 한 번씩 순서대로 답했으나 전환 방향은 기록으로 확인하지 못했다. 답 종료 뒤 게시 전 전환은 Claude·Codex 성공, 뒤에서 명령이 도는 rex→hc 전환은 Codex만 성공 |
| [M12](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8138236848) | 12-28, 모델·Codex fast | hc·rex 모델 적용 합계 4/4. #12274 배포 뒤 rex fast 2/2, hc fast는 고치기 전에 관측. rex Codex의 명령 거절은 `/terminal rex`로 정정됐으며 `/restart` 실측값은 없다 |
| [M13](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8090171734) | 12-26, #11572 배포 뒤 hc에서 실행 중 프로세스 종료 | Claude·Codex 각 1회, 종료 안내 각 1회, 세션 행 해제, 다음 글에 새 프로세스가 떠서 답함. rex는 미실측 |
| M14 | 코디 보고서 `i7583-late-1032` 5절 및 `i11414-recheck2-mac` | 같은 노드의 rex 창에서 시작한 Claude를 묶어 두 글에 순서대로 답 각 1회, 부모 답 0건, 이어 연 세션은 hc. hc 창에서 시작한 Claude 다시 붙이기 1/1, 새 스레드 답 1회, 옛 스레드 새 글 0건. hc 두 글 순서·부모 답 수는 미확인 |

M7은 Herdr에서 잰 값이라 `기준 동작` 칸에만 쓴다. hc와 rex의 결과로 세지 않는다.

| 이름 | 사용자 결정 |
|---|---|
| [U1](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-7211830575) | 11-27: hc 터미널은 사람이 붙어 함께 쓰는 채널이 아니다. 화면 판독과 초안 감지를 가져가지 않는다 |
| [U2](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-7231323150) | 11-28: 유휴 정리는 hc에도 같은 계약으로 넣는다 |
| [U3](https://github.com/itismyfield/AgentDesk/issues/7583) | 12-19 `osc-a2ui-1219`(이슈 본문): 상태는 프로그램이 낸 신호로 받고, AgentDesk는 화면을 읽지 않는다 |
| [U4](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8039050030) | 12-24 `lean7583 ③`: Claude `/model`과 `/effort ultra`는 쉴 때 같은 대화로 다시 여는 방식으로 hc·rex에만 넣는다 |
| U5 | 11-13 20:15: `/restart` 인사말이 대기 글보다 먼저 나가는 순서를 승인([설계 §3.8](herdr-parity-restart.design.md#38-tmux와의-차이-전수와-남은-결정)) |
| [U6](https://github.com/itismyfield/AgentDesk/issues/11414) | 12-26: 밖에서 띄운 세션을 hc와 rex에서도, Claude·Codex·agy 모두 스레드에 붙이고 뗄 수 있게 한다. Herdr는 그 뒤에 지운다 |
| U7 | 12-26: 세션 이름은 채널 이름, 스레드면 스레드 이름으로 하고 창 이름은 provider 이름으로 한다(`i7583-rex-names-first` 지시서) |

## 3. 전수표

| 번호 | 기능 지도 ID / 사용자 동작 | 기준 동작(Herdr) | hc | rex | 근거 |
|---:|---|---|---|---|---|
| 1 | `busy-input` / 사용자 입력이 진행 턴에 합류 | 도는 턴에 글을 한 번 넣는다. 승인·질문을 기다리는 중에도 넣는다. 대상을 확인하지 못하면 대기열에 둔다 | 같음(시험) | 같음(시험) | 코드 `src/services/discord/router/intake_gate/busy_inject.rs:143`. 시험 Claude `src/services/discord/queue_io/input_owner/effect_tests.rs:298`, Codex `src/services/discord/queue_io/input_owner/effect_tests.rs:399`가 양 FakeCore에서 실행 확인 뒤 입력 1회를 단언한다. |
| 2 | `busy-input` / 사람이 터미널에서 먼저 시작한 턴 | 터미널에서 시작한 턴을 알아보고 다음 글을 그 턴에 넣는다. 세션이 바뀌었으면 보류한다 | 해당 없음 · hc 터미널은 사람이 붙어 함께 쓰지 않는다(U1) | 미확인 · 같은 함수를 지나지만 rex 창에서 먼저 시작한 턴으로 본 시험과 실측이 없다 | 코드 `src/services/discord/turn_presence/activity/unbound/hosted_bound.rs:21`와 :92–111. rex 창에서 직접 시작한 턴의 실물은 아직 보지 않았다. |
| 3 | `campaigns` / 캠페인 진행·승인·실행 투영 | 이슈 원장에서 진행·실패·대기를 읽어 보여 준다 | 같음(코드) | 같음(코드) | 원장 조회라 터미널 호스트를 묻지 않는다. 시험 `src/db/campaigns/tests.rs:533` |
| 4 | `cancel-stop` / 활성 턴의 `/stop`·`!stop`·HTTP Cancel | 도는 턴을 멈추고, 기다리던 사람 글은 남긴다. 실행이 바뀌었으면 거절한다 | 같음(실측) · 멈춘 뒤 이어 묻기 2번 중 2번(M3) | 같음(시험) | 코드 `src/services/discord/commands/stop.rs:110`. 시험 `src/services/discord/turn_stop/codex_stop_delivery_tests.rs:71` |
| 5 | `cancel-stop` / `/stop` 걸린 턴 해제 | 취소한 턴이 남아 있으면 그 세션이 끝난 것을 확인한 뒤에만 턴을 풀고 기다리던 글을 시작한다 | 같음(시험) | 같음(시험) | 코드 `src/services/discord/zombie_foreground_release.rs:165`. 시험 `src/services/discord/turn_stop/hosted_stop_pane_tests.rs:29`가 두 호스트에서 끝난 실행만 해제한다. |
| 6 | `cancel-stop` / API `POST /api/agents/{id}/turn/stop` | 활성 세션의 턴을 멈추고 대기열은 남긴다. 멈출 대상을 확인하지 못하면 거절한다 | 같음(코드) | 같음(코드) | 코드 `src/server/routes/agents_stop.rs:16`, `src/services/agents/turn.rs:42`. 확정된 실행 기록이면 호스트를 묻지 않는다. 멈추는 동작은 4번과 같다 |
| 7 | `cancel-stop` / UI·API Terminate/force-kill | 지정한 실행이 맞을 때만 세션을 끝낸다. 사전 거절은 409, 종료 요청 뒤 결과 확인 불능은 500으로 성공 처리하지 않는다 | 같음(시험) | 같음(시험) | 코드 `src/services/discord/session_termination.rs:1128`, `src/server/routes/session_termination.rs:118`. 시험 `src/services/discord/session_termination_route_tests.rs:144`·:193 및 `src/services/session_host/registry/tests.rs:59`가 실행 불일치·종료 뒤 확인 불능·대상 한정 종료를 본다. |
| 8 | `cancel-stop` / `/cancel-queued` | 글 번호로 대기 글을 취소한다 | 같음(코드) | 같음(코드) | 대기열만 고치고 터미널을 부르지 않는다. 코드 `src/services/discord/commands/control.rs:527` |
| 9 | `dm` / DM 대화 퇴역·채널 알림 분리 | DM은 턴을 시작하지 않는다 | 같음(코드) | 같음(코드) | 터미널을 고르기 전에 거절한다. 근거는 [기능 지도](user-feature-map.md)의 같은 줄과 같다 |
| 10 | `effort-model` / Claude `/model` | 저장하고, 떠 있는 세션에는 적용하지 않는다. 다음에 새로 여는 세션부터 쓴다 | 다름(시험) · 쉬는 세션이면 다음 글에서 닫고, 같은 대화를 새 모델로 다시 연다 | 다름(시험) · hc와 같다 | 코드 `src/services/session_host/hosted_turn_launch.rs:254`. 시험 `src/services/session_host/hosted_turn_launch/tests.rs:1163` |
| 11 | `effort-model` / Claude `/effort`·`/fast` | 떠 있는 세션에 바로 적용한다. 세션이 없으면 저장하고 다음 기동부터 쓴다. `ultra`는 56번 | 같음(코드) · effort는 시험, fast 성공은 코드까지 | 같음(코드) · hc와 같다 | 코드 `src/services/session_host/hosted_run.rs:256`. effort/compact 시험 `src/services/discord/commands/tui_passthrough/hosted_settings_tests.rs:355`는 양 호스트. hc의 fast 실패 시험 :305는 저장·기존 실행 보존만 확인하며 fast 성공은 코드 근거다. |
| 12 | `effort-model` / Codex 메시지 본문 `/model` | 모델을 고르는 길을 안내하고 턴을 시작하지 않는다 | 같음(코드) | 같음(코드) | 터미널을 고르기 전에 끝난다. 코드 `src/services/discord/router/message_handler/pre_admission_control.rs:66` |
| 13 | `effort-model` / Codex `/effort`·ultra | 저장하고, 세션을 닫은 뒤 같은 대화를 새 effort로 다시 연다 | 같음(코드) | 같음(코드) | 코드 `src/services/discord/commands/effort_restart/hosted.rs:29`. |
| 14 | `hc-handoff` / tmux→Herdr 넘김 | 은퇴. tmux 호스트를 지워(#10482) 넘길 출발지가 없다 | 해당 없음 · 엔진을 바꾸는 동작은 50번부터 본다 | 해당 없음 · hc와 같다 | 지운 커밋 `9b3828bab0` |
| 15 | `hc-handoff` / 터미널 UI 배치 | 채널마다 Herdr의 workspace·tab·pane을 만든다 | 다름(코드) · 채널마다 hc 세션 하나를 만든다 | 다름(코드) · 채널마다 rex 세션 하나를 만든다 | 코드 `src/services/session_host/hc/host.rs:79`, `src/services/session_host/rex/host.rs:138` |
| 16 | `message-delivery` / Discord 채널 첫 입력·idle 후속 | 첫 글이면 세션을 열고, 다음 글은 같은 세션에 넣는다. 글마다 한 번만 들어간다 | 같음(실측) · M1, M2, M3 | 같음(실측) · M1, M5 | 코드 `src/services/session_host/hosted_turn_launch.rs:56`, `src/services/session_host/hosted_turn_launch.rs:116`. 시험 `src/services/session_host/hosted_turn_launch/tests.rs:740` |
| 17 | `message-delivery` / 출력 본문·placeholder·도구 카드·푸터 | 공통 출력 작성기가 답과 도구 카드, 푸터를 쓴다 | 같음(실측) · 14단계 답이 한 번 올라왔다(M4). 카드·푸터만 따로 보지는 않았다 | 같음(실측) · hc와 같다(M4) | 호스트 화면이 아니라 provider 기록을 읽는다. 코드 `src/services/tui_o/channel_policy.rs:618` |
| 18 | `message-delivery` / API `turn/start`·`turn/deliver` 직접 채널 | 같은 접수 길로 턴을 시작하거나 대기열에 넣는다 | 같음(코드) | 같음(코드) | 코드 `src/services/discord/health/turn_deliver.rs:419` |
| 19 | `message-delivery` / API의 idle transcript 제출·origin 보존 | 일반 대기열 길로 넣고 누가 보냈는지를 남긴다 | 같음(코드) | 같음(코드) | 코드 `src/server/routes/agents_turn_deliver/origin_admission.rs:9` |
| 20 | `message-delivery` / iMessage 답장 대상 | 실행 기록에서 발신한 대화를 찾아 답장을 돌려보낸다 | 미확인 · 저장소 밖 스킬이라 이 장비에서 읽지 못했다 | 미확인 · hc와 같다 | 저장소 밖 imessage-send 스킬 |
| 21 | `reaction-display` / 입력 반응 | 합류가 확인되면 ➕를 한 번 단다 | 같음(코드) | 같음(코드) | 합류 확인은 1번 시험이 두 호스트에서 본다. 표시는 호스트를 묻지 않는다. 코드 `src/services/discord/turn_view_reconciler/reaction_set.rs:16` |
| 22 | `reset-clear` / `!clear`·`/clear` 실행 종료와 새 세션 | 세션을 끝내고, 다음 글을 새 대화로 연다 | 같음(시험) · 새 대화 첫 글은 M3에서 봤다 | 같음(시험) · 새 대화 첫 글은 M5에서 봤다 | 코드 `src/services/discord/commands/control/clear_teardown.rs:271`. 시험 `src/services/discord/session_termination_route_tests.rs:388`, `src/services/session_host/terminal_switch/tests.rs:126`. |
| 23 | `reset-clear` / clear 이전 세션의 종료 기록 | 끝낸 세션의 요약과 사용량을 남긴다 | 같음(코드) | 같음(코드) | 코드 `src/services/discord/commands/control/clear_teardown/clear_end_record.rs:10` |
| 24 | `reset-clear` / `!restart`·`/restart` 확인된 실제 직접 채널 | 세션을 끝내고 같은 대화를 다시 열어 인사말을 보낸다. 끝낸 것을 확인하지 못하면 거절한다 | 같음(실측) · Claude·Codex `!restart` 각 5/5(M11) | 같음(실측) · Claude `/restart` 5/5(M11), Codex는 미측정(M12) | 코드 `src/services/discord/commands/restart/hosted.rs:186`. 시험 `src/services/discord/session_termination/restart_recovery_tests.rs:132`·:170에서 종료 확인과 미확인 보존을 검증. 실측 M11·M12. |
| 25 | `reset-clear` / restart 인사말과 대기 메시지 순서 | 인사말이 먼저, 기다리던 글이 다음이다(U5) | 같음(코드) | 같음(코드) | 코드 `src/services/discord/commands/restart/hosted.rs:209`–227, :314–320의 대기 글 보관과 인사말 예약 경계. |
| 26 | `reset-clear` / provider reset·퇴역한 tmux dispatch recreate | 떠 있는 세션이 있으면 초기화를 거절한다. recreate는 은퇴했다 | 같음(시험) | 같음(코드) | 코드 `src/services/discord/admin_host_guard.rs:104`. 시험 `src/services/discord/admin_host_guard_tests.rs:197` |
| 27 | `reset-clear` / `/resume`·API resume-previous | 지금 세션을 끝내고, 확인한 이전 대화로 다시 연다 | 같음(코드) | 같음(코드) | 코드 `src/services/discord/commands/restart/hosted.rs:354`·:379, `src/services/session_resume.rs:240`. |
| 28 | `reset-clear` / 강제 recovery·doctor (자동 큐 reset과 루틴 전용 session reset은 폐지) | 확인하지 못한 세션은 고치지 않고 거절한다 | 같음(코드) | 같음(코드) | 코드 `src/services/discord/health/recovery.rs:61`, `src/cli/doctor/orchestrator.rs:532` |
| 29 | `reset-clear` / dcserver 부팅·재시작 뒤 실행 복원 | 떠 있는 세션에 다시 붙고, 끝난 세션은 정리한다 | 같음(실측) · 답 도중 재시작에도 답이 한 번 올라왔다(M4) | 같음(실측) · hc와 같다(M4) | 코드 `src/services/discord/recovery_engine/session_reader.rs:531`. 시험 `src/services/discord/router/message_handler/provider_dispatch_hosted_reconnect_tests.rs:11`가 양 FakeCore의 동일 실행 다시 붙기, 종료 기록 은퇴, 중복 입력 없음까지 본다. |
| 30 | `reset-clear` / Herdr 서버 재시작 뒤 빈 셸 잔류 | 셸만 남은 창이 남을 수 있다 | 미확인 · 끝난 세션을 남기지 않게 만들지만(`keep:false`) 서버 재시작 뒤를 세지 않았다 | 같음(실측) · 세션이 모두 빈 셸로 남고, 다시 띄울 때마다 쌓인다(M9: 2개→2개, 4개→4개). 실행 기록을 정리하기 전에 그 셸을 끝내도록 고쳤다. 고친 쪽은 시험만 있다. 이미 끝난 실행의 `/restart`와 답하는 도중 끝난 실행은 아직 셸을 남긴다 | 코드 `src/services/session_host/hc/host.rs:90`, `src/services/session_host/rex/host.rs:229`, `src/services/session_host/registry.rs:476`. 시험 `src/services/session_host/hosted_turn_launch/tests.rs:1092` |
| 31 | `reset-clear` / 5분 주기 정책의 idle 정리(기본 6시간) | 6시간 쉰 세션을 끝내고 대화는 남긴다 | 같음(시험) | 같음(시험) · 실행 표지가 맞는 블록만 닫는다 | 코드 `src/services/session_host/idle_cleanup.rs:20`, `src/services/discord/session_termination.rs:1185`. 시험 `src/server/routes/dispatched_sessions_tests.rs:560`, `src/server/routes/dispatched_sessions_tests.rs:605`. |
| 32 | `reset-clear` / 배포 후 smoke 초기화 | 배포 뒤 시험 채널에 글을 보내 답이 오는지 본다 | 같음(시험) · `claude-hc`와 `codex-hc`에서 연속 두 턴과 비운 뒤 새 세션의 답을 각각 한 번 확인한다 | 미확인 · 하루 순환은 agy 전용이다 | 코드 `scripts/deploy-release.sh:134`, 시험 `scripts/e2e/tui_relay/test_post_deploy_turn_smoke.py` |
| 33 | `routines` / 예약·채널·새 스레드 입력과 후속 답장 | 정한 때에 채널이나 새 스레드로 글을 넣고 턴을 시작한다 | 같음(코드) | 같음(코드) | 코드 `src/services/discord/health/routine_delivery.rs:128` |
| 34 | `routines` / 루틴이 만든 스레드의 유휴 세션 정리 | 1시간 쉬면 끝낸다 | 같음(코드) | 같음(시험) | 31번과 같은 판정을 지난다. 시험 `src/server/routes/dispatched_sessions_tests.rs:551` |
| 35 | `threads` / preferred node의 첫 입력 | 지정한 노드에서 첫 세션을 연다 | 같음(시험) | 같음(코드) | 시험 `src/services/session_host/hosted_turn_launch/tests.rs:740` |
| 36 | `threads` / 실제 child host·source·O 출력 | 스레드는 부모 채널의 엔진을 따른다. 세션이 떠 있는 동안에는 지금 호스트에 머문다 | 같음(실측) · 시험 스레드 두 개(M3) | 같음(실측) · 시험 스레드(M5) | 코드 `src/services/session_host/thread_host.rs:90`. 시험 `src/services/session_host/terminal_switch/tests.rs:308`, `src/services/session_host/terminal_switch/tests.rs:337` |
| 37 | `threads` / turn/start·deliver로 실행 중인 자식 접근 | 떠 있는 스레드 세션에 바로 넣는다 | 같음(코드) | 같음(코드) | 코드 `src/services/discord/health/thread_turn.rs:30` |
| 38 | `threads` / 외부 API로 세션 없는 자식의 첫 턴 시작 | 부모 채널의 엔진으로 첫 세션을 연다 | 같음(코드) | 같음(코드) | 코드 `src/services/discord/health/turn_deliver/prepared.rs:58` |
| 39 | `threads` / 장기 idle GC·selector·child store | 끝난 스레드의 행과 저장소를 지운다. 떠 있으면 남긴다 | 같음(코드) | 같음(코드) | 31번에서 끝난 행을 처리한다. 코드 `src/services/dispatched_sessions/hosted_cleanup/thread_gc.rs:47` |
| 40 | 추가 관찰 항목 / Claude `/compact` | 쉬는 세션에 한 번 넣고, 끝날 때까지 다음 글을 붙잡는다 | 같음(시험) | 같음(시험) | 코드 `src/services/discord/commands/tui_passthrough/compact.rs:104`. 시험 `src/services/session_host/hosted_turn_launch/tests.rs:1198` |
| 41 | 추가 관찰 항목 / `/status`·`/health` 및 `/skill` 진단과 채널 감시 상태 조회 | 닿지 않는 터미널 서버를 이름과 함께 알리고 현재 실행을 확인한 채널의 연결 정체를 보고한다 | 같음(코드) · health 진단은 시험 | 같음(코드) · hc와 같다 | 코드 `src/services/discord/admin_host_guard.rs:9`, 채널 감시 조회 `src/server/routes/queue_api.rs:159` → `src/services/discord/health/snapshot.rs:200`·:241 → `src/services/discord/health/transcript_binding_stall/o_witness.rs:29`. 시험 `/health` `src/server/routes/health_api/runtime_profile.rs:251`; 감시 조회 전체의 두 호스트 실물은 미확인. |
| 42 | 추가 관찰 항목 / `/queue` 및 공통 목록 | 대기열과 세션 정보를 보여 준다 | 같음(코드) | 같음(코드) | 터미널을 부르지 않는다. 코드 `src/services/discord/commands/diagnostics/mod.rs:54` |
| 43 | 추가 관찰 항목 / API 세션 `/output`과 `/agents/{id}/turn`·diag의 화면 | 터미널 화면을 읽어 보여 준다 | 해당 없음 · 지웠다. hc와 rex에서는 언제나 빈 답이었다 | 해당 없음 · hc와 같다 | #7583에서 `/output`과 `/agents/{id}/turn`의 `recent_output`·`recent_output_source` 칸을 지웠다. `/agents/{id}/turn`과 diag의 상태 조회는 남는다. 코드 `src/services/agents/turn.rs:236` |
| 44 | 추가 관찰 항목 / watch-agent-turn | 화면을 이어 읽어 턴이 끝났는지 본다 | 해당 없음 · 읽던 화면 API를 지웠다 | 해당 없음 · hc와 같다 | 43번. 턴이 끝났는지는 `/agents/{id}/turn`의 `status`로 본다. 저장소 밖 스킬 문서는 따로 고쳐야 한다 |
| 45 | 추가 관찰 항목 / API `/sessions/{session_key}/idle-cleanup`와 퇴역한 `kill-tmux` | 요청한 세션이 쉬고 있으면 끝낸다 | 같음(코드) | 같음(코드) | 31번과 같은 경로다. 코드 `src/services/dispatched_sessions/idle_candidates.rs:288` |
| 46 | 추가 관찰 항목 / provider auth login | 로그인 창은 채널 세션과 상관없이 별도 tmux 세션으로 연다 | 해당 없음 · 채널의 호스트를 쓰지 않는다 | 해당 없음 · 채널의 호스트를 쓰지 않는다 | 코드 `src/server/routes/provider_auth_profiles.rs:427` |
| 47 | 추가 관찰 항목 / 퇴역한 `GET /api/sessions?restart_gate=1` projection | 은퇴. tmux 표시를 지웠다 | 해당 없음 · 은퇴 | 해당 없음 · 은퇴 | 지운 커밋 `9b3828bab0`(#10482) |
| 48 | 추가 관찰 항목 / 일반 사용자 명령 | 같은 처리기와 같은 권한 규칙을 쓴다 | 같음(코드) | 같음(코드) | 코드 `src/services/discord/commands/command_policy.rs:88`. 터미널을 다루는 명령은 저마다의 줄에서 본다 |
| 49 | 추가 관찰 항목 / 폐지한 30개 `!` 명령 | 없어진 명령이라고 알려 준다 | 같음(코드) | 같음(코드) | 터미널을 고르기 전에 끝난다. 코드 `src/services/discord/commands/text_commands.rs:33` |
| 50 | 지도에 없음 / `/terminal`로 쉬는 채널의 엔진 바꾸기, Claude | 같은 대화를 고른 엔진에서 이어 연다. Herdr에서 떠날 수 있고, Herdr로 돌아가는 선택지는 없다 | 같음(실측) · hc→rex(M5) | 같음(실측) · rex→hc(M5) | 코드 `src/services/session_host/terminal_switch.rs:116`. 시험 `src/services/session_host/hosted_turn_launch/tests.rs:1387`. 현재 [운영 안내](agent-maintenance/session-hosts.md)를 참조한다 |
| 51 | 지도에 없음 / `/terminal`로 쉬는 채널의 엔진 바꾸기, Codex | 50번과 같다 | 같음(실측) · hc→rex(M5) | 같음(시험) · rex→hc는 실물로 재지 않았다 | 50번 시험이 두 provider를 모두 돈다 |
| 52 | 지도에 없음 / 답하는 도중 글 두 개를 보내고 엔진 바꾸기, Claude | 도는 턴을 멈추고, 두 글을 새 엔진에서 순서대로 한 번씩 답한다 | 같음(실측) · hc→rex, Herdr→hc(M6) | 같음(시험) · 도는 rex에서 떠나는 쪽은 실물로 재지 않았다 | 시험 `src/services/discord/session_termination/http_force_tests/restart_channel_tests.rs:448`(기다리는 글 인계), :2519(먼저 온 입력을 앞에 둠), :2676·:2682(rex 턴 종료와 인계 경합). |
| 53 | 지도에 없음 / 답하는 도중 글 두 개를 보내고 엔진 바꾸기, Codex | 52번과 같다 | 같음(시험) · 실측 두 글은 방향 미확인(M11) | 같음(시험) · 실측 두 글은 방향 미확인(M11) | 시험 `src/services/session_host/terminal_switch/tests.rs:112`, 멈춘 턴에 합류한 글은 `src/services/discord/turn_finalizer/native_receipt_tests.rs:2382`. 글을 넘기는 코드는 52번과 같다 코디 보고서 `i7583-switch-live-mini`도 두 답의 순서와 각 1회만 기록해 어느 쪽에서 떠났는지 확인할 수 없다. |
| 54 | 지도에 없음 / 답하는 도중 보낸 Discord 글이 안내로 다시 올라오지 않는다 | Discord가 넣은 글은 `tui direct input` 안내로 다시 올리지 않는다. Herdr는 3번 중 0번 올라왔다(M8) | 같음(시험) · 고치기 전에는 1번 중 1번 다시 올라왔다(M8) | 같음(시험) · 고치기 전에는 5번 중 5번 다시 올라왔다(M8) | 코드 `src/services/tui_o/writer/input_notices/admission.rs:56`, `src/services/discord/turn_finalizer/active_supply.rs:1215`. 시험 `src/services/discord/turn_finalizer/native_receipt_tests.rs:2774` |
| 55 | 지도에 없음 / Codex 모델·`/fast` 바꾸기 | 다음 턴부터 새 설정을 쓴다. 세션을 닫고 같은 대화를 새 설정으로 다시 연다 | 같음(실측) · 모델은 hc·rex 합계 4/4, fast는 #12274 전 관측(M12) | 같음(실측) · 모델은 hc·rex 합계 4/4, #12274 배포 뒤 fast 2/2·앞 대화 유지(M12) | 코드 `src/services/session_host/hosted_run.rs:256`. 시험 `src/services/session_host/hosted_turn_launch/tests.rs:1140` |
| 56 | 지도에 없음 / Claude `/effort ultra` | 저장하고 다음 기동부터 쓴다 | 다름(시험) · 쉬는 세션이면 다음 글에서 닫고, 같은 대화를 ultra로 다시 연다 | 다름(시험) · hc와 같다 | 시험 `src/services/session_host/hosted_turn_launch/tests.rs:1278` |
| 57 | 지도에 없음 / 모델·effort를 API와 CLI로 바꾸기 | 채널이 있는 노드에서 저장하고 같은 적용 길을 지난다 | 같음(코드) | 같음(코드) | 코드 `src/services/discord/health/channel_clear.rs:91`. 시험 `src/services/discord/health/registry_tests.rs:2025`, `src/cli/args.rs:1077` |
| 58 | 지도에 없음 / 그림이 붙은 글 | 그림을 내려받아 글과 함께 세션에 넘긴다 | 같음(실측) · 1번 중 1번(M3) | 같음(코드) | 코드 `src/services/discord/router/message_handler/attachments.rs:78` |
| 59 | 지도에 없음 / 큰 대화나 부하로 시작이 늦는 Claude 세션 | 살아 있는 동안 같은 세션을 이어서 기다린다. 시작을 알리면 기다리던 글을 넣는다. 끝난 세션만 정리하고 다시 띄운다 | 같음(시험) | 같음(시험) | 코드 `src/services/discord/queue_io/input_owner/pending_recovery.rs:112`. 시험 `src/services/discord/session_termination/never_started_tests.rs:236`·:242의 늦게 시작한 hc·rex와 `src/services/session_host/hosted_turn_launch/tests.rs:991`. |
| 60 | 지도에 없음 / 쉬는 동안 저절로 끝난 세션 | 끝난 것을 확인해 정리한다. 다음 세션은 Claude가 같은 대화로, Codex가 새 대화로 연다 | 같음(시험) | 같음(시험) | 시험 `src/services/session_host/hosted_turn_launch/tests.rs:1061` |
| 61 | 지도에 없음 / 답하는 도중 끝난 세션 | 턴을 닫고 끝났다고 알린다. Codex는 다음 글에서 같은 대화를 잇는다 | 같음(실측) · Claude·Codex 종료 안내 각 1회, 다음 글에 새 프로세스가 떠서 답함(M13). 같은 Codex 대화는 시험 근거 | 같음(시험) · 실물은 미확인 | [#11572](https://github.com/itismyfield/AgentDesk/pull/11572). 코드 `src/services/discord/turn_finalizer/active_supply.rs:385`, `src/services/discord/turn_finalizer/provider_exit.rs:50`. 시험 Claude `src/services/discord/turn_finalizer/native_terminal_tests.rs:446`, Codex `src/services/discord/turn_finalizer/native_root_tests.rs:2074`의 양 호스트에서 종료 안내 1회(:2176), 다음 기동 같은 native ID와 resume(:2212)를 단언한다. |
| 62 | 지도에 없음 / 터미널 서버가 다시 뜬 뒤 같은 대화 잇기 | 세션이 없어진 것을 확인하고 같은 대화를 다시 연다 | 미확인 · 서버를 다시 띄운 뒤를 본 시험과 실측이 없다 | 미확인 · hc와 같다 | 코드 `src/services/discord/recovery_engine/host_reconcile.rs:33`–64, `src/services/discord/recovery_engine/session_reader.rs:531`–619. 터미널 서버 자체 재시작 뒤 실제 대화 재개는 미확인. |
| 63 | 지도에 없음 / 터미널에 보이는 세션 이름 | 창 이름에 채널 이름이 들어 있어 어느 채널인지 알아볼 수 있다 | 부분(코드) · hc가 붙이는 주소는 유지하고 새 세션의 WHERE 라벨에 채널(스레드) 이름을 보낸다. 창 제목은 미변경, 실물 표시는 미확인 | 같음(시험) · 세션은 채널(스레드) 이름, 창은 `Claude`나 `Codex`다 | 코드 `src/services/session_host/hc/host.rs:39`·:90–97, `src/services/session_host/rex/host.rs:77`–78. 시험 `src/services/session_host/event_stream/contract_tests.rs:142`. 은퇴한 Herdr 준비 함수를 근거에서 뺐다. |
| 64 | 지도에 없음 / 같은 노드: 사람이 띄운 Claude를 스레드 하나에 묶기 | 같은 대화를 쓰는 세션이 하나일 때만 묶는다. AgentDesk가 띄운 세션과 이미 묶인 세션은 거절한다(M7) | 같음(실측) · hc 창에서 시작한 Claude 다시 붙이기 1/1(M14) | 같음(실측) · rex 창에서 시작한 Claude 묶기 성공, 이어 연 세션은 hc(M14) | 코드 `src/services/discord/external_adopt/binding.rs:25`–142, :159–171 및 `src/services/session_host/hosted/external_probe.rs:61`–100, :119–137. 같은 노드·provider·관리 여부를 확인하고 등록 뒤 원래 프로세스 종료를 확인해야 재개한다. M14 성공 실측. 거절·해제 시험 `src/services/discord/session_termination_tests.rs:683`·:698은 성공 묶기 전체를 증명하지 않는다. |
| 65 | 지도에 없음 / 같은 노드: 묶은 스레드에 보낸 첫 두 글의 순서 | 두 글이 순서대로 한 번씩 들어간다(M7) | 미확인 · 두 글 순서 미측정 | 같음(실측) · rex 창에서 묶은 뒤 두 글 순서대로 각 1회(M14) | 64번의 등록 경로와 M14. 예전 reconnect 시험은 새 등록→원래 창 종료→재개의 두 입력 순서를 검증하지 않는다. |
| 66 | 지도에 없음 / 같은 노드: 답이 묶은 스레드에 한 번 올라온다 | 글마다 답이 한 번 올라온다(M7) | 같음(실측) · 다시 붙인 새 스레드에 답 1회(M14) | 같음(실측) · 두 글에 각각 답 1회(M14) | 17번과 같은 출력 길이고, 올릴 곳은 실행 기록에 적힌 채널(묶은 스레드)이다. M14에서 rex 창의 두 글, hc 창의 다시 붙인 스레드 답을 확인했다. 이어 연 세션을 rex에서 실행하는 경우는 아직 보지 못했다. |
| 67 | 지도에 없음 / 같은 노드: 부모 채널에는 답이 0건이다 | 부모 채널에는 올라오지 않는다(M7) | 같음(코드) | 같음(실측) · 부모 채널 답 0건(M14) | 66번과 같다. hc의 옛 스레드 새 글 0건은 부모 채널 답 수를 입증하지 않는다. |
| 68 | 지도에 없음 / 다른 노드: 사람이 띄운 Claude를 스레드 하나에 묶기 | 세션이 있는 노드에서 찾아 묶는다(M7) | 미확인 · 코드는 노드를 가리지 않지만 다른 노드에서 돌려 보지 않았다 | 미확인 · 코드는 노드를 가리지 않지만 다른 노드에서 돌려 보지 않았다 | 코드 `src/server/routes/herdr_terminate.rs:208`가 요청을 그 노드로 넘긴다 |
| 69 | 지도에 없음 / 다른 노드: 묶은 스레드에 보낸 첫 두 글의 순서 | 두 글이 순서대로 한 번씩 들어간다(M7) | 미확인 | 미확인 | 68번과 같다 |
| 70 | 지도에 없음 / 다른 노드: 답이 묶은 스레드에 한 번 올라온다 | 글마다 답이 한 번 올라온다(M7) | 미확인 | 미확인 | 68번과 같다 |
| 71 | 지도에 없음 / 다른 노드: 부모 채널에는 답이 0건이다 | 부모 채널에는 올라오지 않는다(M7) | 미확인 | 미확인 | 68번과 같다 |
| 72 | 지도에 없음 / AgentDesk 서버를 다시 띄운 뒤의 묶음(장비 재부팅 아님) | 묶음이 그대로 살아나고 다음 글이 들어간다. 프로세스가 바뀌었으면 거절한다 | 미확인 · 외부 묶음 복구 실측·직접 시험 없음 | 미확인 · hc와 같다 | 코드 `src/services/discord/external_adopt/binding.rs:106`–132, :159–171. 일반 hosted 복구 시험 `src/services/discord/router/message_handler/provider_dispatch_hosted_reconnect_tests.rs:11`은 외부 등록 전체의 서버 재시작 시험이 아니다. |
| 73 | 지도에 없음 / 터미널 서버만 다시 뜬 뒤의 묶음 | 서버가 바뀌면 그 세션도 끝나므로 묶음을 정리한다 | 미확인 · 세션이 서버보다 오래 살아 묶음이 남아야 한다. 모델로만 확인했다 | 미확인 · 세션은 남지만 안에서 돌던 프로그램은 사라지고 빈 셸이 된다(M9). 묶은 Claude로는 보지 않았다 | 모델 [외부 세션 묶기](statecharts/session-lifecycle/herdr-external-adoption.report.md#session-cores-7583) |
| 74 | 지도에 없음 / 사람이 띄운 Codex를 스레드에 묶기 | 같은 방식으로 묶는다 | 같음(코드) · Codex를 받는다. 이 표의 실물은 #11414에서 확인 | 같음(코드) · hc와 같다 | 코드 `src/services/session_host/hosted/external_probe.rs:133`의 provider 식별과 :47–56의 대화 기록 판독이 Claude·Codex를 구별한다. 동일 세션·프로세스 증거가 없으면 거절한다. |
| 75 | 지도에 없음 / 사람이 띄운 agy를 스레드에 묶기 | 거절한다 | 같음(코드) | 같음(코드) | 코드 `src/services/session_host/hosted/external_probe.rs:21`·:133–137에서 Claude·Codex만 받으며 agy는 #11415 이후 지원한다. |
| 76 | 지도에 없음 / agy 채널 | 터미널을 쓰지 않고 ACP로 대화한다. `/stop`, `/clear`, `/resume`, 설정은 ACP 연결에서 처리한다 | 해당 없음 · 터미널이 없다. `/terminal`은 거절한다 | 해당 없음 · hc와 같다 | 코드 `src/services/session_host/terminal_switch.rs:123`. agy를 터미널에서 돌리는 방식은 #11415에서 따로 정한다 |
| 77 | 추가 관찰 항목 / API `/agents/{id}/turn`·diag | 현재 턴의 상태와 메타데이터를 조회한다. 삭제한 화면 API는 43번에서 따로 본다 | 같음(코드) | 같음(코드) | 코드 `src/server/routes/domains/runtime.rs:127`, `src/server/routes/agents.rs:122`·:263, `src/services/agents/turn.rs:200`–236. 두 호스트에 같은 상태 조회를 쓰며 화면을 다시 제공하지 않는다. 실물 재확인은 하지 않았다 |

## 4. 다른 줄과 확인하지 못한 줄

`사용자 확인`은 그 차이를 남겨도 된다고 사용자가 답한 기록이다. 기록이 없으면 미충족이다.

| 번호 | 다른 점 또는 모르는 점 | 이유 | 사용자 확인 | 충족 | 끝내려면 |
|---|---|---|---|---|---|
| 10 | 쉬는 Claude 세션이 새 모델로 다시 열린다. Herdr는 다음 새 세션부터 쓴다 | 은퇴할 Herdr에는 만들지 않기로 했다 | 있음(U4) | 충족 | 실물 1번: 쉬는 채널에서 모델을 바꾸고 글 하나. 앞 대화를 기억하고 새 모델이 답한다 |
| 56 | 쉬는 Claude 세션이 ultra로 다시 열린다. Herdr는 다음 기동부터 쓴다 | 10번과 같다 | 있음(U4) | 충족 | 10번과 함께 본다 |
| 15 | 창 배치가 Herdr의 workspace·tab·pane이 아니라 세션 목록이다 | 앱이 달라 같게 만들 수 없다 | 없음 | 미충족 | 사용자가 이 차이를 받아들이는지 답하면 끝난다 |
| 32 | 배포 점검은 `claude-hc`와 `codex-hc`로 바꿨다. rex는 자동 점검하지 않는다 | 하루 순환은 E-66 agy 전용이다 | 없음 | hc 시험 충족, rex 미확인 | 두 시험 채널을 hc로 옮긴 뒤 E-50·E-51 실측을 확인한다 |
| 63 | hc의 주소에는 한글 채널 이름을 쓸 수 없거나 이름이 겹칠 수 있다 | 주소의 검증은 유지한다. 새 세션의 `where` 라벨에 원래 이름을 보낸다(제어 문자 포함 시 라벨 생략) | WHERE 코드 반영, 창 제목 변경은 보류(U7) | 부분 충족(코드), 실물 미확인 | 새 hc 세션의 WHERE와 창 제목을 각각 확인한다. 기존 주소나 세션 선택 계약을 바꾸지 않는다 |
| 73 | 터미널 서버만 다시 떴을 때 묶음이 남는지 모른다 | 모델로만 확인했다. rex는 세션만 남고 프로그램은 사라지므로(M9) 묶음이 정리되어야 한다 | 없음 | 미충족 | 격리한 hc와 rex에서 띄운 Claude를 묶고 서버만 다시 띄운다. 세션이 남았으면 다음 글이 들어가고, 없어졌으면 묶음이 정리된다 |
| 2 | rex 창에서 사람이 먼저 시작한 턴에 Discord 글이 합류하는지 모른다 | 시험과 실측이 없다 | 없음 | 미충족 | rex 창에서 글을 쳐 턴을 시작하고, 도는 동안 Discord 글을 보낸다. 같은 턴에 한 번 들어가고 ➕가 하나 달린다 |
| 20 | iMessage 답장이 보낸 채널로 돌아오는지 모른다 | 저장소 밖 스킬이라 여기서 읽지 못했다 | 없음 | 미충족 | 그 스킬이 있는 맥에서, hc와 rex 채널이 보낸 iMessage에 답장한다. 답이 그 채널에 한 번 온다 |
| 30 | hc 서버가 다시 뜬 뒤 셸만 남은 세션이 쌓이는지 모른다 | hc는 세지 않았다. rex는 쌓이는 것을 확인하고(M9) 고쳤다. 세션에 AgentDesk가 만든 블록 하나만 있고 그 셸이 쉴 때만 끝낸다. 사람이 그 셸을 다른 프로그램으로 바꿔 놓은 경우(`exec`)는 구별하지 못한다. 프로그램이 스스로 끝난 뒤 남는 블록 없는 세션(M10)은 유휴 정리와 다음 글이 실행 기록을 정리할 때 함께 지우고, 삭제가 거절되면 기록을 남겨 다시 시도한다. 재시작 복구가 끝난 실행을 정리하는 경로는 아직 남긴다 | 없음 | 미충족 | 격리한 hc에 세션 둘을 만들고 서버를 다시 띄운 뒤 남은 세션 수를 센다. rex는 고친 판을 배포한 뒤 서버를 다시 띄우고 글을 보내, 빈 셸이 늘지 않는지 본다. rex의 기본 한도는 64개다 |
| 62 | 터미널 서버가 다시 뜬 뒤 같은 대화로 이어지는지 모른다 | 시험과 실측이 없다 | 없음 | 미충족 | 격리한 hc와 rex에서 글 하나를 주고받고 서버를 다시 띄운 뒤 글 하나를 더 보낸다. 앞 대화를 기억하고 떠 있는 세션은 하나다 |
| 65 | hc 창에서 묶은 뒤 두 글의 순서 미확인 | 새 외부 등록 경로에서 두 글 순서를 보는 시험이 없고 M14 hc 기록은 다시 붙이기 답 1회다 | 없음 | 미충족 | 같은 노드의 hc 창에서 묶은 뒤 글 둘을 보내 순서와 각 1회 확인 |
| 72 | 외부 묶음의 AgentDesk 서버 재시작 뒤 복구 미확인 | 일반 hosted 복구 시험은 외부 등록 전체를 보지 않는다 | 없음 | 미충족 | 각 호스트에서 외부 등록→원래 창 종료→재개 뒤 서버만 다시 띄우고 다음 글 확인 |
| 68–71 | 다른 노드의 hc·rex에서 띄운 Claude를 묶었을 때를 모른다 | Herdr에서만 쟀다(M7) | 없음 | 미충족 | 다른 노드의 hc와 rex에서 Claude를 하나씩 띄우고 각 창에서 `/bind-agentdesk`로 등록한 뒤 창을 닫는다. 글 둘을 2초쯤 띄워 보낸다. 입력 2/2, 보낸 순서, 묶은 스레드에 답 1번씩, 부모 채널 0건을 각각 적는다 |

실물 확인이 남은 항목

- 31·34·39·45번은 배포 뒤 hc와 rex에서 루틴 1시간, 일반 6시간이 지나면 해당 실행만 끝나고 대화가 남는지 확인한다.
- 54번: 고친 판을 배포한 뒤 hc와 rex에서 답하는 도중 글 하나를 보낸다. 답은 한 번씩, 안내는 0개다. 터미널에 직접 친 글의 안내는 그대로 1개다.
- 63번: 배포한 뒤 hc에서 새로 뜬 세션과 비운 뒤의 세션의 WHERE에 한글 채널(스레드) 이름이 보이는지 확인한다. rex의 세션 이름은 기존대로 확인하며 창 제목 검증은 별도로 남긴다. 배포 전에 뜬 세션의 라벨은 바꾸지 않는다.
- 59번: 부하가 낮을 때 hc와 rex에서 지어낸 작은 기록과 270MB 안팎 기록을 각각 세 번 열어, 시작부터 `SessionStart`까지의 시간과 그때 부하를 적는다. 09:10에 rex가 37초 안에 시작하지 못한 까닭이 기록 크기인지 부하인지는 아직 모른다.
- 24번: rex Codex의 `/restart` 연속 5회가 미측정이다. hc는 두 provider의 `!restart`로, rex Claude는 `/restart`로 각 5회 확인했다(M11, M12).
- 51번: 쉬는 Codex 채널을 rex에서 hc로 옮긴다. 앞 대화를 기억한다.
- 52번: Claude가 답하는 도중 rex에서 떠나는 쪽과, 뒤에서 명령이 도는 Claude rex 세션의 전환은 남는다. 답 종료 뒤 게시 전 전환은 Claude·Codex, 백그라운드 명령이 있는 rex→hc 전환은 Codex를 확인했다(M11).
- 53번: 두 글의 순서와 답 각 1회를 확인했다(M11, `i7583-switch-live-mini`). 떠나는 쪽 엔진이 확인되지 않아 두 칸의 시험 근거 판정을 유지한다.
- 61번: rex의 실행 중 프로세스 종료와 다음 글을 실물로 본다. hc의 종료 안내·새 프로세스 답은 M13, Codex의 동일 대화 재개는 시험 근거다.
- 64–67번과 72번: hc 창에서 묶은 뒤 두 글 순서와 부모 채널 답 0건, 묶은 뒤 AgentDesk 서버 재시작 및 이어 연 세션이 rex에서 실행되는 경우를 확인한다. M14의 rex 창 묶기는 이어 연 세션이 hc였다.
- 74번: 구현은 Claude·Codex를 받는다. hc·rex Codex 묶기 실물 판정은 #11414에서 확인한다.

## 5. provider별로 볼 줄

| 대상 | 볼 줄 | 지금까지 |
|---|---|---|
| Claude | 모델·effort 10·11·56, 답 도중 전환 52, 종료 61 | 설정은 기존 시험까지. 답 도중 전환은 hc→rex와 Herdr→hc 실측(M6), 답 종료 뒤 게시 전 전환(M11), hc 종료 후 다음 글 응답(M13)까지 확인했다. |
| Codex | 모델·`/fast` 55, 답 도중 전환 53, 종료 61, 묶기 74 | 모델·fast는 M12의 범위로 실측. 두 글 순서는 실측했지만 전환 방향은 미확인(M11). 종료 후 hc 답은 실측, 같은 대화 재개와 rex는 시험. 묶기는 코드 확인까지. |
| agy | 76, 묶기 75 | 터미널이 없어 전환·화면·유휴 정리 줄이 모두 해당 없음이다 |
| 스레드 | 일반 스레드 35–39, 외부 세션 묶기 64–75 | 일반 스레드는 실측. 같은 노드의 Claude 묶기를 M14 범위로 확인했고 다른 노드 68–71번은 별도 조각이다. |

## 6. 은퇴해서 뺀 옛 줄

예전 표에 있었지만 기능이 없어져 이 표에 넣지 않은 줄이다.

| 옛 줄 | 뺀 이유 |
|---|---|
| `cancel-stop` / 수동 lease 확인·해제 API와 CLI | #8705에서 지움(`dce801096e`) |
| `dm` / DM 대화 | #8813에서 끝냄. 지금 남은 약속은 9번이다 |
| `routines` / 헤드리스·retry, `session/kill`, 끝난 실행 정리, 부팅 때 정리 | #8595·#8738에서 루틴을 채널 입력 하나로 바꾸며 지움(`139358f258`, #9709). 지금 동작은 33·34번이다 |
| `herdr-handoff` / 사용자 소유 Herdr 서버 동의와 복귀 | #10202에서 지움(`41d0cc860b`, #10525) |
| `effort-model` / 저장된 Codex goals와 reset 대기 | #8705에서 지움(`7fe37efc1c`) |
| `reset-clear` / 자동 큐 reset | #9278에서 지움(`e7cd90cf22`). 남은 강제 recovery·doctor는 28번이다 |
| CLI `reset-tmux`, API `kill-tmux` | CLI는 `3e3b7e0689`, API는 tmux 호스트와 함께 #10482에서 지움 |
| Qwen 관리 세션 | #8466에서 지움(`20fb036745`) |

## 7. 줄 수 맞춰 보기

지도의 모든 줄이 hc와 rex 칸을 하나씩 갖는지 세는 명령이다. `REV`에 `31658ab9369708197ce6f0cfa0d90ff681abce33`을 넣으면 고치기 전 상태를 센다.

```sh
python3 - <<'PY'
import re, subprocess
from collections import Counter

REV = ''

def table(path, head):
    text = subprocess.check_output(['git', 'show', f'{REV}:{path}'], text=True) if REV else open(path, encoding='utf-8').read()
    lines = text.split('\n')
    start = next(i for i, line in enumerate(lines) if line.startswith('|') and head in line)
    rows = []
    for line in lines[start:]:
        if not line.startswith('|'):
            break
        rows.append([cell.strip() for cell in line.strip('|').split(' | ')])
    return rows[0], rows[2:]

def key(cell):
    name, _, action = cell.replace('`', '').partition(' / ')
    return name.strip(), action.split('<br>')[-1].strip()

_, wanted = table('docs/user-feature-map.md', '기능·범위')
wanted = Counter(key(row[0]) for row in wanted)
head, rows = table('docs/herdr-parity-next-feature-map.design.md', '기능 지도 ID /')
where = next(i for i, name in enumerate(head) if name.startswith('기능 지도 ID /'))
print(f'지도 {sum(wanted.values())}줄, 이 표 {len(rows)}줄')
for host in ('hc', 'rex'):
    filled = [row for row in rows if host in head and row[head.index(host)]]
    seen = Counter(key(row[where]) for row in filled)
    verdicts = Counter(re.match(r'같음|다름|미확인|부분|해당 없음', row[head.index(host)])[0] for row in filled)
    if '부분' in verdicts:
        verdicts['미확인'] += verdicts.pop('부분')
    print(host, '빠진 줄', sum((wanted - seen).values()), '겹친 줄', sum(n - 1 for n in seen.values()), dict(verdicts))
print('다른 노드 묶기', sum('다른 노드:' in row[where] for row in rows), '줄')
PY
```

고치기 전(`31658ab936`):

```text
지도 49줄, 이 표 55줄
hc 빠진 줄 49 겹친 줄 0 {}
rex 빠진 줄 49 겹친 줄 0 {}
다른 노드 묶기 0 줄
```

지금:

```text
지도 48줄, 이 표 77줄
hc 빠진 줄 0 겹친 줄 0 {'같음': 56, '해당 없음': 7, '다름': 3, '미확인': 11}
rex 빠진 줄 0 겹친 줄 0 {'같음': 58, '미확인': 10, '다름': 3, '해당 없음': 6}
다른 노드 묶기 4 줄
```
