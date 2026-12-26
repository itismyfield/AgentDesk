<!-- doc-path-refs: removed src/services/discord/router/herdr_consent/admission_tests.rs -->
<!-- doc-path-refs: removed src/services/discord/relay_recovery.rs -->
<!-- doc-path-refs: removed src/services/auto_queue/cleanup_tasks_pg_tests.rs -->
<!-- doc-path-refs: removed src/services/discord/session_relay_sink/idle_jsonl.rs -->
# #8588 루트 lib 시험 → 상위 시험 크레이트 이동: 무게 순 조각표

Refs #8588 · 설계 3판(d-8588-3) 후속 · 기준 트리 `origin/main` = `2240535c50` · 문서만(코드 변경 0)

## 0. 결론

- 루트 `agentdesk` lib-test가 장착하는 시험은 **5,213개, 시험 줄 422,937줄**이다(정적 계수, §1 방법). 함께 컴파일되는 루트 비시험 줄은 179,513줄이다.
- CI Main의 `largest_hwm_process`(rustc agentdesk test)는 **13.7 GiB**(`59a4a5d657`)다. 10 GiB 미만으로 가려면 **3.7 GiB**를 더 줄여야 한다. memcgu 기울기 0.0146275 GiB/천 줄(설계 3판 부록 D)로 환산하면 약 **253k줄**을 옮겨야 한다(추정). 이는 루트 시험 줄의 60%다.
- 무게 상위 8개 모듈(§1 표 1~8위)의 합이 254k줄로 추정 3.72 GiB에 해당한다. 상위 15개를 모두 옮기면 315k줄(추정 −4.61 GiB, 남는 값 ≈9.1 GiB)이다. 이것은 필요한 규모를 보이는 수치이고 이동 순서가 아니다. 이동은 정리 착지 뒤 CI HWM이 10 GiB 이상일 때만 한다. 순서는 O=0 후보부터, 그다음 M/O 내림차순이다(§3.1 관문 G0). 현재 트리 추정으로는 §3.3의 19번 후보 부근에서 3.7 GiB에 닿는다.
- 상위 15개 모두 **가시성 변경이 필요하다**(§2). 루트의 `services`·`server`가 비공개 모듈이기 때문이다(`src/lib.rs:134`, `src/lib.rs:141`). 외부 크레이트는 루트 항목을 `test-support` 개방 없이 하나도 볼 수 없다. 개방 없이 옮길 수 있는 것은 하위 크레이트 공개 API만 쓰는 시험 파일뿐이다. 그 하한은 67개 파일, 9.7k줄, 시험 114개다(§2.3).
- 상위 시험 크레이트는 아직 없다(workspace 멤버 6개는 모두 하위, `Cargo.toml:9`). §2.1에서 신설 위치와 장착 방식을 제안한다. 첫 조각은 설계 3판대로 공통 배선과 `scenario_census_e2e`(개방 0)다. relay harness(`relay_e2e`)는 14개 영역 55개 사용자 파일이 모두 떠난 뒤에만 옮긴다(§3.4).
- GCP 실측(§5): `agentdesk` lib-test 단위 **381.8 s**, rustc 최대 RSS **15.79 GiB**(incremental·jobs 기본값이라 CI 13.7 GiB와 조건이 다르다. 판정은 CI로만 한다).

## 1. 무게 순위 (상위 15)

**방법.** `/tmp`의 일회성 스크립트로 `src/lib.rs`에서 `mod`와 `#[path]`를 따라 루트 lib이 실제로 장착하는 파일 1,497개를 셌다. 하위 크레이트가 장착하는 `src/` 파일은 제외했다.
- **시험 수**: `#[test]`, `#[tokio::test]`, `#[sqlx::test]`, `#[test_case]` 속성 줄 수.
- **시험 줄**: `#[cfg(test)]`(또는 `all(test, …)`) 장착 아래 파일 전체의 줄과, 비시험 파일 안 `#[cfg(test)] mod x { … }` 블록의 줄을 더했다.

모듈 키는 `src/services/discord/<영역>`처럼 디렉터리 단위다. DL·KE·KRX test host가 `#[path]`로 끌어온 파일은 **실제 파일 위치**의 영역에 넣었다(예: `dl_turn_bridge_test_host.rs` → `turn_bridge`). 교차 확인으로 `rust_test_sources.py inventory --platform linux`의 루트 시험 5,249개와 대조했고, 차이는 0.7%다(인라인 모듈 안 `#[path]` 해석 차이).

