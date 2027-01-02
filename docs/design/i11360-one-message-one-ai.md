# 다른 컴퓨터로 넘긴 글은 AI를 바꾸는 중에도 한 AI가 한 번 답한다

Refs #11360 · 설계만(제품 코드 없음) · 줄 번호 기준 `eb693aaeb76335101de2bafe18cf9145237d01af`

약칭: `S/`=`src/services/`, `R`=`S/chat/status/runtime_resolve.rs`, `H`=`S/cluster/intake_router_hook.rs`, `W`=`S/cluster/intake_worker.rs`, `I`=`S/chat/queue/input_owner/ingress.rs`, `Q`=`S/chat/input/dispatch/queued.rs`, `V`=`S/chat/settings/validation.rs`, `DB`=`src/db/agents.rs`.
A=바꾸기 전 AI, B=바꾼 뒤 AI. 보낸 쪽=Discord 글을 받은 컴퓨터, 받는 쪽=전달 줄의 대상 컴퓨터, 제3=둘 다 아닌 컴퓨터. 전달 줄=`intake_outbox` 한 행.
[실행]=시제품이나 지금 코드로 돌려 봄. 표시가 없으면 코드를 읽은 결론이다.

## 1. 결론

안 가를 줄여서 고른다. **전달 줄은 고치지 않는다. 받는 컴퓨터가 공유 저장소에 저장된 선택을 읽고, 이미 B로 바뀌었으면 그 글을 B의 대기열에 바로 넣는다.** 고칠 곳은 셋이다.

1. 받는 쪽: 자기 설정(`single_channel`)으로 지금 AI를 다시 정하던 계산을 지우고 `shared_channel_providers`(`DB:1038`)를 읽는다.
2. B의 대기열에서 그 글이 제3 컴퓨터로 다시 가야 하면 다음 차례 번호로 적는다. 지금은 앞 줄과 번호가 겹쳐 안내 없이 사라진다.
3. `/skill`: 이미 있는 `selected_for_command`(`V:605`)로 고른 AI를 권한 검사, 프롬프트, 전송에 똑같이 쓴다.

1과 2는 함께 내야 한다. 1만 내면 지금 «다시 보내 주세요» 안내가 나오는 경우 일부가 2번의 조용한 유실로 바뀐다.
새 표, 설정, 타이머, 상주 작업은 없다. 시간이 지났다는 이유로 끝난 것으로 치는 곳도 없다.

## 2. 지금 무슨 일이 나는가

전제: 채널 하나짜리 설정이다. 글은 A일 때 접수 기록 없이 받는 쪽으로 넘어갔고, 받는 쪽이 가져가기 전에 B로 바꿨다.

|순서|자리|일어나는 일|
|---|---|---|
|1|`H:549`|줄을 A 이름, 1번 차례로 적는다. 접수 기록 번호는 없다|
|2|`I:1048` → `DB:894`|전환 완료 검사는 접수 기록과 이어진 줄만 본다(`JOIN ... routing_receipt_id`). 이 줄은 보이지 않는다|
|3|`I:1052` → `DB:971`|이전 AI 칸을 비우고 전환을 끝낸다|
|4|`W:333` → `R:161`|받는 쪽이 줄을 가져가 `answers_now`를 계산한다. 선택에 A가 없고 자기 설정이 채널 하나짜리라 거짓이다|
|5|`W:336`|`failed_pre_accept`로 거절한다|
|6|`src/db/intake_outbox/pre_accept_sweep.rs:317`|리더가 다음 차례를 **또 A로** 적는다. 4~6을 되풀이한다|
|7|`S/cluster/pre_accept_sweep.rs:36`, `S/message_outbox/forward_exhausted.rs:11`|차례(기본 5회)나 재시도 허용 시간이 다하면 «다른 컴퓨터에서 이 글을 처리하지 못했어요. 다시 보내 주세요.»를 한 번 보낸다|

**답: 사라지지 않고 안내가 나온다. 그러나 B로 옮겨지지 않아 A 0회, B 0회다.** 사람이 다시 보내야 한다.

별개로 이미 있는 결함(앞 고침과 무관하다).

