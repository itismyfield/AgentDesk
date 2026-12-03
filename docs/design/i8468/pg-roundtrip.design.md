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
| I5 | 시험 풀과 doctor 단독 풀(1.7)을 뺀 모든 풀이 훅을 가진다 | 아래 1.3 | `:141` `isolated_bridge_pool_cleans_returned_connection_pg` |

### 1.3 acquire→반환 진입점 전수

풀을 만드는 곳:

| 풀 | 생성 위치 | 훅 |
|---|---|---|
| runtime·bootstrap·startup | `src/db/postgres.rs:203-232` 설정 → `:234-243` `pool_options` | `with_return_cleanup` 직접 |
| 시험 풀 | `src/db/postgres.rs:903-917` | 직접 |
| isolated bridge | `src/utils/async_bridge.rs:108-117` `build_bridge_pg_pool` | `options().clone()`으로 상속 |
| JS read bridge | `src/engine/ops/read_bridge.rs:72-75,259` | 풀이 아니라 `PgConnection::connect_with` 단독 연결이라 반환 경로가 없음 |
| 훅 없는 `PgPoolOptions::new()` | `async_bridge.rs:370`, `health_diagnostics.rs:383`, `cancel_tombstones.rs:185`, `pg_census.rs:347`, `rate_limit_sync.rs:514,538`, `multinode_regression.rs:69`, `policy_tick_logging.rs:82,133` | 모두 `#[cfg(test)]`·시험 모듈 안 |
| doctor 단독 풀(운영) | `src/cli/doctor/orchestrator/configuration_audit.rs:118-137` | 없음. roster SELECT 1회 뒤 닫는다(r2 보강, 1.7) |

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
- 코드에 적힌 문자열 `BEGIN`을 풀 연결에서 직접 실행하는 운영 코드는 없다. `src/db/auto_queue/entries.rs:1597`은 시험용 단독 `PgConnection`이다.
- (r2) 다만 런타임 SQL을 풀에 넘기는 운영 경로(정책 JS·`ExecuteSQL`)가 있다. 문자열 검색으로는 닫을 수 없다(1.7).

### 1.4 판정 방법 비교 (r2)

r1은 sqlx-postgres만 포크하고 "미수신 RFQ 0 ∧ 상태 `I`"로 판정했다. Sol 리뷰(rv-i8468-pgrt-design-97ededc-sol) P1 2건으로 고친다.
- P1-1: sqlx-postgres만 git으로 패치하면 sqlx-core가 둘로 갈라진다(1.6). 그러면 `pool_return.rs:22`의
  registry `raw_sql`이 git 드라이버의 `PgConnection`을 `Executor`로 받지 못한다.
- P1-2: 그 판정은 깨끗한 `I` 연결에 CLEANUP을 보내지 않는다. 그래서 `pool_return_pg_tests.rs:194`의
  `stall` 분기가 기대하는 CLEANUP 정체 → 폐기 → PID 교체가 일어나지 않는다(`:241-249`).

| 후보 | 판정 |
|---|---|
| A. sqlx 깊이(`Connection::is_in_transaction`, `sqlx-core-0.9.0/src/connection.rs:77-79` = `get_transaction_depth != 0`) | 사고 연결은 깊이 0이라 구분하지 못한다(I1 위반). I4 검사로만 남긴다 |
| B. 포크 없이 우리 래퍼가 BEGIN·`Transaction` 진입·종료를 기록 | 기각. 아래 세 가지 이유로 훅이 그 기록을 읽을 길이 없다 |
| C. r1: sqlx-postgres만 포크, `미수신 0 ∧ 상태 I` | 기각. 빌드 불가(P1-1)이고, 깨끗한 연결이 SQL 근거 없이 빠른 길을 탄다(P1-2) |
| **D. sqlx 3크레이트를 한 출처로 포크 + 끈적한 오염 플래그** | **채택** (1.5) |

B를 기각하는 이유:
1. `after_release`가 받는 것은 `&mut PgConnection`과 `PoolConnectionMetadata{age, idle_for}`뿐이다.
   - `PgConnection`의 공개 API는 `server_version_num` 같은 읽기뿐이다(`sqlx-postgres-0.9.0/src/connection/mod.rs:88-91`).
   - 연결을 식별할 키(backend PID 등)나 사용자 슬롯이 없다. 그래서 바깥 표에 기록을 둘 수 없다.
