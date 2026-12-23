# HostMigration

Model written against AgentDesk `feat/i7503-claude-resume-both` `db99888121` (2026-10-30; base `origin/main` `e8d94425a0`), for #7503: a Claude channel moving tmux → Herdr and back (Return) with the same session id. Every counterexample was replayed step by step against the code by reading it (no build or test run); see the table at the end.

Three configs:

- `HostMigration.cfg`: the forward turn may start fresh (force_fresh, no transcript, or another account, `herdr_turn.rs:495-511`). Chart `migration.chart.mmd`.
- `HostMigrationIdOnly.cfg`: the channel may be registered by id only, with no name or alias. Chart `migration-idonly.chart.mmd`.
- `HostMigrationClean.cfg`: neither. All rules hold. Chart `migration-clean.chart.mmd`. The mutants run on this config.

## What the model holds

| Model action | Code (`db99888121`) |
|---|---|
| Restart (mapping may change; processes and rows survive; the listing is rebuilt; an id-only channel loses its name) | `migration.rs:176-187` (Bound local Claude may lose its mapping, Pending may not), `turn_host.rs:157-167` |
| Queued input waits while the channel has no name | `nameless_gate.rs:22-26,184-195`, `adk_session.rs:68-82` |
| ForwardEndsTmux, ForwardLaunchResume, ForwardLaunchFresh, Attach | `herdr_turn.rs:538-549` (`/exit` only when resuming), `:560-563` (auth record), `:571-576`; `session_handoff.rs:60-84` |
| ReturnEndsHerdr, ReturnRetires, ReturnReleases, ReturnMarksTmux | `herdr_return.rs:58-70` (hold, old tmux must have ended), `:71` + `:113-117` (auth record must name the session), `:72-80`, `:83`, `:88` |
| Return is due / finished | `turn_host.rs:102-121` (`return_plan`), `:126-129` (`returned`: marker tmux and not listed) |
| TmuxLaunch | `claude.rs:1770,1831-1864`, `host_gate.rs:53-61`, `tui_session_launch.rs:91-100` |
| Herdr answers (session written back) | `channel_writeback.rs:218-222` |

Left out: the O cursor check (`session_handoff.rs:153-163`, an error before any effect), the Herdr endpoint becoming unreachable (transient `Unknown`), /clear, Codex, other nodes, and a provider exiting on its own.

## Rules

1. `OneProviderPerSession`: one Claude session id has at most one live provider.
2. `ResumesSameSession`: a move resumes the session the leaving host ran, never another one.
3. `NoDeadlock`: a waiting input can always be served. A turn that fails changes nothing and stays pending, which is the same as the user sending it again.
4. `RecordMatchesProcesses`: a Pending/Bound row owns the channel's only live Claude, and a Legacy/Retired row runs none on Herdr.

## Results, `HostMigration.cfg`

TLC reached 264 states and 540 steps. The chart draws 14 states and 18 arrows.
The chart does not draw 317 steps that stay in one chart state.
The view hides 10 steps, so the chart does not draw them.

### RecordMatchesProcesses breaks
The shortest path has 3 steps:
0. On tmux, Claude running (set to tmux)
1. the server restarts, maybe with the other host set: On tmux, Claude running (set to Herdr)
2. you send a message: On tmux, Claude running (set to Herdr)
3. Herdr launches a fresh session [no session to resume]: Herdr launch sent, not bound yet, old tmux Claude still runs

### NoDeadlock breaks
The shortest path has 7 steps:
0. On tmux, Claude running (set to tmux)
1. the server restarts, maybe with the other host set: On tmux, Claude running (set to Herdr)
2. you send a message: On tmux, Claude running (set to Herdr)
3. Herdr launches a fresh session [no session to resume]: Herdr launch sent, not bound yet, old tmux Claude still runs
4. the launch reports its start and binds the Herdr row: On Herdr, Claude running (set to Herdr), old tmux Claude still runs
5. the server restarts, maybe with the other host set: On Herdr, Claude running (set to tmux), old tmux Claude still runs
6. you send a message: On Herdr, Claude running (set to tmux), old tmux Claude still runs
7. you send a message: On Herdr, Claude running (set to tmux), old tmux Claude still runs