**예상 HWM 감소**는 `s × M`이다. `s`는 0.0146275 GiB/천 줄(memcgu `jobs=1` 실측 기울기), `M`은 시험 줄이다. 모든 값은 **추정**이다. 최근 CI 관측 "시험 약 20% 축소로 −1.4 GiB"(약 100k줄 상당)도 천 줄당 약 0.014 GiB로 같은 크기다. **컴파일 시간 몫**은 GCP `i8588-plan-tm` 실측(§5)의 `agentdesk` lib-test 단위 시간 381.8 s를 그 단위가 컴파일하는 전체 줄(시험 422,937 + 비시험 179,513 = 602,450)에 대한 모듈 시험 줄 비율로 나눈 값이다(**추정**). 단계별·모듈별 분해는 `-Zself-profile` 금지로 얻지 않았고, timings의 `sections`도 이 단위에는 비어 있다. 상위 15개 합은 ≈200 s(단위 시간의 52%)다.

| # | 모듈 | 시험 수 | 시험 줄 | 비중 | 루트 비시험 줄 | 예상 HWM 감소(추정) | 누적(추정) | 컴파일 시간 몫 |
|--:|---|--:|--:|--:|--:|--:|--:|--:|
| 1 | `services/discord/router` | 550 | 67,001 | 15.8% | 28,487 | 0.98 GiB | 0.98 | ≈42.5 s |
| 2 | `services/discord/tui_prompt_relay` | 483 | 43,401 | 10.3% | 13,799 | 0.63 | 1.61 | ≈27.5 s |
| 3 | `server/routes` | 345 | 31,705 | 7.5% | 33,512 | 0.46 | 2.07 | ≈20.1 s |
| 4 | `services/discord/health` | 325 | 27,199 | 6.4% | 25,082 | 0.40 | 2.47 | ≈17.2 s |
| 5 | `services/discord/commands` | 260 | 23,122 | 5.5% | 13,667 | 0.34 | 2.81 | ≈14.7 s |
| 6 | `services/discord/runtime_bootstrap` | 340 | 21,867 | 5.2% | 8,004 | 0.32 | 3.13 | ≈13.9 s |
| 7 | `services/discord/turn_bridge` (DL host) | 272 | 20,938 | 5.0% | 0 | 0.31 | 3.43 | ≈13.3 s |
| 8 | `services/discord` 직속 파일 | 353 | 19,272 | 4.6% | 14,543 | 0.28 | **3.72** | ≈12.2 s |
| 9 | `services/discord/turn_presence` (DL host) | 135 | 11,942 | 2.8% | 0 | 0.17 | 3.89 | ≈7.6 s |
| 10 | `services/discord/catch_up` | 194 | 11,000 | 2.6% | 3,477 | 0.16 | 4.05 | ≈7.0 s |
| 11 | `services/discord/session_relay_sink` | 101 | 8,435 | 2.0% | 4,190 | 0.12 | 4.17 | ≈5.3 s |
| 12 | `services/discord/turn_finalizer` (DL host) | 66 | 7,942 | 1.9% | 0 | 0.12 | 4.29 | ≈5.0 s |
| 13 | `services/discord/herdr_terminate` (DL host) | 88 | 7,471 | 1.8% | 0 | 0.11 | 4.40 | ≈4.7 s |
| 14 | `services/discord/queue_io` (DL host) | 101 | 7,426 | 1.8% | 0 | 0.11 | 4.51 | ≈4.7 s |
| 15 | `services/auto_queue` (KE host) | 51 | 6,255 | 1.5% | 0 | 0.09 | 4.60 | ≈4.0 s |

- 16위 이하: `discord/recovery_engine` 5,350줄, `relay_recovery` 5,302줄, `tmux_watcher` 5,292줄, `routines` 4,918줄, `db/auto_queue` 4,598줄 등이다.
- 기울기의 한계: 기울기는 `jobs=1`, 기본 CGU에서 가린 줄로 잰 값이다. CI의 13.7 GiB는 CI 설정으로 잰 값이다. 선형성은 조각마다 실측으로 갱신한다(설계 3판 부록 D "계획값").

## 2. 옮길 때 막히는 것

### 2.1 상위 시험 크레이트 구조 제안 (신설)

- **위치.** 기존 하위 크레이트와 같은 방식을 쓴다(예: `crates/adk-discord/Cargo.toml`의 `[lib] path`가 `src/adk_discord_lib.rs`를 가리킨다). 영역마다 `crates/adk-upper-<영역>`을 만들고 lib 루트 파일은 기존 하위 크레이트처럼 `src/` 바로 아래에 영역 이름으로 새로 만든다.
  - `[dev-dependencies] agentdesk = { path = "../..", features = ["test-support"] }`로만 루트를 본다(설계 3판 부록 C).
  - 루트에는 `test-support` 기능이 이미 있다(`Cargo.toml:42`).
- **장착 방식.** 시험 파일은 **제자리에 두고** 상위 lib의 host 모듈이 `#[path]`로 장착한다. 기존 DL host와 같은 방식이다(`src/services/discord/dl_turn_bridge_test_host.rs:3-9`).
  - host가 원래 모듈 경로를 인라인 `mod services { mod discord { … } }`로 재현하면 시험 ID의 전체 이름이 유지된다. 그러면 바뀌는 것은 binary-id(`agentdesk` → `adk-upper-<영역>`)뿐이다. 이렇게 해야 §4의 ID 대조가 binary 열 하나의 역적용으로 끝난다.
  - 인라인 `#[cfg(test)] mod tests { … }`는 먼저 같은 디렉터리의 파일로 빼내는 동일성 이동을 거친다.
