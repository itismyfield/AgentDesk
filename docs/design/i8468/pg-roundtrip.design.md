# #8468 PG 왕복 줄이기: 반환 정리 SQL과 할 일 없는 repost

기준 main은 `901e30b4a5`다. 이 문서는 운영 코드를 바꾸지 않는다. 근거는 #8468 댓글
issuecomment-7379639280(12-03 i8468-hot 진단)이다. 지정된 `burn/jobs/i8468-hot/out.md`는 이
WSL에 없었다. 그래서 수치(465/s·7.9ms·81.7/s)는 댓글에 인용된 값을 그대로 쓰고, 코드는
이 SHA와 `~/.cargo/registry`의 sqlx 0.9.0 원본을 직접 읽어 좌표를 고정했다.
호스트 다형성은 해당 없다(PG 층이다).

## 1. 반환 정리 SQL (`pool_return.rs`)

### 1.1 지금 동작

- `src/db/postgres/pool_return.rs:10`: `CLEANUP = "SELECT transaction_timestamp() <> statement_timestamp(); BEGIN; ROLLBACK;"`.
- `src/db/postgres/pool_return.rs:12-53`: `after_release` 훅이 하는 일.
  - `:15-18` sqlx 깊이(`is_in_transaction()`)가 0이 아니면 연결을 버린다.
  - `:20-34` 깊이가 0이면 5초 예산(`:9`) 안에서 CLEANUP을 ReadyForQuery까지 모두 소비한다.
  - `:36-44` 열린 트랜잭션이 있었으면 WARN을 남기고 재사용한다.
  - `:45-51` 오류나 시간 초과면 연결을 버린다.
- 훅이 끝나면 sqlx가 다시 `ping`(Sync 1왕복)을 보낸다. 위치는
  `sqlx-core-0.9.0/src/pool/connection.rs:314`이다.
  - 그래서 반환 1회의 비용은 CLEANUP 1왕복 + ping 1왕복이다.
  - 실측(댓글)은 반환 465/s, CLEANUP 평균 7.9ms다. 정리 중인 연결은 idle 큐에 없으므로
    커넥션 약 3개가 늘 묶여 있다.

### 1.2 이 SQL이 지키는 불변식(#7844 → #7855 `c7890d842a`)

사고 경위: sqlx 0.9.0에서 BEGIN 응답을 기다리다 취소되면 문제가 생긴다.
- `sqlx-postgres-0.9.0/src/transaction.rs:17-37`: `begin`이 BEGIN을 큐에 넣는다(`:29`).
  그 뒤 `wait_until_ready`에서 취소되면 `Rollback::drop`(`:79-85`)이 `start_rollback`(`:62-71`)을 부른다.
- 이때 깊이가 아직 0이어서 ROLLBACK을 큐에 넣지 않는다.
- 그 결과 서버는 `T`(트랜잭션 중)인데 클라이언트 깊이는 0인 연결이 풀로 돌아간다.
- 다음 대여자가 이 연결에서 25P02 연쇄 실패를 18분 동안 겪었다.

| 번호 | 불변식 | 코드 좌표 | 회귀 시험 |
|---|---|---|---|
| I1 | idle 큐에 들어가는 연결의 서버 트랜잭션 상태는 `I`(Idle)다. `T`면 rollback하고, `E`면 SELECT가 25P02로 실패해 연결을 버린다 | `pool_return.rs:10,20-27,36-44` | `pool_return_pg_tests.rs:51` `dead_letter_timeout_during_begin_does_not_poison_next_borrower_pg` |
| I2 | 취소된 요청이 남긴 미수신 응답은 재사용 전에 ReadyForQuery까지 모두 소비한다 | `pool_return.rs:21-22` | `:108` `write_after_cancelled_begin_is_visible_to_other_sessions_pg` |
| I3 | 정리 실패나 5초 초과면 재사용하지 않고 버린다 | `pool_return.rs:9,28-33,45-51` | `:194` `returned_connection_disposition_pg` |
| I4 | 깊이가 0보다 큰 채 돌아오면 버린다 | `pool_return.rs:15-18` | `:194` |
| I5 | 시험 풀을 뺀 모든 풀이 훅을 가진다 | 아래 1.3 | `:141` `isolated_bridge_pool_cleans_returned_connection_pg` |