### Rules that hold
OneProviderPerSession, ResumesSameSession

## Results, `HostMigrationIdOnly.cfg`

TLC reached 290 states and 626 steps. The chart draws 12 states and 17 arrows.
The chart does not draw 373 steps that stay in one chart state.
The view hides 11 steps, so the chart does not draw them.

### NoDeadlock breaks
The shortest path has 7 steps:
0. On tmux, no Claude running (set to tmux)
1. the server restarts, maybe with the other host set: On tmux, no Claude running (set to Herdr)
2. you send a message: On tmux, no Claude running (set to Herdr)
3. Herdr launches with --resume of the same session: Herdr launch sent, not bound yet
4. the launch reports its start and binds the Herdr row: On Herdr, Claude running (set to Herdr)
5. the server restarts, maybe with the other host set: On Herdr, Claude running (set to tmux), input waits, channel has no name
6. you send a message: On Herdr, Claude running (set to tmux), input waits, channel has no name
7. you send a message: On Herdr, Claude running (set to tmux), input waits, channel has no name

### Rules that hold
OneProviderPerSession, ResumesSameSession, RecordMatchesProcesses

## Results, `HostMigrationClean.cfg`

TLC reached 151 states and 319 steps. The chart draws 11 states and 13 arrows.
The chart does not draw 188 steps that stay in one chart state.
The view hides 5 steps, so the chart does not draw them.

### Rules that hold
OneProviderPerSession, ResumesSameSession, RecordMatchesProcesses, NoDeadlock

## Mutants (each removes one code guard; run on `HostMigrationClean.cfg` unless noted)

| Mutant (`Mut`) | Code guard removed | Rules that break |
|---|---|---|
| `noExitBeforeLaunch` | `herdr_turn.rs:544-549`: the resume launch no longer ends the old tmux first | OneProviderPerSession, RecordMatchesProcesses, NoDeadlock |
| `retireBeforeExit` | `herdr_return.rs:72-80`: retire without a confirmed `/exit` | RecordMatchesProcesses, OneProviderPerSession |
| `returnedIgnoresMarker` | `turn_host.rs:126-129`: "finished" without the tmux marker | NoDeadlock (tmux refuses on the Herdr marker, no Return is due) |
| `noAuthCheck` (`AllowFresh = TRUE`) | `herdr_return.rs:113-117`: resume without the auth record naming the session | ResumesSameSession (a fresh Herdr session B that never wrote back; Return resumes the old A) |
| `noTmuxCheck` (both configs) | `herdr_return.rs:66-70` | none: in the model a tmux that still runs never shares the Herdr session id, so this guard only blocks (see C2) |

Command for a mutant: copy a config, set `Mut = "<name>"`, and run the command below with that config.

## Counterexamples replayed against the code

