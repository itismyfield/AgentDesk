# #11414 밖에서 띄운 세션을 스레드에 붙이고 떼기

<!-- doc-path-refs: proposed src/services/session_host/bind_probe.rs src/cli/bind.rs skills/bind-agentdesk/SKILL.md skills/unbind-agentdesk/SKILL.md -->

기준 코드 `cb37a42bda`. 설계만 한다(제품 코드 0줄). 구현은 `i7583-rest-bundle`이 착지한 뒤 한 묶음으로 한다.

약어: **EA** `src/services/discord/external_adopt.rs`, **AD** `src/services/session_host/adopted.rs`, **EP** `src/services/session_host/herdr/external_probe.rs`, **PP** `src/services/session_host/herdr/pane_probe.rs`, **RG** `src/services/session_host/registry.rs`, **EX** `src/db/dispatched_sessions/hosted_execution/external.rs`, **RT** `src/server/routes/herdr_terminate.rs`.

`[실측]`은 격리한 서버에서 잰 값, `[코드]`는 읽은 값, `[U]`는 구현 때 확인할 값이다.

## 0. 결론

- 명령은 `agentdesk bind [채널]`, `agentdesk unbind [스레드]`, `agentdesk bindings` 셋이다. `agentdesk herdr adopt`·`unbind`·`list-adopted`는 지운다. API 경로는 지금 것을 그대로 쓴다.
- 세션은 **명령을 친 프로세스의 조상**으로 찾는다. 환경값은 터미널을 찾는 단서로만 쓰고, 터미널이 답한 루트 프로세스가 그 조상 줄에 있을 때만 인정한다.
- 해제 예약은 있는 표 `external_threads`에 열 하나(`release_requested_at`)를 더해 저장한다. 지금 도는 정리 루프(EA `settle_ended`)가 이어받으므로 재시작용 코드를 따로 두지 않는다.
- Herdr에는 새로 붙이지 않는다. 이미 붙은 Herdr 세션은 그대로 돌고 뗄 수 있다. 새 Herdr 탐색 코드(EP)를 지워 순증을 줄인다.
- 예상 순증 약 +270줄이다(§8).

메인이 정할 것 둘:

| 번호 | 물음 | 추천 |
|---|---|---|
| Q-A | Herdr에 새로 붙이는 길을 이 묶음에서 닫아도 되는가 | 닫는다. 열어 두면 은퇴 때 지울 코드를 새 계약에 맞춰 다시 쓴다. 이슈 완료 기준도 hc·rex만 든다 |
| Q-B | Codex 0.180에서 `/bind-agent`까지 쳐도 스킬 후보가 뜨지 않는다 `[실측]`. 완료 기준의 "`/bind-agentdesk`를 치면"을 Codex에서는 `$bind-agentdesk`로 읽어도 되는가 | 그렇게 읽는다. `$` 방식은 재지 못했으므로 구현 첫 단계에서 확인한다 `[U]` |

## 1. 자기 자신을 찾는 방법

### 1.1 잰 값

hc 0.1.23, rex 1.0.1, Claude 2.1.358, Codex 0.180.0을 `/tmp` 아래의 새 홈과 새 소켓으로 띄웠다. 모델 주소는 `127.0.0.1:9`로 막았다. 각 세션 안에서 `!sh who.sh`로 조상 프로세스와 환경값을 적게 했다.

| 칸 | 터미널이 준 환경값 | 서버가 답한 루트 pid | 조상 줄 | 대화 번호 |
|---|---|---|---|---|
| hc Claude | `HC_TERMINAL_ID=t7`, `HC_TERMINAL_SOCKET` | `terminal.get` 70009 | sh → zsh → claude 70009 | `sessions/70009.json`의 `sessionId`와 일치 |
| hc Codex(`--no-daemon`) | `t10` | 8803 | sh → codex 8803 | 8803이 연 rollout과 일치 |
| rex Claude | `REX_BLOCK`, `REX_SERVER` | `terminal.process` 70048 | sh → zsh → claude 70048 | 일치 |
| rex Codex(`--no-daemon`) | 같음 | 8811 | sh → codex 8811 | 일치 |
| Herdr 셸 | `HERDR_PANE_ID=w1:p1`, `HERDR_SOCKET_PATH` | `pane process-info`의 `shell_pid` 12127 | 셸 12127 | 재지 않음 |

