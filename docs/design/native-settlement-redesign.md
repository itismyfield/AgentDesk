# native 정산 재설계 종합 설계서 (#9054)

<!-- doc-path-refs: proposed docs/statecharts/native-settlement -->

결정: 사용자 결정 `native-redesign-1211`(12-11). 메인 종합 결정(12-11 20:3x)에 따라 Pro 원안을 기준으로 삼고, Neon 원안에서 두 가지만 채택했다.
목표 이슈: #9054 (#8081 하위).
기준 SHA: 두 원안 모두 `main` 7e993fe30e(`7e993fe30e58b59272e7a265955975c03d4eccdc`)를 읽었다. 이 문서는 `origin/main` c53211b841 위에서 썼다. 인용한 파일은 두 커밋 사이에 바뀌지 않았으므로 줄 좌표가 그대로 맞다.
원안: 기준안 WebGPT Pro(9조각) `~/.adk/release/lane-runs/hl-20260925/burn/jobs/design-native-redesign/out.md`, 참고안 agy Neon(7조각) `~/.adk/release/lane-runs/hl-20260925/burn/jobs/design-native-redesign-neon/out.md`.
조각 현황: 완료 0/9. 첫 조각 P1 `native-redesign-red-model` 발사.
`PIECES=9` · `LEAN_PROD_NET=-3700`(하한, §4.1)

Neon에서 채택한 것: §2.2 `AttemptPhase` 상태 표, §4.1 조각별 DoD 표현. Pro를 택한 이유는 각 절 끝 "각주(Neon과 차이)"에 적었다: §2.1(①②), §2.3(⑤), §2.4(③), §2.5(⑥), §2.6(④).

경로 표기: Pro 원안의 줄임 접두사를 실제 파일 경로의 뒷부분으로 풀었다.

| 원안 약어 | 이 문서 표기 | 전체 경로 |
|---|---|---|
| `H` | `history/…`, 파일 자체는 `human_frame/history.rs` | `src/services/tui_input/human_frame/history/…` |
| `V` | `history/v2/…`, 파일 자체는 `history/v2.rs` | `src/services/tui_input/human_frame/history/v2/…` |
| `F` | `turn_finalizer/…` | `src/services/discord/turn_finalizer/…` |
| `Q` | `queued_head/…` | `src/services/turn_orchestrator/queued_head/…` |
| `D` | `discord/…` | `src/services/discord/…` |

## 0. 요약

기존 채널 `ChannelMailbox` 안에 `ChannelSettlement`를 두고, 이를 native 정산의 유일한 변경 주체로 만든다.
`ChannelSettlement`는 채널별 상태·색인·저장 파일·I/O 작업을 소유한다. 공용 `TurnFinalizer`에서는 native 장부와 native cleanup 대기를 뺀다.
원본 custody는 기존 큐가 그대로 가진다. 정산 결과는 새 채널 저장소 한 곳에서만 바뀐다.

Pro는 GitHub 연결로 7e993fe30e의 지정 영역 Rust 파일 86개와 인접 호출부·상태 차트·census를 읽었다. 지정 영역 원문은 Git blob SHA와 대조했다. 저장소 수정이나 시험 실행은 하지 않았다. 아래 RED/GREEN은 구현 조각의 인수 조건이다.

운영 증거(사용자 제공): lock-busy 7,053회, stall-release 518회, passive 6,816개, 30~40초 대기.
착지 전제: 진행 중인 i8081 완화, i8487 FIFO fold, i8764, i8800, i8118-s2-w.

## 1. 현재 구조 지도

### 1.1 구조와 호출 흐름

문제는 공용 history 저장소의 잠금과 공용 finalizer의 순차 await가 겹친 데 있다. history만 채널별로 나눠도 finalizer의 native 처리 대기가 남으면 다른 채널의 정산이 계속 막힐 수 있다.

| 구성 | 현재 소유·역할 | 근거 |
|---|---|---|
| 원본 입력 owner | 기존 채널 mailbox의 `queued_head::v2::Owner`가 원본·예약·retained 입력을 소유 | `queued_head/v2.rs:41-78`, `queued_head/v2/actor.rs:105-143` |
| 공용 history 파일 | `<runtime_root>/runtime/injected_frames.json`. 별도 lock 파일로 쓰기를 직렬화 | `human_frame/history.rs:93-117`, `history/v2.rs:362-370` |
| Snapshot | live·planned·passive에 등록·receipt·native 정산 상태를 함께 저장 | `history/v2.rs:105-130,196-202` |
| Registry | 같은 파일 경로의 호출자가 cache·pending·confirmed·pruned를 공유 | `history/v2.rs:272-325` |
| Settlement | ticket·outcome·withdrawal notice·cleanup ack·extra flag가 여러 mutation 경로에서 바뀜 | `history/v2/native.rs:107-165` |
| 공용 finalizer | 런타임 단일 수신 루프가 모든 채널의 native 장부를 들고 등록·복구·cleanup을 순차 await | `discord/turn_finalizer.rs:585-611` |

모듈 이름 v2와 저장 envelope 버전은 다르다. 지금 decoder는 version 2·3을 읽고, native mutation은 version 3을 쓴다. 이전기는 "v2 파일"이라는 이름만 보고 version 2로 한정하면 안 된다. 근거: `history/v2/migration.rs:44-54`, `history/v2/native_control.rs:513-517`.

주요 호출 흐름:

- 등록·projection·receipt: prepare/bind/project/receipt → locked → cache Mutex → history flock → pending Mutex → refresh·검사·변경 → prune·digest → 파일 publish.
- native control·receipt: try-lock 성공 → 같은 전체 snapshot transaction. try-lock으로 들어간다고 성공 뒤 작업이 짧아지지는 않는다.
- 일반 조회: shared Registry → cache Mutex → 파일 stamp/read/parse → 조회.
- native 완료: writer 증거 → native Port → 공용 finalizer → DB terminal receipt·row 정리·lease 처리. 일부 notice 준비는 actor 제출 전에 하지만, cleanup 안의 DB 대기는 공용 actor를 막는다. 근거: `history/v2.rs:347-421`, `history/v2/reader.rs:6-12`, `turn_finalizer/actor_state.rs:345-408`.

### 1.2 잠금 획득 전수표

지정 두 경로의 비시험 동기화 획득 지점이다. 관측용 `Lock::hold`는 이미 잡은 guard를 감싸므로 따로 세지 않는다.