| ID | Rule, path | Replay | Verdict |
|---|---|---|---|
| C1 | RecordMatchesProcesses, `HostMigration.cfg` steps 1-3 | Restart with the Herdr mapping; shutdown keeps tmux (`runtime_bootstrap/shutdown.rs`). First input → `for_turn` Herdr → `launched_source`: `resumed_session` answers `None` (`herdr_turn.rs:499-511`), a fresh id (`:540-543`), no `end_by_exit` (`:544`), launch (`:571`). Nothing else ends the legacy tmux: the reaper kills dead panes only (`tmux_reaper.rs` (removed; former lines 406-410)). | Confirmed by code. Already in main (main never ended the legacy tmux); not new in #7503 |
| C2 | NoDeadlock, `HostMigration.cfg` steps 4-7 | Continuing C1: attach (`herdr_turn.rs:576`), restart without the mapping, accepted for a Bound row (`migration.rs:176-187`). Each input: `for_turn` → `Return` (`turn_host.rs:157-162`) → `herdr_return.rs:66-68` `tmux {logical} still runs`, an error before any effect. No step ever ends that tmux (see C1). The only way out is to put the Herdr mapping back or end the tmux Claude by hand. | Confirmed by code. New in #7503. Reviews A1/A3 covered "a fresh launch skips `/exit`" but not this Return block |
| C3 | NoDeadlock, `HostMigrationIdOnly.cfg` steps 5-7 | Id-only registration; after a restart `core.sessions` has no name; `build_adk_session_key` returns `None` (`adk_session.rs:68-82`), so `returns_to_tmux` sees no row and plans no Return (`nameless_gate.rs`, lines 184-195 on the branch), and the gate keeps holding (`:22-26,33`). | Confirmed by code. Same as review B2 P1-1 (repair B-2, not in `db99888121`) |
| C4 | (as a mutant only) ResumesSameSession without `herdr_return.rs:113-117` | With the guard: a fresh Herdr session B whose first turn did not write back before the mapping went (`channel_writeback.rs:218-222` runs only at completion). The auth record names B (`herdr_turn.rs:562-564`), so Return refuses A on every turn (`herdr_return.rs:113-117`). | Not checked: whether inflight restart recovery finishes that turn and writes B back is not read. Not counted |
| — | `auth_session` record wiped by the reaper before Return | Rejected: the reaper's teardown gate keeps a session whose row is Herdr (`host_teardown_gate.rs:20-27`, `tmux_reaper.rs` (removed; former lines 447-458)) | Model too broad (not in the final model) |

## Run

```sh
export TLA2TOOLS=~/.local/share/tla2tools/tla2tools-1.7.4.jar JAVA=/opt/homebrew/opt/openjdk/bin/java
cd docs/statecharts/host-migration
~/.claude/skills/statechart/scripts/statechart HostMigration.tla --config HostMigration.cfg --view migration.view.mjs --out /tmp/sc-hm
```

The view hides only the end-state step `Done`.

## 미러의 부팅 승인 (#8681)

`HostMigrationMirror.cfg`는 기존 승인과 후보의 투영이 다르고, 대상 채널에 Herdr 실행 행이 있는 경우를 검사한다. 일치하는 원격 `Bound` 실행의 첫 매핑, 로컬 실행, 로컬 노드 변경·미확인, 위치 네 필드 각각의 불일치, 위치 미확인, `Pending`, 기존 매핑의 실행 소스 변경, 미해결 hold를 각각 부팅과 읽기 전용 경로에 넣었다. 모델은 승인 파일을 읽을 수 있고, 행과 hold를 조회할 수 있으며, 요청한 저장이 성공하는 경우를 다룬다. 파일 쓰기 실패와 재시도, 프로바이더 기동과 입력 처리는 이 모델의 범위 밖이다.

TLC는 72개 상태를 검사했다. `MirrorKeepsExecution`은 실행 소유자·pane·세션 ID를 보존한다. `MirrorRejectsUnsafe`는 불일치나 hold가 있는 후보와 읽기 전용 진입점에서 이전 승인 및 적용값을 유지하고 쓰기 횟수가 0임을 확인한다. `MirrorBootApprovesMatch`는 일치하는 후보를 부팅에서 한 번 저장하고 적용하는지 검사한다. 교착 상태는 없었다. 차트는 완료 상태의 자기 전이(`MirrorDone`)를 생략한다.

```mermaid
stateDiagram-v2
  state "기존 Herdr 실행에 대한 새 매핑" as candidate
  state "후보를 저장하고 적용함" as approved
  state "거절하고 기존 승인을 적용함" as refused
  state "기존 승인을 읽고 승인 대기 상태를 유지함" as observed
  [*] --> candidate
  candidate --> approved: 부팅에서 같은 원격 Bound 실행을 확인하고 hold가 없음
  candidate --> refused: 부팅에서 실행 또는 hold가 승인을 막음
  candidate --> observed: CLI 또는 doctor에서 조회함
```