rex의 손잡이는 `세션|블록`인데 환경에는 블록만 있다. `target.resolve`에 블록 전체 번호를 주면 세션이 하나 나오고, 없는 번호는 `not_found`가 나온다.

### 1.2 환경값이나 조상만 믿으면 틀리는 경우

| 경우 | 잰 결과 | 판정 |
|---|---|---|
| 같은 홈에서 Codex를 둘 띄움(기본 설정) | 둘째(t9)에서 친 명령의 `HC_TERMINAL_ID`가 `t8`이고 조상도 t8의 Codex다. 첫째가 띄운 `codex app-server --managed-daemon`을 둘이 함께 쓰기 때문이다 | 조상에 `app-server`가 있으면 거절하고 `codex --no-daemon resume <번호>`를 안내한다. 번호는 데몬이 도구 셸에 준 `CODEX_THREAD_ID`를 CLI가 보여 준다 |
| 공유 데몬이 하나만 돌 때 | rollout은 TUI가 아니라 데몬이 연다. 지금 PP `codex_transcript(pid)`는 못 찾는다 | 위와 같이 거절한다. AgentDesk가 띄우는 Codex는 이미 `--no-daemon`이다 |
| 셸에서 Claude를 띄운 뒤 ctrl+z(`STOP`) | 터미널은 살아 있고 앞 프로세스가 셸로 바뀐다. `tpgid`가 셸의 것이 된다 | 넣기 전에 `pgid == tpgid`를 본다. 아니면 넣지 않는다 |
| 셸에서 띄운 Claude가 끝남 | 터미널 `state`는 여전히 `live` | 루트만 보면 스레드 글이 셸 명령으로 실행된다. 에이전트 프로세스의 번호와 시작 시각도 함께 본다 |

### 1.3 절차

1. CLI가 자기 `ProcessStamp`(번호와 시작 시각)를 보낸다. 서버가 그 번호의 시작 시각을 읽어 다르면 거절한다. 번호 재사용과, 컨테이너 안쪽의 다른 번호 체계를 여기서 거른다.
2. 서버가 조상을 거슬러 `claude`·`codex` 프로세스를 찾는다(EP `provider_of`를 옮겨 쓴다). 하나도 없으면 "에이전트 세션 안이 아님"이다. 셸을 사이에 두고 둘 이상이면(세션 안에서 돌린 `claude -p` 등) 거절한다. `app-server`가 끼면 거절한다.
3. 그 프로세스의 환경에 `AGENTDESK_BINDING_CONTEXT`가 있으면 AgentDesk가 띄운 세션이다(PP `check_environment`).
4. 이 노드의 `local_cores()`를 돌며 `InteractiveSessionHost::terminal_in(environ)`을 부른다. 소켓 경로가 자기 것과 같을 때만 손잡이를 낸다. 경로는 실제 경로로 맞춘다(`/tmp`와 `/private/tmp`).
5. 그 손잡이의 `execution_pid`가 2에서 찾은 프로세스이거나 그 조상이어야 한다. **이것이 증명이다.** 환경값이 낡았거나 물려받은 것이면 여기서 걸린다.
6. 앞에 떠 있는지(`pgid == tpgid`) 본다.
7. 대화 번호와 파일을 찾는다. Claude는 `sessions/<pid>.json`(PP `current_conversation`), Codex는 그 프로세스가 연 rollout이다(PP `codex_transcript`). 둘 다 지금 코드다.
8. 2의 프로세스를 다시 읽어 바뀌지 않았는지 확인한다.

공통 계약에 더하는 것은 `terminal_in` 하나다. 기본 구현은 `None`이고 hc·rex만 채운다. 루트 확인은 이미 있는 `execution_pid`와 `liveness`를 쓴다. 부르는 쪽에 호스트 종류 분기는 없다.

떼기는 호스트에 묻지 않는다. 1·2로 찾은 프로세스와 `expected.provider_process`가 같은 붙은 기록을 고른다. Herdr에 붙은 세션도 같은 길로 떼진다.

### 1.4 agy

2에서 `claude`·`codex`가 아니면 `provider_unsupported`로 거절한다. #11415 뒤에는 이름 하나, 대화 파일 찾기 하나, `skills/manifest.json`의 `antigravity` 한 낱말을 더한다. 스킬 배포 코드는 이미 agy를 안다(`src/runtime_layout/skill_sync.rs`). 지금 agy용 코드는 넣지 않는다.