| 잠금 | 획득 위치 | 잠금 안 작업 |
|---|---|---|
| 전역 Registry `SHARED` | `history/v2.rs:314` | 경로별 Registry 조회·생성 |
| blocking cache / flock / pending | `history/v2.rs:359,369,374` | load·scan·변경·serialize·write·fsync |
| inspect cache / flock | `history/v2.rs:648,656` | refresh와 조회 closure |
| 일반 reader cache | `history/v2/reader.rs:11` | 파일 load·parse, history 조회 |
| try cache / flock / pending | `history/v2/native_control.rs:443,453,458-462`, try_mutex `:543` | native control·receipt transaction |
| confirmed | `history/v2/native_control.rs:471,480,486` | stamp 비교·갱신. 바깥 cache/flock 유지 |
| pruned | `history/v2/retention.rs:25` | prune 시각 갱신. 실제 prune도 바깥 transaction 안 |
| 전역 `READERS` | `human_frame/history.rs:199,210` | reader retain·검색 |
| 전역 screen `CACHE` | `history/screen.rs:46` | miss에서 history 잠금에 중첩 진입 |
| holder 관측 `HISTORY` / `LOGS` | `history/v2/lock_observation.rs:55,215-219` | Weak owner map·로그 throttle |
| physical writer `HELD` / `Holder.keys` | `tui_input/writer_lease.rs:35,42,50,67` | target 소유권과 holder의 target 목록 |
| provider composer 위임 | `tui_input/actor/pane.rs:308,313` | 물리 target 입력 배타 |
| `Port.pending` | `turn_finalizer/native_supply.rs:397,405,506,515,520,681,691` | 메모리 job map. 직접 파일 I/O·await 없음 |
| 같은 `Port.pending` | `turn_finalizer/native_resubmit.rs:227,342` | jobs/keys 복제·열거 |
| `Seen`/`Memo` | `turn_finalizer/native_resubmit.rs:141,147,165` | stamp·retry 분류. 165에서 `RETRIES` 중첩 |
| `native_boot_held` / `TOLD` | `turn_finalizer/native_restore.rs:447,652,668` | held channel set·로그 중복 억제 |
| `SharedData.core` | `turn_finalizer/native_completion.rs:194,218` | cleared/selector cache. DB write는 두 guard 사이 |
| `RETRIES` DashMap | `turn_finalizer/native_resubmit.rs:27,32,37,44,58,328` | 실패 수·epoch·hold reason |
| source authority(간접) | `turn_finalizer/native_supply.rs:91-95`, `turn_finalizer/native_binding.rs:274-333` | callback 안 history write·binding scan·파일 관측 |
| PG row authority(간접) | `turn_finalizer/native_prepare.rs:122-138` | FOR SHARE 뒤 handoff 파일 CAS, 그다음 DB commit |

`turn_finalizer/native_*`의 직접 Mutex 획득은 17곳, `RETRIES` DashMap 접근은 6곳이다. 짧은 메모리 map 잠금과 history 전체 I/O 잠금을 같은 원인으로 다루지 않는다. 다만 새 정산 핫패스는 admission 때 받은 채널·target handle을 써서 전역 map을 매번 다시 찾지 않는다.

### 1.3 잠금 안 I/O·스캔

| 작업 | 위치 | 영향 |
|---|---|---|
| mkdir/open/flock | `history/v2.rs:360-369` | 파일 잠금을 기다리는 동안 cache Mutex 점유 |
| metadata/read/digest/decode | `history/v2/read_stamp.rs:184-218` | 전체 파일 크기에 비례 |
| passive transcript probe·prune | `history/v2/retention.rs:76-155` | passive 전수 순회와 파일 metadata |
| encode/write/rename/fsync·확인 | `history/v2/read_stamp.rs:93-109,250-260`, `history/v2/native_control.rs:412-490` | 정산마다 전체 snapshot publication |
| projection·receipt 경쟁 검사 | `history/v2.rs:542-632`, `history/v2/native_receipt.rs:39-118` | locate·owner·rival·mutable locate 반복 |
| 채널 view 재색인 | `history/v2/channel_views.rs:140-260` | 전체 색인을 무효화하고 다시 구성 |
| finalizer 전역 ledger scan | `turn_finalizer/native_prepare.rs:325-351`, `turn_finalizer/native_supply.rs:780-848` | 모든 채널을 훑고 대상 입력 선택 |

i8487-notsent-rival 경로도 코드에서 확인된다. writer는 `!not_sent` 후보를 쓰지만, `collision::rival`은 ABANDONED·native event 여부만 보고 settlement의 `not_sent`를 빼지 않는다. 그래서 `native_receipt`의 contested 검사가 writer가 확정한 형제 시도의 receipt를 거절할 수 있다. 새 구조에서는 모두 같은 typed attempt 상태(§2.2)를 읽는다. 근거: `input_facts/native/receipt.rs:135-153`, `history/v2/collision.rs:59-77`, `history/v2/native_receipt.rs:84-90`.

### 1.4 증상 장치와 대체 성질

| 현재 장치 | 메우는 구조적 구멍 | 새 구조의 대체 |
|---|---|---|
| Start 5초/20ms wait | primary Start와 native 등록의 소유자가 나뉨 | 한 채널 admission에서 input·episode·custody 등록 |
| no-key 1.5초/25ms retry·background retry | 키를 안 보냈다는 사실도 공용 장부 busy로 저장 못 함 | 같은 reducer의 NoKey 사실과 durable ack |
| Seen/Memo/Stamp·reoffer | 여러 파일·actor의 변화를 polling으로 조합 | 채널 revision과 명시적 evidence/effect 사건 |
| `native_stall_release` | terminal 관측·정산·lease 해제가 나뉨 | durable 결과와 exact lease 조건 |
| native backstop reoffer | 공용 finalizer가 못 닫은 native를 반복 호출 | 공용 finalizer에 native entry 자체가 없음 |
| holder observe | 전역 잠금 보유자를 별도 장부로 추적 | 해당 잠금 제거 |
| source-bind retry·abstain 왕복 | source binding·custody·정산의 정본이 나뉨 | 한 owner의 상태 전이 |

각 장치의 위치: `turn_finalizer/native_prepare.rs:168-209`, `history/v2/native_control.rs:246-264`, `turn_finalizer/native_resubmit.rs:18-410`, `turn_finalizer/reconcile.rs:390-420`.

외부 host 호출의 timeout, readiness deadline, non-native watcher까지 한꺼번에 지우지는 않는다. 시간이 지났다는 이유로 결과나 lease 해제를 합성하는 native 보정 경로를 지운다.

## 2. 새 구조

### 2.1 채널 소유 모델

소유 키는 `(runtime root, provider/token namespace, channel_id)`다.

| 구성 | 단독 소유 |
|---|---|
| 기존 queued-head Owner | 원본 본문·대기 순서·dispatch reservation |
| 같은 mailbox의 `ChannelSettlement` | attempt 상태·source/row 소유·정산 결과·control·effect ack |
| 채널별 직렬 I/O 작업 | immutable candidate 하나의 저장과 durability 결과 |
| writer/provider adapter | 검증된 source·row·range·hash·execution 증거 |
| DB/outbox/lease adapter | 확정 결과가 지정한 효과의 실행 |
| 기존 공용 finalizer | 남아 있는 non-native finalization |

queue V2 파일과 새 정산 파일은 합치지 않는다. 원본 custody와 정산 결과는 책임이 다르고, 정산을 바꾸는 주체는 하나다. queue의 native outcome mutator와 history 직접 쓰기는 지운다.