- **초기화.** 각 상위 시험 실행 파일에 기존 `TEST_PROCESS_INIT`/`test_process`를 한 번 장착한다(`src/adk_engine_lib.rs`).
- **묶음 단위.** 공유 시험 harness가 있으므로 크레이트 경계를 모듈 경계에 맞추지 않는다.
  - harness는 `tui_prompt_relay/relay_e2e`(19,126줄, 장착 `src/services/discord/tui_prompt_relay.rs`의 `mod relay_e2e`)다. 사용자는 14개 영역 55개 파일이다. 전수 목록과 이동 관문은 §3.4에 있다.
  - **권고:** `adk-upper-relay` 하나에 relay harness를 쓰는 discord 영역을 모은다. 이 크레이트 자체의 HWM이 10 GiB에 가까워지면 harness를 `adk-upper-harness` lib(비 `cfg(test)`)로 떼어 나눈다. `server/routes`는 `adk-upper-routes`로 따로 둔다.
  - harness를 쓰는 시험이 루트에 하나라도 남아 있는 동안 harness는 루트에 두고 `any(test, feature = "test-support")`로 연다. 이때 harness 줄은 이득에서 빼고(설계 3판 2단계), 마지막 사용자가 떠날 때 harness도 옮긴다.

### 2.2 모듈별 장애와 판정

**열 정의**(정적 계수이므로 상한·추정이다):
- **`super::` 참조**: 시험 줄 안 `super::` 출현 수. 시험이 부모 루트 모듈의 비공개 항목을 읽는 경로다. `use super::*`가 섞여 있어 고유 항목 수는 컴파일러로만 확정된다.
- **루트 항목**: 시험 줄의 `crate::…` 경로 가운데 루트 정의 항목으로 해석된 고유 항목 수와 가시성 분포. 하위 크레이트 재수출(`pub(crate) use adk_*::…`)로 해석된 경로는 제외했다. 그런 경로는 상위에서 `adk_*` 공개 API로 닿는다.
- **제품 쪽 `cfg(test)`**: 시험이 아닌 파일의 `#[cfg(test)]`·`#[cfg(all(test, …))]` 항목(재수출, 훅, 시험 전용 필드·함수) 수. 상위에서 보려면 `any(test, feature = "test-support")`로 바꿔야 한다.

**공통 근거**:
- 루트 최상위 `mod services;`·`mod server;`·`mod bootstrap;`·`mod cli;`·`mod launch;`가 비공개다(`src/lib.rs:88-89`, `:119`, `:134`, `:141`). 그래서 **어떤 루트 항목이든 상위에서 쓰려면 모듈 사슬부터 `test-support` 뒤에서 열어야 한다.**
- 운영 가시성을 바꾸지 않는 개방 방식은 저장소에 선례가 있다.
  - 이중 선언: `#[cfg(any(test, feature = "test-support"))] pub …` / `#[cfg(not(…))] pub(crate) …`(`src/db/o_piece_delivery.rs:252-255`).
  - 기능 뒤 재수출(`src/lib.rs:143-144`).
- 도구도 이미 있다. 개방 집합은 `scripts/crate_split/vistool.py`(컴파일러 기반 shadow 개방)로 확정한다. `cfg(test)` 치환은 `scripts/crate_split/test_support_codemod.py`로 하고 `test_support_verify.py`로 검증한다. 검증된 치환 줄은 설계 3판 부록 D에 따라 조각의 비시험 줄 계산에서 제외한다.