## 2. 붙이는 순서와 복구

지금 순서(EA `adopt` → `place` → `commit` → `connect`)를 유지하고 두 곳을 바꾼다.

| 단계 | 하는 일 | 여기서 죽으면 |
|---|---|---|
| B1 찾기 | §1.3 | 남는 것 없음 |
| B2 거절 확인 | 붙었는지, AgentDesk 세션인지, 채널이 정해지는지 **스레드를 만들기 전에** 본다 | 남는 것 없음 |
| B3 스레드 | 이름 `연결 중 · <nonce 앞 8자>`로 만든다 | 임시 이름의 빈 스레드가 남는다. 다음 부팅에서 정리한다(아래) |
| B4 기록 | 지금 트랜잭션 `adopt_external_pg` 하나로 소유와 세션 행을 쓴다 | 롤백된다. B3과 같다 |
| B5 연결 | 등록하고 출력 자리를 연다 | 행이 `bound`이므로 부팅의 `seed_external`이 잇는다 |
| B6 이름 | 정한 이름으로 바꾸고 링크를 돌려준다 | 부팅에서 행이 있으면 이름만 고친다 |

부팅 정리: 봇이 만든 활성 스레드 가운데 이름이 `연결 중 · `와 16진수 8자로 정확히 맞는 것만 본다. `external_threads`에 있으면 이름을 고치고, 없으면 보관하고 잠근다(EA `Place::discard`와 같은 동작). 이름을 표식으로 쓰는 까닭은, 스레드 번호를 알기 전에 죽는 틈이 있어 DB 기록만으로는 찾을 수 없기 때문이다. 삭제는 하지 않는다.

실행 중 거절이나 `commit_unknown`도 지금처럼 다룬다. 앞의 것은 바로 보관하고, 뒤의 것은 다음 부팅이 행을 보고 가른다.

한 세션 두 스레드 금지는 지금의 잠금 세 개(스레드, 터미널, 대화)와 유일 색인 둘이 지킨다(`migrations/postgres/20261222192526_sessions_external_adoption.sql`). 바꾸지 않는다.

`server_identity`는 Herdr 판정에만 쓰인다. hc·rex의 신원은 `expected.root`와 `expected.provider_process`의 번호와 시작 시각이므로 이 칸에는 호스트 이름을 넣는다. Herdr용 서버 허가(`admit_external`, `keep_grant`)는 부르는 곳이 없어져 지운다.

### hc·rex 길에서 고칠 곳

지금 외부 세션의 보호는 대부분 `record.external()`로 판정해 호스트와 무관하다. 종료(`src/services/discord/herdr_terminate.rs`), 유휴 정리, 교체, DB의 재기동 거절(`plan_install`, `plan_state_change`)이 그렇다. 아래 네 곳만 Herdr에 묶여 있다.

| 곳 | 지금 | 바꿈 |
|---|---|---|
| RG `CoreExecution`의 `submit`·`press`·`interrupt` | 외부 기록이어도 `write_while_bound`를 거치지 않는다 | `admitted` 한 곳에서 거치게 한다. 해제와 동시에 들어가는 글을 막는다 |
| RG `CoreExecution::liveness` | 루트 프로세스만 본다 | 에이전트 프로세스의 시작 시각과 앞에 떠 있는지도 본다. 관리 세션은 루트가 곧 에이전트라 결과가 같다 |
| AD `AdoptedPane` | `HerdrTarget`만 구현한다 | `CoreExecution`도 구현한다. 대화 번호 비교는 PP `current_conversation`을 함께 쓴다 |
| `src/services/session_host/pane_state.rs` `read_host_kind_marker` | 외부 세션이면 무조건 Herdr | 기록의 `location.host`를 쓴다 |

## 3. 어디까지 스레드에 올리나

지금 규칙을 그대로 쓴다. AD `pin_transcript`가 붙이는 순간 대화 파일의 마지막 줄 끝을 시작점으로 못 박고, 앞부분의 해시를 함께 저장한다. 자식 대화도 같다.

명령은 답하는 도중에 불린다. 그래서 명령을 부르기 전에 나온 글은 올라가지 않고, 명령 결과와 그 뒤의 마무리 말이 스레드의 첫 글이 된다. 앞선 대화는 게시하지 않는다. CLI가 돌려준 링크를 에이전트가 답에 적으므로, 스레드 첫머리에 자기 링크가 한 번 보인다. 이것은 막지 않는다.