기존 input identity·ticket attempt nonce·episode generation을 재사용한다. 새 독립 actor, 새 원본 큐, 별도 WAL은 만들지 않는다.

공유 source의 유일 소유도 지킨다. 지금은 전역 receipt 검사가 채널을 가리지 않고 기존 row owner를 확인한다(`history/v2/native_receipt.rs:67-82`). 채널별 map만 만들면 이 보장이 사라진다. 다음 계약으로 대신한다.

- `SourceHandle`은 canonical 정산 owner channel, source identity, authority generation, 유효 구간, 등록 revision을 담는다.
- receipt는 그 handle이 가리키는 mailbox만 받는다.
- source 권한이 A에서 B로 넘어가도 과거 row의 정산 소유권은 자동으로 옮기지 않는다.
- A의 구간 종료/fence와 기존 source authority의 handoff가 durable해진 뒤에야 B가 checkpoint 이후 구간을 받는다.
- legacy shared source는 importer가 전체 owner/range 충돌을 검사한다. 모호하면 그 source를 막는다.

**각주(Neon과 차이)**

- ① 소유자. Neon은 채널마다 새 태스크 셋(`ChannelSettlementActor`·`ChannelFlusher`·`SettlementDriver`)을 두고, 유휴 채널은 파킹했다가 다시 올린다(Neon §2.1·§5). 이 설계는 기존 `ChannelMailbox` 안의 `ChannelSettlement`를 유일한 변경 주체로 둔다. 채널 mailbox가 이미 채널마다 있으므로 새 태스크도, 파킹 장치도 필요 없다.
- ② 채널 사이 공유 source. Neon은 receipt 소유를 채널 안 단일 소유(`(path, ino, kind:row)`)로만 다룬다. 그러면 지금 전역 receipt 검사가 주던 보장, 곧 두 채널이 같은 source/row를 이중으로 받지 않는다는 보장을 잃는다. 이 설계는 위 `SourceHandle`의 canonical owner와 durable handoff로 이를 지킨다.

### 2.2 정산 상태 기계

상태는 채널 owner(`ChannelSettlement`)만 바꾼다. `CommitPending`은 상태가 아니라 저장 하위 상태다. 저장이 성공하기 전에는 committed state를 앞으로 보내지 않는다.

핵심 규칙:

- NotSent는 우선 attempt의 사실이다. NoKey 형제를 row 경쟁자로 세지 않는다.
- 형제 하나라도 delivery/absorption이 증명되거나 MayHaveSent이면, 입력 전체의 InputNotSent 안내를 만들지 않는다.
- timeout·파일 부재·host Indeterminate는 NoKey 증거가 아니다.
- 결과는 한 번만 확정한다. 그 뒤에는 effect ack만 단조 증가한다.
- TransferredUnverified는 기존 처분을 유지하되, 실행 성공도 미전송도 주장하지 않는다. 보존 원본을 자동으로 다시 보내지 않는다.
- foreground stop은 enqueue 사실과 구별한다. 자기 episode/root/흡수 관계의 증거가 있어야 interrupt 권한을 얻는다. 기존 모델의 계약(`docs/statecharts/input-single-path/InputNativeStop.tla` 98-140행)을 유지한다.

**AttemptPhase 상태 표(Neon §2.2 채택)**

한 입력 `(namespace, attempt_key)`의 `AttemptPhase`는 그 채널의 `ChannelSettlement` 한 곳만 전이한다. 기존 `Settlement.extra` JSON 플래그(`any_key`, `not_sent`, `control_intent`, `foreign_prompt_barrier`)와 `Passive.state` 문자열(`retained`/`abandoned`/`settled`)로 상태를 두 번 적던 방식은 폐기하고, 아래 표로 대신한다.

| 상태 (`AttemptPhase`) | 허용 전이 (명령 → 다음 상태) | 불변식·권한 가드 |
|---|---|---|
| `Planned { ticket, frame }` | `BindSource`→`Bound`, `MarkKeyed`→`Keyed`, `MarkNotSent`→`NotSent`, `MarkAbandoned`→`Abandoned` | source 전 준비 완료. 아직 키 0. `source == None`. |
| `Bound { ticket, source, frame }` | `MarkKeyed`→`Keyed`, `MarkNotSent`→`NotSent`, `MarkAbandoned`→`Abandoned` | `source` 고정. 아직 키 0. |
| `NotSent { ticket, frame_hash }` | 종결. 다시 전이하지 않는다. | 키 0 확정. `rival()`·`contested()`·evidence 후보에서 바로 뺀다. `MarkKeyed`·`CommitOutcome`은 거절. |
| `Abandoned { ticket, frame_hash }` | 종결. 다시 전이하지 않는다. | 큐의 `known_not_sent`/`refused` 확정. `rival()`·`contested()`에서 뺀다. |
| `Keyed { ticket, source, frame }` | `BindSource`(1회, `source==None`일 때)→`Keyed`, `RecordReceipt`→`Receipted`, `CommitOutcome(Withdrawn/Transferred)`→`OutcomeCommitted`, `CommitControl(Cancelled/OperatorReleased)`→`OutcomeCommitted` | 키를 하나 이상 보냈을 수 있다. `MarkNotSent`는 거절. *Pro 반영*: 이 전이는 첫 키 전에 durable해야 한다(MayHaveSent 허가, §2.3). |
| `Receipted { ticket, source, frame, receipts }` | `RecordReceipt`(다른 kind 추가, 멱등), `RecordBarrier`→`Barriered`, `CommitOutcome`→`OutcomeCommitted`, `CommitControl`→`OutcomeCommitted` | `(path, ino, kind:row)`는 채널 안에서 하나만 소유한다. `rival()`은 `Planned \| Bound \| Keyed \| Receipted \| Barriered` 가운데 같은 `(file, frame_hash)`이고 `offset <= row_start`인 미종결 형제만 본다. *Pro 반영*: 채널 사이에서는 `SourceHandle`의 canonical owner만 receipt를 받는다(§2.1). |
| `Barriered { ticket, source, frame, receipts, barrier }` | `CommitOutcome(Cancelled + exact Supersession)`→`OutcomeCommitted`, `CommitControl`→`OutcomeCommitted`, `CommitAbstain(current source Idle)`→`OutcomeCommitted(Abstained)` | 일반 `Executed`는 막는다(`admits_native`). |
| `OutcomeCommitted { ticket, source, frame_hash, outcome, withdrawal_notice_acked }` | `AckWithdrawalNotice`(Withdrawn일 때 1회), `AckCleanup`→`CleanupDone` | 승자 하나만 CAS로 고정한다. `outcome`은 한 번 쓰면 덮어쓸 수 없다(같은 outcome은 멱등 `Ok(false)`). |
| `CleanupDone { ticket, source, frame_hash, outcome }` | `Retire`→`Retired` | primary의 mailbox 해제·inflight 정리·PG receipt·queue wake 완료 확정. `boot_records`에서 뺀다. *Pro 반영*: lease 해제와 successor wake는 따로 오는 EffectAck다(§2.3). |
| `Retired { key_digest, channel_id, primary_msg, sources, gen, transcript, file, class_hash, disposition, retired_at }` | *Pro 반영*: reader 의무가 끝나면 연속 prefix floor와 함께 상세를 지운다(§2.4). Neon의 `SettledIndex` 축약은 쓰지 않는다. | 표시 필드는 이미 비움. 활성 transcript의 notice/dedupe 판별만 지원. |