|결함|자리|결과|
|---|---|---|
|가. 가져간 뒤 바꾸고, B의 세션이 제3 컴퓨터에 있다|받는 쪽 A 대기열 → B 대기열(`I:964`) → 제3으로 넘김(`H:483`) → 같은 글·같은 차례 번호라 `SkippedDuplicate`(`H:582`) → `Q:168` → `Q:196`에서 대기열을 비운다|**안내 없이 사라진다. A 0회, B 0회.** [실행] 겹침 판정까지 확인했다|
|나. 위와 같고 접수 기록이 있다|`S/cluster/intake_router_hook/owner_record/custody.rs:136`|«input already has another admission»으로 B 대기열에 계속 남는다. 사라지지는 않지만 시작하지 못한다. [실행] 이 오류까지 확인했다|
|다. Discord에서 친 `/skill`을 A의 봇이 받았다|`S/discord/commands/skill.rs:137`, `:185`|받은 봇의 AI로 프롬프트를 만들고 그 AI의 이름으로 보낸다. 저장된 선택은 보지 않는다|

## 3. 세 안의 비교

|안|가져가기 전|가져간 뒤, 제3 컴퓨터|받는 컴퓨터가 꺼짐|판정|
|---|---|---|---|---|
|가(원형): 전환을 끝낼 때 줄을 B로 고침|B 1회|못 잡는다. `pending`이 아니라 대상이 아니다|B의 컴퓨터를 다시 계산해 옮기면 산다|버림. 아래 두 까닭|
|**가(고른 것): 받는 쪽이 B 대기열에 넣음**|B 1회|B 1회|켜질 때까지 기다린 뒤 B 1회|**선택**|
|나: 접수 기록 없는 줄도 끝나기를 기다림|A 1회|못 잡는다. 줄은 대기열에 넣자마자 `done`(`W:443`)이라 기다림이 먼저 풀린다|**채널 전체가 멈춘다.** 전환이 끝나지 않아 새 글도 못 받는다|버림|
|다: 지금 그대로|A 0회·B 0회와 안내|A 0회·B 0회, 안내 없음|켜진 뒤 거절, 안내|버림|
|`answers_now`만 지움|A의 봇이 이 채널을 직접 적은 설정이면 A 대기열을 거쳐 B 1회|못 잡는다|같음|버림. 봇이 다른 채널만 적은 설정이면 `R:171`에서 여전히 거절된다|

가(원형)를 버린 까닭
- **B의 컴퓨터가 다르다.** 줄에는 A 기준으로 고른 대상과 필요한 라벨이 들어 있다. AI 이름만 바꾸면 B의 세션이 없는 컴퓨터가 실행한다. 대상까지 바꾸려면 전환 완료가 라우팅 전체(`H:483`)를 다시 해야 한다.
- **가져가기와 겹친다.** A 작업자의 가져가기는 `FOR UPDATE ... SKIP LOCKED`(`src/db/intake_outbox/worker_status.rs:155`)다. 전환이 먼저 고치면 A 작업자가 못 가져가고, A가 먼저 가져가면 고칠 줄이 없다. 두 번 실행은 없지만 뒤의 경우가 그대로 남아 받는 쪽 고침이 또 필요하다.

고른 안은 이 둘을 피한다. 줄을 고치지 않으니 가져가기와 겹칠 것이 없다. B의 컴퓨터는 B 대기열의 앞 글이 시작할 때 지금 쓰는 라우팅이 정한다. 정본(`docs/design/i12551-one-channel.design.md:132`)의 «아직 시작하지 않은 사람 글은 새 AI로 옮긴다»와도 맞다.

**앞 리뷰의 «A 1회·B 0회»는 가져가기 전에는 정본과 어긋난다.** 바른 기대는 A 0회·B 1회다. A 1회·B 0회는 A가 이미 시작한 글에만 맞다.

## 4. 고칠 내용