## 4. 해제 예약

### 4.1 저장 자리

`external_threads(thread_id)`에 `release_requested_at TIMESTAMPTZ` 열을 더한다. 붙은 스레드마다 행이 이미 하나 있고, 수명도 같다.

`hosted_execution` JSON에 칸을 더하는 안은 버린다. `owner_execution.rs`의 `Authority.binding`이 이 JSON 전체를 비교해서, 답을 올리는 도중에 출력 허가가 다시 만들어진다. `HostedExecution`이 모르는 칸을 거절하므로 옛 노드가 그 스레드를 읽지 못하게도 된다. 열은 옛 노드가 모른 채 지나간다.

### 4.2 전이

```text
None ──붙이기 커밋──▶ Bound ──해제 요청, 답하는 중──▶ Releasing ──답 끝 + 게시 끝──▶ Retired
                        │                                  │ ▲
                        ├──해제 요청, 쉬는 중──────────────┼─┼──────────────────▶ Retired
                        │                                  │ └─ 재시작(열이 남아 그대로)
                        └──세션이 끝남 / 대화가 바뀜───────┴───────────────────────▶ Retired
```

- 요청: 터미널 잠금(`lock_source`, 배타)을 잡고 열을 쓴다. 넣는 쪽은 같은 잠금을 공유로 잡으므로(EX `hold_bound_pg`), 이미 넣던 글은 끝까지 들어가고 그 뒤 글은 예약을 본다. 두 번 요청해도 시각은 처음 것을 지킨다.
- 응답: 쉬는 중이면 지금처럼 바로 풀고 200이다. 답하는 중이면 202 `{"ok":true,"state":"releasing"}`이다. `turn_in_progress` 거절은 지운다.
- 실행: `settle_ended`를 `settle`로 넓힌다. 붙은 기록마다 예약, 끝남, 바뀜을 보고 EA `unbind`를 부른다. 지금 주기는 10초다. 이 노드에 예약이 있는 동안만 1초로 줄인다. 다른 주기와 대기 창은 건드리지 않는다.

### 4.3 답이 끝까지 올라갔는지

셋이 모두 참이어야 푼다.

1. 대화 파일이 답이 끝난 상태다: `observe_provider_jsonl_turn_state == Idle`(`src/services/tui_turn_state.rs`). 터미널에서 직접 친 턴도 잡힌다.
2. AgentDesk가 넣은 턴이 남지 않았다: `channel_runs_turn == false`(`src/services/discord/mailbox_probe.rs`).
3. 게시할 것이 남지 않았다: `drained`(`src/services/tui_o/writer/host/child_retirement.rs`). 잡지 못한 줄, 보내는 중인 글, 봉하지 않은 글이 모두 0이다.

3만으로는 모자란다. 해제 명령이 도구로 도는 동안에는 앞 글이 이미 올라가 빚이 0일 수 있다. 1이 그 경우를 막는다.

순서는 1 → 2 → 입력 울타리 → 3 → 1 다시 → 은퇴 트랜잭션이다. 다시 본 1이 바쁨이면 울타리를 열고 다음 바퀴로 넘긴다. 상태를 `Unknown`으로 읽으면 풀지 않는다. `agentdesk bindings`에 예약 시각이 보이고, 운영자는 지금처럼 `--force-offline`을 쓸 수 있다.

세션이 끝났거나 대화가 바뀐 해제는 1을 건너뛴다. 지금 동작과 같다.

#8081의 터미널 상태 신호는 스레드의 진행 표시에 쓰고, 해제 판정에는 넣지 않는다. 신호가 없는 세션(`Silent`)에서도 끝을 알아야 하기 때문이다. moshi-hook 등 다른 앱의 훅도 쓰지 않는다.

### 4.4 재시작

열은 PostgreSQL에 있다. 부팅의 `seed_external`이 `bound` 행을 다시 등록하고, 같은 루프가 열을 읽어 이어 간다. 새 복구 코드는 없다. 재시작 전에 덜 올린 글은 출력 저장소의 커서부터 이어 올라간다(지금 동작).

### 4.5 예약 뒤에 온 글