### 1.3 acquire→반환 진입점 전수

풀을 만드는 곳:

| 풀 | 생성 위치 | 훅 |
|---|---|---|
| runtime·bootstrap·startup | `src/db/postgres.rs:203-232` 설정 → `:234-243` `pool_options` | `with_return_cleanup` 직접 |
| 시험 풀 | `src/db/postgres.rs:903-917` | 직접 |
| isolated bridge | `src/utils/async_bridge.rs:108-117` `build_bridge_pg_pool` | `options().clone()`으로 상속 |
| JS read bridge | `src/engine/ops/read_bridge.rs:72-75,259` | 풀이 아니라 `PgConnection::connect_with` 단독 연결이라 반환 경로가 없음 |
| 훅 없는 `PgPoolOptions::new()` | `async_bridge.rs:370`, `health_diagnostics.rs:383`, `cancel_tombstones.rs:185`, `pg_census.rs:347`, `rate_limit_sync.rs:514,538`, `multinode_regression.rs:69`, `policy_tick_logging.rs:82,133` | 모두 `#[cfg(test)]`·시험 모듈 안 |

연결이 반환되는 길은 모두 `PoolConnection::drop`(`sqlx-core-0.9.0/src/pool/connection.rs:199-210`)
→ `return_to_pool`(`:275-327`) → `after_release`(`:289`) → `ping`(`:314`)로 모인다.

| 호출 형태 | 반환 시점 | 비고 |
|---|---|---|
| `query(..).fetch*(&pool)`·`execute(&pool)` | `pool/executor.rs:18,39`가 문장마다 acquire하고 drop | 반환 대부분이 여기다(문장당 1회) |
| `pool.acquire()` → `PoolConnection` | 호출자가 drop할 때 | |
| `pool.begin()`·`begin_with`·`try_begin*` (`pool/mod.rs:371-404`) | `Transaction` drop·commit 뒤 소유한 `PoolConnection` drop | 취소 사고 경로(I1·I2) |
| `close_on_drop()` (`src/db/postgres.rs:374`) | `take_and_close`(`connection.rs:201-203`) | 훅을 건너뛰고 닫는다. 영향 없음 |
| `detach()` (`src/db/postgres/advisory_lock.rs:47`, `policy_close.rs:389`) | 풀에서 빠진다 | 영향 없음 |

BEGIN 경로 전수: 운영 코드 154파일에 `.begin()`·`begin_with(`·`.transaction(`·`"BEGIN"` 호출이 354곳 있다.
- `src/services/tui_o/ownership/execution.rs:142`는 `begin_with("BEGIN ISOLATION LEVEL …")`다.
- 문자열 `BEGIN`을 직접 실행하는 곳은 `src/db/auto_queue/entries.rs:1597` 하나다. 시험용 단독
  `PgConnection`이라 풀 경로가 아니다.

### 1.4 판정 방법 비교

| 후보 | 왕복 0으로 판정 가능? | 판정 |
|---|---|---|
| A. sqlx 깊이(`Connection::is_in_transaction`, `sqlx-core-0.9.0/src/connection.rs:78-80`) | 사고 연결은 깊이가 0이라 구분하지 못한다(I1 위반) | 단독으로는 기각. I4 검사로만 유지 |
| B. 래퍼 플래그(우리 begin 래퍼가 취소를 연결에 표시) | 354곳을 래퍼로 옮겨야 한다. 게다가 `after_release`가 받는 `&mut PgConnection`에는 확장 슬롯이 없다. `pool.begin()`은 연결을 future 안으로 옮기므로, 취소된 순간 래퍼가 그 연결을 붙잡아 `close_on_drop`할 방법도 없다. 새 BEGIN 호출이 래퍼를 빠뜨리면 조용히 I1이 깨진다 | 기각 |
| C. 프로토콜 상태(ReadyForQuery 상태 바이트 + 미수신 RFQ 수) | 가능. sqlx가 이미 `PgConnection` 안에 들고 있다(`sqlx-postgres-0.9.0/src/connection/mod.rs:72,75`, 갱신 `:110-130`). 다만 `pub(crate)`다(`in_transaction` `:143-148`) | **채택**. sqlx-postgres에 공개 접근자 1개를 패치한다 |