### 4.1 받는 쪽: `resolve_intake_worker_runtime`(`R:249`)
- `shared_channel_providers`가 돌려주는 `[지금 AI, 전환 중이면 이전 AI]`에 줄의 AI가 있으면 줄의 AI를 쓴다. 없으면 첫 칸인 지금 AI를 쓴다. 저장된 선택이 아예 없으면 줄의 AI를 쓴다. 자기 선택이 없는 스레드는 이 함수가 부모의 선택을 준다.
- 그 AI로 `resolve_direct_channel_shared`를 부른다. 봇 허용 검사는 그 안의 `find_channel_bots`가 지금처럼 한다. 새로 건너뛰는 검사는 없다.
- B의 실행 단위를 돌려주면 뒤는 고칠 것이 없다. 실행 입구는 줄의 AI가 아니라 받은 `shared.provider`의 대기열에 넣는다(`S/chat/input/start/intake_turn/worker_entry.rs:40`).
- 읽은 직후 선택이 또 바뀌어도 안전하다. 시작 직전에 선택을 다시 보고(`S/cluster/intake_router_hook/owner_record/input_start.rs:18`, `S/chat/input/start/provider_dispatch/owner_input.rs:131`), 틀리면 시작하지 않고 `advance_switch`(`I:824`)가 맞는 대기열로 옮긴다.
- 이 컴퓨터에 B의 봇이 없으면 지금처럼 거절하고 재시도 뒤 안내한다.

### 4.2 B 대기열의 앞 글이 다시 나갈 때
- 대기열 앞 글일 때만, 같은 글의 마지막 줄이 «AI가 나와 다르고 대상이 이 컴퓨터»인지 본다. 맞으면 그 차례 번호+1로 적는다(`H:549`와 `custody.rs:134`에 번호를 넘긴다).
- 이 조건은 «이 컴퓨터가 앞 AI로 받은 글을 이제 새 AI로 내보낸다»는 뜻이다. Discord가 같은 글을 두 번 보낸 경우는 AI가 같거나 대기열 앞 글이 아니라서 지금처럼 걸러진다.
- 한 번 내보내면 마지막 줄의 AI가 B가 된다. 조건이 다시 맞지 않아 두 번 나가지 않는다. 두 컴퓨터가 동시에 적어도 `(채널, 글, 차례)` 고유 키가 하나만 받는다.
- 앞 줄이 아직 열려 있으면 `SkippedDuplicate`가 온다. 이때는 버리지 않고 대기열에 둔다. 그 줄이 끝나면 기존 깨우기(`migrations/postgres/20261225072700_queue_release_wakeup.sql:43`)가 다시 시도한다.

### 4.3 `/skill`
- `run_skill_slash_command` 첫머리에서 `ctx.data().selected_for_command(...)`를 한 번 부른다. `/model`이 쓰는 그 함수(`S/chat/models.rs:423`)이며 안에서 고른 봇의 권한 검사까지 한다.
- 얻은 `Data` 하나를 작업 폴더, 스킬 목록, 프롬프트, 확인 글, 전송에 쓴다. 대기열에 저장되는 AI도 그 값이 된다.
- **전용 명령 봇의 선택은 그대로 쓸 수 있다.** 켜져 있으면 `S/discord/connect/gateway_runtime.rs:498`이 같은 `selected`로 고른 `Data`로 명령을 부른다. 새 호출은 같은 AI라 바꿀 것이 없다고 답한다. 꺼져 있을 때(기본, `S/discord/connect.rs:168`)만 새로 고른다. 그래서 명령 봇 쪽은 고치지 않는다.

## 5. 지울 것

|이름|지울 수 있나|
|---|---|
|`answers_now`(`R:95`, `R:151`, `R:161`, `R:208`)|**지운다.** 읽는 곳이 `for_forwarded_input` 하나다|
|`for_forwarded_input`(`R:105`)|**지운다.** 부르는 곳이 `R:258` 하나이고 `for_new_input`을 쓰는 기존 함수로 바뀐다|
|`single_channel`(`V:5`)|남긴다. 설정과 봇 허용 검사의 다른 사용처가 있다|

전환 뒤에도 A로 줄을 적는 자리가 남으면 위 삭제가 위험하다. 전수표는 다음과 같다.