| 글 | 처리 |
|---|---|
| 예약 전에 세션에 들어간 글 | 답까지 올린 뒤 푼다(4.3의 2) |
| 예약 전에 받았지만 아직 넣지 못한 글 | 넣지 않는다. 은퇴 트랜잭션이 지금처럼 `external_session_unbound`로 닫는다 |
| 예약 뒤 스레드에 쓴 글 | `fallback_route.rs`의 `external_home`이 예약도 해제로 읽어 막고, 지금 안내를 고쳐 보여 준다: "이 스레드는 외부 세션과 연결을 끊었거나 끊는 중이라 글을 전달하지 않았습니다. 그 세션에서 `/bind-agentdesk`로 새 스레드에 연결하세요." |
| 예약 뒤의 중지 요청 | 받는다. 답을 멈추면 해제가 빨라진다. `write_while_bound`에 넣기와 멈춤을 가르는 인자를 더한다 |

풀리면 지금처럼 은퇴 트랜잭션이 스레드에 한 줄을 남긴다. 같은 대화는 새 스레드에 다시 붙일 수 있다. 은퇴가 `external_source_key`와 대화 번호를 비우기 때문이다.

## 5. 거절

| 경우 | 판정 | 코드 | 안내 |
|---|---|---|---|
| 일반 터미널 | 4에서 손잡이를 낸 호스트가 없음 | `no_terminal_host` 409 | 이 세션은 hc나 rex 밖에서 열려 글을 넣을 수 없습니다. `hc run claude --resume <대화 번호>`처럼 hc나 rex에서 다시 여세요. |
| 등록하지 않은 hc·rex 서버 | 환경값은 있으나 소켓이 다름 | `terminal_host_unknown` 409 | 이 세션의 hc 서버(<소켓>)는 AgentDesk에 등록되지 않았습니다. |
| Herdr | Herdr 환경값만 있음 | `no_terminal_host` 409 | 일반 터미널과 같다 |
| AgentDesk 세션 | 3의 표지, 또는 같은 터미널의 `pending`·`bound` 행이 외부 소유가 아님 | `agentdesk_session` 409 | AgentDesk가 띄운 세션이라 이미 채널에 연결되어 있습니다. |
| 이미 붙은 세션 | 같은 터미널이나 대화의 `bound` 외부 행 | `already_bound` 409 | 이미 <스레드 링크>에 연결되어 있습니다. |
| 끊는 중인 세션 | 위 행에 예약이 있음 | `releasing` 409 | <스레드 링크>와 연결을 끊는 중입니다. 답이 끝난 뒤 다시 하세요. |
| Codex 공유 데몬 | 조상에 `app-server` | `codex_shared_daemon` 409 | 여러 Codex가 서버를 함께 써서 이 터미널을 가릴 수 없습니다. `codex --no-daemon resume <대화 번호>`로 다시 여세요. |
| 겹친 에이전트 | 조상에 에이전트가 둘 이상 | `nested_agent` 409 | 세션 안에서 다시 띄운 에이전트입니다. 바깥 세션에서 부르세요. |
| 채널 자리에 스레드 | 부모가 글 채널이 아님 | `new_thread_only` 409 | 새 스레드를 만들어 붙입니다. 스레드 말고 채널을 적으세요. |

지금 API의 `thread_id`(안 쓴 스레드 지정)는 지운다. 이슈가 붙일 곳을 새 스레드로 정했고, 지우면 `Destination`과 `unused_here`가 함께 빠진다. DB의 `thread_refusal`은 마지막 확인으로 남긴다.

세션 밖에서 `agentdesk bind`를 치면 `--session <대화 번호>`를 요구한다. 이때 서버는 `local_cores()`의 터미널을 훑지 않는다. 그 번호를 가진 살아 있는 에이전트 프로세스를 이 사용자의 프로세스에서 찾아 §1.3의 2부터 밟는다. 정확히 하나가 아니면 거절한다.

## 6. 채널 고르기

채널을 적으면 그 채널을 쓴다. 적지 않으면 서버가 고른다.

1. 후보: 설정의 에이전트 채널 가운데 제공자가 같고 `BootChannels::tui_bound`가 참인 것.
2. 각 채널의 작업 폴더(`config_workspace`)를 실제 경로로 바꾸고, 세션의 작업 폴더와 같거나 그 위인 것만 남긴다.
3. 가장 깊은 폴더의 채널만 남긴다. 하나면 그 채널이다.
4. 아니면 멈추고 `channel_ambiguous` 409와 후보를 준다.