2. 반환은 `PoolConnection::drop`이 띄운 별도 future(`sqlx-core-0.9.0/src/pool/connection.rs:199-210`)에서 돈다.
   그래서 task-local로 넘길 수도 없다.
3. 래퍼를 거치지 않는 경로가 운영에 있다(1.3 보강 표). 정책 JS·`ExecuteSQL` intent는 런타임 SQL을 그대로
   풀에 넘긴다. 이런 경로에 "안 열었음" 기록을 줄 수 없다.
   - 기록이 없는 연결을 느린 길로 보내면 운영 반환 대부분(`query(..).fetch(&pool)`, `pool/executor.rs:18,39`)도
     래퍼를 안 거치므로 이득이 없다.
   - 기록이 없는 연결을 빠른 길로 보내면 I1이 깨진다.

포크를 승인받지 못하면 지금 SQL을 유지한다. 포크 없이 안전하면서 이득도 있는 판정은 없다.

### 1.5 채택안 D: "확실히 트랜잭션을 안 연 연결"의 판정

포크 `PgConnectionInner`에 `release_tainted: bool`을 하나 둔다. 뜻은 "마지막 정리 확인 뒤로 트랜잭션이
열렸을 수 있는 근거가 있었다"이다. 한 번 서면 훅이 지울 때까지 남는다(끈적함).

| 오염(=true) 시점 | 포크 위치(0.9.0 좌표) | 잡는 경로 |
|---|---|---|
| 연결 생성 직후 | `connection/establish.rs:145` 부근 초기화 | 새 연결의 **첫 반환은 늘 CLEANUP**을 탄다 |
| simple `Query`를 큐에 넣을 때 | `connection/mod.rs:136-140` `queue_simple_query` | `raw_sql`·`&str` 실행(`executor.rs:284`), sqlx `begin`·`commit`·`rollback`(`transaction.rs:29,64`), advisory lock 해제(`advisory_lock.rs:431`) |
| COPY 시작 | `copy.rs:151,326` (`send(Query)` 직접) | COPY in/out |
| RFQ 상태가 `I`가 아닐 때 | `connection/mod.rs:110-130` 두 RFQ 처리 함수 | extended 프로토콜로 보낸 `BEGIN`·트랜잭션 안 문장·`E` 상태 |

공개 API 두 개(포크 +25줄 안팎):
- `release_clean(&self) -> bool`. 아래가 모두 참이어야 한다.
  - `!release_tainted`
  - `pending_ready_for_query_count == 0`
  - `stream.write_buffer().is_empty()`: 읽기 전용 접근자다(`sqlx-core-0.9.0/src/net/socket/buffered.rs:83-85`). r1의 `write_buffer_mut()`는 `&self`에서 부를 수 없다
  - `transaction_status == Idle`
- `mark_release_checked(&mut self) -> bool`: 미수신 0 ∧ 버퍼 빔 ∧ `Idle`일 때만 오염을 지우고 true를 돌려준다.

새 훅 판정:

```text
if depth != 0                 -> Err                         (I4, 지금과 같음)
else if conn.release_clean()  -> Ok(true), SQL 없음           (빠른 길)
else                          -> 지금 CLEANUP 그대로(I1·I2·I3)
                                 성공하면 conn.mark_release_checked()
```

왜 "확실히 안 열었음"인가:
1. sqlx의 extended 실행은 문장마다 `Sync`를 보내고(`executor.rs:150-158`), 문장마다 RFQ를 같은 경로로
   처리한다(`executor.rs:359-362` → `handle_ready_for_query`).
   - 그래서 extended 문장만 쓴 연결은 **모든 문장 경계의 상태 바이트를 관측**한다.
   - 한 번이라도 `T`/`E`가 보였으면 오염이 선다. 뒤에 `COMMIT`으로 `I`가 돌아와도 지워지지 않는다.
2. simple `Query`는 여러 문장 묶음의 마지막 상태만 알린다. `BEGIN; ROLLBACK;` 한 묶음은 `T`를 보이지 않는다.
   그래서 보내는 순간 오염으로 친다. 받은 상태와 무관하다.