|들어오는 길|AI를 정하는 자리|전환 뒤 A로 적히나|
|---|---|---|
|일반 글, 스레드 글|`S/discord/receive.rs:324` → `V:579`|아니다. 줄을 적기 직전에 바뀌면 A로 적히지만 4.1이 받는다|
|놓친 글 다시 읽기|`S/discord/catch_up/recovery.rs:496`|아니다. 공유 선택을 읽는다|
|대기열 앞 글|`Q:131`, 시작 직전 `input_start.rs:18`|아니다. 먼저 이관된다|
|**`/skill`, 명령 봇 끔**|`S/discord/commands/skill.rs:185`|**그렇다.** 4.3으로 없앤다|
|`/skill`, 명령 봇 켬|`gateway_runtime.rs:498`|아니다|
|`/model`, `/stop`|`S/chat/models.rs:423`, 글로 친 정지는 `receive.rs:324`|전달 줄을 적지 않는다|
|`/compact`, `/effort`, `/tuimode`, 그 밖의 명령|`S/discord/commands/tui_passthrough.rs:43`, `tuimode.rs:299`|전달 줄을 적지 않는다|
|**재시도**|`src/db/intake_outbox/pre_accept_sweep.rs:317`|**그렇다.** 원래 줄의 AI를 잇는다. 4.1이 받아 B로 넣으므로 고치지 않는다|
|예약, 루틴|`S/chat/status/routine_ports.rs:153`, `:387`|전달 줄을 적지 않는다. 그 컴퓨터에서 바로 시작한다|
|위임과 위임 결과(HTTP)|`src/server/routes/agents_turn_target.rs`의 대상 선택|전달 줄을 적지 않는다|
|인계 스레드|`S/chat/handoff/thread_worker.rs:76`|전달 줄을 적지 않는다|

«적지 않는다»의 근거: 제품 코드에서 `intake_outbox`에 새 줄을 넣는 입구는 `H:549`, `custody.rs:134`, 재시도(`pre_accept_sweep.rs:317`)와 접수 기록 쓰기(`src/db/replay_disposition/write/start.rs`)뿐이고, 앞 둘은 Discord 글과 `/skill`, 대기열 앞 글만 지난다.

## 6. 앞 리뷰의 급하지 않은 지적 둘

둘 다 **없어지지 않는다.** 넘긴 글이 아니라 봇을 고르는 자리다. 이번 범위에 넣지 않고 필요한 줄 수만 적는다(추정).

|지적|지금|필요한 고침|
|---|---|---|
|부모가 허용하지 않은 봇이 인계 스레드를 만든 뒤 거절됨|`S/chat/handoff/thread_worker.rs:53`이 스레드를 먼저 만들고, 부모 허용 검사(`S/chat/status/thread_turn.rs:166`)는 `:76`에서 한다|`input_target`(`S/chat/status/routine_ports.rs:306`)이 설정을 읽는 자리에서 같은 검사를 먼저 한다. 약 5~8줄|
|자식만 적은 봇 때문에 부모를 허용한 다른 봇까지 막힘|`R:132`가 자식과 부모 중 먼저 걸린 번호 하나로만 봇 목록을 만든다|자식을 적은 봇과 부모를 적은 봇을 함께 후보로 둔다. 약 3~5줄. 권한을 넓히는 변경이라 따로 리뷰한다|

## 7. 상태표

그림: `docs/statecharts/i11360/OneMessage.chart.mmd`. 공유 선택, 전달 줄, 각 컴퓨터의 대기열을 나란히 그렸다.

|전이|자리|바뀌나|
|---|---|---|
|선택 저장 → 전환 중|`V:676`, `DB:838`|그대로|
|전환 중 → 완료|`I:892`, `I:1052`, `DB:971`|그대로. 꺼진 컴퓨터를 기다리지 않는다|
|이전 봇을 설정에서 뺀 전환|`I:920`|그대로|
|줄 만들기 → `pending`|`H:549`, `custody.rs:134`|차례 번호만 밖에서 받는다|
|`pending` → `claimed`|`src/db/intake_outbox/worker_status.rs:102`|그대로. 줄의 AI로 가져간다|
|`claimed` → `pending`|`worker_status.rs:408`|그대로. 수락 전에 멈춘 줄을 되돌린다|
|`claimed` → `failed_pre_accept`|`W:336`|A의 줄이라는 이유로는 더 거절하지 않는다|
|`failed_pre_accept` → `pending`|`pre_accept_sweep.rs:317`|그대로|
|`claimed` → `accepted` → `spawned` → `done`|`W:400`, `W:419`, `W:443`|넣는 대기열이 B가 된다|
|B 대기열 → 시작|`Q:131`|그대로|
|B 대기열 → 제3 컴퓨터|`H:483`, `H:582`|유실에서 다음 차례로 바뀐다|

`done`은 «대기열에 넣었다»는 뜻이지 «답했다»가 아니다. 그래서 실행 횟수는 `done`이 아니라 실제 시작으로 센다.