CLI가 보여 주는 것:

```text
작업 폴더 /work/agentdesk 로 채널을 하나로 정하지 못했습니다. 하나를 골라 다시 하세요.
  agentdesk bind 1234…  #adk-cc      agentdesk       /work/agentdesk
  agentdesk bind 5678…  #adk-review  agentdesk-rev   /work/agentdesk
```

2에서 하나도 남지 않으면 1의 후보를 모두 보여 준다. 이슈 레인의 git 작업 나무처럼 설정 밖 폴더에서 부르면 이 경우다. 폴더를 추측해 넓히지 않는다.

## 7. 권한

지금 확인(RT `Caller::admit` → `local_operator`)을 그대로 쓴다. 이 컴퓨터에서 직접 온 요청이고, 브라우저 출처가 없고, 토큰을 설정했으면 그 토큰을 가진 요청만 받는다. 다른 노드가 넘긴 요청도 지금 규칙이다.

- 스킬 때문에 새로 열리는 권한은 없다. 이미 이 컴퓨터에서 CLI를 부를 수 있는 프로세스만 부른다.
- 자기 찾기(`process`)는 이 노드에서만 뜻이 있으므로 `node`와 함께 오면 400이다. 전달하지 않는다.
- 프로세스 환경은 서버 안에서만 읽고 응답과 로그에 싣지 않는다.
- Discord 쪽에는 명령을 만들지 않는다.

Codex 샌드박스는 기본값과 `workspace-write`에서 `127.0.0.1` 접속을 막는다 `[실측: curl rc 7, network_access=true면 200]`. 스킬에 "샌드박스 밖 실행을 요청한다"를 적고, CLI는 접속 실패 때 같은 말을 안내한다.

## 8. 크기와 순서

### 8.1 예상 줄 수(제품 코드, 빈 줄·주석 제외)

| 파일 | 지움 | 더함 |
|---|---|---|
| EP → `src/services/session_host/bind_probe.rs`로 옮기며 Herdr 부분을 지움 | 303 | 190 |
| `src/services/session_host/traits.rs`, `herdr_core/host.rs`, `rex/host.rs`: `terminal_in` | 0 | 45 |
| RG, AD, `src/services/session_host/pane_state.rs`: 외부 세션 보호(§2) | 5 | 90 |
| EA: 스레드 지정·서버 허가 지움, 예약·임시 이름·부팅 정리 | 95 | 135 |
| 채널 고르기(EA 옆, 설정 조회는 `channel_roles`) | 0 | 60 |
| EX와 마이그레이션 한 줄, `fallback_route.rs`, `notice.rs` | 5 | 45 |
| `src/services/discord/runtime_bootstrap/owner_cleanup.rs`: 예약 중 1초 | 1 | 6 |
| RT: `process`·`session`·응답 상태 | 10 | 45 |
| `src/cli/herdr.rs` → `src/cli/bind.rs`, `args.rs` | 75 | 80 |
| `src/services/session_host/herdr/launch_host.rs`: `admit_external`·`keep_grant` | 22 | 0 |
| 합계 | 516 | 696 |

합계는 순증 +180이다. 추정 오차를 절반쯤 두고 **+270**으로 적는다. 1.5배인 +405를 넘을 것 같으면 멈추고 묻는다. 옮긴 뒤 이름만 남는 `herdr_registry::adopted_pane`은 RG로 옮기고 Herdr 쪽을 지운다.

LEAN_PROD_NET=+270
LEAN_SMALLER=부팅 때 임시 이름 스레드 정리(-45)와 채널 자동 고르기(-60)를 빼면 약 +165이지만, 빈 스레드가 남을 수 있고 채널을 늘 적어야 해서 이슈 요구에 못 미친다

문서·스킬: `skills/bind-agentdesk/SKILL.md`, `skills/unbind-agentdesk/SKILL.md`(각 15줄 안팎, CLI를 부르고 결과를 전하기만 한다), `skills/manifest.json`, `docs/session-binding.md`, `docs/operational-api-trust-boundary.md`, `docs/data/api-endpoints.json`, `docs/user-feature-map.rows.yaml`. EA의 `EXTERNAL_OWNED_NOTICE`와 `notice.rs`의 옛 명령 이름도 바꾼다.

### 8.2 한 묶음 안의 순서