| # | 모듈 | `super::` | 루트 항목(가시성) | 제품 `cfg(test)` | 판정 | 근거 file:line |
|--:|---|--:|---|--:|---|---|
| 1 | router | 391 | 51 (pub(in discord) 19, pub(crate) 15, private 5, pub(super) 5, pub(in router) 3, pub 4) | 184 | 가시성 변경 필요 | `super`: `src/services/discord/router/herdr_consent/admission_tests.rs:1` · 시험 전용 재수출: `src/services/discord/router/mod.rs:20-21` · 교차 시험 모듈: `src/services/discord/tui_prompt_relay.rs`(relay_e2e) |
| 2 | tui_prompt_relay | 487 | 23 (pub(in discord) 9, private 3, pub(super) 3, …) | 104 | 가시성 변경 필요. 단, `src/services/discord/tui_prompt_relay/tests/scenario_census_e2e.rs`는 이동만 가능 | `super`: `src/services/discord/tui_prompt_relay/scheduled_prompt_tests.rs:4` · 제품 cfg(test): `src/services/discord/tui_prompt_relay/hook_observer.rs:1` · census는 `adk_runtime`·`adk_discord` 재수출만 사용: `src/services/discord/tui_prompt_relay/tests/scenario_census_e2e.rs:15-23,51`(→ `src/services/mod.rs:9,104,130`, `src/services/discord/mod.rs:153`) |
| 3 | server/routes | 208 | 15 (pub(crate) 8, private 3, pub 3, pub(super) 1) | 47 | 가시성 변경 필요 | `super`: `src/server/routes/mod.rs:277` · 루트 항목: `src/server/routes/mod.rs:106`(`HealthRegistry`) · 제품 cfg(test): `src/server/routes/mod.rs:8-9`(`DELIVERY_PROBE_FOR_TEST`) |
| 4 | health | 257 | 26 (pub(in discord) 9, pub(crate) 7, private 4, …) | 166 | 가시성 변경 필요 + 훅 동등성 점검 | 공유 health 시작: `src/services/discord/health/headless_turn.rs`; 이전 DM 전용 시험은 #8813에서 퇴역 · 시험 전용 thread_local: `src/services/discord/health/boot_hold.rs:10-11` · 교차 시험 모듈: `src/services/discord/relay_recovery.rs`의 `mod tests` |
| 5 | commands | 174 | 21 (pub(in discord) 7, pub(super) 6, pub(crate) 5, …) | 45 | 가시성 변경 필요 | `super`: `src/services/discord/commands/mod.rs:109` · 시험 재수출: `src/services/discord/commands/mod.rs:22-23` · 교차 시험 모듈: `src/services/discord/commands/control.rs:212` |
| 6 | runtime_bootstrap | 159 | 15 (pub(in discord) 6, pub(crate) 3, pub(super) 3, …) | 40 | 가시성 변경 필요 | `super`: `src/services/discord/runtime_bootstrap/framework_setup.rs`(`slash_command_registration_tests`) · 루트 항목: `src/bootstrap.rs`(`prepare_dcserver_boot`, pub(crate)) · 시험 장착: `src/services/discord/runtime_bootstrap/gateway_handback_breaker.rs:19-20` |
| 7 | turn_bridge (DL host) | 24 | 19 (pub(in discord) 6, pub(crate) 4, private 3, pub(super) 3, pub 3) | 0 | 가시성 변경 필요(루트 항목만, 제품 cfg(test) 0) | host: `src/services/discord/dl_turn_bridge_test_host.rs:1` · 비공개 test host 참조: `src/lib.rs:282`(`ke_engine_test_host`) |
| 8 | discord 직속 | 205 | 16 (pub(crate) 9, pub(in discord) 3, private 2, …) | 199 | 가시성 변경 필요 | `super`: [삭제된 검증 초기화 시험](https://github.com/itismyfield/AgentDesk/blob/3ff3cd9e3c346ed1bbde46b285a226433c966f71/src/services/discord/admin_host_guard_verified_reset_tests.rs#L1) · 제품 cfg(test): `src/services/discord/mod.rs:2-3` · 시험 모듈: `src/services/discord/admin_host_guard.rs` |
| 9 | turn_presence (DL host) | 13 | 9 (pub(in discord) 4, pub(crate) 2, pub 2, private 1) | 0 | 가시성 변경 필요(소량) | `super`: [T3 이전 receipt tests](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/turn_presence/activity/unbound/receipt_tests.rs#L2) · 교차 시험 모듈: `src/services/discord/commands/control.rs:212` |
| 10 | catch_up | 145 | 6 (pub(super) 3, pub(crate) 1, …) | 4 | 가시성 변경 필요 + 훅 동등성 점검 | `super`: `src/services/discord/catch_up/checkpoint_retention.rs` (삭제됨) · pub(super) 항목: `src/services/discord/catch_up/frontier_evidence.rs:9` · 제품 경로의 시험 훅: `src/services/discord/catch_up/consumed_commands.rs:132-133`(`test_gate::pause`) |
| 11 | session_relay_sink | 124 | 5 (pub(in discord) 2, pub(crate) 2, pub 1) | 19 | 가시성 변경 필요 | `src/services/discord/session_relay_sink/idle_jsonl.rs`의 `source_identity_tests` · 임대 조회 시험은 제품 경로 `idle_jsonl_prepare_dedup_shared`를 사용 |
| 12 | `services/discord/turn_finalizer` (DL host) | 66 | 7,942 | 1.9% | 0 | 0.12 | 4.29 | ≈5.0 s |
| 13 | herdr_terminate (DL host) | 19 | 8 (private 2, pub(crate) 2, pub(in discord) 2, …) | 0 | 가시성 변경 필요(소량) | 비공개 host: `src/lib.rs:272`(`krx_session_host_tests`) · pub(super): `src/services/discord/admin_host_guard.rs:97` |
| 14 | queue_io (DL host) | 7 | 9 (pub(crate) 3, pub(in discord) 3, pub 2, private 1) | 0 | 가시성 변경 필요(소량) | 항목: `src/services/discord/agent_handoff.rs:507`(`start_agent_handoff_turn`) · `super`: [T3 이전 custody tests](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/queue_io/input_owner/claude_handoff/tests/custody_tests.rs#L3) |
| 15 | auto_queue (KE host) | 4 | 3 (private 1, pub(crate) 1, pub 1) | 0 | 가시성 변경 필요(최소) | 비공개 host: `src/lib.rs:276`(`ke_assembly_test_host`) · `super`: `src/services/auto_queue/cleanup_tasks_pg_tests.rs:5` |

**표 읽는 법:**
- **루트 항목**에 다른 영역의 **시험 모듈**이 섞여 있다(예: `relay_e2e`, `admin_host_guard::tests`, `ke_engine_test_host`). 이는 비공개 `cfg(test)` 헬퍼 의존이다. 그 헬퍼를 함께 옮기거나 `test-support` 뒤에서 루트에 남겨 열어야 한다(§2.1 harness 규칙).
- **"훅 동등성 점검"**: 제품 경로 안의 `cfg(test)` 분기(예: `consumed_commands.rs:132` `test_gate::pause`, 설계 3판 부록 C의 `watchdog` 대기 상수·`busy_inject::listed()`)는 `(test=0, feature=1)`에서 종전 `(1,0)`과 같은 분기를 타야 한다. 운영 `(0,0)`은 바뀌지 않아야 한다. 동등성을 보이지 못하는 묶음은 루트에 남긴다.
- **DL·KE host 영역(7, 9, 12~15)**은 제품 `cfg(test)`가 0이고 `super::`가 적다. 따라서 개방 수 `O`가 작다. 같은 `M`이면 이쪽이 조각당 이득이 크다.

### 2.3 이동만 가능한 파일(개방 0)의 하한

시험 파일 전체가 `super::` 0, 루트 정의 항목 0, 미해석 경로 0인 경우만 셌다. 모두 67개 파일, 9,703줄, 시험 114개(추정 −0.14 GiB)다. `use crate::{…}` 중괄호 import는 보수적으로 미해석 처리했으므로 하한이다(`scenario_census_e2e`도 그래서 여기서 빠졌다. 수작업 확인으로는 개방 0이다).

| 모듈 | 파일 | 줄 | 시험 |
|---|--:|--:|--:|
| `db/server_campaigns` | 1 | 1,473 | 13 |
| `services/krx_db_b_tests` | 4 | 1,184 | 31 |
| `db/auto_queue` | 1 | 953 | 12 |
| `db/replay_disposition_tests` | 2 | 634 | 6 |
| `services/session_host/herdr` | 1 | 481 | 1 |
| `server/database_fixture_invariant_tests` | 1 | 452 | 8 |
| `engine/ops` | 2 | 420 | 5 |
| 그 밖 18개 모듈 | 55 | 4,106 | 38 |

이 묶음만으로는 목표에 크게 못 미친다(0.14/3.7 GiB). 그래도 설계 3판 순서 규칙(M>0, O=0부터)에 따라 S0b 직후, 모든 O>0 후보보다 먼저 옮긴다(§3.3 2행).

## 3. 조각표

### 3.1 선행 관문 G0 — 정리 착지 뒤에만 이동한다

설계 3판 착지 순서 1~2항을 그대로 따른다. 아래 3.3의 표는 **확정 순서가 아니다.** 현재 트리(`2240535c50`)에서 센 **후보 목록**이다.

1. **#8463 정리 착지 확인.** `git merge-base --is-ancestor "$P" origin/main`으로 정리가 착지한 SHA `P`가 main에 있는지 확인한다.
2. **CI 측정.** `P`의 main CI `runner-memory`에서 루트 `largest_hwm_process`를 읽는다(§5-1).
   - **10 GiB 미만이면 이동은 0건이고 이 계획은 닫는다.**
   - 10 GiB 이상이면 3으로 간다.
3. **재계수.** `P`에서 설계 3판 부록 D의 재계수로 후보마다 M, O, M/O를 다시 센다.
   - 정적 장착 추적과 dep-info로 M을 센다.
   - `vistool.py` shadow 실행으로 O를 확정한다(세 플랫폼 고유 선언 수).
   - 아래 표의 M·O는 이 재계수로 **대체된다.**
4. **순서 규칙**(설계 3판 2항):
   - M>0, O=0 후보를 먼저 둔다.
   - 그다음은 M/O 내림차순, 동률이면 큰 M부터다.
   - 루트에 계속 장착되는 helper 줄과 앞 조각에서 이미 빠진 줄은 M에서 뺀다.
   - O=0 후보를 O>0 후보 뒤에 두지 않는다.
5. **착지마다 반복.** 각 이동 착지 SHA에서 루트와 도입한 상위 패키지를 각각 잰다. 남은 후보의 순위를 다시 세고, 모두 10 GiB 미만이면 멈춘다.

### 3.2 공통 규칙

- 조각당 비시험 변경은 400줄 이하다. 세는 방법은 설계 3판 부록 D "조각 크기"를 따른다.
  - 동일성 이동, 시험 전용 구간, `test_support_verify.py`로 검증한 cfg 치환은 제외한다.
  - 새 접근자·이중 선언·재수출·Cargo·CI 변경은 센다.
  - 이동 줄은 리뷰에서 동일성만 본다.
- 비시험 예상 줄은 개방 항목당 약 4줄(이중 선언)에 host·manifest 약 40줄을 더한 추정이다. O 추정값이 약 90을 넘는 후보는 하위 디렉터리 단위로 나눈다. 나눈 조각마다 파일 목록, M, O, 비시험 줄, 예상 감소를 G0-3 재계수 시점에 따로 적는다.
- 예상 HWM 감소는 `s × M`(s = 0.0146275 GiB/천 줄, **추정**)이다. 착지 실측 두 점으로 `s`를 갱신한다.

### 3.3 후보 목록 (현재 트리 추정, G0에서 재계수)

**값의 출처:**
- O 추정 = §2.2의 루트 항목 수 + ⌈`super::` 참조 수 / 3⌉. 컴파일러 확정 전의 상한 쪽 추정이다.
- **H**(relay harness 사용자)는 3.4의 harness 규칙을 받는다.
- 첫 H 후보 앞에는 harness 개방 조각 **H0**가 온다(시험 이동 없음, 루트 잔류 개방). 사용자가 참조하는 harness 경로는 정적 계수로 고유 11개다. 여러 줄 import를 감안해 O는 11~40, 비시험 줄은 60~200으로 본다.
- tui_prompt_relay의 M은 census(S0b, 428줄)와 harness(19,126줄)를 뺀 값이다.

| 순 | 후보 | M(시험 줄) | O 추정 | M/O | H | 예상 감소(추정) | 누적(추정) | 예상 비시험 줄·분할 |
|--:|---|--:|--:|--:|:-:|--:|--:|---|
| — | **S0a** CI 생산·소비 배선(설계 3판 3단계·부록 B, §5-1 증거 형식 포함) | 0 | — | — | | 0 | 0 | 250~400 |
| 1 | **S0b** `adk-upper-relay` 골격 + `scenario_census_e2e` + `TEST_PROCESS_INIT` | 428 | 0 | ∞ | | 0.01 | 0.01 | 60~140 |
| 2 | **O=0 잔여** 67개 파일(§2.3; 크레이트별 1~2조각) | 9,703 | 0 | ∞ | | 0.14 | 0.15 | 크레이트당 40~120 |
| 3 | turn_finalizer (DL host) | 7,942 | 3 | 2,647 | | 0.12 | 0.26 | 60~100 |
| 4 | auto_queue (KE host) | 6,255 | 5 | 1,251 | | 0.09 | 0.36 | 60~100 |
| — | **H0** harness `relay_e2e` 개방(루트 잔류) | 0 | 11~40 | — | | 0 | 0.36 | 60~200 |
| 5 | turn_presence (DL host) | 11,942 | 14 | 853 | H | 0.17 | 0.53 | 80~120 |
| 6 | turn_bridge (DL host) | 20,938 | 27 | 775 | H | 0.31 | 0.84 | 120~200 |
| 7 | db/auto_queue | 4,598 | 7 | 657 | | 0.07 | 0.90 | 60~100 |
| 8 | queue_io (DL host) | 7,426 | 12 | 619 | H | 0.11 | 1.01 | 80~100 |
| 9 | recovery_engine (DL host) | 5,350 | 9 | 594 | H | 0.08 | 1.09 | 60~100 |
| 10 | tmux_watcher (DL host) | 5,292 | 10 | 529 | H | 0.08 | 1.17 | 60~100 |
| 11 | herdr_terminate (DL host) | 7,471 | 15 | 498 | H | 0.11 | 1.28 | 80~120 |
| 12 | `services/discord/turn_finalizer` (DL host) | 66 | 7,942 | 1.9% | 0 | 0.12 | 4.29 | ≈5.0 s |
| 13 | server/routes (`adk-upper-routes` 신설) | 31,705 | 85 | 373 | | 0.46 | 1.81 | 2분할 × 200~300 |
| 14 | router | 67,001 | 182 | 368 | H | 0.98 | 2.79 | 4분할(`message_handler`·`intake_gate`·`intake_dispatch`·그 밖) × 200~350 |
| 15 | runtime_bootstrap | 21,867 | 68 | 322 | H | 0.32 | 3.11 | 200~350 |
| 16 | commands | 23,122 | 79 | 293 | H | 0.34 | 3.45 | 250~400 |
| 17 | health(+부록 C 훅 동등성) | 27,199 | 112 | 243 | H | 0.40 | 3.85 | 2분할 × 250~350 |
| 18 | watchers | 1,845 | 8 | 231 | H | 0.03 | 3.88 | 60~80 |
| 19 | discord 직속 | 19,272 | 85 | 227 | H | 0.28 | 4.16 | 2분할 × 200~300 |
| 20 | catch_up(+`test_gate` 훅 동등성) | 11,000 | 55 | 200 | | 0.16 | 4.32 | 150~250 |
| 21 | session_relay_sink | 8,435 | 47 | 179 | H | 0.12 | 4.44 | 150~250 |
| 22 | tui_prompt_relay(census·harness 제외) | 23,847 | 186 | 128 | H | 0.35 | 4.79 | 3분할 × 200~350 |
| 23 | relay_recovery | 5,302 | 65 | 82 | | 0.08 | 4.87 | 200~300 |
| 끝 | **HZ** harness `relay_e2e` 이동 + H0 개방 철회(3.4 관문 뒤) | 19,126 | 0(철회) | — | | 0.28 | 5.15 | 60~150 |

- §2.3의 O=0 파일 가운데 약 0.8k줄은 routes·session_relay_sink·discord 직속·router·recovery_engine 안에 있다. 그 줄은 2행에서 이미 옮기므로 G0 재계수 때 해당 후보의 M에서 뺀다.
- 추정으로는 19번 후보 부근(누적 3.85~4.16)에서 CI 13.7 GiB 기준 3.7 GiB 감소에 닿는다. 다만 실제 멈춤 지점은 착지마다의 CI 실측으로 정한다.
- 추정 M/O 순서상 harness 사용자가 아닌 후보가 앞에 많다. 따라서 H0 비용은 첫 H 후보(5번)에서 한 번 치른다. HZ 전까지 harness 19,126줄은 루트에 남으므로 이득에 넣지 않는다.

### 3.4 harness `relay_e2e` 관문

- **현재 사용자 전수**(`grep -rlE 'relay_e2e\b' src --include=*.rs`에서 harness 자신 `tui_prompt_relay/relay_e2e/` 제외): 55개 파일, 14개 영역이다.
  - router 19
  - commands 9
  - runtime_bootstrap 5
  - turn_presence 5
  - health 4(`health/test_support.rs` 포함)
  - turn_bridge 2
  - herdr_terminate 2
  - tui_prompt_relay 2(장착점 `src/services/discord/tui_prompt_relay.rs`의 `mod relay_e2e` 제외 시 1)
  - discord 직속 2(`admin_host_guard_tests.rs`, 장착 파일 `tui_prompt_relay.rs`)
  - queue_io 1, recovery_engine 1, session_relay_sink 1, tmux_watcher 1, watchers 1
  - 이 목록은 §2.1 초판의 8개 영역보다 넓다. 초판은 4단계 디렉터리 집계에서 queue_io·recovery_engine·session_relay_sink·tmux_watcher·watchers·discord 직속을 빠뜨렸다.
- **HZ 착수 조건.** 같은 grep과 HZ 직전 SHA의 `cargo check -p agentdesk --lib --tests`(harness 장착을 끊은 초안)로 확인한다. 루트에 남은 사용자가 **0**이고 컴파일 오류가 **0**이어야 한다. 하나라도 남으면 그 사용자 파일을 HZ 앞의 조각으로 먼저 옮긴다. 옮길 수 없으면 harness를 루트에 두고 HZ를 취소한다(이득 0으로 기록).
- **H 후보 일부만 옮긴 채 멈춘 경우**에도 harness는 루트에 남는다. 따라서 harness 19,126줄은 HZ 전까지 어떤 누적 추정에도 넣지 않는다.

**판정과 중단:**
- 각 착지 SHA에서 루트 HWM < 10 GiB이고 도입한 상위 크레이트 각각도 < 10 GiB이면 그 지점에서 **이동을 멈춘다**(설계 3판 DoD 1행).
- 상위 크레이트(`adk-upper-relay`) 자신의 HWM이 한도에 가까워지면 다음 조각부터 대상 크레이트를 새로 연다(`adk-upper-relay2` 등). 이 경우 공유 harness는 `adk-upper-harness` lib로 분리한다.
- 동등성·가시성을 지키지 못하는 묶음은 루트에 둔다. 후보가 소진되면 설계 3판의 libsplit3로 넘어간다.

## 4. 시험 ID 보존 확인 (DoD 4)

각 이동 PR은 설계 3판 부록 A의 **이동 모드**로 `base_compare`를 통과해야 한다. 기준은 `Uₜ(P) = 역적용(Uₜ(H))`, 양방향 차이 0, 중복 0, ignored 전환 0이다.

| 플랫폼 | 전(P) | 후(H) | 대조 |
|---|---|---|---|
| Linux | CI가 만든 각 archive의 `cargo nextest list --ignore-default-filter --message-format json` 합본(`(binary-id, 전체 이름, ignored)`) | 같은 방법. 루트 archive와 상위 archive 각각을 합친다 | `scripts/ci/rust_test_relocations.txt`의 이동 행(binary 열 `agentdesk` → `adk-upper-<영역>`, 파일·ID는 §2.1 경로 재현으로 동일)을 H에 역적용한 뒤 P와 집합 비교. 무필터 실물 목록이라 증거 종류는 "실물" |
| macOS | `rust_test_sources.py --repo-root <P 체크아웃> inventory --platform macos --json-out …` | 같은 명령을 H 체크아웃에서 실행. 상위 패키지 lib 루트 포함(S0a에서 패키지 루트 인식 추가) | 정적 목록 양방향 차이. 증거 종류 "정적" |
| Windows | 위와 같음(`--platform windows`) | 위와 같음 | 정적 목록 양방향 차이. `cfg(unix)` 시험은 양쪽 모두에서 빠져야 같다 |

- 레그에서는 `nextest list`를 돌리지 않는다. Linux 실물 목록은 착지 묶음 CI의 `base_compare`가 만든다.
- 레그의 사전 확인은 로컬 정적 명령만 쓴다: `python3 scripts/ci/rust_test_sources.py --repo-root . inventory --platform {linux,macos,windows} --json-out /tmp/<sha>-<t>.json`을 P와 H 체크아웃에서 실행하고, 이름 집합이 같은지 `diff`로 본다. 현재 도구는 이름만 내므로 binary 이동은 CI가 확인한다.

## 5. 측정 방법 고정

1. **착지 판정은 CI 아티팩트로만 한다.** main 실행의 `runner-memory` 아티팩트에서 `Archive` 단계의 `largest_hwm_process`(rustc `agentdesk` test, `scripts/ci/runner-memory.sh:156-176`)를 본다. 루트와 도입한 상위 패키지를 별도 Cargo 호출로 빌드하므로(설계 3판 부록 B) 각 호출의 표본을 따로 기록한다. 판정 표본이 cache hit이거나 metadata-only면 무효다.
   - **증거 형식(S0a에서 생산).** 착지 증거 한 행은 `(SHA, 패키지, Cargo 호출 인자, rustc 단위 = 크레이트 이름·--test 여부, 종료 코드, 최대 RSS KiB, 경과 s, 산출 실행 파일 경로와 SHA-256, archive SHA-256)`다.
   - 각 패키지의 archive 생산 호출 안에서 rustc `--test` 단위의 종료 0과 실행 파일 생성을 같은 행에 묶는다. 실행 파일 해시가 그 archive 안의 해시와 같을 때만 유효 표본이다(설계 3판 부록 D "유효 링크 표본"). `runner-memory.sh`의 job 단위 cgroup peak·OOM 증분은 보조 열로 붙인다.
   - `largest_hwm_process`가 다른 패키지의 rustc를 가리키거나 해시 대응이 없으면 그 패키지의 판정은 "표본 없음"이다. 이 경우 설계 3판 중단 조건대로 그 패키지만 재링크한다.
2. **로컬 측정이 필요하면** `cargo clean -p agentdesk` 뒤 `cargo test -p agentdesk --lib --no-run`으로 lib-test 단위를 **전체 재컴파일·재링크**한다.
   - `touch` 방식은 금지다. memhwm-1203에서 재링크가 일어나지 않아 7.6 GiB로 잘못 잰 사례가 있다.
   - 상위 패키지는 `cargo clean -p <상위>` 뒤 `cargo test -p <상위> --lib --no-run`으로 잰다.
   - 호스트가 바뀌면 같은 SHA의 기준점을 다시 잡는다.
3. **이번 계획의 컴파일 시간 근거 — GCP `i8588-plan-tm` 실측(rc=0, 기준 `2240535c50` 트리).**
   - 조건: 32코어, `jobs`·`CARGO_INCREMENTAL` 기본값(test 프로필 incremental 켜짐), `CARGO_PROFILE_{DEV,TEST}_DEBUG=0`, rustc 1.94.1. 슬롯이 workspace 크레이트를 지운 뒤 `cargo clean -p agentdesk` → `cargo test -p agentdesk --lib --no-run --timings`를 실행했다. 전체 642 s가 걸렸다.
   - `agentdesk` lib (test) 단위: **381.8 s**(timings `UNIT_DATA`). 같은 단계의 `adk-runtime`은 95.6 s, `adk-discord`는 70.1 s다.
   - 보조 계측(RUSTC_WRAPPER가 rustc 자식의 `ru_maxrss`를 기록): **rustc agentdesk `--test` = 16,561,856 KiB(15.79 GiB)**, 경과 381.7 s, rc 0. 실제 재컴파일·재링크 표본이다.
   - CI 13.7 GiB와 2.1 GiB 차이가 나는 것은 조건(incremental·jobs·CGU)이 달라서로 본다(추정). 이 값은 **10 GiB 판정에 쓰지 않는다.** 같은 GCP 조건에서 조각 전후 감소량을 비교하는 기준점으로만 쓴다. 이 조건에서 같은 줄을 옮겼을 때의 감소폭은 CI보다 클 수 있다(절대값이 큰 만큼). 따라서 `s`는 CI 실측 두 점으로 갱신한다(설계 3판 부록 D).