## 8. 환경·실패 전수표

칸은 «지금 → 고친 뒤»이고 A/B는 실행이 시작된 횟수다. «안내»는 다시 보내 달라는 글이다.

**정상 경로.** 받는 쪽에 두 봇이 모두 있다.

|받는 쪽 설정|전환 시점|접수 기록|B 세션이 받는 쪽|B 세션이 보낸 쪽이나 제3|
|---|---|---|---|---|
|채널 하나짜리|가져가기 전|없음|A0 B0 안내 → **A0 B1**|A0 B0 안내 → **A0 B1**|
|옛 채널 두 개짜리|가져가기 전|없음|A0 B1 → 같음. A 대기열에서 이관된다|A0 B0 **안내 없음** → **A0 B1**|
|둘 다|가져간 뒤, 시작 전|없음|A0 B1 → 같음(`I:964`)|A0 B0 **안내 없음** → **A0 B1**|
|둘 다|시작한 뒤|없음·있음|A1 B0 → 같음|A1 B0 → 같음|
|둘 다|가져가기 전|있음|전환이 줄을 기다린다(`DB:894`). 이전 AI가 아직 A라 A 대기열에 들어간 뒤 이관된다. A0 B1 → 같음|A0 B0, 대기열에 남음(2절 결함 나) → **A0 B1**|
|둘 다|가져간 뒤, 시작 전|있음|위와 같음|위와 같음|

옛 설정에서 A의 봇이 이 채널을 적지 않았으면 지금은 `R:171`에서 거절되어 첫 줄과 같다.

**실패 경로.**

|실패|지금|고친 뒤|좌표|
|---|---|---|---|
|수락 전 실패 뒤 재시도, 그 사이 전환|A0 B0 안내|A0 B1. 새 차례를 4.1이 받는다|`pre_accept_sweep.rs:317`, `R:249`|
|차례가 모두 다함|A0 B0 안내|같음|`S/cluster/pre_accept_sweep.rs:36`|
|받는 컴퓨터가 꺼짐, 가져가기 전|켜진 뒤 거절, 안내|켜질 때까지 `pending`. 켜지면 A0 B1. **그동안 이 채널의 다른 전달 줄도 기다린다**(채널당 열린 줄 하나, 지금과 같다)|`worker_status.rs:102`|
|받는 컴퓨터가 꺼짐, 가져간 뒤 수락 전|`pending`으로 되돌린 뒤 위와 같음|위와 같음|`worker_status.rs:408`|
|받는 컴퓨터가 꺼짐, 대기열에 넣는 도중|`unknown`으로 닫고 다시 실행하지 않는다|같음. 시작했는지 모르는 글을 되풀이하지 않는다|`src/db/intake_outbox_delivery_proof.rs:121`|
|받는 쪽이 선택을 못 읽음(DB 오류)|거절 뒤 재시도|같음. 추측해서 A나 B로 넣지 않는다|`R:149`, `W:336`|
|B 앞 글이 앞 줄을 못 읽음(DB 오류)|해당 없음|대기열에 두고 다시 시도|`S/chat/input/dispatch/admission.rs:286`|
|전환 끝내는 도중 재시작|시작할 때 미결 전환을 다시 진행한다(`S/chat/recovery/boot/queued.rs:181`)|같음. 완료 저장은 한 번의 갱신이다|`DB:964`|
|받는 쪽에 B의 봇이 없음, 가져가기 전|A0 B0 안내|같음|`W:336`|
|받는 쪽에 B의 봇이 없음, 가져간 뒤|A 대기열에 남는다|같음. 남는 한계(아래)|`I:917`|

**명령 봇.**

|`/skill`을 친 때|명령 봇|지금|고친 뒤|
|---|---|---|---|
|전환 끝난 뒤|켬|A0 B1|같음|
|전환 끝난 뒤|끔|A의 봇으로 치면 A용 프롬프트로 A의 줄을 적는다. 다른 컴퓨터로 넘어가면 A0 B0 안내|**A0 B1**, B용 프롬프트|
|전환 중|켬·끔|앞 AI가 답하는 동안 기다린다|같음. 선택은 B이므로 B용 프롬프트로 기다린다|

