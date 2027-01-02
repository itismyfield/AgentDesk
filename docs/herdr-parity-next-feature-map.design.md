# 사용자 동작 전수표 — Herdr, hc, rex

2026-12-29 기준이다. [#7583](https://github.com/itismyfield/AgentDesk/issues/7583)의 비교 기준은 Herdr가 제공했던 동작이다. tmux 채널 호스트는 #10482, Herdr는 #11899에서 은퇴했다. 이후 추가된 동작은 현재 사용자 계약을 기준으로 삼았다. [이전 tmux·Herdr 비교](https://github.com/itismyfield/AgentDesk/blob/31658ab9369708197ce6f0cfa0d90ff681abce33/docs/herdr-parity-next-feature-map.design.md)와 [호스트 등록·분기 조사](session-host-parity.design.md#새-엔진을-등록하는-자리와-남은-전용-도구)도 참조한다.

**53번은 기준을 바꿔 읽음(메인 12-30).** 사용자 답을 기다리는 항목은 없다. 두 방향의 배포본 확인은 5절에 남겼다. 10·56번은 사용자 결정 U4를 따랐고, 15번은 작업 공간·탭·칸 나누기가 필요 없다는 답을 받아 두 엔진 모두 충족으로 판정했다. 다른 노드의 hc에서 Claude를 붙인 뒤 글 둘의 순서와 답 각 한 번, 부모 채널 답 0건을 확인했다. 같은 조건의 rex 기록은 없다. 같은 노드의 hc에서 붙인 Claude는 두 글의 순서와 AgentDesk 재시작 뒤 이어짐까지 확인했다. 따라서 두 완료 기준 모두 일부만 확인했다.

| 판정 | hc | rex |
|---|---:|---:|
| 같음(실측) | 24 | 22 |
| 같음(시험) | 15 | 15 |
| 같음(코드) | 31 | 31 |
| 다름(시험) | 2 | 2 |
| 충족(사용자 확인) | 1 | 1 |
| 부분(실측) | 2 | 0 |
| 배포본 확인 전 | 1 | 1 |
| 부분(시험) | 0 | 0 |
| 미확인 | 4 | 9 |
| 해당 없음 | 6 | 5 |
| 합계 | 86 | 86 |

## 1. 읽는 법

- **같음**과 **다름**은 기준 동작과 비교한 결과다. **부분**은 동작의 일부만 입증됐다. **미확인**은 근거가 부족하거나 수정 뒤 확인이 남은 칸이다. **해당 없음**은 은퇴했거나 해당 엔진의 관리 대상 밖이다.
- **실측**은 지정된 환경에서 직접 관측한 범위, **시험**은 저장소의 계약·회귀 시험이 다루는 범위다. 시험에는 호스트 대역도 포함한다. **코드**는 두 엔진이 같은 경로를 쓴다는 뜻이다. 시험 이름은 근거를 찾기 위한 것으로, 이 문서를 고친 커밋에서 다시 실행했다는 뜻은 아니다.
- 근거 칸은 양쪽에 적용한다. 한쪽만 관측한 경우에는 해당 열에 관측 범위를 적었다. 이름을 적은 시험도 일부만 다루면 그 한계를 명시했다. 재시작은 세션 명령(24), AgentDesk 교체(29·72), 터미널 서버 교체(30·62·73)로 나눴다.
- 64–71번의 열은 **사람이 처음 띄운 창**을 가리킨다. 원래 창이 끝난 뒤 대화를 이어 연 엔진을 별도로 기록했다. 일반 창의 기록(M20·M24)은 엔진별 결과에 합산하지 않는다.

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
| [M13](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8090171734) | 12-26, #11572 배포 뒤 hc에서 실행 중 프로세스 종료 | Claude·Codex 각 1회, 종료 안내 각 1회, 세션 행 해제, 다음 글에 새 프로세스가 떠서 답함. 당시 rex는 미실측. 후속 실측은 M17 |
| M14 | 코디 보고서 `i7583-late-1032` 5절 및 `i11414-recheck2-mac` | 같은 노드의 rex 창에서 시작한 Claude를 묶어 두 글에 순서대로 답 각 1회, 부모 답 0건, 이어 연 세션은 hc. hc 창에서 시작한 Claude 다시 붙이기 1/1, 새 스레드 답 1회, 옛 스레드 새 글 0건. hc 두 글 순서·부모 답 수는 M25 |
| [M15](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8147071930) | 12-28 KST, 터미널 서버만 재시작한 뒤 이전 낱말을 한 번씩 맞히고 스레드별 세션 하나 유지(입력 → 답) | 4번 중 4번, 제외 0번, 부모 답 0건<br>hc Claude 19:10:54 → 19:10:59<br>hc Codex 19:10:55 → 19:11:04<br>rex Claude 19:12:23 → 19:12:30<br>rex Codex 19:12:24 → 19:12:32 |
| [M16](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8147071930) | 12-28 KST, 터미널 서버 중단 중 입력 → 복귀 뒤 답 1회 | 2번 중 2번, 제외 0번, 부모 답 0건<br>hc Claude 19:15:48 → 19:16:00<br>rex Codex 19:19:43 → 19:19:53 |
| [M17](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8147071930) | 12-28 KST, 답변 도중 공급자 종료 안내와 다음 답 각 1회. Codex는 이전 낱말도 일치(입력 → 종료 안내, 다음 입력 → 답) | 3번 중 3번, 제외 0번<br>hc Codex 19:13:47 → 19:14:03, 19:14:15 → 19:14:23<br>rex Claude 19:17:17 → 19:17:35, 19:17:53 → 19:18:05<br>rex Codex 19:17:18 → 19:17:39, 19:17:56 → 19:18:05 |
| [M18](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8147071930) | 12-28 KST, 새 hc 세션의 WHERE와 한글 스레드 이름 일치(첫 입력 → 답) | 4번 중 4번, 제외 0번<br>hc Claude 19:10:31 → 19:10:46<br>hc Codex 19:10:33 → 19:10:43<br>hc Codex 19:13:28 → 19:13:38<br>hc Claude 19:15:24 → 19:15:39 |
| [M19](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8143978107) | 12-28, 다른 노드 hc Claude, `86ccb2e1fd` | 정상 기동 때 원래 창을 닫고 2.021초 간격으로 보낸 글 둘이 순서대로 각 1회 전달됐다. 첫 답은 기억한 낱말과 일치, 둘째는 요청 문구와 달랐다. 각 원문에 답 참조 1건, 부모 0건. 별도 배포 중 시도는 5분 넘게 WriterBoot에서 0/2로 멈춰 취소했다. 새 묶음의 `!clear`도 거절됐다. 다른 노드 rex 실행 자리는 없었다 |
| [M20](https://github.com/itismyfield/AgentDesk/issues/11414#issuecomment-8144011699) | 12-28, 시험 서버 `7799e1f773`, 일반 창의 Claude·Codex | 붙이기, 원래 창이 살아 있을 때 대기, 떼기 안내 1회, 실행 유지, 옛 스레드 입력 차단, 재등록을 확인했다. Claude 권한 물음은 원래 창에서만 보였다. 보호 장치 때문에 종료 뒤 재개는 보지 못했다 |
| [M21](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8143851273) | 12-28, 기록 시각을 72시간 전으로 만든 시험 | 옛 세션 이름이 다른 채널·스레드 첫 답이 #12328 전 0/8에서 수정 뒤 8/8(5–13초)로 바뀌었다. 별도 rex→hc 시험은 전달 22/22, 답 21/22. 합류한 Codex 두 글 중 첫 답 누락은 재시도 다섯 번에서 재현되지 않았다 |
| M22 | 12-28 19:08 KST, 격리 시험 서버의 hc Claude 스레드 | 첫 답 1건과 API 일치, `!restart` 접수와 새 실행, 긴 답 중 `!stop`에 키 전송 안내와 중단 푸터를 확인했다. 활성 턴 중단은 같은 스레드의 원문으로 재확인했다 |
| M23 | 12-28 19:14 KST, 격리 시험 서버의 rex 1.0.1 Claude 스레드 | M22와 같은 절차로 첫 답 1건과 API 일치, 재시작 뒤 새 실행, 중지 키 전송과 중단 푸터를 확인했다. 두 시험의 AgentDesk 실행 파일은 모두 `2b2c12c01c`다 |
| [M24](https://github.com/itismyfield/AgentDesk/issues/11414#issuecomment-8146878251) | 12-28, `70053a438`·`b941a2cb0`, 직접 시작한 Claude·Codex | 원래 창 종료 뒤 모두 낱말을 기억했다. Claude는 세 글에 모두 답했고 질문 단추도 동작했다. Codex는 둘째 답 중 들어온 셋째 글에 완료 표시만 남겼고 단추 없이 글로 물었다. 두 세션 모두 훅이 들어갔다. 응답 중 떼면 40줄을 다 올린 뒤 풀렸고 실행이 남았다 |
| [M25](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8149322443) | 12-28 KST, 같은 노드의 hc 창에서 시작한 Claude를 묶고 배포 재시작 1회(`6e25a5ab48` → `a40895e4d1`)를 지남(입력 → 답) | 경우마다 1번 중 1번, 제외 0번, 부모 답 0건, 이어 연 세션은 hc<br>원래 창을 닫고 3.239초 간격으로 보낸 두 글 20:39:12 → 20:39:22, 20:39:15 → 20:39:26. 순서대로 답 각 1회<br>두 답 뒤 재시작 20:50:02 → 20:50:09<br>등록 직후 재시작한 뒤 원래 창을 닫음 20:50:15 → 20:50:25<br>낱말을 물은 글 셋 모두 기억한 낱말과 일치 |
| [M26](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8160544724) | 12-29 KST, hc 0.1.23과 rex 1.0.1에서 터미널 서버만 세 번 다시 띄우고 매번 Claude·Codex 스레드에 글 하나(입력 → 답) | hc·rex 각각 3번 중 3번, 제외 0번, 부모 답 0건. 답 뒤 실행 중인 세션은 매번 둘이다. rex는 재기동 직후 빈 셸 둘이 다음 글에서 사라진다. hc는 `--all`에 끝난 기록만 쌓인다<br>hc Claude 03:13:01 → 03:13:12, 03:13:29 → 03:13:39, 03:13:55 → 03:14:05<br>hc Codex 03:13:01 → 03:13:16, 03:13:29 → 03:13:42, 03:13:55 → 03:14:08<br>rex Claude 03:09:26 → 03:09:35, 03:09:43 → 03:09:53, 03:10:00 → 03:10:11<br>rex Codex 03:09:27 → 03:09:37, 03:09:44 → 03:09:54, 03:10:01 → 03:10:13 |
| [M27](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8160544724) | 12-29 KST, rex 1.0.1에서 턴이 도는 중에 프로그램을 끝낸 뒤 남은 세션 | 고치기 전 7번 중 7번 `!clear` 뒤에도 남음. 고친 뒤 9번 중 9번 5초 안에 없어짐. 제외 4번은 끊기 전에 답이 끝난 경우다<br>이미 끝난 실행의 `!restart`는 고치기 전 2번 중 2번 남음, 고친 뒤 2번 중 0번 |
| [M28](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8160544724) | 12-29 KST, rex 1.0.1에서 Codex `!restart`와 바로 뒤의 글 연속 5회, Claude·Codex 연속 두 턴과 `!clear` 뒤 첫 글(입력 → 답) | 재시작 5번 중 5번, 제외 0번, 인사 뒤 답 각 1회, 마지막에 처음 낱말 일치<br>03:18:58 → 03:19:19, 03:19:22 → 03:19:41, 03:19:45 → 03:20:09, 03:20:18 → 03:20:40, 03:20:50 → 03:21:08<br>두 턴과 비우기 각 1번 중 1번, 답 각 1회, 비운 뒤 새 세션<br>비운 뒤 Claude 03:19:44 → 03:19:58, Codex 03:19:44 → 03:20:00 |
| [M29](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8160544724) | 12-29 KST, rex 1.0.1 창에 직접 친 턴이 도는 동안 Discord 글 하나(입력 → 답) | Claude·Codex 각 2번 중 2번, 제외 0번, 그 턴에 한 번 합류하고 ➕ 한 번, 답 1회<br>Claude 03:23:32 → 03:23:44, 03:39:06 → 03:39:17<br>Codex 03:23:33 → 03:23:42, 03:39:06 → 03:39:18 |
| [M30](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8160544724) | 12-29 KST, rex 1.0.1에서 답 도중 끊긴 Claude의 다음 답이 답장한 글(입력 → 답) | 고치기 전 5번 중 5번 끊긴 앞 글. 고친 뒤 3번 중 3번 그 답을 부른 글, 제외 0번<br>03:39:42 → 03:39:52, 03:39:42 → 03:39:53, 03:39:43 → 03:39:55 |
| [M31](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8167123682) | 12-29 KST, 도구 카드와 본문이 나온 뒤 Claude를 끝내고 30초 넘게 지나 보낸 글의 푸터 시간(입력 → 답) | 끊긴 턴부터 세지 않은 것이 rex 1.0.1 3번 중 3번, hc 0.1.23 2번 중 2번, 제외 0번. 푸터 1~2초, 프로그램 기록의 입력→답 1.4~1.7초<br>rex 06:24:32 → 06:24:41, 06:24:33 → 06:24:43, 06:24:33 → 06:24:46<br>hc 06:46:26 → 06:46:38, 06:46:27 → 06:46:38<br>답이 끝나기 전 AgentDesk만 재시작(rex) 1번 중 1번, 답 1회. 06:25:23 → 06:26:01, 푸터 28초, 기록 28.6초<br>푸터는 글이 프로그램에 들어간 때부터 센다. Discord 입력→답보다 7~11초 짧고, 끊기지 않은 턴도 같은 방식으로 짧다 |
| [M32](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8167123682) | 12-29 KST, 턴이 도는 중에 보낸 Discord 글과 rex 창에 직접 친 글의 `tui direct input` 안내 수 | Discord 글(입력 → 답)은 hc·rex, Claude·Codex 각 1번 중 1번 안내 0건, 제외 0번, 부모 0건<br>hc Claude 07:47:12 → 07:47:20, Codex 07:47:12 → 07:47:19<br>rex Claude 07:56:25 → 07:56:49, Codex 07:56:26 → 07:56:35<br>rex에 직접 친 글의 안내 1건은 Claude가 고치기 전 2번 중 2번, 고친 뒤 2번 중 2번. Codex는 고치기 전 4번 중 0번, 고친 뒤 5번 중 5번이며 AgentDesk 재시작 뒤와 창에서 `/clear`를 친 뒤를 포함한다 |
| [M33](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8167123682) | 12-29 KST, 한글 이름 스레드에서 `!clear` 전후의 이름(비운 뒤 첫 글 입력 → 답) | Claude·Codex 각 1번 중 1번, 제외 0번. hc WHERE와 rex 세션 이름은 비우기 전후 모두 스레드 이름<br>hc Claude 07:48:14 → 07:48:21, Codex 07:48:15 → 07:48:24<br>rex Claude 07:59:17 → 07:59:25, Codex 07:59:17 → 07:59:28<br>rex 창 이름은 전후 모두 `Claude`·`Codex`. 프로그램이 낸 제목은 Claude가 대화 요약, Codex가 `codex` |
| [M34](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8167123682) | 12-29 KST, rex 1.0.1 서버만 다시 띄운 뒤 남은 빈 셸 하나에서 `sleep 600`을 돌리고 글을 보냄(입력 → 답) | Claude·Codex 각 1번 중 1번, 제외 0번. `sleep`이 도는 셸과 프로세스는 남고 대조로 둔 빈 셸은 없어짐, 답 각 1회<br>`sleep` 쪽 Claude 06:42:05 → 06:42:26, Codex 06:42:06 → 06:42:30<br>대조 쪽 Claude 06:42:07 → 06:42:28, Codex 06:42:07 → 06:42:30 |
| [M35](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8174602946) | 12-29 KST, 쉬는 Codex, 답하는 Claude, 뒤에서 `sleep 300`이 도는 Claude를 rex 1.0.1에서 hc 0.1.23으로 전환(입력 → 답) | 옛 엔진에 실행이 남지 않음, 부모 0건<br>쉬는 Codex 2번 중 2번, 제외 0번. 낱말 일치, 답 1회. 11:17:15 → 11:17:28, 11:17:22 → 11:17:35<br>답하는 Claude에 글 둘은 2번 중 2번, 제외 2번. 순서대로 답 각 1회. 11:21:41 → 11:22:17과 11:21:45 → 11:22:18, 11:21:43 → 11:22:16과 11:21:47 → 11:22:18<br>`sleep` 중 Claude 2번 중 2번, 제외 0번. 낱말 일치, 답 1회. 11:17:38 → 11:17:55, 11:17:41 → 11:17:57 |
| [M36](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8174602946) | 12-29 KST, 답하는 Codex에 글 둘을 보내고 전환. 두 글에 순서대로 답 한 번씩인지 봄 | hc→rex는 고친 뒤 7번 중 4번, 제외 4번. 이 가운데 둘째 글을 새 엔진이 돌린 것은 3번이고 1번은 두 답 모두 옛 엔진이 끝나기 전에 나왔다. 나머지 1번은 첫 글이, 2번은 두 글 모두 "답을 받지 못했어요" 안내로 끝남. 고치기 전은 2번 중 0번, 제외 5번이고 두 글 모두 안내<br>rex→hc는 고친 뒤 3번 중 1번, 제외 20번. 이 1번은 두 답 모두 옛 엔진에서 나와 새 엔진에서 돈 통과는 0번이다. 2번은 답이 하나이고 뒤 글의 낱말만 있음(1번은 옛 엔진, 1번은 새 엔진의 답). 고치기 전은 1번 중 0번, 제외 3번이고 답한 첫 글에 안내가 잘못 붙음. 안내가 잘못 붙던 순간은 고친 뒤 다시 만들지 못해 회귀 시험으로만 본다 |
| [M37](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8174602946) | 12-29 KST, 묶은 스레드에서 터미널 서버만 재기동(hc 0.1.23, rex 1.0.1). 원래 창이 엔진 밖인 경우와 그 서버 안인 경우 | 부모 답 0건, 답 각 1회, 낱말 일치<br>엔진 밖 창: 등록이 남고 창이 열린 동안 글이 기다리다 닫은 뒤 답함. hc Claude·Codex 각 2번 중 2번, rex Claude 1번 중 1번, Codex 2번 중 2번, 제외는 rex Codex 1번<br>이어 연 뒤 재기동: 실행 하나. hc Claude 3번 중 3번, Codex 2번 중 2번, rex Claude·Codex 각 2번 중 2번, 제외 0번<br>서버 안 창: 서버와 함께 끝나고 다음 글이 같은 대화로 이어짐. hc 1번 중 1번 13:23:36 → 13:23:46, rex 1번 중 1번 13:20:25 → 13:20:39, 제외 0번 |

M7은 Herdr에서 잰 값이라 `기준 동작` 칸에만 쓴다. hc와 rex의 결과로 세지 않는다. M15–M18은 PR #12380의 CI 빌드(`cbd0fa7eff`와 같은 트리)와 전용 소켓의 hc 0.1.23·rex 1.0.1에서 관측했다. M15·M16은 AgentDesk를 계속 실행하고 터미널 서버만 다시 띄운 경우다.

| 이름 | 사용자 결정 |
|---|---|
| [U1](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-7211830575) | 11-27: hc 터미널은 사람이 붙어 함께 쓰는 채널이 아니다. 화면 판독과 초안 감지를 가져가지 않는다 |
| [U2](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-7231323150) | 11-28: 유휴 정리는 hc에도 같은 계약으로 넣는다 |
| [U3](https://github.com/itismyfield/AgentDesk/issues/7583) · 12-19 `osc-a2ui-1219` 프로그램 상태 신호 · [물음 카드](discord-session-lifecycle/prompt-cards.md#where-to-answer) | ① Claude가 스스로 알린 물음 창은 그 알림마다 한 번만 읽고, 정해 둔 모양과 맞을 때만 카드를 낸다.<br>② 모델 메뉴는 열렸을 때 읽고, 정해 둔 모양과 맞을 때만 카드를 낸다. |
| [U4](https://github.com/itismyfield/AgentDesk/issues/7583#issuecomment-8039050030) | 12-24 `lean7583 ③`: Claude `/model`과 `/effort ultra`는 쉴 때 같은 대화로 다시 여는 방식으로 hc·rex에만 넣는다 |
| U5 | 11-13 20:15: `/restart` 인사말이 대기 글보다 먼저 나가는 순서를 승인([설계 §3.8](herdr-parity-restart.design.md#38-tmux와의-차이-전수와-남은-결정)) |
| [U6](https://github.com/itismyfield/AgentDesk/issues/11414) | 12-26: 밖에서 띄운 세션을 hc와 rex에서도, Claude·Codex·agy 모두 스레드에 붙이고 뗄 수 있게 한다. Herdr는 그 뒤에 지운다 |
| U7 | 12-26: 세션 이름은 채널 이름, 스레드면 스레드 이름으로 하고 창 이름은 provider 이름으로 한다(`i7583-rex-names-first` 지시서) |

## 3. 전수표

| 번호 | 사용자 동작 | 기준 동작 | hc | rex | 근거 |
|---:|---|---|---|---|---|
| 1 | 진행 중인 턴에 입력 | 실행을 확인한 뒤 한 번만 넣는다. 승인·질문 대기 중에도 적용하고 대상을 모르면 보류한다 | 같음(시험) | 같음(시험) | Claude `a_session_core_takes_a_busy_claude_input_once_also_while_it_asks`, Codex `busy_codex_requires_a_live_writer_and_channel_attempt_before_submitting_once` |
| 2 | 터미널에서 먼저 시작한 턴 | 뒤에 온 글이 같은 턴에 합류한다 | 해당 없음 · U1 | 같음(실측) · Claude·Codex 각 2/2 M29 | 1번은 Discord 입력이다. `restarted_hosted_channel_drains_only_an_admitted_bound_run_without_a_watcher_pg`는 복원된 실행만 본다 |
| 3 | 캠페인 진행·승인·대기 | 이슈 원장에서 상태를 읽는다 | 같음(코드) | 같음(코드) | `postgres_live_status_reads_the_issue_card_without_touching_the_ledger_pg`, `postgres_campaign_decision_waits_replay_choices_and_expiry_after_reconnect_pg` |
| 4 | `/stop`·`!stop`·HTTP Cancel | 현재 턴을 멈추고 기다리던 글을 남긴다. 이미 합쳐진 글은 일부 실행됐을 수 있어 자동으로 다시 보내지 않는다. 답을 마치지 못한 글은 앞부분을 보여 준다 | 같음(실측) · M3·M22 | 같음(실측) · M23 | `a_session_core_takes_one_stop_and_an_ended_session_none`, `actual_stop_action_keeps_hold_and_queued_input_pg`. 실측은 Claude의 `!stop`, 대기 글 보존은 시험. 합쳐진 글의 안내는 `a_stop_identifies_the_unanswered_joined_post_once_pg` |
| 5 | 취소한 턴 해제 | 끝난 것을 확인해야 턴을 풀고 대기 글을 시작한다 | 같음(시험) | 같음(시험) | `a_cancelled_turn_is_released_only_once_its_core_session_ended` |
| 6 | `POST /api/agents/{id}/turn/stop` | 활성 턴만 멈춘다. 다른 대상이면 거절한다 | 같음(코드) | 같음(코드) | `stop_routes_keep_a_runtime_turn_on_another_host_pg`, 4번 |
| 7 | UI·API Terminate/force-kill | 실행이 달라 사전에 거절하면 409, 종료 시도 뒤 확인 불능이면 500 | 같음(시험) | 같음(시험) | `act_route_wrong_nonce_zero_effect_pg`, `act_route_endpoint_lost_after_close_is_indeterminate_pg`, `a_close_ends_nothing_but_the_recorded_process` |
| 8 | `/cancel-queued` | 번호로 대기 글을 취소한다 | 같음(코드) | 같음(코드) | `cancel_queued_t4_scope_and_authorization`, `cancel_queued_t10_invalid_explicit_id_never_clears` |
| 9 | DM 대화와 채널 알림 | DM으로 턴을 시작하지 않는다. 알림은 채널 또는 스레드로 보낸다 | 같음(코드) | 같음(코드) | `src/services/discord/receive.rs:191`, `turn_start_rejects_dm_user_id_without_starting_in_the_channel_pg`. 옛 발신 기록은 `dm_session_routes_outbox_delivery_through_provider_bot` |
| 10 | Claude `/model` | 저장하고 다음 새 세션부터 적용했다 | 다름(시험) · 유휴 시 다음 글에서 같은 대화를 새 모델로 연다 | 다름(시험) · hc와 동일 | `a_claude_model_changed_on_a_resting_session_applies_to_the_next_turn_of_the_conversation`, M12·U4 |
| 11 | Claude `/effort`·`/fast` | 기동 중이면 적용하고 없으면 저장한다. ultra는 56번 | 같음(코드) | 같음(코드) | `a_session_core_takes_effort_and_compact_at_rest_pg`, `truthful_failed_fast_save_never_publishes_or_resets_live_pg`. fast 성공은 공통 경로만 확인 |
| 12 | Codex 메시지 본문 `/model` | 턴을 열지 않고 슬래시 명령을 안내한다 | 같음(코드) | 같음(코드) | `src/services/chat/input/start/pre_admission_control.rs:66`, `route_branch_table_is_pinned` |
| 13 | Codex `/effort`·ultra | 저장하고 같은 대화를 새 설정으로 연다 | 같음(코드) | 같음(코드) | `src/services/chat/actions/effort_restart/hosted.rs:175`, `effort_restart_resumes_the_ended_thread_while_an_older_cursor_drains` |
| 14 | tmux→Herdr 넘김 | tmux 호스트가 은퇴했다 | 해당 없음 | 해당 없음 | #10482 `9b3828bab0`, `tmux_session_assignments_reject_nonempty_legacy_config`. 현행 전환은 50–53번 |
| 15 | 터미널 배치 | 채널마다 작업 공간·탭·칸을 나눴다 | 충족(사용자 확인) · 채널마다 hc 세션 | 충족(사용자 확인) · 채널마다 rex 세션 | `contract_create_naming_and_korean_channel`. 창 배치에 대한 사용자 확인은 4절에 있다 |
| 16 | 첫 글과 유휴 후속 글 | 첫 글에 세션을 열고 뒤의 글은 같은 세션에 한 번씩 넣는다 | 같음(실측) · M1–3·M22 | 같음(실측) · M1·M5·M23 | `the_queue_owner_submits_the_first_prompt_of_the_session_its_turn_created`. 오래 쉰 기록은 M21, 진행 중 합류는 1번 |
| 17 | 답 본문 게시 | 공통 작성기가 기록에서 최종 답을 한 번 게시한다 | 같음(실측) · M4 | 같음(실측) · M4 | M4는 최종 답 1회. 답 도중 끊긴 Claude의 다음 답 푸터 시간은 M31에서 두 엔진 모두 확인했다. 카드·푸터의 모양은 따로 비교하지 않았다. 재시작 중 게시는 `a_restarted_writer_recovers_the_newest_post_from_its_ledger` |
| 18 | API `turn/start`·`turn/deliver` | 접수 후 시작하거나 대기시킨다 | 같음(코드) | 같음(코드) | `turn_start_refusals_and_new_session_contract_pg`, `owner_channel_deliver_is_admitted_pg` |
| 19 | API 유휴 입력의 발신 기록 | 대기 중에도 원본과 발신 경로를 보존한다 | 같음(코드) | 같음(코드) | `origin_retry_audits_the_already_delivered_input_once_pg`, `different_origin_ids_accept_equal_text_inside_the_dedup_window_pg` |
| 20 | iMessage 답장 대상 | 원래 보낸 대화로 답장을 돌려보낸다 | 미확인 | 미확인 | `the_v1_contract_names_the_guid_and_both_reply_commands`는 원문 식별자와 회신 명령만 확인한다. 외부 전송 뒤 수신처 미측정 |
| 21 | 입력 반응 | 합류를 확인하면 ➕를 한 번 붙인다 | 같음(코드) | 같음(코드) | `native_direct_injection_stays_pending_until_join_and_never_shows_mailbox`, 1번 |
| 22 | `!clear`·`/clear` | 세션을 끝내고 다음 글을 새 대화로 연다 | 같음(시험) | 같음(시험) | `clear_retires_a_live_turn_without_inflight_pg`, `a_clear_after_the_move_opens_a_new_conversation_on_the_new_core` |
| 23 | clear 직전 종료 기록 | 끝난 세션의 요약과 사용량을 남긴다 | 같음(코드) | 같음(코드) | `src/services/chat/actions/control/clear_teardown/clear_end_record.rs:10`, `non_tmux_clear_closes_the_stopped_session_and_resets_tokens_pg`는 종료·토큰 경계 |
| 24 | `!restart`·`/restart` | 종료 확인 후 같은 대화로 다시 열고 인사한다. 확인할 수 없으면 거절한다 | 같음(실측) · Claude·Codex 각 5/5 M11, M22 | 같음(실측) · Claude 5/5 M11, M23. Codex 5/5 M28 | `a_restart_retires_a_core_session_unasked_only_once_it_ended_pg`, `unconfirmed_restart_recovery_keeps_row_and_sends_nothing_pg` |
| 25 | restart 인사말 순서 | 인사말을 먼저 보내고 기다리던 글을 이어 보낸다 | 같음(코드) | 같음(코드) | U5, `restart_replays_busy_inputs_after_the_greeting_once_pg`는 두 provider의 공통 대기열을 확인한다 |
| 26 | provider reset | 살아 있는 세션을 초기화하지 않는다. recreate는 은퇴했다 | 같음(시험) | 같음(코드) | `a_clear_goes_ahead_on_any_host_while_a_reset_refuses_a_kept_session_pg` |
| 27 | `/resume`·API resume-previous | 현재 실행을 끝내고 확인한 이전 대화로 다시 연다 | 같음(코드) | 같음(코드) | `src/services/chat/actions/restart_hosted.rs:379`, `resume_refuses_a_session_whose_runtime_runs_another_session_pg` |
| 28 | 강제 recovery·doctor | 확인하지 못한 세션은 거절한다. 자동 큐 reset과 루틴 전용 reset은 폐지됐다 | 같음(코드) | 같음(코드) | `src/services/chat/status/recovery.rs:61`, `unconfirmed_restart_recovery_keeps_row_and_sends_nothing_pg`는 종료 확인 경계 |
| 29 | AgentDesk 재시작 뒤 실행 복원 | 떠 있는 세션에 다시 붙고 끝난 세션은 정리한다 | 같음(실측) · M4 | 같음(실측) · M4 | `a_restart_reconnects_a_running_core_session_and_retires_an_ended_one_pg`. 외부 등록은 72번 |
| 30 | 터미널 서버 재시작 뒤 빈 셸 | 실제 프로그램과 남은 셸을 가려 정리한다 | 같음(실측) · 재기동 3/3 M26 | 같음(실측) · 재기동 3/3 M26, 프로그램 종료 뒤 정리 M27, 셸에서 다른 프로그램이 돌면 유지 2/2 M34. 수정 전 누적 M9·M10 | `an_idle_shell_a_restarted_server_left_ends_with_its_row`는 rex 정리 시험. `a_program_that_ended_in_a_block_rex_left_open_is_gone`은 종료 판정만 본다. 답 도중 끝난 프로그램과 이미 끝난 실행의 `!restart`가 남기던 블록 없는 rex 세션은 `a_claude_exit_mid_turn_posts_its_output_and_one_exit_notice_pg`, `a_restart_retires_a_core_session_unasked_only_once_it_ended_pg`가 본다 |
| 31 | 주기적 유휴 정리 | 지정 시간이 지난 실행만 끝내고 대화 선택자를 보존한다 | 같음(시험) | 같음(시험) | `hosted_idle_six_hour_scan_rechecks_occupancy_before_disconnect_pg`, `hc_idle_ordinary_thread_pg`, `rex_idle_ordinary_thread_pg` |
| 32 | 배포 직후 초기화 점검 | 시험 채널에서 연속 두 턴과 비운 뒤의 답을 확인한다 | 같음(시험) | 같음(실측) · Claude·Codex 각 1/1 M28. 자동 점검 대상 밖 | `test_clean_codex_run_passes_with_expected_session_lineage`, `test_claude_body_withheld_after_clear_fails_with_zero_deliveries`. 시험 스레드의 restart는 대체 근거가 아니다 |
| 33 | 예약·채널·새 스레드 입력과 후속 답장 | 루틴 글로 채널이나 스레드의 턴을 연다 | 같음(코드) | 같음(코드) | `routine_source_message_is_pinned_for_channel_and_thread_input_pg` |
| 34 | 루틴 스레드 유휴 정리 | 루틴 답을 다 게시하면 다음 정리 때 끝낸다. 턴 종료나 대화 복구 정보를 확인하지 못했거나 다른 턴이 있으면 1시간 기준을 유지한다 | 같음(코드) | 같음(시험) | `hosted_idle_scan_retires_routine_threads_after_one_hour_pg`, `rex_idle_claude_routine_pg` |
| 35 | 스레드의 preferred node | 부모 설정을 상속하는 스레드는 부모가 고른 노드로 간다 | 같음(코드) | 같음(코드) | `a_thread_shows_the_node_it_inherits_from_its_parent_pg`는 상속 설정, `thread_launch_decision_table_pg`와 `red_hosted_turn_and_child_thread_launch_uses_registry`는 기동 경계. 노드 간 실측은 68–71번 |
| 36 | 스레드의 엔진과 답 | 부모가 지정한 엔진에서 첫 글에 답한다 | 같음(실측) · M3·M22 | 같음(실측) · M5·M23 | 부모가 이동해도 이미 열린 스레드가 끝날 때까지 남는 동작은 `a_live_thread_stays_on_its_core_when_its_parent_moves_and_follows_once_it_ended`에서만 확인 |
| 37 | API로 실행 중인 스레드에 글 보내기 | 지정한 스레드에 바로 넣는다 | 같음(코드) | 같음(코드) | `src/services/chat/status/thread_turn.rs:30`, `concurrent_channel_and_thread_turns_both_listed_pg`는 대상 구분 |
| 38 | API로 비어 있는 스레드 시작 | 부모의 엔진으로 첫 세션을 연다 | 같음(코드) | 같음(코드) | `first_thread_start_keeps_its_rowless_store_watched_pg`, `decision_cold_thread_starts_once_with_the_approved_input_pg` |
| 39 | 오래 쉰 자식 세션 정리 | 끝난 스레드의 행과 저장소만 지운다 | 같음(코드) | 같음(코드) | `thread_child_store_retires_only_after_its_rows_gc_delete_and_its_next_input_resumes_it_pg`, `thread_child_writer_owing_output_refuses_retirement_and_keeps_writer_and_store_pg` |
| 40 | Claude `/compact` | 유휴 세션에 한 번 보내고 완료까지 다음 글을 보류한다 | 같음(시험) | 같음(시험) | `core_claude_compact_holds_followup_and_setting_retirement_until_its_output` |
| 41 | `/status`·`/health`·`/skill` 및 감시 | 응답 없는 엔진을 표시하고 현재 실행의 연결 정체를 보고한다 | 같음(코드) | 같음(코드) | `health_names_each_local_hc_and_rex_endpoint_that_is_unreachable`는 health, 나머지는 공통 진단 경로 |
| 42 | `/queue`·목록 | 대기 글과 세션을 표시한다 | 같음(코드) | 같음(코드) | `queue_report_shows_waiting_v2_items_in_memory_and_on_disk` |
| 43 | 세션 `/output`·turn·diag의 화면 | 예전에는 터미널 화면을 보여 줬다 | 해당 없음 · 화면 API 폐지 | 해당 없음 · 화면 API 폐지 | U3. 남은 상태 조회는 77번의 `turn_status_preserves_the_current_session_with_stale_history_pg` |
| 44 | watch-agent-turn | 예전에는 화면을 읽어 종료를 판단했다 | 해당 없음 | 해당 없음 | U3, 43·77번. 외부 스킬의 변경 여부는 미확인 |
| 45 | API `/sessions/{session_key}/idle-cleanup` | 요청한 실행이 쉬고 있을 때만 끝낸다 | 같음(코드) | 같음(코드) | 31번, `idle_cleanup_refuses_missing_and_future_host_proof_without_mutation_pg` |
| 46 | provider 인증 로그인 | 채널 세션 밖의 tmux에서 로그인한다 | 해당 없음 | 해당 없음 | `identity_login_retry_replaces_only_a_marked_auth_session`, `src/server/routes/provider_auth_profiles.rs:262,352`. 관리 호스트를 선택하지 않는다 |
| 47 | `GET /api/sessions?restart_gate=1` | tmux 표시를 지웠다 | 해당 없음 | 해당 없음 | #10482 `9b3828bab0`. `retired_provider_session_row_lists_and_reads_as_unsupported_pg`는 남은 조회 계약만 본다 |
| 48 | 일반 사용자 명령 | 같은 명령 처리기와 권한 검사를 거친다 | 같음(코드) | 같음(코드) | `unauthorized_slash_actions_leave_interactions_unanswered_and_fast_mode_unchanged` |
| 49 | 퇴역한 `!` 명령 | 없어진 명령은 턴을 열지 않고 안내한다 | 같음(코드) | 같음(코드) | `src/services/discord/commands/text_commands.rs:70–98`, `only_exact_command_words_are_text_commands`는 인식 경계 |
| 50 | 유휴 Claude `/terminal` | 선택한 엔진에서 같은 대화를 이어 간다 | 같음(실측) · hc→rex M5 | 같음(실측) · rex→hc M5 | `a_switch_is_saved_once_the_same_conversation_is_bound_on_the_other_core`. Herdr로 돌아가는 선택지는 없다 |
| 51 | 유휴 Codex `/terminal` | 50번과 같다 | 같음(실측) · hc→rex M5 | 같음(실측) · rex→hc 2/2 M35 | 50번 및 `a_moved_conversation_goes_on_whichever_input_opens_the_new_session`. M21은 오래 쉰 채널에서의 전달 |
| 52 | Claude 응답 중 두 글을 보내고 전환 | 진행 턴을 멈추고 새 엔진에서 두 글에 순서대로 한 번씩 답한다 | 같음(실측) · hc→rex M6 | 같음(실측) · rex→hc 답하는 중 2/2, 뒤에서 명령이 도는 중 2/2 M35 | M11, `switch_interrupts_answer_and_keeps_two_waiting_inputs`, `terminal_returns_older_input_before_a_new_arrival_pg`, `terminal_leaves_rex_while_its_ended_turn_still_settles_pg` |
| 53 | Codex 응답 중 두 글을 보내고 전환 | 두 글이 순서대로 한 번씩 전달되고 각 글이 답이나 안내를 한 번 받는다. 한 답으로 묶으면 두 글의 내용을 모두 다뤄야 센다. 안내에는 글 앞부분과 다시 보내기 버튼이 있고 조용히 사라지는 글은 0건이다 | 배포본 확인 전 | 배포본 확인 전 | 기준을 바꿔 읽음(메인 12-30). M36은 변경 전 기록이다. `a_switch_tells_a_joined_input_only_when_its_turn_ended_without_an_answer_pg`는 미응답 판정을 본다 |
| 54 | 합류한 Discord 입력을 다시 안내하지 않기 | 직접 친 글만 `tui direct input`으로 알린다. Codex 비동기 질문의 단추 답도 Discord 입력이다 | 같음(실측) · Discord 글 안내 0건 2/2 M32. 수정 전 1/1 중복 M8 | 같음(실측) · Discord 글 안내 0건 2/2, 직접 친 글 안내 1건 7/7 M32. 수정 전 5/5 중복 M8 | `busy_discord_paste_and_direct_input_have_distinct_notices_pg`. 단추 답과 같은 문구를 직접 쓴 경우는 `codex_thread_question_after_done_accepts_one_click_and_retires_on_text_pg`에서 구분한다. 수정 뒤 단추 답은 실측 전이다. hc 창에 직접 친 글은 보지 않았다. 새로 띄운 Codex의 안내가 빠지던 결함은 `codex_restart_resolves_a_late_rollout_on_the_source_tick_pg`가 본다 |
| 55 | Codex 모델·`/fast` | 다음 턴부터 같은 대화를 새 설정으로 연다 | 같음(실측) · fast는 수정 전 관측 | 같음(실측) · 수정 뒤 fast 2/2 | M12, `a_codex_model_changed_on_a_live_session_applies_to_the_next_turn_of_the_conversation`, `codex_fast_turned_on_after_an_off_launch_or_a_refusal_still_answers_the_prompt_pg` |
| 56 | Claude `/effort ultra` | 저장하고 다음 새 세션부터 썼다 | 다름(시험) · 유휴 시 같은 대화를 ultra로 다시 연다 | 다름(시험) · hc와 동일 | U4, `a_claude_ultra_effort_chosen_on_a_resting_session_restarts_its_conversation` |
| 57 | API·CLI 모델·effort | 채널 소유 노드에서 저장하고 동일 설정을 적용한다 | 같음(코드) | 같음(코드) | `remote_channel_settings_route_keeps_thread_and_owner_boundaries`, 10·11·13·55·56번. CLI 실측은 없다 |
| 58 | 그림 첨부 | 그림을 내려받아 글과 함께 넘긴다 | 같음(실측) · M3 | 같음(코드) | `normal_and_busy_preparation_preserve_attachment_bytes_and_retention_pg` |
| 59 | 시작이 늦은 Claude | 실행이 살아 있으면 기다린다. 시작 신호 뒤 대기 글을 넣고 죽었을 때만 정리한다 | 같음(시험) | 같음(시험) | `a_late_hc_start_is_waited_for_and_retired_only_once_it_is_dead`, `a_late_rex_start_is_waited_for_and_retired_only_once_it_is_dead`. 큰 기록의 지연 원인은 미확인 |
| 60 | 유휴 중 자발적 종료 | 종료를 확인한다. 다음 글에서 Claude는 이어 열고 Codex는 새로 연다 | 같음(시험) | 같음(시험) | `a_session_that_ended_by_itself_is_retired_and_only_claude_resumes_it_unasked` |
| 61 | 응답 도중 프로그램 종료 | 종료 안내를 한 번 보내고 Codex는 다음 글에서 같은 대화를 이어 간다 | 같음(실측) · M13, M17의 Codex 기억 확인 | 같음(실측) · M17 Claude·Codex 각 1회, Codex 기억 확인. 답장 대상 M30 | #11572, `a_claude_exit_mid_turn_posts_its_output_and_one_exit_notice_pg`, `a_codex_exit_mid_turn_resumes_its_thread_for_the_next_message_pg`. Claude의 다음 답이 끊긴 앞 글에 답장하던 것은 고쳤다. `an_answer_after_a_mid_turn_exit_replies_to_its_own_input` |
| 62 | 터미널 서버 재기동 뒤 대화 | 세션이 없어진 것을 확인하고 같은 대화를 다시 연다 | 같음(실측) · Claude·Codex 2/2, 중단 중 Claude 1/1 | 같음(실측) · Claude·Codex 2/2, 중단 중 Codex 1/1 | M15·M16. 재기동 뒤 앞 낱말을 한 번씩 답하고 스레드마다 세션 하나를 확인했다. 부모 답 0건. `a_restart_holds_input_until_the_same_core_is_readable_then_prompts_once_pg`는 연결 복구다. 터미널 서버 교체와 구별한다 |
| 63 | 터미널에서 채널·스레드 이름 식별 | 창 이름으로 어느 채널인지 식별할 수 있다 | 부분(실측) · 새 스레드 한글 WHERE 4/4 M18, 비운 뒤 2/2 M33, 창 제목 변경은 보류 | 같음(실측) · 세션 이름은 스레드 이름 2/2, 창 이름은 제공자 이름 M33 | M18·M33·U7, `contract_create_naming_and_korean_channel`, `korean_thread_and_agy_title_reach_the_host`. hc 창 제목은 Claude에서 `Code word bd64b13cde`·`AgentDesk dispatch code word`, Codex에서 `codex`였다. 제어 문자가 있으면 WHERE를 생략하고 이미 떠 있는 세션은 유지한다 |
| 64 | 같은 노드에서 직접 시작한 Claude 묶기 | 같은 대화를 확인해 새 스레드에 붙인다. 관리 중이거나 이미 묶인 세션은 거절한다 | 같음(실측) · 다시 붙이기 1/1 M14 | 같음(실측) · rex 창→hc M14 | M20은 일반 창. `a_thread_closed_before_the_claim_is_not_adopted_pg`, `ordinary_claude_resumes_after_exit`. 등록 전 거절과 등록 후 재개를 구별한다 |
| 65 | 같은 노드의 첫 두 글 | 순서대로 한 번씩 들어간다 | 같음(실측) · 2/2, 간격 3.239초 | 같음(실측) · M14 | M25, M14. M14의 rex는 시작한 창이다. `ordinary_claude_resumes_after_exit`는 첫 입력 하나만 확인한다 |
| 66 | 같은 노드의 스레드 답 | 묶은 스레드에 글마다 답이 한 번 온다 | 같음(실측) · 두 글에 각 1회 | 같음(실측) · 두 글에 각 1회 | M25, M14, `a_new_claude_thread_accepts_its_first_input_before_any_binding_and_posts_once_pg`는 일반 스레드다. 이어 연 쪽이 rex인 실물은 미확인 |
| 67 | 같은 노드의 부모 채널 | 부모 답 0건 | 같음(실측) · 0건 M25 | 같음(실측) · 0건 M14 | 66번 시험도 부모 답 수를 증명하지 않는다 |
| 68 | 다른 노드의 Claude 묶기 | 세션이 있는 노드에서 찾아 묶고 원래 창을 닫으면 같은 대화로 잇는다 | 같음(실측) · 첫 답에서 낱말 회상 | 미확인 · 실행 자리 없음 | M19. `src/services/chat/session/adopt/binding.rs:25–132`에서 실행 노드와 소유자 대조 |
| 69 | 다른 노드의 첫 두 글 | 순서대로 한 번씩 들어간다 | 같음(실측) · 2/2, 간격 2.021초 | 미확인 · 실행 자리 없음 | M19 정상 기동 때. 배포와 겹친 0/2는 72번, `restart_forwards_registered_thread_history_once_in_order_pg` |
| 70 | 다른 노드의 스레드 답 | 글마다 답 한 번 | 같음(실측) · 원글 참조 각 1건 | 미확인 · 실행 자리 없음 | M19. 둘째 답의 문구는 기대와 달랐다. 여기서는 게시 횟수만 판정한다 |
| 71 | 다른 노드의 부모 채널 | 부모 답 0건 | 같음(실측) · 0건 | 미확인 · 실행 자리 없음 | M19. M7은 예전 Herdr 기록이다 |
| 72 | 묶은 뒤 AgentDesk 서버 재시작 | 등록을 복구하고 다음 글을 넣는다. 프로세스가 다르면 거절한다 | 부분(실측) · 같은 노드 2/2. 다른 노드는 M19 실패를 고친 뒤 재측정 없음 | 미확인 · 등록 복원 시험만 있음 | M25, #12375, `restart_forwards_registered_thread_history_once_in_order_pg`, `claude_attached_thread_restarts_by_its_bind_record_pg`. M25는 같은 노드에서 답이 끝난 뒤와 등록 직후를 각 1회 봤다. 프로세스가 다를 때의 거절은 실측이 없다 |
| 73 | 터미널 서버만 재기동한 묶음 | 묶은 프로그램이 남으면 유지하고 끝나면 정리한다 | 같음(실측) · 엔진 밖 창 4/4, 서버 안 창 1/1 M37 | 같음(실측) · 엔진 밖 창 3/3, 서버 안 창 1/1 M37 | 서버 안 창은 Claude만 봤다. M15·M16의 62번은 일반 스레드, M9는 대역이다. `input_waits_while_the_original_window_runs`는 원래 창의 생존 여부만 본다 |
| 74 | 직접 시작한 Codex 묶기 | 등록하고 원래 창이 끝나야 같은 대화를 이어 연다 | 같음(시험) | 같음(시험) | M20·M24, `first_codex_prompt_once_before_session_start`, `input_waits_while_the_original_window_runs`, `codex_rebind_delivers_the_first_input_once_after_a_failed_seal_pg`. 겹친 글의 누락은 83번 |
| 75 | 직접 시작한 agy 묶기 | 지원하지 않는 provider는 거절한다 | 같음(코드) | 같음(코드) | U6, [#11414](https://github.com/itismyfield/AgentDesk/issues/11414). `src/services/session_host/hosted/external_probe.rs:119–137`은 Claude·Codex만 식별한다. agy 지원 요구는 미완료 |
| 76 | agy 관리 채널 | ACP와 화면 모드를 구분한다. 화면 모드에서는 터미널을 바꿀 수 있다 | 같음(시험) · 자식 스레드 화면 유지 | 같음(시험) · 전환 후 입력·답 1회 | `a_live_agy_thread_keeps_its_screen_until_it_ends_when_its_parent_turns_it_off`, `switching_an_agy_screen_to_rex_delivers_input_and_answer_once_pg`. ACP에는 터미널 없음. 화면 모드 실측은 미확인 |
| 77 | API `/agents/{id}/turn`·diag | 현재 턴의 상태와 메타데이터를 돌려준다 | 같음(코드) | 같음(코드) | `turn_status_preserves_the_current_session_with_stale_history_pg`, `diagnosis_finds_an_agy_channel_bound_only_by_provider_channels_pg`. 화면 출력은 43번 |
| 78 | 프로젝트 결정 요청 | 선택을 기록하고 필요한 경우에만 턴을 시작한다 | 같음(코드) | 같음(코드) | `decision_record_only_answer_is_kept_for_get_and_never_reaches_a_session_pg`, `decision_cold_thread_starts_once_with_the_approved_input_pg` |
| 79 | 일반 창에서 직접 시작한 대화 붙이기·떼기 | 원래 창이 살아 있으면 글을 대기시킨다. 스레드 삭제 이벤트를 받아도 해제를 예약한다. 떼어도 실행은 유지하고 새 스레드에 다시 붙일 수 있다 | 같음(코드) | 같음(코드) | M20·M24는 호스트 미지정. `input_waits_while_the_original_window_runs`는 두 엔진의 대기, `unbind_during_answer_survives_restart_and_blocks_old_thread_pg`, `unbind_typed_in_the_window_posts_its_last_answer_before_release_pg`는 공통 해제 경계. 삭제 후 부모의 `/node`는 `registered_external_thread_blocks_parent_movement_before_discovery_pg`로 확인하며 엔진별 실측은 남아 있다 |
| 80 | 다른 노드에 묶은 스레드의 `!clear` | 소유 노드로 전달하고 결과를 한 번 알린다 | 미확인 · M19 거절 뒤 수정 | 미확인 | #12375 `text_and_slash_clear_reach_the_remote_owner_and_reply_once_pg`. 엔진별 실측 없음 |
| 81 | 화면 모드와 공식 통신 방식 사이 전환 | 같은 대화를 유지한다 | 같음(코드) | 같음(시험) | `a_claude_conversation_goes_on_through_both_modes_wherever_it_began`, `a_codex_conversation_goes_on_through_both_modes_wherever_it_began`는 rex에서 확인한다. hc도 `src/services/session_host/terminal_switch.rs:232–323`을 지난다 |
| 82 | 직접 띄운 대화를 이어 연 뒤 질문 단추 | 스레드에서 한 번 답하면 이어진다 | 미확인 | 미확인 | M20·M24. Claude 질문 성공, Codex는 글로만 질문했다. 엔진별 관측은 없다 |
| 83 | 직접 띄운 대화에 응답 중 다음 글 보내기 | 새 글에도 답한다 | 미확인 | 미확인 | M24. Claude 3/3, Codex 셋째 글은 완료 표시만 있었다. 누락의 원인과 엔진 미확인 |
| 84 | 폴더 신뢰 요청 안내 | 단추 없이 창을 찾는 방법을 알린다. 자동으로 응답하지 않는다 | 같음(시험) · 기본 소켓과 안전한 ID일 때만 붙이기 명령 | 같음(시험) · 목록에서 세션·블록 찾기 | `a_pending_folder_trust_window_notifies_the_channel_without_buttons_pg`. 접속 방식의 차이는 15번과 관련된다 |
| 85 | 관리 세션의 Claude 권한 요청 | 카드 하나에서 한 번 허용하거나 거절한다 | 같음(시험) | 같음(시험) | `a_permission_window_is_one_card_that_allows_once_or_refuses_pg`. 82번의 직접 시작한 대화와 구별한다 |
| 86 | 초기 설정의 기본 엔진 선택 | 새 기본값을 저장해도 기존 채널 배정을 보존한다 | 같음(시험) | 같음(시험) | `a_new_default_engine_survives_reload_and_leaves_existing_channels_alone`, `onboarding_writers_persist_core_default_and_preserve_channel_hosts`. 설치는 hc 스크립트, rex는 Linux 스크립트·macOS 다운로드 안내 |

## 4. 남은 차이와 사용자 확인

| 번호 | 차이가 생기는 이유 | 사용자 확인 |
|---|---|---|
| 10·56 | 은퇴한 Herdr는 저장한 설정을 다음 새 기동부터 사용했다. hc·rex는 쉬는 Claude 대화를 같은 이력으로 다시 열어 모델과 ultra를 적용한다. Herdr에는 이 동작을 추가하지 않기로 했다 | U4로 확인했다. 모델 실측 M12를 ultra 실측으로 세지 않는다 |
| 15 | hc와 rex에서는 각 엔진의 세션 목록에서 채널과 스레드를 찾는다 | **있음**. 사용자가 Herdr처럼 작업 공간·탭·칸을 나눌 필요가 없다고 확인했다 |

## 5. 남은 검증과 알려진 문제

다음은 사용자 동의로 끝낼 수 없는 검증 또는 수리 항목이다.

| 번호 | 남은 일 |
|---|---|
| 20 | iMessage는 외부 스킬이 있는 환경에서 회신처를 본다 |
| 17·31·34·39·45 | 임시 표시·도구 카드·푸터 모양, 일반·루틴 스레드의 유휴 기준별 정리와 대화 보존을 확인한다. M22·M23은 Claude 한 번씩이다 |
| 30 | 정리 거절 뒤 재시도를 실물에서 확인한다. rex 셸에서 다른 프로그램이 도는 경우는 M34에서 확인했다 |
| 53 | 기준을 바꿔 읽음(메인 12-30). 배포본에서 hc→rex와 rex→hc 모두 두 글의 순서와 전달 횟수, 각 글의 답 또는 안내를 확인한다. 답 하나가 두 글을 모두 다뤘는지, 안내에서 각 글을 알아보고 버튼으로 한 번만 보낼 수 있는지, 빠진 글이 없는지 본다. M36의 이전 결과는 새 판정에 넣지 않는다 |
| 59·63 | rex의 270MB 안팎 기록이 37초 안에 열리지 않은 원인은 불명이다. 낮은 부하에서 작은 기록과 비교한다. hc 창 제목 변경은 보류다(U7) |
| 64–71 | 같은 노드의 rex 원본에서 이어 연 엔진도 rex인 경우를 본다. 다른 노드 rex에서 창을 닫고 두 글을 보내 순서·원문별 답·부모 0건을 확인한다 |
| 72·80 | [#12375](https://github.com/itismyfield/AgentDesk/pull/12375)에서 M19의 배포 중 입력 정체와 원격 clear 거절을 수리했다. 같은 노드의 hc는 M25에서 확인했다. 다른 노드의 hc와 rex에서 등록 직후 배포 및 두 답이 끝난 뒤의 재시작을 분리해 다음 글, 취소·중복 여부와 원격 clear 결과를 재측정한다 |
| 74–76·79·82·83 | [#11414](https://github.com/itismyfield/AgentDesk/issues/11414)의 Codex 답 누락과 질문 단추, 외부 agy 지원은 남았다. M24의 재개·해제는 엔진 미지정이다. moshi-hook 없는 환경은 M20의 붙이기·떼기까지만 확인했다. 관리 채널 agy 화면 모드와 외부 agy 등록은 별개다 |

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