C의 근거:
1. 서버는 명령마다 ReadyForQuery로 `I`/`T`/`E`를 알린다. sqlx는 받은 RFQ마다
   `transaction_status`를 덮어쓰고 `pending_ready_for_query_count`를 줄인다(`connection/mod.rs:110-130`).
2. 미수신 RFQ가 0이고 쓰기 버퍼가 비었다면, 마지막 RFQ 뒤로 서버에 간 명령이 없다는 뜻이다.
   그러면 마지막 상태 바이트가 지금 서버 상태와 같다.
3. 사고 경로를 보자. BEGIN을 큐에 넣는 순간(`connection/mod.rs:136-140`) 미수신 수가 1이 된다.
   - `wait_until_ready`(`:94-107`)는 RFQ를 받으면 await 없이 같은 자리에서 수를 줄인다.
   - 그래서 취소된 BEGIN은 반드시 미수신 수가 0보다 큰 상태로 남는다.
   - 응답이 다 들어온 뒤에는 `transaction.rs:31-34`까지 await가 없어 취소될 수 없다.
4. 문자열 `BEGIN`을 직접 실행하면 깊이 0·상태 `T`가 된다. fetch 스트림 도중 취소되면 미수신이 남는다.
   둘 다 빠른 길을 타지 않는다.

새 훅 판정(의사 코드):

```text
if depth != 0                        -> Err (I4, 지금과 같음)
else if conn.protocol_idle()         -> Ok(true)  // 미수신 0 ∧ 쓰기 버퍼 빔 ∧ 상태 I. 왕복 없음
else                                 -> 지금의 CLEANUP 경로 그대로 (I1·I2·I3)
```