**남는 한계(이번에 고치지 않음).**
- 받는 쪽에 B의 봇이 없고 글이 이미 A 대기열에 있으면 안내 없이 남는다. 지금도 같다.
- 접수 기록이 있는 A의 줄은 전환을 붙잡는다. 그 컴퓨터가 꺼져 있으면 전환도 기다린다. 지금도 같다.
- 전환 **전에** A용으로 만든 `/skill` 프롬프트가 B로 이관되면 문구는 A용 그대로다. 저장된 글에 스킬 이름이 따로 없어 다시 만들 수 없다.

## 9. 시험

새 시험 파일은 만들지 않는다. 실행 시작은 `observe_turn_starts()`(`S/chat/input/dispatch/boot_probe.rs:55`)로 글 번호별로 센다. 지금 이 관측값에는 AI가 없으므로 시험 쪽에서 A와 B의 대기열을 따로 두고 각각 센다. 어느 봇을 골랐는지만 보는 시험은 근거로 세지 않는다.

|시험|넓힐 파일|고치기 전 실패|
|---|---|---|
|`a_row_taken_after_the_switch_starts_once_on_the_new_ai_pg`|`S/chat/input/dispatch/queued/transition_busy_tests.rs`|A0 B0. 거절된다. 실제 `resolve_intake_worker_runtime`과 작업자를 거친다|
|`a_message_taken_before_the_switch_reaches_the_new_ais_third_computer_pg`|같은 파일|A0 B0. `SkippedDuplicate`|
|`a_handed_over_message_gets_the_next_attempt_on_another_computer_pg`|`src/db/intake_outbox/postgres_tests.rs`|줄이 생기지 않는다. 접수 기록 있음·없음을 함께 본다|
|`a_retry_after_the_switch_starts_once_on_the_new_ai_pg`|`S/chat/input/dispatch/queued/transition_busy_tests.rs`|새 차례도 거절된다|
|`a_skill_typed_to_the_old_bot_runs_as_the_chosen_ai_pg`|`S/discord/connect/gateway_runtime/slash_command_tests.rs`|프롬프트와 저장된 AI가 A다|

- 회귀로 함께 본다: A가 시작한 글은 A1 B0, 같은 Discord 글이 두 번 오면 1회, 앞 줄이 열려 있으면 버리지 않고 기다림, 봇이 허용되지 않은 채널은 계속 거절.
- **결함 시험으로 세지 않는 것**: «B로 적힌 줄은 B만 가져간다». 가져가기가 줄의 AI로 거르므로(`worker_status.rs:102`) 고치기 전에도 통과한다.
- 기대값을 바꿀 기존 시험: `R:492` `every_receiving_side_gives_one_answer_for_a_parent_and_ai_pg`. 받는 쪽이 거절할 때의 이유가 «A의 봇이 없다»에서 «B의 봇이 없다»로 바뀌어 `R:602`의 이유 확인이 맞지 않는다. 받는 쪽에 A의 봇만 있으면 여전히 거절된다는 표의 나머지 기대값은 그대로다[실행].

**이 방에서 돌린 시험**(기준 바로 앞 main `8fdf977d40`에서 돌림. 그 뒤 들어온 변경은 이 글이 고칠 파일을 건드리지 않았다. 로컬 PostgreSQL 16, `--test-threads=1`, 시제품과 임시 시험은 커밋하지 않음)

|시험|결과|
|---|---|
|임시 `tmp_handed_over_front_reaches_the_third_node_pg`|지금처럼 1번 차례로 적으면 `SkippedDuplicate`, 시제품의 2번 차례면 `Forwarded`. 그 줄은 제3 컴퓨터의 B 작업자만 가져갔다. 접수 기록 없는 A 줄이 열려 있어도 전환 완료 검사는 «답하는 중 아님»이라고 했다|
|임시 `tmp_second_ai_cannot_stage_a_message_the_first_ai_received_pg`|접수 기록이 있는 길. 1번 차례는 «input already has another admission», 2번 차례는 성공|
|임시 `tmp_old_ai_row_runs_once_as_the_new_ai_pg`|A(Claude) 줄을 B(Codex) 실행 단위로 받으면 시작이 정확히 한 번|
|`worker_answers_with_the_shared_ai_when_its_own_config_lists_the_old_one_pg`|통과. 두 봇이 다 있을 때 Claude 줄에 Codex를 돌려주는 확인을 임시로 더해 그것도 통과|
|`every_receiving_side_gives_one_answer_for_a_parent_and_ai_pg`|`R:602`의 이유 확인에서 실패. 그 한 줄만 임시로 넓히니 통과|
|`worker_claimant_uses_channel_owner_credentials_without_gateway`, `late_routed_message_runs_before_a_newer_waiting_message_pg`, `queued_before_self_delivery_starts_once_after_a_busy_turn_pg`, `queued_before_self_delivery_routes_at_the_front_then_starts_once_pg`, `an_exhausted_forward_asks_for_one_resend_and_never_retries_pg`, `new_input_routes_and_historical_home_stamps_stay_held_pg`|통과 6개|