#10202에서 consent hold 조회가 제거됐다. 위 모델의 hold 조건은 당시 검증 범위에만 속한다. 현재 부팅 경로는 변경 대상 채널의 실행 행으로 승인 여부를 판정한다.

| 모델 초기화와 전이 | 코드 좌표와 효과 |
|---|---|
| `MirrorInit` | `src/bootstrap.rs:182`에서 후보를 만들고 `src/config/session_hosts/migration.rs:240`, `:272`, `:276`에서 기존 승인을 읽고 투영과 변경 채널을 비교한다. |
| `ApproveMirror` | `src/config/session_hosts/migration.rs:171`, `:189`에서 위치와 로컬 노드를 비교하고 `:193`에서 원격 Bound 실행의 첫 매핑을 허용한다. 차단 행이 없으면 `:325`, `:328`에서 후보를 저장하고 선택한다. 쓰기 대상은 `src/config/session_hosts/approval_store.rs:133`의 승인 스냅숏이다. |
| `RefuseMirror` | `src/config/session_hosts/migration.rs:189`, `:208`에서 위치나 실행 소스 변경을 판정한다. `:316`, `:322`에서 차단 행을 모아 저장 전에 거부 진단을 반환한다. |
| `ObserveMirror` | `src/config/session_hosts/migration.rs:281`, `:292`에서 이전 승인을 선택하고 읽기 전용 요청에 승인 대기 진단을 돌려준다. |
| `MirrorDone` | `src/config/session_hosts/migration.rs:292`, `:322`, `:328`의 반환 뒤 종료 상태를 표현하는 모델 전이다. |

| 운영 진입점 | 승인 투영을 선택하는 경로 |
|---|---|
| `dcserver` 정상 부팅 | `src/cli/dcserver.rs:846` → `src/bootstrap.rs:183`, `:168` → `src/config/session_hosts/migration.rs:218`에서 쓰기 허용, `:306`에서 PG 행 조회 → `src/bootstrap.rs:186` 적용 |
| `runserver` 정상 부팅 | `src/launch.rs:68` → `src/bootstrap.rs:183`, `:168` → `dcserver`와 같은 쓰기 허용 경로 |
| `herdr status`, `herdr retire` | `src/cli/herdr.rs:135`, `:104` → `select` 읽기 전용 → `:111`에서 관측용 투영 설치. `retire`의 실행 행 처리는 별도로 `:138`에서 시작한다. |
| `herdr terminate`, `herdr probe-user-default` | `src/cli/herdr.rs:63`, `:67`에서 각각 서버 API와 서버 소켓 검사로 분기한다. 프로세스의 승인 투영을 이 경로에서 새로 선택하는 일은 없다. |
| `doctor`, `doctor --fix` (은퇴한 전용 경로) | [과거 관리 설정 doctor](https://github.com/itismyfield/AgentDesk/blob/e7cd90cf22c13bb05f2e0e4e3fa630dfb843ed1f/src/cli/doctor/orchestrator/managed_herdr_config.rs#L30-L80)는 설치 투영을 사용하고, 없으면 `select`를 읽기 전용 호출했다. #8705 이후 이 배선은 없다. |
| `config audit` | `src/services/discord_config_audit.rs:155`에서 TUI 호스트 정책 유효성을 확인한다. 승인 투영 선택은 정상 부팅에 맡긴다. |

```sh
cd docs/statecharts/host-migration
~/.codex/skills/statechart/scripts/statechart HostMigration.tla --config HostMigrationMirror.cfg --view migration.view.mjs --out "$(mktemp -d /tmp/sc-host-mirror.XXXXXX)"
```