1. 확인: `$bind-agentdesk`(Q-B), AgentDesk 훅 없이 hc·rex에 붙인 세션의 첫 글이 들어갔다고 판정되는지 `[U]`. 뒤의 것은 지금 Herdr 입양이 훅 없이 되는 근거(대화 파일로 확인)를 hc·rex 길에서도 쓰는지 본다.
2. §2의 외부 세션 보호. 붙이는 길을 열기 전에 먼저 넣는다.
3. 자기 찾기와 붙이기, 채널 고르기, 새 CLI와 API 본문. 옛 CLI와 EP를 같은 커밋에서 지운다.
4. 해제 예약과 정리 루프, 예약 뒤 글.
5. 상태 차트, 문서, 스킬.

### 8.3 상태 차트

- 고칠 것: `docs/statecharts/session-lifecycle/HerdrExternalAdoption.tla`, 같은 폴더의 `herdr-external-adoption.report.md`, `docs/statecharts/expected/session-lifecycle/HerdrExternalAdoption.tsv`, `docs/statecharts/index.d/168-session-lifecycle-herdr-external-adoption.md`. 이름은 이번에 바꾸지 않는다. Herdr 은퇴 조각이 바꾼다.
- 더할 변수: `release`(예약), `turn`(열림·닫힘), `front`(에이전트·셸), `thread`(없음·임시·정식).
- 더할 전이: `Create`, `Reserve`, `EndTurn`, `Suspend`, `SweepProvisional`. `Restart`는 `release`를 지우지 않는다. `Retire`는 `turn`이 닫혀야 한다.
- 더할 규칙: `ReleaseHappens`(예약은 결국 은퇴로 간다), `AnswerPostedBeforeRelease`, `NoWriteAfterReserve`, `NoWriteToShell`, `NoOrphanThread`.
- 깨져야 하는 설정: 예약을 메모리에만 둠, 턴 끝을 보지 않음, 앞 프로세스를 보지 않음, 부팅 정리 없음.

### 8.4 지금 Herdr에 붙은 세션이 넘어가는 순서

배포 때 끊기지 않는 까닭: 행의 모양을 바꾸지 않는다. `location.host`가 `herdr`인 기록은 지금과 같은 `HerdrTarget`으로 복구된다. 새 열은 `NULL`이다. 지우는 것은 새로 붙이는 코드뿐이다.

1. 이 묶음을 배포한다. 붙은 Herdr 세션은 재시작 뒤 그대로 이어진다. 세션을 닫을 필요가 없다.
2. 세션이 쉴 때 그 세션에서 `/unbind-agentdesk`를 친다. 마지막 답이 올라간 뒤 풀린다.
3. Herdr에서 세션을 끝내고 hc나 rex에서 `claude --resume <번호>` 또는 `codex --no-daemon resume <번호>`로 연다. 대화는 이어진다.
4. `/bind-agentdesk`를 친다. 새 스레드가 생긴다.
5. `agentdesk bindings`에 Herdr가 없으면 `i7583-herdr-retire`를 시작한다.

2와 4 사이에는 스레드로 글을 보낼 수 없다. 옛 스레드에 쓴 글은 거절 안내를 받고 사라지지 않는다. 이 틈은 없애지 않는다. 같은 대화를 두 터미널에서 동시에 열지 않으려면 필요하다. 코디네이터 세션의 시점은 사용자가 정한다. 옮기는 전용 코드는 만들지 않는다.

## 9. 완료 기준 대조

| # | 이슈 완료 기준 | 구현 자리 | 확인 |
|---|---|---|---|
| 1 | hc·rex × Claude·Codex에서 붙이면 새 스레드가 생기고 답이 한 번만 온다 | §1, §2, §3 | 실기 4칸. 시험 T1, T2. Codex는 `--no-daemon`으로 연다 |
| 2 | 떼면 그 답이 끝까지 올라온 뒤 풀리고 세션은 돈다 | §4.3 | 실기. 시험 T3 |
| 3 | 답하는 중 API 해제를 받고, 재시작돼도 지킨다 | §4.1, §4.4 | 시험 T3(재시작 포함) |
| 4 | 푼 뒤 글이 안 들어가고 다시 붙일 수 있다 | §4.5 | 실기. 시험 T4 |
| 5 | agy도 같은 결과 | §1.4 | #11415 뒤 실기. 이 묶음에서는 확인하지 않음 |
| 6 | 세 경우를 까닭과 함께 거절한다 | §5 | 시험 T5 |
| 7 | moshi-hook 없이 된다 | §4.3 | 훅이 없는 새 홈으로 1·2를 실기 |
| 8 | 옛 명령이 없고 새 명령과 API가 guide와 `/api/docs`에 나온다 | §8.1 | 시험 T6과 `agentdesk guide`, `/api/docs` 실기 |