보지 못한 것: 가져가기부터 거절까지를 고치지 않은 코드로 이어 돌린 실패, 컴퓨터 셋을 이은 끝까지의 실행, 앞 줄이 열려 있을 때의 보류와 깨우기, `/skill` 실행(시제품 컴파일만 통과), 실제 Discord. 8절의 나머지 칸은 코드를 읽은 결론이다.

## 10. 실제 환경 확인

|시나리오|기대|확인 방법|
|---|---|---|
|Claude → Codex, 가져가기 전|Codex 1회, Claude 0회|preland-wsl|
|Codex → Claude 뒤 새 `/skill`|Claude 1회, Claude용 프롬프트|preland-wsl|
|부모만 바꾼 기존 스레드|스레드에 저장된 AI가 1회. 부모를 따라가지 않는다|preland-wsl|
|자기 선택이 저장된 스레드|그 AI가 1회|preland-wsl|
|Claude → agy|agy 1회|manual. 위 DB 시험에 agy 칸을 둔다|

|DEV_VERIFY|시험 서버 둘로|대신하는 시험|
|---|---|---|
|가져가기 전 전환|만들 수 있다. 받는 서버의 작업자를 멈춘 채 글을 넘기고 바꾼 뒤 켠다|-|
|받는 컴퓨터가 꺼졌다 켜짐|만들 수 있다. 위와 같은 방법이다|-|
|새 `/skill`, 스레드 둘|만들 수 있다|-|
|B 세션이 제3 컴퓨터|못 만든다. 서버가 셋 필요하다|`a_message_taken_before_the_switch_reaches_the_new_ais_third_computer_pg`|
|가져간 뒤 시작 전의 짧은 틈|순서를 맞출 수 없다|위와 같음|
|수락 전 실패 뒤 재시도 중 전환, DB 읽기 실패|순서를 맞출 수 없다|`a_retry_after_the_switch_starts_once_on_the_new_ai_pg`|
|agy|시험 로그인이 없을 수 있다(미확인)|DB 시험의 agy 칸|

시험 서버 두 대가 같은 DB와 봇을 나눠 쓰는 준비 절차는 이 방에서 돌려 보지 않았다(미확인).

## 11. 바뀌는 파일

시제품의 실제 줄 수다(더함+지움, 시험 제외). 시제품은 커밋하지 않고 되돌렸다.

|파일|줄|내용|
|---|---|---|
|`R`|26|4.1, 두 이름 삭제|
|`src/db/intake_outbox.rs`|19|앞 AI로 받은 줄의 다음 차례 번호를 읽는 함수 하나|
|`S/chat/input/dispatch/admission.rs`|20|대기열 앞 글에만 그 번호를 쓰고, 열린 줄이면 보류|
|`H`, `H` 아래 `model.rs`, `o_input/fallback_route.rs`, `owner_record/custody.rs`|14|차례 번호를 넘긴다|
|`S/discord/commands/skill.rs`|22|4.3|
|**합계**|**101**|**OVER_50**|

50줄을 넘는 까닭: 1번만이면 26줄이지만 안내가 나오던 경우 일부가 조용한 유실로 바뀐다. 2번 53줄 중 14줄은 번호를 넘기는 줄이다. 3번은 독립이라 먼저 낼 수 있다.

## 12. 완료 기준

1번은 체크하지 않고 이슈를 닫지 않는다. 이 커밋은 설계뿐이고, 실제 환경 확인은 구현 뒤의 일이다. 봇의 수신 허용 검사와 이어진 코드라 점박이 대상이 아니다.