- 빠른 길은 I1·I2가 이미 성립한 연결에만 열린다.
- 의심스러운 연결은 지금과 같은 SQL·예산·폐기 규칙을 탄다. 그래서 사고 시험 4개의 기대는 바뀌지 않는다.
- sqlx의 반환 ping(`connection.rs:314`)은 그대로 남아 생존 확인을 계속한다.
- 세션 advisory lock(#7851)은 지금 SQL도 풀지 않으므로 범위 밖이다.

패치 형태: `[patch.crates-io] sqlx-postgres = { git = <fork>, rev = … }`.
- 0.9.0 태그에 `PgConnection::protocol_idle(&self) -> bool` 하나를 더한다.
  - 내용: `pending_ready_for_query_count == 0`, `stream.write_buffer_mut().is_empty()`, `transaction_status == Idle`.
  - 크기는 fork 쪽 +12줄이다.
- fork 저장소를 만드는 일은 외부에 게시하는 작업이라 착수 전에 사용자 승인을 받는다(아래 결정 대기).
- 대안: 상위 sqlx 최신 릴리스에 같은 공개 API가 있는지는 이번에 확인하지 못했다(네트워크 미조회).
  있으면 fork 대신 버전을 올린다.

### 1.5 조각 1 변경·크기·시험·위험

- 바뀌는 파일:
  - `Cargo.toml`: `[patch]` +3.
  - `Cargo.lock`: git 출처로 갱신.
  - `src/db/postgres/pool_return.rs`: 빠른 길 분기 +8, WARN 없는 정상 반환을 세는 카운터는 넣지 않는다.
  - `src/db/postgres/pool_return_pg_tests.rs`: 시험 +40.
- 운영 코드는 +11 안팎이다.
- 수용 시험(호출 수 spy로 전후 비교):
  - `clean_return_sends_no_cleanup_query_pg` — 범주 ① #8468 RED→GREEN.
  - `src/services/health_diagnostics/pg_wire_proxy_tests.rs:82-135` 프록시로 풀을 만들고 `fetch(&pool)` N회를 돈다.
  - 그 사이 `transaction_timestamp`를 포함한 simple Query 수를 센다. 전에는 N(RED), 뒤에는 0(GREEN)이다.
  - `pool_return_pg_tests.rs:51,108,141,194` 4개(범주 ①②)는 바꾸지 않고 GREEN을 유지해야 한다.
  - 특히 `:51`·`:108`은 취소된 BEGIN이 느린 길로 가는지 증명한다.
- 위험:
  1. sqlx를 올릴 때 패치가 빠지면 컴파일 오류로 드러난다(조용한 회귀는 아님).
  2. sqlx 내부의 미수신 RFQ 의미가 바뀔 수 있다. 위 시험 `:51`이 RED로 잡는다.
  3. fork를 관리하는 부담이 생긴다.
  4. s0b census 훅(acquire·release 이벤트)과 같은 builder를 공유하므로, 착지 순서에 따라 충돌을 수동으로 풀어야 한다.
- 기대 효과: 반환당 CLEANUP 왕복이 사라진다(465/s × 7.9ms ≈ 상시 3.7칸). 반환 ping 1왕복은 남는다.

## 2. 할 일 없는 `tui_o.repost`

### 2.1 할 일이 없을 때 PG를 잡는 경로

writer actor 루프(`src/services/tui_o/writer/actor/publishing.rs`)는 `POLL_INTERVAL`(`actor.rs:23`, 1초)마다 돈다(`:111`).
- 유휴로 건너뛰는 갈래에서도 repost를 부른다(`:140`). 본문 갈래도 마찬가지다(`:261`).
- 호출 사슬:
  - `repost_if_ready`(`:323-332`)
  - `ChannelWriter::repost_turn`(`src/services/tui_o/writer/deliver.rs:371-384`)
  - `ChannelTurn::turn`(`src/services/tui_o/repost/runner.rs:571-576`, census 경로 `tui_o.repost`)
  - `run`(`:392-438`)

| 단계 | 좌표 | 할 일 없을 때 PG |
|---|---|---|
| `admit`: ledger에서 미확정 latest 계산·sidecar 열기 | `runner.rs:442-480` | 없음(메모리·파일) |
| `resume_pending` | `runner.rs:481`, `admission.rs:323-346` | sidecar pending이 비면 없음 |
| `adopt_uncertain` | `runner.rs:499-512`, `admission.rs:292-302` | 적격 후보가 없으면 없음 |
| `tick` → `admitted_keys` | `runner.rs:170`, `o_piece_delivery.rs:406-413` | **매 턴 1회** |
| 키마다 `settle_expired` | `runner.rs:173`, `o_piece_attempts.rs:272-` | **키마다 BEGIN·UPDATE·COMMIT** |
| 키마다 `load`·`attempts` | `runner.rs:174-175`, `o_piece_delivery.rs:401`, `o_piece_attempts.rs:351` | **키마다 2회** |
| `receipts` | `runner.rs:178,120-147` | **매 턴 1회** |

- `o_piece_delivery` 행은 운영 코드에서 지우지 않는다(`DELETE`는 시험에만 있다). 그래서 이미 영수증이 붙은
  키도 매초 `settle_expired`·`load`·`attempts`를 돈다. 채널마다 초당 대여 2+3k회·왕복 2+5k회로 커진다(k=누적 키 수).
- 이것이 81.7/s의 출처다.
- `o_piece_delivery::admit`의 운영 호출자는 이 모듈의 `admission.rs:302,369`뿐이다.
- `DispatchIntent::OperatorResume`(`runner.rs:268`)는 운영 코드에서 만드는 곳이 없다.

### 2.2 할 일 유무를 메모리로 판정

`ChannelTurn`(`runner.rs:348-357`)에 `quiet: Option<QuietMark>`를 둔다.
- `QuietMark = { candidates: BTreeSet<u64>, generation: Option<u64>, at: Instant }`.
  - `candidates`: `admit`이 계산한 `latest`의 serial 집합.
  - `generation`: sidecar activation.

설정: 다음을 모두 만족한 턴의 끝에서만 표시한다.
- 전체 `tick`이 `Ok`였다.
- `report.ready`·`report.waiting`·`report.recorded`가 모두 비었다. 즉 열린 slot이 없고, 진행 중인 probe가
  없으며, 모든 키에 영수증이 있다.
- `receipts`를 읽었다(`Some`).
- 이번 턴 `admit`이 아무것도 adopt·resume하지 않았다.

사용: `run`은 지금처럼 `admit`을 먼저 돈다. 할 일이 없으면 이 단계는 PG를 쓰지 않는다.
- 아래가 모두 참이면 `tick` 이후를 건너뛴다.
  - 이번 턴 `latest` 집합과 `generation`이 표시와 같다.
  - adopt·resume이 일어나지 않았다.
  - `at`에서 `QUIET_REFRESH`(30초)가 지나지 않았다.
- 하나라도 다르면 표시를 지우고 전체 tick을 돈다.

기대: 할 일 없는 채널의 대여가 채널마다 초당 (2+3k)회에서 30초당 (2+3k)회로 준다.

### 2.3 놓치면 안 되는 깨우기 경로 전수

| 경로 | 무엇이 바뀌나 | 표시가 풀리는 근거 |
|---|---|---|
| 부팅·actor 재시작·복구 | `host.rs:729-744`가 시작마다 `io.repost()`를 새로 만든다(`o_writer_host.rs:388-419`, run uuid도 새로) | 새 `ChannelTurn`은 `quiet = None`이라 첫 턴에 전체 tick을 돈다 |
| 새 원본이 미확정으로 끝남(POST 응답 없음 등) | ledger에 새 serial·outcome | `latest` 집합이 바뀐다. `admit`이 adopt하면 그 자체로도 풀린다 |
| PG 관리 원본 송신(`original_gate`, `runner.rs:521-550`) | sidecar에 intent append → pending | 다음 턴 `resume_pending`이 adopt해서 풀린다 |
| crash가 남긴 sidecar pending | `log.state().pending()` | `resume_pending`은 표시 검사 전에 돈다(`runner.rs:481`) |
| sidecar 쓰기 실패 후 다시 열기 | `self.log = None` → 새 activation(`:374-390`) | `generation`이 달라져 풀린다 |
| clear(Herdr·rebind) | transition mailbox → ledger 재구성. 대개 actor 재시작 | 재시작이면 첫 행, 아니면 `latest` 변화 |
| 취소(turn cancel) | piece outcome이 `NotSent`/`Rejected`로 바뀐다 | 후보가 줄 뿐 새 일은 없다. 집합 변화로 한 번 전체 tick을 돈다 |
| grant TTL 만료(`GRANT_TTL` 180초) | 열린 slot이 있는 키에서만 의미가 있다 | 열린 slot은 `waiting` 비어 있음 조건에 걸려 표시를 만들지 않는다 |
| 다른 노드·옛 incarnation이 같은 채널에 admit | PG만 바뀐다 | ownership gate가 채널당 writer 하나를 보장한다. 넘겨받으면 재시작 행으로 간다. 넘김 경합 창은 `QUIET_REFRESH` 30초가 상한이다 |
| 정지·suspension·verified 채널 | `deliver.rs:372-377`, `publishing.rs:324-329` | 지금도 turn 자체를 부르지 않는다 |

### 2.4 조각 2 변경·크기·시험·위험

- 바뀌는 파일: `src/services/tui_o/repost/runner.rs`(613줄)에 표시 필드·판정·설정을 넣는다(+35).
  - `admit`이 adopt 여부와 `latest` 집합을 돌려주도록 반환형을 넓힌다.
  - 1,000줄을 넘기지 않는다.
- 운영 코드는 +35 안팎이다.
- 선택 사항: `tick`에서 `receipts`를 먼저 읽고 영수증 붙은 키의 3쿼리를 건너뛴다.
  - 이것은 할 일이 있을 때의 비용을 줄인다.
  - 영수증이 있는 키의 만료 grant를 정산하지 않는 의미 변화가 생기므로 별도 조각으로 둔다.
- 수용 시험(범주 ①, spy는 `src/services/tui_o/repost/pg_statements_tests.rs`의 `Statements` 프록시):
  - `quiet_channel_turns_skip_pg_until_new_uncertain_piece`:
    - 영수증이 붙은 키 1개가 있는 채널에서 turn 3회를 돈다. 첫 턴은 문장 > 0이고, 다음 두 턴은 0이다.
    - 그다음 ledger에 미확정 원본을 하나 더하고 turn을 돈다. 문장 > 0이고, 그 키가 admitted다.
  - 전에는 두 번째·세 번째 턴의 문장 수가 > 0이라 RED다.
  - 기존 `runner_tests.rs`·`backlog_tests.rs`·`writer_activation_tests.rs`는 GREEN을 유지해야 한다
    (재시작·sidecar 재개 경로, 범주 ②).
- 위험:
  1. 표시 조건을 빠뜨리면 repost가 최대 30초 늦어진다. 그래도 유실은 아니다. 30초 갱신이 남고,
     미확정 원본은 ledger와 sidecar에 남는다.
  2. PG를 사람이 직접 고치면(admit 행 수동 삽입) 30초 안에 반영된다.
  3. 이것은 관측 경로라서, 중복 송신 불변식(grant CAS, `o_piece_attempts.rs:169`)에 닿지 않는다.

## 3. 상태 차트

- `docs/statecharts/tui-o-writer/WriterIdle.tla`는 1초 poll·wake·timer를 다룬다(`writer-idle.report.md`).
  - repost turn은 변수로 없다(`grep -i repost`가 0건).
- `WriterRestartEndRepost.cfg`(`expected.tsv:2396`)는 POST→crash→두 번째 POST 중복 경계를 다룬다.
  - turn을 깨우는 경로나 PG 읽기 빈도는 가정하지 않는다.
- 결론: repost 깨우기 경로를 다루는 기존 모델은 없다. 새 모델도 만들지 않는다.
  - 사유 1: 이 변경은 같은 poll 안 관측 단계를 메모리 표시로 건너뛰는 것이다. 바뀌는 상태는 한 actor 안의 지역 상태 하나다.
  - 사유 2: 깨우기 근거가 모두 같은 턴 앞부분(`admit`)의 동기 계산이거나 새 `ChannelTurn` 생성이다.
  - 사유 3: 남는 비동기 경로(다른 노드 admit)는 30초 갱신이 막는다.
  - 2.4의 spy 시험이 이 경로들을 직접 시험한다.
- 다시 돌릴 cfg: 가정이 바뀌는 cfg는 없다. 확인 차원에서 `WriterIdleFixed.cfg`·`WriterRestartEndRepost.cfg`의
  기대(`expected.tsv:2364,2396`)가 그대로인지 착지 묶음의 TLC smoke에서 본다.
- 조각 1(PG 층)은 상태 차트와 관계가 없다.

## 4. 결정 대기와 순서

1. 조각 2부터 착수하기를 권한다. 외부 의존이 없고 운영 코드 +35다.
2. 조각 1은 sqlx-postgres fork 생성(외부 게시) 승인이 필요하다. 상위 sqlx에 같은 API가 있는지 먼저 확인한다.
   - 승인이 나지 않으면 지금 SQL을 유지한다. 후보 B는 I1을 지키지 못해 쓰지 않는다.
3. 두 조각 모두 배포 뒤 `/api/health/detail`의 `pg_census` 지문·경로별 대여로 효과를 잰다.
   - 볼 값: `transaction_timestamp` 지문의 Δcalls, `tui_o.repost`의 Δacquires.