`NotSent`와 `Abandoned`는 독립 종결 상태라서 `rival()` 판정 집합에 아예 들어가지 않는다. 형제 `not_sent`가 있어도 흡수된 시도의 `RecordReceipt`가 "native receipt ownership unresolved"로 거절될 수 없다. i8487-notsent-rival이 구조적으로 사라진다.

표의 *Pro 반영* 네 곳은 Neon 원문을 이 설계의 본문(§2.1·§2.3·§2.4)에 맞춰 고친 것이다.

### 2.3 I/O와 효과 실행 순서

1. ingress·reader·host adapter가 이미 받은 채널 handle로 typed event를 보낸다.
2. reducer는 메모리만 읽어 immutable candidate와 예정 효과를 만든다.
3. 채널별 I/O 작업이 기존 durable publication을 쓴다. 상태 잠금·map guard·source authority·PG transaction을 잡은 채로 파일 I/O를 하지 않는다.
4. `CommitAck(epoch, revision, digest)` 뒤에 committed view를 앞으로 보낸다.
5. 첫 키 전에 MayHaveSent 허가가 durable해야 한다. 원본 삭제·lease 해제 전에 결과가 durable해야 한다.
6. DB/outbox 결과는 그 채널의 `EffectAck`로 돌아온다.

결과 commit에는 terminal/origin receipt에 필요한 captured row 전체와 불변 effect payload를 저장한다. lease 해제와 successor wake는 나눈다.

- exact execution/lease 조건이 맞으면 자기 lease를 해제한다.
- 다음 입력은 INF-M2의 exact projection 교체 CAS가 이전 episode와 successor를 갈라놓은 뒤에 깨운다.
- 그 계약이 아직 없으면 지금처럼 DB receipt·exact row 정리가 끝날 때까지 같은 채널의 wake를 보류한다.
- 늦게 온 과거 receipt ack는 자기 debt만 끝낸다. 현재 row·lease·selector를 다시 정리하지 않는다.

지금 cleanup 순서는 lease 해제 → terminal receipt → row CAS → wake다(`turn_finalizer/terminal_handler.rs:796-834`). 이를 풀려면 위 payload·projection 계약이 먼저 있어야 한다.

**각주(Neon과 차이)**

- ⑤ lease 해제와 successor wake. Neon의 `SettlementDriver`는 completion 기록 → mailbox CAS → inflight clear → `AckCleanup` → wake를 한 드라이버에서 이어서 처리한다(Neon §2.1). 또 INF-M2를 재설계 뒤로 미룬다(Neon §4.1). 이 설계는 lease 해제와 successor wake를 나누고, INF-M2의 projection 교체 CAS를 P5·P6보다 먼저 둔다(§4.3). 그래야 과거 episode의 cleanup이 successor의 row·lease를 건드리지 않는다.

### 2.4 저장 형식과 보존 상한

저장 경로: `<runtime_root>/runtime/native-settlement/<namespace-id>/<channel_id>.json`

format 4의 채널별 atomic snapshot에 다음을 저장한다.

- format/version/namespace/channel
- committed revision과 actor epoch
- input custody 참조·attempt·source binding·delivery 상태
- immutable 결과·control intent
- captured row·effect payload·ack
- replay floor·source 등록 revision·retired fence
- bounded passive
- import digest·필요한 migration quota

초기 기본 상한은 아래와 같다. 운영 실측값이 아니라 설계 제안값이다.

| 분류 | 상한 | 도달했을 때 |
|---|---|---|
| passive 상세 | 1,024개 또는 직렬화 4MiB | reader 의무가 끝난 항목을 floor와 함께 제거 |
| 미결·reader-pinned·effect debt | 256개 또는 8MiB | 그 채널의 새 dispatch/source admission 보류 |
| 정상 candidate | 직렬화 최대 12MiB, 채널당 미확정 하나 | 같은 채널의 다음 commit을 앞세우지 않음 |

metadata·source fence·effect payload도 budget에 넣는다. 실제 메모리는 committed state·candidate·encode buffer를 모두 포함하므로 "12MiB RSS"라고 주장하지 않는다.

보존 하한은 비교할 수 있는 좌표로 정한다.

- source 등록 때의 채널 committed revision을 durable ordinal로 재사용한다.
- source 안 floor는 검증된 byte offset의 연속 완료 prefix다.
- source ordinal floor도 연속으로 닫힌 prefix만 압축한다.
- S1 완료·S2 미결·S3 완료이면 floor를 S3까지 올리지 않는다.
- handle 없는 과거 source는 UnknownSource/OutOfRetention이다. 이를 사람 입력·NotSent·새 admission으로 바꾸지 않는다.
- 기존 `known(frame) -> bool` facade도 source를 포함하는 typed 조회로 바꾼다(`human_frame/history.rs:335-345`).

지금 retention은 transcript가 사라져도 executed 증거를 남긴다. 이 의미를 버리고 시간·개수만으로 지우면, 재시작 때 주입 입력을 사람 입력으로 잘못 분류할 수 있다(`history/v2/retention.rs:91-97,139-142`).

**각주(Neon과 차이)**

- ③ 보존 방식. Neon은 채널당 passive 256개, `settled_index` 2,048개·TTL 7일을 두고, transcript가 지워졌거나 7일이 지난 항목부터 개수로 축출한다(Neon §2.3). 시간·개수로 지우면 위에서 말한 executed 증거가 사라져, 재시작 뒤 주입 입력이 사람 입력으로 잘못 분류될 수 있다. 이 설계는 연속 prefix floor로만 압축하고, floor 밖 과거 source는 UnknownSource/OutOfRetention으로 남긴다.

### 2.5 v2/v3 이전과 재시작

이전은 제어된 재시작에서 한다.

1. admission을 닫고 구 writer를 끝낸다.
2. 기존 root singleton 권한을 확보한다.
3. legacy version 1/2/3, queue V2, native boot custody, 미완료 효과를 읽고 원문 digest를 기록한다.
4. full ticket·namespace·channel·source·episode로 정규화한다.
5. 채널 snapshot을 flush하고 identity·outcome·ack·원본 보존을 검증한다.
6. activation manifest를 durable publish한 뒤 v4 owner만 활성화한다.

저장소 admission에는 기존 `OwnedRuntimeRoot`를 쓴다. queue의 incarnation/last_success_sequence는 지금 진단용이므로 권한 fence로 보지 않는다. 근거: `services/dcserver_singleton.rs:31-59`, `queued_head/v2.rs:70-72`.

정상 상한을 넘는 유효한 운영 기록에는 탈출 경로가 필요하다. 이 경우는 ImportBlocked로 내버려 두지 않고, 같은 v4 owner의 MigrationDrain 모드로 연다.