3. 취소된 문장은 미수신 RFQ를 남긴다. #7844처럼 BEGIN 대기 중 취소된 경우는 simple 오염과 미수신 > 0이 둘 다 선다.
4. 따라서 `release_clean()`이 참이면, 마지막 SQL 근거 확인(CLEANUP 성공) 뒤에 이 연결은 extended 단일 문장만
   실행했다. 그 모든 경계에서 서버는 `I`였다. 남은 응답도 없다. I1·I2가 SQL 없이 성립한다.
5. 반환 ping(`sqlx-core-0.9.0/src/pool/connection.rs:314`)은 `Sync`만 보내고 상태를 바꾸지 않는다.
   그대로 생존 확인을 한다.

범위 밖(지금 CLEANUP도 풀지 않음): 세션 `SET`·advisory lock(#7851)·`LISTEN`·임시 테이블.

### 1.6 패치 구성과 lockfile 영향

sqlx 0.9.0 저장소는 한 workspace다. 회원 크레이트는 `sqlx-core`를 workspace 경로 의존으로 가져온다
(`sqlx-postgres-0.9.0/Cargo.toml.orig:75`, `sqlx-0.9.0/Cargo.toml.orig:168`).
- 그래서 git 쪽 크레이트 하나만 패치하면 git `sqlx-core`가 함께 들어오고, registry `sqlx`는 registry `sqlx-core`를 쓴다.
- 두 `sqlx-core`의 트레이트는 서로 다른 타입이다. 이것이 P1-1의 컴파일 오류다.

구성: 포크 저장소 하나(`v0.9.0` 태그 + 커밋 1개)를 만든다. lockfile의 sqlx 계열 7개를 모두 같은 `rev`로 패치한다
(`Cargo.lock:3250-3420`).

```toml
[patch.crates-io]
sqlx             = { git = "<fork>", rev = "<R>" }
sqlx-core        = { git = "<fork>", rev = "<R>" }
sqlx-postgres    = { git = "<fork>", rev = "<R>" }
sqlx-macros      = { git = "<fork>", rev = "<R>" }
sqlx-macros-core = { git = "<fork>", rev = "<R>" }
sqlx-mysql       = { git = "<fork>", rev = "<R>" }   # lock에 있는 한 같은 core를 쓰도록
sqlx-sqlite      = { git = "<fork>", rev = "<R>" }
```

- 근거: `sqlx-core`를 쓰는 모든 회원이 같은 출처여야 core가 하나로 모인다. 쓰이지 않는 패치는 cargo가
  경고만 낸다.
- `[patch]`는 workspace 루트 `Cargo.toml`에만 둔다. `crates/adk-{discord,engine,runtime,store}`의 `sqlx = "0.9"`도
  같이 패치된다(`Cargo.toml:8-9,60`).
- `Cargo.lock` 영향:
  - 위 7개 `[[package]]`의 `source`가 `registry+…`에서 `git+<fork>?rev=<R>#<sha>`로 바뀐다. `checksum` 줄이 빠진다.
  - `version`은 0.9.0 그대로다. 다른 패키지 항목·의존 목록은 변하지 않는다. 같은 태그라 의존 버전이 같다.
- 확인 명령(GCP): `cargo tree -i sqlx-core --workspace -e normal`이 한 줄 출처여야 한다.
  - 그다음 `check --workspace --lib --tests`를 돈다.
- `[profile.release.build-override] strip = false`(`Cargo.toml:203-214`, #3673)는 패키지 이름 기준이 아니다.
  그래서 출처가 바뀌어도 영향이 없다.
- 빌드 환경: GCP·미니·CI가 포크 git URL을 받아올 수 있어야 한다. 오프라인 빌드는 `cargo fetch`로 미리 받아 둔다.
- 포크 저장소 생성은 외부 게시라 사용자 승인이 필요하다(4장).
- 대안: 상위 sqlx 새 릴리스에 같은 공개 API가 생기면 포크를 버리고 버전을 올린다. 이번에는 네트워크를 조회하지 않았다.

### 1.7 진입점 보강 (P2-1) — 새 판정으로 어디로 가나

| 경로 | 좌표 | 보내는 방식 | 새 판정 |
|---|---|---|---|
| 정책 JS `query`/`execute`, `ExecuteSQL` intent | `src/engine/ops/db_ops.rs:117-131,163-172,192-214,225-238` (SQL 준비 `:298-315`) | `sqlx::query(..)` + bind → extended 단일 문장(`&pool`) | `BEGIN`을 넘기면 RFQ `T` → 오염 → CLEANUP. extended는 여러 문장을 받지 않는다. 문자열을 검사할 필요가 없다 |
| `SET LOCAL` | `src/db/relay_dead_letter.rs:80-86`, `src/services/tui_o/ownership/execution.rs:142-148`, `src/services/cluster/intake_router_hook/owner_record/input_start.rs:115` | sqlx `Transaction` 안 | `begin`의 simple 큐로 오염 → CLEANUP |
| raw `BEGIN`을 풀 연결에서 실행(회귀 시험) | `pool_return_pg_tests.rs:150-155,225-228` | `raw_sql` simple | 오염 → CLEANUP(지금과 같음) |
| doctor 단독 풀 | `src/cli/doctor/orchestrator/configuration_audit.rs:118-137` | 훅 없는 `PgPoolOptions::new()`, roster SELECT 한 번 | 훅이 없으니 이번 변경과 무관하다. 1.3 I5의 운영 예외로 표에 더한다 |
| JS read bridge | `src/engine/ops/read_bridge.rs:72-75` | 단독 `PgConnection` | 반환 경로가 없다 |

r1의 "문자열 `BEGIN`을 직접 실행하는 곳은 하나" 문장은 철회한다. 문자열 검색으로는 런타임 SQL을 잡을 수 없다.
D는 문자열이 아니라 프로토콜 관측으로 판정하므로 이 전수에 기대지 않는다.

### 1.8 #7855 시험이 그대로 통과하는 근거 (P1-2)

시험 파일은 고치지 않는다.
- `:194` `returned_connection_disposition_pg`: 상태 `I`·`T`·`E`·`stall`마다 새 프록시·새 풀·새 연결을 만든다(`:212-221`).
  - 각 연결의 반환은 **첫 반환**이다. 생성 직후 오염이 서 있으므로 지금과 같은 CLEANUP을 탄다.
  - `stall`은 그 CLEANUP의 `BEGIN; ROLLBACK;`에 걸린다. 300ms 예산 초과 → 폐기 → PID 교체가 그대로다(`:241-264`).
  - `I`는 CLEANUP 성공 → 오염 해제 → 재사용·WARN 없음 그대로다.
  - 초기 오염이 없으면 이 시험이 깨진다. 그래서 초기 오염은 필수 조건이다.
- `:51`·`:108`: 취소된 `BEGIN`(sqlx `begin`)은 simple 오염과 미수신 > 0이 둘 다 서서 CLEANUP을 탄다. 기대가 같다.
- `:141`: 풀 연결의 `raw_sql("BEGIN")`은 simple 오염이라 CLEANUP을 탄다. marker 1건 기대가 같다.

### 1.9 조각 1 변경·크기·시험·위험

- 바뀌는 파일:
  - `Cargo.toml`: `[patch.crates-io]` +8.
  - `Cargo.lock`: 7개 항목의 `source` 변경.
  - `src/db/postgres/pool_return.rs`: 빠른 길 분기 +6, CLEANUP 성공 뒤 `mark_release_checked` +2.
  - `src/db/postgres/pool_return_pg_tests.rs`: 315줄에 시험 +35.
- 운영 코드는 +8 안팎이다. 포크 쪽은 +25다.
- 새 시험 1개 `clean_return_skips_cleanup_after_first_pg` — 범주 ① #8468 RED→GREEN.
  - 풀: `runtime_options().connect_lazy_with(proxy.connect_options())`. 운영 훅이 붙는다. `PgWireProxy::pool()`은
    훅이 없어 변경 전에도 0이라 쓰지 않는다(`pg_wire_proxy_tests.rs:83-99`).
  - `sqlx::query("SELECT 1").execute(&pool)`을 N=5회 돈다. 마지막 반환이 끝나도록 `idle(&pool)`(`:26-33`)을 기다린다.
    그다음 `proxy.executions()`(`:128`)에서 `transaction_timestamp`를 담은 문장 수를 센다.
  - 기대: 변경 전 5(RED), 변경 뒤 1(GREEN, 첫 반환만).
  - 같은 시험 끝에서 `pool.begin()` → `commit()` 뒤 한 번 더 반환하면 수가 1 늘어나는지 단언한다.
    트랜잭션을 쓴 연결이 다시 SQL 근거 경로로 가는지 보는 것이다.
- 기존 `:51,108,141,194` 4개(범주 ①②)는 고치지 않고 GREEN이어야 한다(1.8).
- 위험:
  1. sqlx를 올릴 때 패치가 빠지면 `release_clean`이 없어 컴파일 오류로 드러난다.
  2. sqlx 내부의 RFQ·simple 큐 의미가 바뀔 수 있다. `:51`·`:108`·새 시험이 RED로 잡는다.
  3. 포크 관리 부담과 git 의존 빌드 환경 요구(1.6)가 생긴다.
  4. s0b census 훅과 builder를 공유하므로 착지 순서에 따라 충돌을 손으로 푼다.
- 기대 효과의 상한: 반환당 CLEANUP 1왕복(465/s × 7.9ms ≈ 상시 3.7칸).
  - 실제 절감은 빠른 길 통과율 × 465/s다.
  - 통과하지 못하는 반환: 새 연결의 첫 반환, sqlx `Transaction`을 쓴 반환, `raw_sql`을 쓴 반환, 취소된 반환.
  - 착지 뒤 `pg_census`에서 통과율을 잰다. 계산은 `1 − Δcalls(transaction_timestamp 지문) / Δacquires(전체)`다.
  - 착지 전 추정은 지금 census의 경로별 대여 중 트랜잭션 경로 비율로 한다. 이번에는 재지 않았다.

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

### 2.2 할 일 유무를 메모리로 판정 (r2)

`ChannelTurn`(`runner.rs:348-357`)에 `quiet: Option<QuietMark>`를 둔다.
- `QuietMark = { candidates: BTreeSet<u64>, generation: Option<u64>, at: tokio::time::Instant }`.
  - `candidates`: `admit`이 계산한 `latest`(미확정이면서 그 piece의 최신 시도인 serial, `runner.rs:445-458`)의 집합.
  - `generation`: sidecar activation.
  - `at`: tokio 시계라서 시험에서 `pause`·`advance`로 30초 갱신을 재현할 수 있다.

설정: 다음을 모두 만족한 턴의 끝에서만 표시한다.
- `tick`이 `Ok(Tick::Ran)`이었다. `receipts`를 읽었다(`Some`).
- `report.ready`·`report.waiting`·`report.recorded`가 모두 비었다.
- **(r2, P2-2) `tick`이 이미 읽은 `rows`의 모든 `attempts`에 열린 slot(`AttemptRow.result == None`,
  `o_piece_attempts.rs:87-94`)이 없다. 영수증이 있는 키도 포함한다.**
  - r1은 빈 `waiting`을 "열린 slot 없음"으로 읽었다. 그런데 `runner.rs:186-189`는 영수증 있는 키를 열린 slot
    검사(`:190-198`) 전에 건너뛴다.
  - grant(`o_piece_attempts.rs:216-231`) 뒤 만료 전에 같은 키에 영수증이 기록되면, 슬롯이 열린 채 `waiting`은 빈다.
    이때 표시를 세우면 그 슬롯의 `settle_expired`(`:272-286`)가 다음 갱신까지 밀린다.
  - `rows`는 이미 메모리에 있으므로 이 검사는 PG를 더 쓰지 않는다. `tick` 반환(`TickReport`)에
    `open_slots: bool` 하나를 더한다.
- 이번 턴 `admit`의 `resume_pending`·`adopt_uncertain` 호출이 0회였다. `Existing` 결과도 호출로 센다.

사용: `run`은 지금처럼 `writer.guard()`와 `admit`을 먼저 돈다. 할 일이 없으면 이 단계는 PG를 쓰지 않는다.
- 아래가 모두 참이면 `tick` 이후를 건너뛴다.
  - 이번 턴 `latest` 집합과 `generation`이 표시와 같다.
  - `admit`의 호출 수가 0이다.
  - `at`에서 `QUIET_REFRESH`(30초)가 지나지 않았다.
- 하나라도 다르면 표시를 지우고 전체 tick을 돈다.
- 30초는 시계 기준이 아니다. **다음에 실행되는 턴**에서 판정하는 기준이다. suspension·정지 중에는 턴이 돌지 않는다
  (`deliver.rs:371-379`). 그래서 실제 갱신은 턴이 다시 실행되는 첫 폴에서 일어난다.

기대: 할 일 없는 채널의 대여가 채널마다 초당 (2+3k)회에서, 실행되는 턴 기준 30초당 (2+3k)회로 준다.

표시가 맞는 이유: tick이 할 일을 만드는 입력은 네 가지다.
1. ledger의 미확정 latest와 sidecar 상태: 표시 키로 비교한다.
2. 이 채널의 PG admitted 행: 이 actor의 `admit`만 바꾼다(`o_piece_delivery::admit` 운영 호출자는 `admission.rs:302,369`).
   다른 writer가 바꾸는 경우는 2.3 마지막 행에서 다룬다.
3. 열린 slot의 만료: 열린 slot이 있으면 표시하지 않는다.
4. 진행 중 probe: `waiting`·`recorded`가 비어야 표시한다.

### 2.3 놓치면 안 되는 깨우기 경로 전수 (r2, P2-3 반영)

| 경로 | 실제로 바뀌는 것 | 표시와의 관계 |
|---|---|---|
| 부팅·actor 재시작·복구 | `writer/host.rs:729-744`가 시작마다 `io.repost()`로 새 훅을 만든다(`o_writer_host.rs:388-419`, run uuid도 새로) | 새 `ChannelTurn`은 `quiet = None`이라 첫 턴에 전체 tick을 돈다 |
| 새 원본이 미확정으로 끝남 | ledger에 새 serial(미확정) | `latest` 집합이 바뀌어 풀린다. 같은 턴의 `admit`에서 `classify`가 `Eligible`이면 `adopt_uncertain`(`runner.rs:499-512`)으로 들어가고, 호출 수 > 0으로도 풀린다 |
| PG 관리 원본 송신(`original_gate`, `runner.rs:521-550`) | sidecar에 `Intent`만 append한다. `AdmissionPending`은 아니다(`provenance.rs:153-174`) | 그 자체로는 할 일이 아니다. 송신이 미확정으로 끝나면 위 행으로 간다. 확정 송신이면 할 일이 없다 |
| 중단된 입원(crash·PG 실패로 `AdmissionPending`만 남음) | `log.state().pending()` | `resume_pending`(`admission.rs:323-346`)이 표시 검사 전에 돌고 호출 수 > 0으로 풀린다 |
| sidecar 쓰기 실패 후 다시 열기 | `self.log = None` → 새 activation(`runner.rs:374-390`) | `generation`이 달라져 풀린다 |
| Codex clear 뒤 같은 actor의 rescope(`writer/actor/fresh_resume.rs:38-80,113-122`) | selection·파생기를 바꾼다. ledger와 repost 훅은 그대로 둔다. rescope는 `ledger().unresolved().is_none()` 등 정지 조건에서만 돈다 | latest가 바뀐다는 보장은 없다. 다만 clear는 미확정 원본·admitted 행·slot을 만들지 않으므로 새 repost 일이 없다. 표시가 남는 것이 맞다. 남은 suspension이 있으면 턴 자체가 막힌다(`deliver.rs:372-375`) |
| 취소(turn cancel) | mailbox 토큰과 tombstone을 갱신한다(`src/services/discord/mailbox_stop.rs:27-35`). Codex `turn_aborted`는 새 요약 piece를 만들 수 있다(`writer/turn_summary.rs:283-296,349-354`). 기존 piece의 outcome은 바꾸지 않는다 | 새 요약 piece가 미확정으로 끝날 때만 latest가 바뀌어 풀린다. 확정 송신이면 할 일이 없으니 표시가 남는다 |
| 열린 grant의 TTL 만료(`GRANT_TTL` 180초) | 열린 slot이 있는 키 | 열린 slot이 하나라도 있으면(영수증 있는 키 포함) 표시를 만들지 않는다(2.2 r2 조건). 그래서 매 턴 `settle_expired`가 지금처럼 돈다 |
| 다른 노드·옛 incarnation이 같은 채널에 admit | PG만 바뀐다 | ownership gate가 채널당 writer 하나를 보장한다. 넘겨받으면 재시작 행으로 간다. 넘김 경합 창의 상한은 다음 실행 턴의 30초 갱신이다 |
| 정지·suspension·verified 채널 | `deliver.rs:371-379`, `publishing.rs:324-329` | 지금도 턴 자체를 부르지 않는다. 풀린 뒤 첫 실행 턴에서 30초 기준을 판정한다 |

r1에서 고친 서술:
- "clear는 대개 actor 재시작"은 철회한다. 같은 actor rescope 경로가 있다.
- "취소가 outcome을 `NotSent`/`Rejected`로 바꾼다"는 근거가 없어 철회한다.
- "PG 관리 원본 → `resume_pending`이 adopt"는 틀렸다. 새 원본은 `adopt_uncertain`으로 들어가고, `resume_pending`은 중단된 입원만 맡는다.

### 2.4 조각 2 변경·크기·시험·위험 (r2)

- 바뀌는 파일: `src/services/tui_o/repost/runner.rs`(613줄)에 아래를 넣는다(+40, 1,000줄 미만 유지).
  - 표시 필드·판정·설정.
  - `TickReport.open_slots`.
  - `admit`이 호출 수와 `latest` 집합을 돌려주도록 넓힌 반환형.
- 운영 코드는 +40 안팎이다.
- 선택 사항(별도 조각): `tick`에서 `receipts`를 먼저 읽고 영수증 붙은 키의 3쿼리를 건너뛴다.
  - 영수증 있는 키의 만료 grant를 정산하지 않는 의미 변화라서 이번에는 넣지 않는다.
- 수용 시험 1개 `quiet_channel_turn_borrows_nothing_until_work_returns` — 범주 ① #8468 RED→GREEN.
  - 같은 파일에서 P2-2 회귀도 함께 단언한다.
  - 계측: 대여 0회는 `Statements`로 증명할 수 없다. `Statements`는 세 repost 테이블의 SQL만 센다
    (`pg_statements_tests.rs:38-45`). 그래서 `pg_census` layer의 경로별 `acquires`로 잰다.
    - 풀에 `acquire_time_level(Debug)`를 건다. 근거는 `src/logging/pg_census.rs:249-258`, 도우미 꼴은 `:305-318`.
    - 경로는 `turn()`이 거는 `tui_o.repost` span이다(`runner.rs:571-576`).
    - `original()` 훅은 이 span 밖이다. 그래서 훅 자체의 `admitted_keys` 조회(`runner.rs:524`)는 턴 측정에 들어가지 않는다.
    - 단계마다 census 스냅샷 차이로 센다.
  - 준비: 실제 `original` 훅으로 원본을 보낸다. 그러면 sidecar에 `Intent`가 남는다. 그 뒤 ledger에 미확정 결과를 기록한다.
    ledger에 piece만 넣으면 `NoIntent`로 분류되어 입원하지 않는다(`admission.rs:60-105`).
  - 단계:
    1. 턴 1: 입원(`admitted_keys`에 키) 확인 → 영수증을 기록한다.
    2. 턴 2: 전체 tick이 돌고 표시가 선다. 시험 전용 `is_quiet()`로 단언한다.
    3. 턴 3·4: `acquires == 0`. 변경 전에는 > 0이라 RED다.
    4. 확정 송신된 요약 piece를 ledger에 더한다. 취소·clear처럼 latest가 그대로인 변화다. 턴 5: `acquires == 0`, 표시 유지.
    5. `tokio::time::advance(31s)` 뒤 턴 6: `acquires > 0`(30초 갱신), 다시 표시.
    6. 같은 키에 grant를 열고 영수증만 있는 상태를 만든다. 턴 7·8: 매 턴 `acquires > 0`, 표시 없음. P2-2 회귀다.
       r1 판정이면 턴 8이 0이라 RED다.
    7. grant를 닫고 표시를 다시 세운다. 그다음 실제 `original` 훅으로 새 원본을 미확정으로 남긴다.
       턴 9: `acquires > 0`, 그 키 admitted.
    8. 같은 runner·ledger로 새 `ChannelTurn`을 만든다(재시작). 첫 턴: `acquires > 0`.
  - 시험 파일: `runner_tests.rs` 옆에 새 `quiet_turn_pg_tests.rs`(+120)를 둔다. 큰 파일은 키우지 않는다.
  - 기존 `runner_tests.rs`·`backlog_tests.rs`·`writer_activation_tests.rs`(재시작·sidecar 재개, 범주 ②)는 GREEN이어야 한다.
- 위험:
  1. 표시 조건을 빠뜨리면 repost가 다음 실행 턴 기준 최대 30초 늦어진다. 유실은 아니다.
     미확정 원본은 ledger와 sidecar에 남는다.
  2. PG를 사람이 직접 고치면(admit 행 수동 삽입) 다음 실행 턴의 30초 갱신에서 반영된다.
  3. 관측 경로라서 중복 송신 불변식(grant CAS, `o_piece_attempts.rs:169`)에 닿지 않는다.

## 3. 상태 차트

- `docs/statecharts/tui-o-writer/WriterIdle.tla`는 1초 poll·wake·timer를 다룬다(`writer-idle.report.md`).
  - repost turn은 변수로 없다(`grep -i repost`가 0건).
- `WriterRestartEndRepost.cfg`(`expected.tsv:2396`)는 POST→crash→두 번째 POST 중복 경계를 다룬다.
  - turn을 깨우는 경로나 PG 재조회 간격은 가정하지 않는다.
- 결론: repost 깨우기 경로·PG 재조회 간격을 다루는 기존 모델은 없다(Sol 리뷰도 같은 판정). 새 모델도 만들지 않는다.
  - 사유 1: 바뀌는 상태는 한 actor 안의 지역 표시 하나다. 이 변경은 같은 poll 안의 관측 단계를 건너뛰는 것이다.
  - 사유 2: 깨우기 근거는 같은 턴 앞부분(`admit`)의 동기 계산이거나 새 `ChannelTurn` 생성이다. clear·취소는 표시 입력을 바꾸지 않는다(2.3).
  - 사유 3: 남는 비동기 경로(다른 writer의 admit)는 다음 실행 턴의 30초 갱신이 막는다. 열린 slot 만료는 표시 금지로 막는다.
  - 2.4 시험이 이 경로들을 단계별로 단언한다.
- 바뀌는 가정: 없다. 확인 차원에서 `WriterIdleFixed.cfg`·`WriterRestartEndRepost.cfg`의 기대
  (`expected.tsv:2364,2396`)가 그대로인지 착지 묶음의 TLC smoke에서 본다.
- 조각 1(PG 층)은 상태 차트와 관계가 없다.

## 4. 결정 대기와 순서

1. 조각 2부터 착수하기를 권한다. 외부 의존이 없고 운영 코드 +40이다.
2. 조각 1은 sqlx 포크 저장소 생성(외부 게시) 승인이 필요하다. 승인 뒤 순서:
   1. 포크를 만든다(7크레이트, 1.6).
   2. GCP에서 `cargo tree -i sqlx-core`로 출처가 하나인지 본다.
   3. `check --workspace --lib --tests`를 돈다.
   4. 표적 `test -p agentdesk --lib pool_return`을 돈다.
   - 상위 sqlx에 같은 API가 있으면 포크 대신 버전을 올린다.
   - 승인이 나지 않으면 지금 SQL을 유지한다. 포크 없는 판정(B)은 1.4대로 안전하지 않거나 이득이 없다.
3. 두 조각 모두 배포 뒤 `/api/health/detail`의 `pg_census`로 효과를 잰다.
   - 볼 값: `transaction_timestamp` 지문의 Δcalls와 전체 Δacquires(조각 1 통과율, 1.9), `tui_o.repost`의 Δacquires.
