# Codex 늦은 소스 발견 — 레거시 watcher 재부착 제거 (#7651 D11)
<!-- doc-path-refs: removed src/services/discord/watchers/lifecycle/restore.rs -->

모델: `CodexLateBootSource.tla` (CI 설정 `CodexLateBootSource*.cfg`, 기대 결과는 `docs/statecharts/expected/input-single-path/CodexLateBootSource.tsv`에 등록).
범위: 첫 부팅 스캔 뒤 native Codex transcript를 발견했을 때의 두 번째 legacy watcher 등록만.
범위 밖: 첫 부팅 공용 세션 등록·정리, `recovery_flush.rs`, D15 수동 복구, D22 자동 복구, agy.

## 바뀐 전이와 코드 좌표

| 전이 | 전(before) | 후(after) |
|---|---|---|
| BootScan | [T3 이전 restore retry](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/watchers/lifecycle/restore_retry.rs) `restore_tmux_watchers` → retry 등록 + `restore.rs` `RestoreScope::Startup` | [T3 이전 restore](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/watchers/lifecycle/restore.rs)의 `restore_tmux_watchers` |
| Discover | `tui_prompt_relay/source_tick.rs` `codex_source_phase` rehydrate | `codex_source_phase`가 `row_end_pass`와 `rehydrate_codex_source_bindings`를 실행 |
| LegacyAttach | `source_tick.rs` → `restore_retry::after_rehydration` → `restore.rs` `RestoreScope::Rehydrated` watcher 제출 | **삭제** |
| ExactAdmit | (watcher 채널 바인딩이 Bound를 줌) | `turn_presence/activity.rs` → [T3 이전 exact bound](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/turn_presence/activity/unbound/exact_bound.rs)의 `LocalCodexSource`. 단일 local tmux owner의 살아 있는 pane과 검증된 전사를 확인한다. |
| Wake | (watcher가 깨움) | `source_tick.rs`의 `wake_exact_codex_owners` → `queue_io/backstop.rs`의 `schedule_deferred_idle_queue_kickoff` → 기존 입력 소유자 `owner_wake` (소스당 1회) |
| Tick(반복) | retry 1회 예산 | `WOKEN` 집합과 watcher 확인으로 무동작 |

## 진입점 전수표

| 진입점 | 좌표 | D11 뒤 동작 |
|---|---|---|
| 첫 부팅 | `runtime_bootstrap/recovery_flush.rs` → `restore.rs`의 `restore_tmux_watchers` | 부팅 watcher 복구와 `DeadSessionCleanup` 실행 |
| 늦은 발견 | `source_tick.rs`의 `codex_source_phase` | 바인딩을 복원하고 확인된 소스의 입력 큐에 wake 1회 요청 |
| 반복 tick | `source_tick.rs`의 `wake_exact_codex_owners` | 같은 (채널, tmux, source)의 바인딩 유지, wake 요청 1회, watcher 제출 0 |
| 큐 kick | `queue_io/backstop.rs:218` | 소유자 있으면 `wake_coalesced` owner wake, 없으면 지연 kick 후 `activity` 판독(정확한 source만 Idle) |

## TLC 결과 (tla2tools 1.7.4, `-deadlock`)

| 설정 | 기대 | 결과 |
|---|---|---|
| `CodexLateBootSourceBefore.cfg` (수정 전) | RED | `NoLegacyWatcher` 위반 (4 states) |
| `CodexLateBootSourceAfter.cfg` (수정 후, 검증 source) | GREEN | No error (13 generated / 7 distinct) — 원본 보존·중복 0·`ConfirmedProgress` 성립 |
| `CodexLateBootSourceAfterUnverified.cfg` | GREEN | No error — 미검증 source는 Ready 없음, 입력은 보존된 채 보류 |
| `CodexLateBootSourceNoWake.cfg` (mutant: wake 미연결) | RED | `ConfirmedProgress` 위반 (영구 정지) |
| `CodexLateBootSourceWakeUnverified.cfg` (mutant: 미검증 source admit) | RED | `NoUnverifiedReady` 위반 |

불변식: `OriginalPreserved`(queue+admitted=1), `NoDuplicateAdmission`(≤1), `NoUnverifiedReady`, `NoLegacyWatcher`; 활성: `ConfirmedProgress`(검증 source ⇒ 원래 입력이 결국 1회 처리).
코드 시험: `services::discord::tui_prompt_relay::source_tick::restore_after_rehydration_tests::delayed_codex_rehydration_restores_one_idle_watcher_pg` (ID 유지).