- importer가 기존 ID 집합·개수·정규화 bytes·완료 전이에 필요한 유한 예약 공간을 재서 quota를 고정한다.
- quota 증액과 새 input/attempt/source admission을 금지한다.
- 기존 evidence/control/effect ack만 정산한다.
- 정상 budget 안에 들면 같은 snapshot에서 Normal로 바꾼다.
- 형식·identity·owner 충돌로 정규화할 수 없을 때만 ImportBlocked다.

| 경계 | 읽고 보존하는 것 | 버리거나 금지하는 것 |
|---|---|---|
| 최초 이전 | legacy 기록·queue 원본·boot custody·효과 debt | 충돌 결과 임의 선택, passive 일괄 삭제 |
| daemon 재시작 | v4 snapshot·queue 원본·host recover. 결과 없는 시도는 증거 조회 | CancelToken·pointer·Instant·retry memo 폐기. 자동 키 재전송 금지 |
| OS 부팅 | 기존 generation/nonce와 실제 host execution | 파일/row 부재를 Ended·NotSent로 해석 금지 |
| MigrationDrain 재시작 | frozen quota·ID 집합과 기존 debt | quota 증액·새 attempt·silent drop |
| actor incarnation 교체 | 직전 durable revision·worker/effect 종료 | 과거 debt에 새 lease remint 금지 |
| /clear 뒤 재시작 | durable clear fence·제거 ID·selector 결과 | 이전 queue·selector 부활 금지 |
| commit 불확정 | old/candidate digest와 실제 저장 결과 | 확인 전 그 채널의 새 효과 금지 |

v4에서 새로 만든 reservation은 native intent가 없으면 첫 키 전이라고 판정할 수 있다. 가져온 legacy reservation에는 이 추론을 쓰지 않는다. 기존 키 증거·receipt·custody로 확인되지 않는 시도는 MayHaveSent/HeldUnknown으로 옮긴다.

같은 process 안 교체는 다음 순서를 지킨다. old ack를 거절하는 것만으로는 늦은 rename을 막지 못한다. 이전 worker의 drain/join을 확인하고, 같은 actor인지 검사한 뒤 registry entry를 지운다. 기다리는 동안 registry/purge 잠금을 잡지 않는다. 지금 purge는 새 비동기 writer가 끝나는 것까지 보장하는 계약이 아니므로 이 변경이 필요하다(`turn_orchestrator/registry_purge.rs:277-324`).

**각주(Neon과 차이)**

- ⑥ 정상 상한을 넘는 기존 기록. Neon은 이전 때 채널별 passive 256개 초과분을 곧바로 `settled_index`로 축약한다(Neon §2.4 5단계). 이 설계는 기존 기록을 이전 단계에서 줄이지 않는다. MigrationDrain으로 열어 quota를 고정하고 새 admission을 막은 채 기존 debt만 정산하며, 정상 budget에 들어오면 Normal로 바꾼다.

### 2.6 Cancel·Terminate·/clear·stop과 작성자 분류

| 경로 | 채널 owner의 처리 | 지킬 경계 |
|---|---|---|
| Cancel queued | exact ID 집합과 reservation 무효화를 durable 처리 | active terminal을 합성하지 않음 |
| Cancel active | captured input/episode에 cancel intent | 다른 대기 입력까지 취소하지 않음 |
| stop | foreground 증거와 current permit 확인 뒤 interrupt | enqueue·timeout만으로 권한/결과를 만들지 않음 |
| Terminate | exact warrant와 종료 증거로 전이 | Ended·ProviderAlive·Unconfirmed 구별 |
| /clear·!clear | durable fence 먼저. 제거 ID·selector reset·host ack는 따로 | count Unknown을 0으로 바꾸지 않음 |
| operator release | exact lease/nonce에 대한 명시 처분 | stall timer와 분리 |
| restart/handoff | 실제 재시작 attempt·세대 사건 소비 | 셸 텍스트로 재시작을 추측하지 않음 |

지금 /clear는 guard timeout 뒤에도 진행할 수 있고, 메모리 clear를 먼저 한다. 새 구조에서는 durable fence가 완료 응답의 기준이다. i8720은 Unknown count, 오류 뒤 재시작, 새 selector 보존까지 포함해 마무리한다. 근거: `discord/commands/control.rs:644-652,679-680`, `control/clear_report.rs:45-58,254-255`.

| 작성자·origin | 정책 | 정산 owner |
|---|---|---|
| 사람 Discord/iMessage | 인증된 origin·stable source. 기존 running-turn 합류 정책 | 해당 채널 |
| 사람 Decision | 사람 입력이지만 기존 turn boundary 정책 | 해당 채널 |
| 에이전트·봇 | author/source ID·stable ticket. label로 사람 승격 금지 | 해당 채널 |
| Routine/HTTP | stable origin·reservation | 해당 채널 |
| 시스템 effort/restart seed | 기존 합성 입력 정책 | 해당 채널 |
| receipt/control/replay | 새 사용자 입력이 아닌 사건 | 원래 input/epoch의 owner |

분류 근거: `input_owner/origin.rs:5-38,41-121`.

호스트 차이는 `InteractiveSessionHost::capabilities`와 typed 결과로만 다룬다. 지금 capability에 없는 능력이 필요하면 traits/model과 adapter를 넓힌다. 신규 caller의 `if herdr`, `match HostKind`, `is_tmux`는 0으로 둔다. 근거: `session_host/traits.rs:9-76`, `session_host/model.rs:103-110,126-135`.

**각주(Neon과 차이)**

- ④ /stop 판정. Neon은 foreground 도구/크롬 판정을 `InteractiveSessionHost::capabilities().capture_screen` 화면 판정 경로로 단일화한다(Neon §2.2·§2.7). 이는 입력 경로의 화면 판독을 줄인다는 사용자 원칙(12-08)에 어긋난다. 이 설계는 자기 episode/root/흡수 관계의 증거로 interrupt 권한을 정하고, `InputNativeStop` 모델의 계약을 유지한다(§2.2).

### 2.7 상태 차트 모델 계획

기존 native control 모델은 mutex/flock를 생략한다고 밝힌다(`input-single-path/native-attribution-control.report.md:5-9`). 그래서 기존 GREEN으로는 이번 다채널 경합이 풀렸다고 증명할 수 없다.

새 폴더는 `docs/statecharts/native-settlement/`, 중심 모델은 `ChannelSettlement.tla`다. 기존 attribution/preparation/terminal/completion/restart/stop/cancel/reset/retention 모델의 계약을 잇고 historical RED를 남긴다.