### 시험

모두 있는 시험 파일에 더한다. 지우는 코드의 시험(EP를 부르는 `dispatched_sessions_tests.rs`의 둘)은 같은 계약의 새 진입점으로 옮긴다.

| 이름 | 범주 | 고치기 전에 실패하는 까닭 |
|---|---|---|
| T1 `bind_names_only_the_terminal_whose_root_is_an_ancestor_of_the_caller` | ⑤ | 자기 찾기가 없다. 물려받은 환경값과 공유 데몬 표본을 함께 넣는다 |
| T2 `an_external_core_session_takes_no_input_once_its_agent_left_the_foreground_pg` | ② | 지금 `CoreExecution::liveness`는 루트만 봐서 셸에 글을 넣는다 |
| T3 `a_release_asked_mid_answer_retires_after_the_answer_across_a_restart_pg` | ② | 지금은 409 `turn_in_progress`이고 저장되지 않는다 |
| T4 `input_after_a_release_request_never_reaches_the_session_pg` | ② | 예약이라는 상태가 없어 글이 들어간다 |
| T5 `bind_refuses_plain_managed_and_already_bound_sessions_pg` | ⑤ | hc·rex 세션이 모두 `endpoint_unknown`이 된다 |
| T6 `bind_replaces_the_herdr_adoption_commands` | ⑤ | 새 명령이 해석되지 않는다 |
| T7 `a_provisional_thread_without_a_row_is_archived_at_boot_pg` | ② | 정리가 없어 빈 스레드가 남는다 |

## 10. 환경·실패 경로 전수표

| 외부 의존 | 상태 | 기대 동작 | 확인 |
|---|---|---|---|
| 환경값 상속 | 떼어 놓은 자식이나 tmux 안의 세션이 낡은 터미널 번호를 가짐 | 조상 줄에 루트가 없어 거절 | T1 |
| 환경값 상속 | Codex 공유 데몬 | 거절하고 `--no-daemon` 안내 | T1 |
| 임시 폴더·소켓 경로 | `/tmp`와 `/private/tmp`처럼 표기가 다름 | 실제 경로로 맞춰 같다고 봄 | T1 |
| 서버 없음 | hc·rex 서버가 꺼짐 | 붙이기는 503. 이미 붙은 기록은 풀지 않고 기다림 | 차트 `Disconnect`, 코드 검토 |
| CLI 링크 | rex 실행 파일이 없음 | rex 후보만 빠지고 안내에 까닭을 적음 | 코드 검토 |
| CLI 접속 | Codex 샌드박스가 막음 | CLI가 샌드박스 밖 실행을 안내 | 실기 |
| 프로세스 수명 | 붙이는 사이 에이전트가 바뀜 | §1.3의 8에서 거절 | T1 |
| 프로세스 수명 | 에이전트만 끝나고 셸이 남음 | 넣지 않고 `Ended`로 품 | T2 |
| 프로세스 수명 | ctrl+z로 멈춤 | 넣지 않고 기다림. 풀지 않음 | T2 |
| 대화 바뀜 | `/clear`나 다른 대화 재개 | 지금처럼 `Moved`로 품 | 있는 시험 |
| 대상이 아닌 턴 | 터미널에서 직접 친 턴 중 해제 | 그 답까지 올린 뒤 품 | T3 |
| 대상이 아닌 턴 | 쉬는 틈이 1초보다 짧게 턴이 이어짐 | 해제가 늦어질 수 있다. `bindings`에 보임 | `[U]` 실기에서 잰다 |
| 서버 재시작 | 예약 뒤 | 열을 읽어 이어 감 | T3 |
| 서버 재시작 | 스레드를 만들고 기록 전 | 부팅에서 보관 | T7 |
| DB 끊김 | 예약을 쓰지 못함 | 503. 예약했다고 답하지 않음 | 코드 검토 |
| 노드 여럿 | 붙은 노드가 옛 버전 | 옛 노드가 지금 규칙대로 답함(409) | 배포 순서로 피함 |