| 종류 | 필수 계약 |
|---|---|
| INVARIANT — 소유 | SingleSettlementWriter, OneStoreWorker, SourceAuthorityUnique, OneOwnerPerSourceRow |
| INVARIANT — durable 순서 | NoKeyBeforeDurableIntent, NoCleanupBeforeDurable, DurableRevisionNeverRegresses |
| INVARIANT — 결과·원본 | AtMostOneResult, NoFalseNotSent, NoNotSentRival, OriginalCustodyConserved |
| INVARIANT — lease·재시작 | NoSuccessorRelease, NoLeaseRemintOnBoot, NoOldEpochMutation, NoSuccessorOpenBeforePriorWorkerJoined |
| INVARIANT — 보존·control | ClearDoesNotResurrect, FloorNeverSkipsLiveSource, UnknownSourceNeverBecomesHuman, bounded passive, quota 증액 금지 |
| PROPERTY | AcceptedEventuallySettled, DurableResultEventuallyApplied, IndependentChannelEventuallySettles, EligiblePassiveEventuallyPruned, RecoverableMigrationEventuallyNormal |

첫 구성은 채널 2개, 채널당 원본 2개, 형제 attempt 2개, source 2개, epoch 2개, crash 1회다. 두 채널이 같은 source/row를 보는 경우와, 권한 이전 뒤 과거 row replay도 넣는다.

진척성 설정은 나눈다.

- 일반 정산: 필요한 증거/control 도착, 그 채널의 저장·효과 회복과 처리 WF를 가정한다.
- 다채널 독립성: A worker는 영구 stuck이다. A 회복 fairness는 빼고, B의 dequeue/I/O/effect에만 WF를 건다.

모든 채널이 결국 회복한다고 가정해 핵심 실패 상황을 빼지 않는다. PROPERTY는 실제 temporal assumption과 SPECIFICATION으로 돌리고, SYMMETRY와 함께 돌리지 않는다. 예산은 README의 cfg별 300초·PR 30분을 따른다(`docs/statecharts/README.md:32-55`).

## 3. 삭제 목록

### 3.1 삭제·교체 면적

사용자가 준 "57파일·14,986줄" 기준은 `*_tests.rs`만 빼면 재현된다. 아래는 저장소 production-line 분류를 적용하고 별도 시험 모듈을 뺀 물리행이다. 빈 줄·주석은 포함한다(`scripts/rust_production.py:56-242`). 8,881행은 기존 교체 면적이다. 순감은 새 구현과 보존 의미의 이동을 반영해 약 3,700행이다.

| 삭제·교체 대상 | 비시험 행 | 대체 |
|---|---:|---|
| `history/v2/lock_observation.rs:43-219` — Locks/Observation/Guard/HISTORY/LOGS | 221 | 공유 정산 잠금 제거 |
| `history/v2/read_stamp.rs:12-367` — Kept/Cache/load/changed/publish | 357 | actor state·committed revision |
| `history/v2/channel_views.rs:54-351` — Views/index/ensure | 351 | 채널 고유 색인 |
| `history/v2/retention.rs:24-158` — prune_due/drop_lost/prune_retired | 158 | cap·durable floor |
| `history/v2/native_fingerprint.rs:1-24` | 17 | typed source identity |
| `history/v2/collision.rs:9-79` — contested/rival | 79 | 같은 attempt 상태로 후보 판정 |
| 위 6파일 | 1,183 | |
| `history/v2.rs:196-987` — Snapshot/Registry/locked/project/scoped API, 기존 본문 교체 | 978 | 채널 snapshot·진입점 이관 |
| `history/v2/native.rs:107-887` — Settlement mutator/adopt/transaction, 기존 본문 교체 | 991 | reducer·import·검증 |
| `history/v2/native_control.rs:5-549` — busy/try_mutex/transaction/retry | 542 | command·commit ack |
| 위 3파일 | 2,511 | |
| `history/v2/native_receipt.rs:16-123` | 114 | ReceiptObserved |
| `history/v2/native_binding.rs:1-96` | 96 | owner의 source binding |
| `history/v2/native_delivery.rs:1-159` | 159 | input aggregate |
| `history/v2/native_barrier.rs:1-214` | 211 | typed source barrier |
| `history/v2/native_validation.rs:1-80` | 80 | 경계 decode·reducer 검사 |
| `history/v2/keyless.rs:1-109` | 105 | owner가 확인된 writer event |
| `history/v2/migration.rs:1-117` | 117 | 일회성 v4 import |
| `history/v2/reader.rs:6-171` | 171 | immutable typed view |
| 위 8파일 | 1,053 | |
| `turn_finalizer/native_resubmit.rs:18-410` — Seen/Memo/Stamp/RETRIES/retry_held | 410 | revision·event |
| `turn_finalizer/native_abstain.rs:1-255` | 255 | 같은 owner의 전이 |
| `turn_finalizer/native_policy.rs:1-352` | 352 | exact control·lease |
| `turn_finalizer/native_prepare.rs:1-475` | 472 | 단일 admission |
| `turn_finalizer/native_restore.rs:1-779` | 777 | snapshot replay |
| `turn_finalizer/native_supply.rs:1-924` | 917 | 얇은 evidence adapter |
| 위 6파일 | 3,183 | |
| `turn_finalizer/terminal_handler.rs:332-901` — NativeAdmission/Prepared/Cleanup | 568 | 검증·effect adapter |
| `turn_finalizer/actor_state.rs:56-61,79-90,133-192,201-207,343-422` | 162 | 공용 native 메시지·장부 제거 |
| `turn_finalizer/reconcile.rs:108-140,390-420` | 64 | stall/reoffer 제거 |
| `turn_finalizer/operator_release.rs:263-296,559-578,598-600` | 56 | 명시 operator release만 유지 |
| `turn_finalizer/native_binding.rs:162-262` | 101 | 흩어진 bind retry 제거 |
| 위 부분 삭제 | 951 | |
| 총 교체 면적 | 8,881 | 신규·보존 코드를 반영한 계획 순감 −3,700 |

수량은 같은 SHA의 source와 production counter로 센 값이다. 앞으로 착지할 diff의 실측 순감은 아니다.

다음 의미는 옮겨서 지킨다.

- `notice_owner/census.rs`는 CI census가 아니라 transcript membership 처리다. 통째로 지우지 않는다.
- `history/v2/carried.rs`의 exact source/row/frame과 i8487 FIFO fold 계약을 지킨다.
- `history/append.rs`의 mixed prompt/receipt·사람 초안 정책을 지킨다.
- native completion의 reaction/transcript/selector/work/scheduled projection과, native terminal의 source/raw-tail/종료 검증을 지킨다.
- generic watcher backstop, tmux 전체, recovery_engine 전체의 삭제를 이번 순감에 겹쳐 세지 않는다.

### 3.2 시험·allowlist·census 정리

| 대상 | 처리 |
|---|---|
| native holder/try-lock·retry memo·reoffer 횟수 시험 | 삭제. 새 채널 독립성·commit 계약 시험으로 대체 |
| read_stamp cache 크기·재색인 구현 시험 | 삭제. source 교체·barrier·채널 작업량 격리 시험은 유지 |
| 무한 registration 보존 기대 | cap·floor·late receipt·restart 시험으로 교체 |
| full ticket CAS·successor/nonce ABA·cleanup/wake 단일 적용 | 새 owner 시험으로 이전 |
| pin·lineage·ack 유실·proof 뒤 append·tail read 실패 | 의미 보존 |
| `scripts/crate_cfg_test_baseline.txt:239-242` | 삭제되는 read_stamp 계측 행 제거. 살아 있는 notice census는 유지 |
| `scripts/ci/test_wait_allowlist.txt:61,64-68,92-94,128-129` | 실제 receipt/recovery/stop/tmux 시험의 이동·삭제에 맞춰 정리 |
| `scripts/ci/rust_test_relocations.txt:113-129,159` | 실제 이동 행만 갱신 |
| `scripts/ci/source_text_guard_allowlist.txt` | 직접 항목이 없으므로 삭제 작업을 만들지 않음 |
| writer census·audit allowlist | native stop의 새 효과 소유 경로 반영. TB 예외는 TB 삭제 때 제거 |
| legacy supervision census | 실제로 바뀐 bootstrap/reaper 함수만 다시 pin |
| input mapping census | 은퇴한 InputActor/ledger 엔진이 다시 나타나지 않게 유지 |
| terminal notice census | 살아 있는 notice 안전성 시험 유지 |

근거: `scripts/crate_cfg_test_baseline.txt:237-242`, `scripts/ci/test_wait_allowlist.txt:61-94`, `scripts/ci/rust_test_relocations.txt:113-129`, `scripts/test_input_mapping_census.py:90-118`.

최종 census는 실제 호출 그래프에서 다음 넷을 확인한다: old Registry mutation 0, 공용 finalizer native 메시지 0, native stall/reoffer 타이머 0, 신규 caller host 분기 0.

## 4. 조각 순서

### 4.1 9개 조각

P2–P5는 새 backend 준비다. 그동안 구 backend 전체는 계속 동작한다. P6에서 한 번에 활성화하고, P7·P8에서 구 코드를 지운다. P5에서 필요한 구 dispatcher를 먼저 지운 채 P6까지 legacy를 운영하는 중간 상태는 만들지 않는다.

조각 구성·선행·크기는 Pro 원안 그대로다. DoD 칸만 Neon 원안의 표현(수정 전 RED → 수정 후 GREEN을 나눠 적기)으로 다듬었다.

| 조각 | 범위 | 선행 | 예상 prod 파일 | 순증 | DoD 시험 |
|---|---|---|---:|---:|---|
| P1 `native-redesign-red-model` | 실제 공유 history·finalizer DB 대기 harness, Before 모델 | baseline·착지 예정 계약 | 0 | 0 | **전 RED**: 현 구조에서 R1 공유 history 경합, R2 finalizer DB 대기 trace, R3 not_sent/clear/foreground 반례를 재현해 고정한다(§4.2).<br>**후 GREEN**: 이 조각은 RED 증거만 남긴다. RED 시험은 P2–P6에서 GREEN으로 바뀐다. |
| P2 `native-settlement-state` | 상태(§2.2 `AttemptPhase`)·typed event·색인·control·cap/floor | P1 | 14 | +1,250 | **전 RED**: NoKey 형제·중복 receipt·control/result 경합 mutant 시험.<br>**후 GREEN**: 같은 입력의 결과가 하나만 확정된다. |
| P3 `native-channel-store-import` | snapshot/I/O·root admission·import·Drain·join | P2 | 18 | +1,400 | **전 RED**: crash·손상 envelope·보호 record 257개·quota 증액·늦은 rename 시험.<br>**후 GREEN**: 기록이 보존되고 복구된다. |
| P4 `native-owner-evidence` | 새 backend의 reservation/key/receipt/FIFO/source/typed view | P2–P3·i8487 | 26 | +650 | **전 RED**: 첫 키 뒤 기록·잘못된 rival·shared source·tokenless replay 시험.<br>**후 GREEN**: 증거가 올바른 attempt·owner에 귀속된다. |
| P5 `native-owner-effects` | DB/outbox·lease·captured row debt·projection CAS | P4·INF-M2 | 25 | +1,000 | **전 RED**: DB 대기 전염·과거 receipt의 successor cleanup 시험.<br>**후 GREEN**: 채널끼리 독립하고, 효과는 exact 대상에만 적용된다. |
| P6 `native-controls-boot-cutover` | Cancel/Terminate/stop/clear·bootstrap·일괄 activation | P3–P5·진행 중 조각·INF-M2 | 27 | +400 | **전 RED**: count Unknown→0·selector 부활·lease remint·activation crash 시험.<br>**후 GREEN**: 전체 회귀 GREEN. |
| P7 `native-finalizer-retire` | 구 Native 장부·dispatcher·wait·reoffer·stall·boot 제거 | P6·필요 helper 이동 | 18 | −4,000 | **전 RED**: 공용 native await를 되살린 mutant 시험.<br>**후 GREEN**: 공용 finalizer native 메시지 0(§3.2 census). |
| P8 `native-history-retire` | 구 Registry/cache/try-lock/views/retention/writer 제거 | P7 | 28 | −4,000 | **전 RED**: 공유 파일 경합·floor gap 시험.<br>**후 GREEN**: 채널 I/O가 서로 독립하고, 보존이 상한 안에 든다. |
| P9 `native-retirement-census` | 남은 전역 lookup·adapter·시험·allowlist·census, 추가 감축 검토(아래) | P8·해당 TB/L2 이동 | 16 | −400 | **전 RED**: 구 writer·global lookup을 되살린 mutant 시험.<br>**후 GREEN**: 핫패스 전역 정산 잠금 0. §3.2 최종 census 네 항목이 모두 0. |
| 합계 | | | 조각당 최대 28 | −3,700 | |

준비·전환은 +4,700, 삭제·정리는 −8,400이다. 모든 조각을 prod 30파일·순 +1,500 이하로 나눴다. 300줄 미만의 순수 삭제는 이웃 조각에 넣었다. 파일 수·순증은 추정이며, 착지 diff에서 다시 센다.

순감 목표: −3,700을 하한으로 둔다.

P9 추가 감축 검토:

- Neon 원안의 LEAN_SMALLER: #8118 S2(tmux 은퇴) 뒤 carried·native_binding·keyless를 한 번에 접는다(Neon 추정 추가 약 1,100줄). 이 설계에서 P8이 이미 지우는 부분과 겹치는지 P9 착수 때 다시 세고, 겹친 행은 두 번 세지 않는다(§5 "감량 이중 계산").
- Pro 원안의 LEAN_SMALLER: 모든 운영 루트의 format 4 이전을 검증한 뒤, 일회성 importer와 호환 facade를 마지막 삭제 묶음에 합치면 약 300~500줄을 더 줄일 수 있다.

### 4.2 첫 조각의 RED

**R1 — 실제 공유 history의 I/O 경합**

- A–H 채널이 하나의 runtime/Registry 파일을 쓰고 passive 6,816개를 둔다.
- A의 실제 publish/fsync 진입에서 latch를 닫는다.
- B/C는 입력·receipt·정산, D는 /clear, 나머지는 독립 입력을 동시에 보낸다.
- A latch를 열기 전에 다른 채널의 정확한 결과가 durable해야 한다.
- 지금 구조는 cache/flock 공유로 RED다. 새 구조는 A만 CommitPending이고 독립 채널은 GREEN이어야 한다.
- 같은 A 채널의 후속 사건은 미확정 commit을 앞지르지 못해야 한다.

**R2 — finalizer 안 DB 대기**

A가 `NativeCleanup::drive`의 terminal receipt DB write에 닿은 뒤 응답을 막는다. B/C의 독립 native 정산이 앞으로 가야 한다.

메시지 제출 전 notice 준비를 막거나, 채널마다 다른 history 파일을 주는 시험으로 대신하지 않는다. 지금 공용 actor의 await와 DB 위치는 `turn_finalizer/actor_state.rs:406-408`, `turn_finalizer/terminal_handler.rs:816-818`이다.

**R3 — 정산 의미**

같은 원본에 A=확정 NoKey, B=writer-confirmed receipt/absorption을 만든다. B receipt 수락, 결과 하나, InputNotSent 안내 0을 요구한다. foreground own-root/흡수/재시작 증거와 clear count Unknown도 첫 fixture 집합에 넣는다.

성능 인수 조건은 다른 채널의 passive가 늘어도 내 handler가 방문하는 항목·직렬화 bytes가 늘지 않는 것이다. 최대 정상 snapshot A와 작은 B를 함께 돌리고, B가 A의 latch를 기다리지 않는지 검증한다. p95/p99는 구현 뒤 실측하며, 이번 설계에서 잰 값처럼 내놓지 않는다.

### 4.3 #8705 겹침과 순서

작업 라벨의 범위는 사용자가 준 전제다. 아래 호출 관계는 7e993fe30e에서 확인했다. 아직 착지하지 않은 조각의 최종 changed-files까지 확인했다고 보지 않는다.

| 조각 | 겹치는 파일·참조 | 먼저 둘 작업 |
|---|---|---|
| INF-M2 native inflight 이동 | `turn_finalizer/native_prepare.rs:33,132-139`, `turn_finalizer/native_policy.rs:3,52,218,262`, `turn_finalizer/native_abstain.rs:3,169-186`, `turn_finalizer/native_restore.rs:3,159-172,274,305,392`, `turn_finalizer/native_completion.rs:6,54` | P2 identity/effect 계약 → INF-M2 이동·captured row/projection CAS → P5 연결 → P6 활성화 |
| INF-M2 receipt_settle/tui_direct 인접 | `discord/receipt_settle.rs:238-386`, native restore/abstain의 custody caller | P3/P4 원본 인수 계약 → INF 이동 → P6에서 새 정본 사용 |
| TB completion helper | `turn_finalizer/native_completion.rs:236,289,313`, `turn_bridge/native_input.rs:19-76` | 살아 있는 helper 이동 → P5/P6 caller 전환 → TB 삭제 |
| TB/#8118 native stop | `tmux_runtime/native_stop.rs:199-421`, `tmux_runtime/owned_input_stop.rs:28-233` | P6 host-neutral stop 계약 → #8118 S2 조건 충족 → tmux/TB 삭제 |
| L2② recovery_engine | `turn_finalizer/native_terminal.rs:6`, `turn_finalizer/native_restore.rs:4`, `recovery_engine/host_reconcile.rs:93,118` | P3/P6 복구·host recover 연결 → L2 삭제 |
| INF/L2 boot reaper | bootstrap/reaper/confirm_at_boot 함수의 census(`scripts/check_legacy_supervision_census.py:23-35`) | 새 저장소의 original/custody 인수 확인 → old reaper → L2 삭제 |

helper 이동은 순감 0으로 센다. #8705가 먼저 지운 행은 이번 감량에서 다시 세지 않는다.

## 5. 위험

| 위험 | 완화·검증 | 되돌림 |
|---|---|---|
| v2 모듈명과 실제 format 오인 | 1/2/3 golden fixture, 원문 digest, 모든 outcome/ack·custody 대조 | activation 전에는 새 후보를 버리고 unchanged legacy 사용 |
| 부분 이전·미매핑 source | 채널별 import 상태. owner/range 충돌은 차단. 원본 RO 보존 | 영향 채널의 admission 보류, 임의 귀속 금지 |
| 정상 cap을 넘는 기존 미결 | frozen ID/quota의 MigrationDrain, 새 dispatch 차단 | v4 Drain 상태로 복구. quota 증액·silent drop 금지 |
| 운영 이중 writer | 구 writer 종료, root admission, startup에서 backend 하나 선택 | 활성화 전에는 취소 가능. 활성화 뒤 stale legacy 복귀 금지 |
| 첫 키 뒤 crash | MayHaveSent write-ahead, 키 직전·직후 crash 시험 | 자동 resend 금지. 증거/control로 정산 |
| rename/fsync 결과 불확정 | revision·digest와 실제 파일 대조 | 그 채널만 hold. raw snapshot 덮어쓰기 금지 |
| old worker의 늦은 overwrite | Retiring 유지, drain/join, same-actor 제거, successor open | join을 시간 초과로 건너뛰지 않음 |
| 과거 receipt가 successor 정리 | captured payload와 exact episode/CAS. ack는 자기 debt만 변경 | 새 row·lease·selector 보존 |
| DB/output 정체 전염 | 채널별 effect future. successor는 projection 안전 조건 뒤 개방 | 문제 채널의 debt만 유지. stall-release 복원 금지 |
| cap으로 provenance 소실 | 연속 prefix floor와 상세 삭제를 같은 commit에. Unknown typed 조회 | 새 dispatch/source admission 보류 |
| shared source 중복 소유 | canonical source owner·유효 구간·durable handoff | 그 source를 보류. 양쪽에 복사해 받지 않음 |
| 한 채널 snapshot 비용 증가 | count/byte 상한, no-op 저장 생략, 안전한 commit 병합, 최대 크기 시험 | 실측으로 batch·상한 조정 |
| 호스트 분기 재도입 | capability 조합과 Confirmed/Refused/Indeterminate 시험 | adapter에서 수정 |
| 모델만 GREEN | 실제 공유 파일 RED·DB latch·반례 mutant와 연결 | 코드 반례가 남으면 활성화 중단 |
| 감량 이중 계산 | frozen baseline과 landing diff 분리, production counter 일원화 | PIECES·LEAN 산식 갱신 |

rollback 경계는 activation이다. 그 전에는 legacy가 그대로 정본이므로 이전을 취소할 수 있다. 그 뒤에는 v4에 새 입력·clear·정산이 기록되므로, 과거 `injected_frames.json`을 되살리는 binary rollback은 안전하지 않다. 전환 뒤에는 v4를 읽고 같은 정산 계약을 지키는 직전 build만 쓸 수 있다. 그런 build가 없으면 admission을 보류하고 forward fix한다.

구현 완료 조건: 전역 정산 잠금과 공용 native await 제거, 첫 키·결과·lease의 durable 순서 보존, 기존 기록의 무손실 이전, bounded passive, 증상 장치 삭제, 제품 순감.
