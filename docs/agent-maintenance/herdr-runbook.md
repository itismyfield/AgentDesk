# Herdr 운영 runbook — #5340

기준 커밋: `b3006723b4f0cd9d850b9a479f2f1f3a8b582166`.

현재 실행 설정과 사용자 기본 서버의 실제 운영 절차는 [herdr-user-default.md](herdr-user-default.md)를 우선한다. 아래 전용 모드·관리 설정 자동 보장 설명은 과거 기록이며 실행 절차로 사용하지 않는다.

이 문서의 모든 `경로:줄` 좌표는 위 커밋을 가리킨다. `경로` (`심볼`) 형식 참조와 (삭제됨) 표기는 현재 main 기준이다. 코드 동작과 운영 정책을 구분한다. `[O-U-n]`은 추가 확인이 필요한 항목이며, §8.2의 방법과 완료 증거를 충족하기 전에는 완료로 기록하지 않는다.

문서 작성은 지정 커밋의 정적 검토로만 수행했다. 파일·브랜치를 변경하지 않았고 cargo·시험·네트워크를 사용하지 않았다. `agentdesk.yaml`, `launchd.env`, 런타임 디렉터리의 값도 읽거나 기록하지 않았다. 아래 운영 명령과 검증 절차는 실행하지 않았다.

실제 설정값·인증정보·이메일·호스트 IP는 이 문서에 기록하지 않는다. `<ADK>`는 대상 노드·runtime에 맞는 AgentDesk 바이너리, `<HERDR_BIN>`은 고정한 Herdr 바이너리다. 나머지 꺾쇠 표기는 운영자가 확인할 자리표시자다.

T3 retired managed tmux sessions, including the same-channel legacy return and
watcher restore paths. Herdr is the interactive session host. An unconfigured
Claude/Codex request is refused before the turn starts; #7651 also removed the
process delivery path a nonterminal request used. Treat the legacy comparisons below as historical.
A missing parent or unreadable execution is not authority to launch or terminate.

## 1. 현재 구현과 전환 한계

### 1.1 실행 선택

`session_hosts.herdr.channels`는 채널 ID를 endpoint key에 연결한다. `session_hosts.herdr.default_endpoint`는 별도 지정이 없는 Claude·Codex TUI 채널에 적용한다. T3 이후 `session_hosts.tmux_channels`는 생략하거나 빈 배열이어야 한다. 비어 있지 않거나 존재하지 않는 endpoint를 참조하면 설정 로딩이 실패한다. 이 설정은 부팅 시 고정된다.

`legacy_dedicated` endpoint에는 `execution_node`, 절대경로인 `socket_path`와 `herdr_home`, `herdr_session`이 필요하다. 기본 endpoint를 생략해도 기존 설정으로 부팅할 수 있다. `agentdesk config validate <path>`은 기본 endpoint가 없을 때 미배정 TUI 채널 ID를 오류에 표시한다. 미배정 Claude·Codex TUI 입력은 실행하지 않으며, 비터미널 요청과 구분한다.

근거는 `src/config/session_hosts.rs`의 `validate_effective`와 `audit_tui_hosts`다.

이 노드는 `execution_node`가 자신의 `cluster.instance_id`와 같은 endpoint만 등록한다. 다른 노드의 endpoint를 지정한 턴은 `endpoint_not_local(...)`로 거절된다. Adapter가 원격 Unix socket에 직접 연결하거나 다른 노드에서 대신 실행한다고 해석하지 않는다.

근거: `src/services/session_host/herdr_registry.rs:143`; `src/services/turn_host.rs` (`configured_turn`).

채널 매핑 제거와 실행 은퇴는 별개다. 매핑이 없어도 읽힌 hosted record가 Pending·Bound 또는 해석 불가능한 Herdr record이면 기존 실행 경로로 넘기지 않는다. Retired record도 관리용 증거에서는 Herdr이며, 다른 host로 넘길 수 있는 권한이 아니다.

정상 Herdr launch가 기록한 host와 실행 nonce는 은퇴가 완료되어도 다른 host의 시작 근거가 되지 않는다. 안전한 종료 범위는 §3을 따른다.

근거: `src/services/turn_host.rs:91`, `:140`; `src/services/session_host/session_record.rs:8`; `src/services/herdr_launch.rs:351`, `:569`; `src/cli/herdr.rs:259`, `:285`; [pre-T3 claude L1776](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/claude.rs#L1776).

### 1.2 설정·스위치·필수 준비

| 항목 | 미설정 또는 미충족 시 동작 | 적용 및 의미 |
|---|---|---|
| `session_hosts.herdr.endpoints`, `.channels` | 빈 map | 부팅 고정. 변경 반영에는 dcserver 재시작 필요 |
| `session_hosts.herdr.default_endpoint` | 기본 배정 없음 | 부팅 고정. Herdr로 배정되는 provider의 실행 스위치와 O writer 준비 상태 확인 |
| `session_hosts.herdr_core`, `session_hosts.rex` | 빈 배정 | 부팅 고정. 세션 코어 `hc`·`rex`의 endpoint와 채널 배정. 노드마다 종류별로 하나만 쓴다. `/terminal hc\|rex`로 고른 채널은 그 선택이 우선한다. Herdr provider 실행 스위치는 적용되지 않으며, `runtime.herdr_terminate_enabled: false`는 만료된 세션의 자동 종료만 막는다 |
| `runtime.herdr_turn_enabled` | false | Claude Herdr 턴 실행 허용. live 설정을 읽음 |
| `runtime.herdr_codex_turn_enabled` | false | Codex Herdr 턴 실행 허용. 꺼져 있으면 unsupported provider로 거절 |
| `runtime.herdr_cancel_enabled` | false | 요청 스위치. 현재 생산 빌드에서는 true여도 Escape 전달 불가 |
| `runtime.herdr_terminate_enabled` | false | 명시적 운영자 pane 종료 허용. live 설정을 읽음 |
| O writer 채널 선택 | 자동 준비를 보장하지 않음 | `tui_o.writer.channels` 또는 `all_tui`로 선택하는 부팅 설정. 실행 노드별 확인 필요 |
| 대상 채널의 O 소유권·accepting writer·기존 binding checkpoint | 하나라도 없으면 `o_writer_not_ready` | 일반 Herdr 턴의 필수 준비 조건. 채널 선택만으로 충족되지 않음 |
| Codex cold-launch hook·daemon isolation 조건 | `HooksUnavailable` 또는 `DaemonIsolationUnavailable` 등으로 거절 | hook 활성화·endpoint·바이너리 hook capability와 `--no-daemon` 지원을 별도로 확인 |
| `ADK_HERDR_ADMISSION` | 미설정이면 허용 | 최초 사용 시 읽음. 설정된 값 중 `on`만 허용하며 나머지는 거절 |
| `<runtime_root>/herdr/admission-off` | 파일이 없으면 허용 | 발견하면 해당 프로세스 종료까지 정지 상태를 유지 |


공유 workspace의 자식 pane을 닫기 직전에는 같은 snapshot에서 부모 pane이 살아 있고 탭이 두 개 이상인지 확인한다. 마지막 pane이거나 판정할 수 없으면 종료를 보류한다. snapshot 조회와 종료는 원자적이지 않다. 조회 직후 외부 UI에서 부모 탭을 닫으면 자식이 마지막 pane이 될 수 있으므로 검증 중에는 해당 workspace의 탭을 직접 조작하지 않는다.

근거: `src/config/session_hosts.rs:31`, `:244`; `src/config/runtime_settings.rs:33`; `src/services/session_host/turn_switch.rs` (`herdr_turn_switched_on`, `herdr_turn_switched_on_for`); `src/services/turn_host.rs` (`configured_turn`); `src/services/herdr_launch.rs:61`, `:67`; `src/services/tui_o/channel_policy.rs:1`, `:62`; [pre-T3 tui session launch L416](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/codex/tui_session_launch.rs#L416), [pre-T3 tui session launch L427](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/codex/tui_session_launch.rs#L427), [pre-T3 tui session launch L433](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/codex/tui_session_launch.rs#L433), [pre-T3 tui session launch L436](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/codex/tui_session_launch.rs#L436); `src/services/provider/cancel_token_claude_interrupt.rs` (`herdr_stop_settlement_available`, `herdr_cancel_enabled`); `src/services/discord/herdr_terminate.rs:68`; `src/services/herdr_admission.rs:31`, `:40`, `:61`, `:68`.

admission 정지는 새 Herdr 작업을 막으며 pane을 종료하지 않는다. 일반 턴 선택과 입력 gate가 모두 admission을 검사하므로 기존 실행의 후속 입력과 시험 입력도 영향을 받는다. 이를 범용 intake pause나 대기 입력의 안전한 동결·이관 기능으로 취급하지 않는다.

admission은 해당 프로세스의 공통 스위치다. 특정 채널만 멈추려는 작업에서는 같은 runtime의 다른 Herdr 채널에 미치는 영향도 확인한다. 취소 키는 입력 admission 예외지만 현재 생산 빌드의 Herdr stop settlement는 hard-false다.

근거: `src/services/herdr_admission.rs:1`, `:67`; `src/services/turn_host.rs` (`configured_turn`); `src/services/session_host/herdr_gate.rs:70`, `:635`; `src/services/provider/cancel_token_claude_interrupt.rs` (`herdr_stop_settlement_available`, `herdr_cancel_enabled`).

## 2. 실행 노드별 준비

각 실행 노드에서 다음 준비를 따로 완료한다. 파일·프로젝트·환경·MCP·인증정보의 자동 복제는 #5340 범위 밖이다. 다른 노드에 준비되어 있다는 이유로 이 노드의 준비를 생략하지 않는다.

### 2.1 Herdr 바이너리와 서버 설정

운영 정책:

- 검증한 서버 바이너리를 버전별 경로에 고정하고 배포물 식별값을 운영 기록에 남긴다.
- 클라이언트 업데이트와 실행 서버 바이너리 교체를 별도 작업으로 관리한다.
- 무인 서버 교체·자동 재시작을 허용하지 않는다.
- 관리 대상 서버를 사용자 개인 Herdr 환경과 분리한다. named session 이름만으로 설정까지 분리된다고 가정하지 않는다.
- 아래 전용 서버 설정과 E7 검증은 과거 운영 기록이다. 사용자 기본 서버는 §2.1.2를 따른다.

현재 adapter의 protocol은 22다. `supported_herdr_server`가 사용자 기본 서버의 호환성을 판정한다. 조건은 pong의 `protocol=22`와 `MAJOR.MINOR.PATCH` 안정판 버전 **0.9.3 이상**이다. protocol 22만으로는 restore 동작을 측정하기 전인 0.9.0~0.9.2를 가를 수 없어 최소 버전을 둔다. 사전 배포판(`0.9.5-preview.…`)·빈 값·해석할 수 없는 버전은 거부한다. 일반 ping handshake는 protocol만 확인하며, 읽힌 pong의 protocol이 다르면 서버 부재가 아니라 지원하지 않는 서버(사용자 기본 서버 `Unsupported`)로 거부한다. 새 herdr를 따라갈 때는 0.9.4·0.9.5 때처럼 변경 기록에서 pane 환경·ansi 렌더·`pane.close`·restore 설정이 바뀌었는지 보고, 실제 바이너리 시험(`ADK_TEST_HERDR_BIN`)을 그 버전으로 돌린다. protocol이 바뀌면 adapter 변경이 먼저다.

근거: `src/services/session_host/herdr/model.rs:12`, `:17`, `:21`, `src/services/session_host/herdr/transport.rs:319`, `src/services/session_host/herdr/policy/peer.rs:112`.

과거 전용 서버에서 E7이 요구한 canonical config는 다음 바이트열이었다. 마지막 줄의 줄바꿈도 포함한다.

```toml
[session]
resume_agents_on_restore = false
```

E7은 설정 내용과 수정 시각, 서버의 `HERDR_CONFIG_PATH`와 `XDG_CONFIG_HOME`, socket peer의 PID와 시작 식별을 확인했다. 설정 파일은 서버 시작보다 1초 넘게 앞서 작성되어야 했다.

과거 근거는 [전용 서버의 설정과 프로세스 검증](https://github.com/itismyfield/AgentDesk/blob/a48223b7a73afc2e9e7902e260f3c0edf0a831b2/src/services/session_host/herdr/observe.rs#L109-L156)에 남아 있다.

#### 2.1.1 전용(legacy_dedicated) endpoint의 config 자동 보장 (운영 종료)

AgentDesk가 이 노드의 `legacy_dedicated` endpoint가 선언한 `<herdr_home>/config.toml`을 위 canonical 바이트로 맞춘다. 사람이 파일을 준비할 필요가 없다.

- 시점: dcserver 부팅 때 설치된 BOOT snapshot 기준으로 1회, 이후 process마다 하나인 점검 task가 30초마다, 그리고 `agentdesk doctor --fix`. 세 경로가 같은 writer와 같은 home lock(`.agentdesk-config.lock`)을 쓴다. migration이 거부돼 이전 승인 snapshot으로 부팅하면 그 snapshot의 home만 고친다. live YAML의 새 endpoint는 dcserver 재시작 뒤에 대상이 된다.
- 이미 canonical이면 아무것도 쓰지 않는다. 바이트·inode·mtime이 그대로이고 lock·기록 파일도 만들지 않는다. 일반 `agentdesk doctor`와 health 조회는 언제나 쓰지 않는다.
- 내용이 다르면 원본 전체를 `config.toml.bak.<epoch>-<nanos>.<uuid>`(0600)에 남긴 뒤 원자 교체한다. 순서는 `.agentdesk-config-state`에 `v1 preparing` 확정 → 백업 확정 → canonical 교체 → `v1 committed <초> <나노초>` 확정이다. 백업을 자동으로 지우거나 원본을 자동 복원하지 않는다.
- 다른 writer가 lock을 쥐고 있으면(busy) 다음 30초 tick에 다시 시도한다. busy 자체는 health 사유가 아니다.
- 쓰기를 거부하는 경우: home이 개인 Herdr 경로(`~/.config/herdr`, `$XDG_CONFIG_HOME/herdr`, `~/.local/bin/herdr`, `/opt/homebrew/bin/herdr`)와 겹치거나 symlink·hardlink를 거치는 경우, 실행 계정 소유가 아니거나 group/other 쓰기 권한이 있는 경우, 같은 home을 서로 다른 socket·경로로 선언한 경우다. dcserver 실행 계정의 `HOME`이나 `XDG_CONFIG_HOME`이 관리 home 안을 가리키면 개인 경계를 확인할 수 없으므로 이 노드의 모든 관리 home 쓰기를 거부한다. 한 endpoint의 거부가 다른 home의 보장을 막지 않는다.

**적용과 재시작.** 실행 중 서버는 config를 다시 읽지 않는다. 고친 config는 다음 서버 시작부터 적용되고, 그전까지 그 서버는 E7 Unverified로 생성·입력이 거부된다(fail-closed). 기다려도 Off로 바뀌지 않는다. 운영자는 기존 서비스 관리자로 서버를 계획 재시작한다.

1. 실행 중인 작업과 대기 입력의 보존·정지 계획을 확인한다.
2. health `herdr.endpoints.<key>.managed_config.earliest_start_after` 또는 doctor 출력의 "E7 accepts a server started after …" 시각을 확인한다. Committed 기록 뒤 **2.1초 이상** 지나야 한다. Linux는 process 시작 시각이 최대 1초 이르게 읽힌다.
3. 그 시각 뒤에 서비스 관리자로 서버를 시작한다. KeepAlive가 더 일찍 올린 서버는 Unverified로 남으므로 다시 계획 재시작한다.
4. health의 `last_e7`이 `off`가 되고 `managed_config.reason`이 사라졌는지 확인한다.

중단된 publication을 이어 끝낸 경우(Recovered)에도 새 Committed 시각이 생기므로 그 뒤에 다시 재시작해야 한다. AgentDesk는 herdr 재시작·정지·reload, job 설치·수정, 바이너리 교체, pane 정리를 하지 않는다. `agentdesk doctor --fix --allow-restart`의 재시작 권한도 dcserver 서비스에만 해당한다.

**health 상세(`/api/health/detail`의 `herdr`).** 로컬 전용 endpoint마다 `managed_config`(`config`, `backup`, `reason`, `observed_at`, `earliest_start_after`)와 마지막 E7(`last_e7`)을 보이고, `managed_config_reasons`에 고정 사유를 모은다. 이 사유는 아직 top-level `status`·`degraded_reasons`와 Discord 알림에 연결하지 않았다(공통 경고 owner 연결 대기).

| 사유 | 의미와 조치 |
|---|---|
| `herdr_config_restart_required` | config는 canonical이지만 실행 중 서버가 그보다 먼저 시작했다. 위 재시작 절차 |
| `herdr_config_fix_failed` | 백업·쓰기·fsync가 실패했다. 디스크·권한을 확인한 뒤 다음 tick이나 `doctor --fix` 결과를 본다 |
| `herdr_managed_home_unsafe` | 위 거부 조건에 걸렸다. 전용 디렉터리·소유자·권한·dcserver 환경을 고친다. 고치기 전에는 아무것도 쓰지 않는다 |
| `herdr_config_record_unreadable` | `.agentdesk-config-state`가 손상됐거나 v1 형식이 아니다. 자동으로 지우지 않는다. 수동: 서버를 정지하고 config.toml이 canonical인지 확인한 뒤 기록을 다른 곳으로 옮기고 `agentdesk doctor --fix`를 실행한 다음 2.1초 이상 지나 서버를 시작한다 |
| `herdr_job_env_mismatch` | 실행 중 서버의 `HERDR_CONFIG_PATH`·`XDG_CONFIG_HOME`이 선언한 home과 다르다. job 정의를 고치고 계획 재시작한다 |
| `herdr_config_observation_stale` | 점검 기록이 90초 넘게 갱신되지 않았다. dcserver 로그의 점검 task를 확인한다 |

`herdr.restart_required`는 부팅 후보와 현재 설정의 차이를 표시한다. 기본 endpoint를 쓰는 경우 agent 바인딩 변경으로 해석된 배정이 달라져도 재시작이 필요하다. migration 진단이 있으면 `herdr.candidate_channels`에는 후보의 Discord 채널 ID와 endpoint key가, `herdr.configured_channels`에는 실제로 설치된 Herdr 채널 ID가 표시된다.

**launchd job 점검.** macOS의 `agentdesk doctor`는 `~/Library/LaunchAgents/com.agentdesk.herdr.plist`의 `Label`과 `EnvironmentVariables`의 `HERDR_CONFIG_PATH`·`XDG_CONFIG_HOME`이 `<herdr_home>/config.toml`·`<herdr_home>/xdg`를 가리키는지 읽기만 하고 불일치·누락·읽기 실패·여러 전용 home의 대응 불명을 보고한다. 이 결과는 다음 시작 정의일 뿐이며 실행 중 서버의 판정은 E7이 한다. doctor는 job을 설치·수정·load·재시작하지 않는다.

위 전용 관리 경로는 #8705에서 은퇴했다. 과거 근거: [관리 설정](https://github.com/itismyfield/AgentDesk/blob/e7cd90cf22c13bb05f2e0e4e3fa630dfb843ed1f/src/services/session_host/herdr/managed_config.rs), [home 경계](https://github.com/itismyfield/AgentDesk/blob/e7cd90cf22c13bb05f2e0e4e3fa630dfb843ed1f/src/services/session_host/herdr/managed_config/path.rs), [정비](https://github.com/itismyfield/AgentDesk/blob/e7cd90cf22c13bb05f2e0e4e3fa630dfb843ed1f/src/services/session_host/herdr/managed_config/maintenance.rs), [doctor](https://github.com/itismyfield/AgentDesk/blob/e7cd90cf22c13bb05f2e0e4e3fa630dfb843ed1f/src/cli/doctor/orchestrator/managed_herdr_config.rs), [health](https://github.com/itismyfield/AgentDesk/blob/e7cd90cf22c13bb05f2e0e4e3fa630dfb843ed1f/src/server/routes/health_api/runtime_profile/managed_herdr.rs).

[O-U-1] 실제 서비스 관리자, 실행 파일 고정 경로, socket·디렉터리 소유권과 권한은 배포 환경에서 확인해야 한다. 코드는 launchd job을 설치·강제하지 않는다. E7에는 config mode 0444 검사가 없고, writer는 canonical인 기존 파일의 mode를 바꾸지 않는다.

#### 2.1.2 사용자 기본(user_default) endpoint

사용자 개인 Herdr 서버의 config는 위 자동 보장의 대상이 아니다. 자동 writer는 개인 Herdr 설정을 바꾸지 않는다. 개인 설정은 실행 사용자가 직접 변경한다. 실제 권한과 적용 시점은 사용자 기본 서버의 proof 확인을 따른다. 절차는 [herdr-user-default.md](herdr-user-default.md)를 따른다.

### 2.2 AgentDesk·O·프로젝트·provider 환경

각 실행 노드에서 다음을 준비한다.

- 해당 runtime의 AgentDesk 바이너리, PG 연결과 runtime 저장소 접근 권한.
- 고유하고 올바른 `cluster.instance_id`, 로컬 endpoint와 Claude 또는 Codex TUI 채널 바인딩.
- **대상 채널의 O 소유권, writer의 수락 상태, 기존 binding checkpoint.**
- 실제 작업 디렉터리, 프로젝트 및 필요한 개발 도구.
- 해당 provider 바이너리와 인증 profile.
- 해당 프로젝트가 사용하는 MCP와 AgentDesk provider hook.
- transcript/rollout 및 AgentDesk 배달 기록을 읽고 유지할 권한.

O readiness는 해당 노드에서 출력 소유권이 확인되고, writer가 작업을 수락하며, 기존 O store에 대상 채널의 binding checkpoint가 있을 때만 충족된다. checkpoint는 발견한 baseline 또는 적용한 binding이 기록한 것이어야 한다. 빈 store를 만들거나 writer 채널 목록만 선택한 것으로 준비 완료를 선언하지 않는다. writer membership은 부팅 설정이므로 필요한 변경의 적용 범위와 재시작을 따로 계획한다.

근거: `src/services/herdr_launch.rs:65`, `:67`, `:72`; `src/services/turn_host.rs` (`configured_turn`); `src/services/tui_o/channel_policy.rs:1`, `:62`.

**Codex Herdr cold launch는 다음 조건을 별도로 확인한다.**

1. Codex 바이너리가 있다.
2. direct TUI hook overrides가 활성화되어 있다.
3. 현재 AgentDesk hook endpoint가 존재한다.
4. 선택된 바이너리의 버전·help 정보로 hook capability가 확인된다.
5. 해당 바이너리의 `resume --help`가 `--no-daemon` 지원을 나타낸다.

이 검사는 새 Pending row를 쓰기 전에 수행된다. hook 조건 미충족은 `HooksUnavailable`, daemon isolation 미지원은 `DaemonIsolationUnavailable`로 거절된다. 일반 TUI resume eligibility만으로 Herdr cold-launch 준비를 대신 판정하지 않는다.

근거: `src/services/codex/herdr_turn.rs:194`, `:197`; [pre-T3 tui session launch L395](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/codex/tui_session_launch.rs#L395), [pre-T3 tui session launch L418](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/codex/tui_session_launch.rs#L418), [pre-T3 tui session launch L429](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/codex/tui_session_launch.rs#L429), [pre-T3 tui session launch L432](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/codex/tui_session_launch.rs#L432), [pre-T3 tui session launch L435](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/codex/tui_session_launch.rs#L435), [pre-T3 tui session launch L438](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/codex/tui_session_launch.rs#L438).

코드는 실행 전에 cwd가 존재하는 절대 디렉터리인지 검사한다. Claude Herdr launch는 해당 노드의 AgentDesk 실행 파일과 Claude 바이너리를 사용하고 기존 TUI launch script를 준비한다. 다른 노드의 파일이나 도구를 복제하는 기능은 아니다.

근거: `src/services/herdr_launch.rs:275`; `src/services/claude/tui_session_launch.rs:169`.

Herdr integration installer를 중복 적용하지 않는 것을 운영 정책으로 한다. 현재 launch는 provider exec 직전에 지정된 Herdr pane 환경변수를 제거한다. Claude는 기존 AgentDesk hook endpoint를 launch 설정에 전달한다. Codex는 위의 cold-launch 조건을 검사하고 `--no-daemon`을 포함하는 실행 명령을 준비한다. Herdr 화면의 agent 감지나 상태 보고를 AgentDesk hook·응답 회수의 대체물로 삼지 않는다.

근거: `src/services/herdr_launch.rs:36`, `:285`; `src/services/claude/tui_session_launch.rs:182`; [pre-T3 tui session launch L458](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/codex/tui_session_launch.rs#L458), [pre-T3 tui session launch L485](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/codex/tui_session_launch.rs#L485).

[O-U-2] 실제 노드 준비는 코드의 cwd 검사만으로 증명되지 않는다. 각 Mac에서 프로젝트·도구·MCP·인증·응답 회수를 확인한다. O checkpoint 누락, writer 미선택 또는 수락 불가, Codex hook 비활성화·endpoint 부재, `--no-daemon` 미지원 조건은 격리 환경에서 각각 준비 실패로 판정되는지도 확인한다. 조건 하나의 성공으로 나머지 준비를 대체하지 않는다.

### 2.3 다중 노드 운용

채널 홈 위임의 부팅 경로와 `channel-home` CLI는 제거됐다. Herdr 실행 endpoint와 일반 노드 배치는 각각의 기존 설정과 소유권 경계를 따른다.

[O-U-3] Mac 두 대의 실제 전달·후속 대화·단절 중 완료 후 회수는 별도로 검증한다. 한 Herdr 클라이언트에서 양쪽 화면을 보았다는 사실만으로 이를 통과 처리하지 않는다.

## 3. 안전한 중단 범위

관리형 TUI에서 다른 host로 복귀하는 경로는 T3에서 퇴역했다. 매핑 제거만으로 실행이
끝났다고 간주하지 않는다. 정확한 종료 증거·Retired CAS·동일 nonce의 hold 해제는
Herdr 경로에 남는다. 복구는 기록된 source·provider·실행 신원의 일치 여부를 기준으로 한다.

### 3.1 보존할 대상과 배출 기준

중단 전에 채널별로 진행 턴, 대기 입력의 원래 요청 식별, 배달 결과, hosted row의 provider·owner·nonce, provider 대화 기록을 대조한다. 운영 기록에는 입력 원문·인증정보를 넣지 않는다.

다음 관측은 서로 다른 의미다.

- `GET /api/health/detail`의 `mailboxes`에서 provider와 channel_id가 일치하는 항목의 `has_cancel_token`과 `agent_turn_status`를 대조한다. 항목 누락이나 조회 실패를 idle로 해석하지 않는다.
- watcher-state의 `has_pending_queue`는 대기 intervention의 존재 여부다. 이것만으로 모든 대기 상태가 없다고 증명하지 않는다.
- 채널 queue API는 pending/dispatched **dispatch 목록**이다. mailbox 입력 목록이 아니다. SQL 실패가 빈 목록으로 축약될 수도 있다.
- 내부 home drain은 mailbox의 active token·intervention·pending dispatch, O의 `owed/prepared/unsealed/uncaptured/binding_pending`, open intake, 진행 중 POST를 별도로 확인한다.

근거: `src/services/discord/health/mailbox.rs`의 `MailboxHealthSnapshot`·`mailbox_agent_turn_status`; `src/services/discord/health/snapshot.rs:117`; `src/server/routes/queue_api.rs:20`; `src/services/cluster/channel_home_port.rs` (삭제됨), `src/services/cluster/channel_home_drain.rs` (삭제됨, channel-home 제거).

**spool 파일을 삭제하거나 비우지 않는다.** 배출은 미완료 책임이 없다는 뜻이다. 보존된 spool 기록 파일이 없어야 한다는 뜻이 아니다. O actor는 spool을 재생하고 owed 조각을 배달한다. 위임 drain도 파일 삭제가 아니라 미완료 카운터를 판정한다.

근거: `src/services/tui_o/writer/actor.rs:1`; `src/services/cluster/channel_home_drain.rs` (삭제됨, channel-home 제거).

[O-U-4] 일반 채널의 배출 완료를 공개 CLI/API만으로 모두 증명하는 방법은 아직 확정하지 않는다. 확인되지 않은 필드, `null`, 관측 실패, 빈 dispatch 목록을 배출 완료로 처리하지 않는다.

### 3.2 현재 가능한 제출 중단·배출·실행 은퇴

이 절은 안전한 중단과 기록 보전을 위한 절차다. 같은 채널의 legacy 복귀 완료 절차로 사용하지 않는다.

1. **대상 채널의 새 작업 제출을 운영상 중단한다.** 사용자·자동 작업 생산자가 더 보내지 않도록 조정한다. admission 파일을 범용 intake pause로 취급하지 않는다. 이미 접수된 요청은 원래 식별을 유지하며 처리·배달 여부를 대조한다. 제출 중단 수단의 적용 범위는 [O-U-4]에서 확인한다.

2. **Herdr 실행 스위치·endpoint·O 배달 경로를 유지한 채 진행 턴과 대기 입력을 배출한다.** §3.1의 관측을 확인한다. 해결되지 않은 input hold가 있으면 다음 입력을 보내지 않는다. 불명확한 prompt를 같은 실행이나 다른 노드에 재전송하지 않는다.

   근거: `src/services/claude/herdr_turn.rs:1`, `:395`, `:406`; `src/services/codex/herdr_turn.rs:147`.

3. **배출 후 새 Herdr admission을 닫는다.** 대상 runtime의 admission stop-file을 설정하거나 dcserver 시작 환경의 `ADK_HERDR_ADMISSION=off`를 사용한다. 파일 방식은 발견되면 latch되고 환경값은 최초 사용 시 읽힌다. health에서 `stopped(file)` 또는 `stopped(env)`를 확인한다. 같은 runtime의 다른 Herdr 채널에 미치는 영향을 먼저 확인한다. 두 방법 모두 pane 종료 기능이 아니다.

   근거: `src/services/herdr_admission.rs:38`, `:48`, `:70`, `:78`; `src/server/routes/health_api/runtime_profile.rs:20`.

4. **계획된 종료가 필요한 실행만 종료·retire한다.** 먼저 대화·결과 기록 보존을 확인한다. provider의 정상 종료 방법은 채택 provider에서 확인한다([O-U-5]). 명시적 pane 종료가 필요하면 §3.4의 대상·권한 확인 절차를 따른다. 실행 노드에서 `<ADK> herdr retire <channel>`을 수행할 때는 원래 endpoint를 유지한다.

   retire는 pane을 읽기만 한다. complete snapshot에서 pane이 없거나 기록된 root shell만 남았다는 증거가 있을 때 owner·nonce를 확인하는 CAS로 Retired를 쓴다. CAS 성공 후 해당 nonce의 hold만 해제한다. retire 성공은 legacy 표식·관리 witness의 전환 성공이 아니다.

   Herdr 재시작이 pane을 다른 셸 하나로 복원한 경우(`herdr status`의 `root_replaced`)는 좁은 예외다. 기록된 root shell과 provider 프로세스가 **둘 다** 부재로 증명될 때만 같은 CAS로 Retired를 쓴다. 둘 중 하나라도 살아 있거나, PID가 다른 프로세스로 재사용됐거나, 조회에 실패하면 거절한다. 복원된 셸 pane은 닫지 않으며, 다음 입력은 새 workspace를 만들어 그 pane에만 입력한다.

   근거: `src/cli/herdr.rs:163`, `:199`, `:259`, `:285`; `src/db/dispatched_sessions/hosted_execution.rs:434`.

5. **중단 상태와 남은 책임을 기록한다.** 전용 runtime에서 모든 대상 실행을 배출·종료한 경우 필요한 Herdr 실행·관리 스위치를 끌 수 있다. runtime 전역 스위치의 다른 채널 영향을 확인한다. 스위치를 끈 매핑 채널은 거절되며 tmux로 자동 전환되지 않는다. 매핑 제거·dcserver 재시작을 같은 채널 복귀의 다음 단계로 안내하지 않는다.

   근거: `src/config/runtime_settings.rs:33`; `src/services/turn_host.rs:178`, `:199`, `:261`.

현재 유지할 수 있는 legacy 운영은 **이미 legacy 조건을 충족하는 다른 채널·노드의 실행**이다. Herdr 매핑이 없고 해당 실행에 Herdr record·표식 등 충돌 증거가 없어야 한다. 새 작업을 다른 채널에서 시작하는 결정은 원래 요청의 실행·배달 결과를 먼저 확인한 별도 결정으로 기록한다. 이것을 원래 채널의 복귀나 대화 이전으로 기록하지 않는다.

근거: `src/services/turn_host.rs:91`, `:140`; `src/services/session_host/session_record.rs:8`.

다른 Herdr 채널을 다시 운용할 때는 일반 제출 중단을 유지하고 admission stop-file과 시작 환경의 정지 조건을 해제한 뒤 dcserver를 재시작한다. 설정된 Herdr 채널이 있는 runtime에서 `admission="open"`을 확인하고 승인된 시험 입력을 검증한 후 일반 제출을 재개한다. 파일 제거만으로 이미 latch된 프로세스가 열리지 않는다.

근거: `src/services/herdr_admission.rs:38`, `:48`, `:53`, `:78`; `src/server/routes/health_api/runtime_profile.rs:20`; `scripts/e2e/tui_relay/herdr.py:92`.

### 3.3 살아 있는 실행을 보존해야 하는 경우

살아 있는 Herdr 프로세스·pane·진행 턴을 그대로 tmux에 넘기는 절차는 제공하지 않는다. 프로세스를 유지해야 하면 Herdr endpoint와 실행 경로를 유지하고 서버 교체와 같은 채널 전환을 연기한다.

provider 대화 resume은 새 프로세스에서 기록을 재개하는 동작이다. 기존 프로세스의 보존·이전과 구분해 검증한다([O-U-5]). resume 실측이 성공해도 §3 첫머리의 Claude legacy gate 차단이 해소되지는 않는다.

retire의 다음 거절을 강제로 해제하지 않는다.

| 결과 | 대응 |
|---|---|
| `ProviderRunning` | 실행을 유지하거나 명시적 종료를 별도로 결정 |
| `Unproven("no recorded pane")` | pane 없는 Pending을 CLI retire로 해결할 수 없음. 원본 유지·조사 |
| 기록 없는 root shell | root shell 비교만으로 retire 불가. 대상 확인 후 종료 필요성을 검토 |
| root 교체·provider 미검증·snapshot 불완전 | 연결·소유권·실행 증거 조사. 조회 실패를 종료 증거로 쓰지 않음. 재시작으로 복원된 셸은 프롬프트로 안정돼 `root_replaced`로 보인 뒤 retire·`/clear`를 다시 시도 |
| `Changed(...)` | row가 변했으므로 다시 관측 |
| `NoLocalEndpoint` | 원래 endpoint를 확보한 뒤 재관측 |
| `NoRow(...)` | 유일한 대상이 없음. 임의 대상 선택 금지 |

근거: `src/cli/herdr.rs:92`, `:199`, `:259`.

### 3.4 비상 정지와 강제 종료

즉시 입력을 막아야 하면 배출 전에 admission을 닫는다. 진행 프로세스는 유지되지만 대기 입력의 처리·복구 결과까지 보장되는 것은 아니다. 이 경우 §3.2의 정상 배출을 통과했다고 기록하지 않고 원래 요청별 결과를 확인한다([O-U-4]).

강제 종료는 별도 운영자 결정이다. `runtime.herdr_terminate_enabled=true`를 필요한 기간에만 허용하고 다음 명령을 실행한다.

```sh
<ADK> herdr terminate \
  --session-key <verified-session-key> \
  --execution-nonce <verified-execution-nonce> \
  --reason <non-secret-reason>
```

nonce는 `herdr status`에 나오지만 **session key와 pane ID는 나오지 않는다.** `/api/sessions`는 session key 후보를 제공하지만 channel·hosted nonce 결합을 제공하는 응답은 아니다. [O-U-6]에서 대상 관계를 확인할 수 없으면 강제 종료하지 않는다.

근거: `src/cli/herdr.rs:26`, `:335`; `src/server/routes/agents_crud.rs`.

CLI는 loopback API에 POST 한 번을 보낸다. redirect·자동 재시도·proxy를 사용하지 않고 최대 120초 응답을 기다린다. 서버는 loopback peer, Origin 부재, 인증 principal을 검사한다. `server.auth_token`이 비어 있지 않으면 관리자 Bearer가 필요하다. 인증정보를 명령 예시나 운영 기록에 넣지 않는다.

근거: `src/cli/herdr.rs:61`; `src/cli/client/transport.rs:78`; `src/server/routes/herdr_terminate.rs:35`.

성공은 HTTP 200과 `result="retired"`뿐이다. 서버는 pane 종료 확인·row retire·hold 해제·포착한 턴의 정산을 수행한다. `retire`와 동시에 실행하지 않는 것을 운영 정책으로 한다. terminate 성공도 legacy 전환 성공이 아니다.

근거: `src/cli/herdr.rs:69`; `src/server/routes/herdr_terminate.rs:102`; `src/services/discord/herdr_terminate.rs:214`, `:250`, `:299`, `:417`.

- `disabled`, `refused`, `gate_refused`, `not_sent`: 원인을 해결하고 대상을 재관측한다.
- `confirmation_required`: 서비스는 확인을 대신 주지 않는다. workspace/group 전체 종료로 확대하지 않는다.
- `provider_survived_close`: pane close 후 provider 생존이 확인된 상태다. retire 완료로 보지 않는다.
- `indeterminate`: 종료가 반영됐거나 row·hold 정리가 일부 끝났을 수 있다. 원래 key·nonce와 서버 결과 로그를 먼저 확인한다.
- 요청 연결이 끊겨도 서버 task는 계속할 수 있다. CLI 오류만 보고 즉시 새 실행을 만들지 않는다.
- 이미 Retired인데 hold가 남으면 같은 채널의 `herdr retire`로 해당 hold 해제를 재시도한다. `remains`와 durability 미확정 출력은 완료가 아니다.

근거: `src/services/discord/herdr_terminate.rs:36`, `:215`, `:250`, `:441`; `src/cli/herdr.rs:139`, `:229`.

턴 상태가 남으면 제출 중단을 유지하고 §3.1의 관측과 실제 종료·배달 결과를 대조한다. `turn-lease inspect`와 `turn-lease release`는 #8705에서 제거됐다. 종료나 배달을 확인할 수 없으면 자동으로 다시 보내지 않는다.

### 3.4.1 never-attached 실행의 정리

attach가 한 번도 되지 않은 Pending 실행(logged start 없음)은 다음 턴마다 거절된다. 거절 사유는 `herdr turn: pending execution <nonce> never attached (no logged start of <session>)`로 시작하고, 뒤의 꼬리가 아래 경우를 가른다. 같은 내용이 dcserver 로그 `event="herdr_turn_never_attached"`에 channel·session key·nonce·pane·terminate 스위치와 함께 남는다. 이 경우에 한해 session key를 거절 사유와 로그에서 얻을 수 있다(§3.4의 [O-U-6] 공백).

pane 위치는 있고 launch 증거가 없으면, 거절하기 전에 기존 launch 재탐침이 그 pane을 한 번 더 읽는다. 자기 nonce의 provider가 root shell의 자식으로 증명될 때만 증거를 한 번 기록한다. pane을 만들거나 입력하거나 닫지 않는다. create가 서버에 닿지 않은 launch(marker 실패, 두 번째 E7 거절, create `NotSent`)는 그 자리에서 자기 Pending을 Retired로 만든다. 다음 입력은 새 launch로 간다.

근거: `src/services/claude/herdr_turn/never_attached.rs:12`, `:30`; `src/services/herdr_launch.rs:448`.

**A. 증거 있음 — 꼬리 `end it with ...` 또는 `ending it needs runtime.herdr_terminate_enabled ...`**

0. 대상 확정(읽기 전용). 거절 사유나 로그에서 session key·nonce·실행 노드를 얻는다. 그 노드의 `<ADK> herdr status`에서 같은 channel·nonce가 `state pending`·`launch_evidence recorded`인지 대조한다. 다르면 멈춘다.
1. 사용자 결정: 그 노드의 `runtime.herdr_terminate_enabled`를 켤지 정한다. 이미 켜져 있으면 3으로 간다.
2. 적용: 그 노드의 live 설정에 `herdr_terminate_enabled: true`를 넣는다(§1.2 live reload).
3. 실행: `<ADK> herdr terminate --session-key <key> --execution-nonce <nonce> --reason never-attached`. `disabled`는 아무것도 읽거나 쓰지 않은 결과라 재시도해도 안전하다. 적용을 기다린 뒤 다시 실행한다.
4. 성공은 HTTP 200 `result="retired"`뿐이다. 다른 결과는 §3.4 분류를 따른다. `herdr status`에서 그 channel 항목이 사라졌는지 확인한다.
5. 1에서 켰으면 원래 값으로 되돌린다. 다음 사용자 입력은 새 launch로 간다.

operator terminate는 대기열을 건드리지 않으므로 Retired 뒤 남은 큐가 새 launch로 진행한다. `/clear`도 같은 실행을 terminate 서비스로 끝내지만 실행 시점의 대기열을 버린다. 이미 끝난 실행(pane 부재, 기록 root shell만 남음, §3.2 예외의 복원 셸)은 pane을 닫지 않고 retire한다. 스위치가 꺼져 있으면 `/clear`는 pane 종료·row retire를 하지 않고 종료 미확인을 알리지만, 큐 폐기와 세션 초기화는 그대로 한다. 막힌 동안 도착한 입력은 각자 턴으로 거절돼 소비되므로, 보존되는 것은 terminate 시점에 남은 대기열뿐이다.

근거: `src/services/discord/herdr_terminate.rs:27`, `:70`; `src/services/discord/commands/control.rs:376`; `src/services/discord/commands/control/clear_teardown.rs:121`.

**B. 위치 있음, provider 미증명 — 꼬리 `its provider in pane <pane> is not proven (...)`** (손 조치, 자동 복구가 아님)

1. `herdr status`에서 nonce와 `pane root_shell_unrecorded`(또는 `provider_unverified`)를 확인한다. 거절 사유의 pane ID를 확인한다.
2. 사용자 승인 뒤 그 노드의 release herdr 서버에서 `herdr pane process-info <pane>`으로 root shell과 자식을 확인한다. 기대와 다르면 멈춘다.
3. `herdr pane close <pane>`.
4. `<ADK> herdr retire <channel>` → `retired`. status 항목이 사라졌는지 확인한다.

**C. 위치 없음 — create 결과를 모르는 Pending** (자동 해소)

create 응답을 잃었거나 위치 기록 전에 실패해 pane이 있을 수도 있는 상태다. 그 채널의 다음 턴과 재시작 pass가 채널 전환 lease를 잡고 자동으로 해소한다. 손으로 row를 덮어쓰거나 pane을 닫지 않는다.

- 판정은 launch가 끝나고 60초가 지난 뒤에만 한다. 그 채널의 label(`<logical_key>#<nonce>` 또는 표지 이전의 `<logical_key>`)을 단 workspace만 읽는다.
- 같은 채널 label 안에 다른 실행(row가 기록하지 않은 nonce)의 provider가 binding context로 확인되면, terminate 서비스로 그 pane을 먼저 닫고 종료를 확인한다. live terminate 스위치가 꺼져 있거나 종료를 확인하지 못하면 Held다. 이때 row 쓰기·턴 정리는 하지 않는다.
- 그 launch의 provider가 binding context로 확인되면 입양한다. 위치와 증거를 한 번에 기록한다.
- 그 launch가 만든 손대지 않은 셸만 있으면 같은 서버에서 닫고, 종료를 확인한 뒤 retire한다. 다음 턴이 새로 launch한다.
- 그 launch의 흔적이 없으면 retire한다.
- 판정할 수 없으면 그대로 둔다(Held). 턴은 `has no recorded pane and is held: <사유>`로 거절되고, 로그 이벤트는 `herdr_unplaced_pending`이다. 사유는 다음과 같다.
  - 닫지 못했거나 닫은 뒤에도 남은 다른 실행의 provider(`orphan <nonce> not closed`, `unrecorded executions outlived a close`)
  - 사람이 손댄 표지 workspace(`residue_touched`)
  - 시점으로 가를 수 없는 표지 이전 셸(`legacy_unattributed`)
  - 읽기 실패
- Held의 원인을 사람이 치우면 다음 턴이나 pass가 다시 판정한다.
- 이렇게 retire된 row는 위치와 증거가 없어 tmux Return 종료 증거가 되지 않는다(`Incomplete`).

근거: `src/services/herdr_launch/unplaced.rs`; `src/services/session_host/herdr_gate.rs`(residue); `src/services/discord/herdr_terminate.rs`(`close_unrecorded`); `src/services/discord/recovery_engine/herdr_reader.rs`.

### 3.5 같은 채널의 legacy 복귀

T3에서 관리형 tmux host와 복귀 경로를 퇴역했다. Herdr에서 처리 중인 입력은 실행 신원과
종료·정산 여부를 확인한다. 다른 호스트를 만드는 복귀 동작으로 우회하지 않는다.

#### 평소에는 rex로 복귀한다. hc 채널을 Herdr로 되돌리는 절차는 비상시에만 사용한다.
1. 해당 채널의 답변이 끝나면 `kv_meta`에서 `channel_pref:terminal:<channel_id>`와 `channel_pref:terminal_move:<channel_id>` 두 행을 삭제한다.
2. 해당 채널을 맡은 노드에서 `agentdesk restart-dcserver`로 서버를 재시작한다.
3. 해당 채널에서 `/restart`를 실행한다. hc로 열린 스레드마다 한 번씩 실행한다.
4. 2단계와 3단계 사이에 온 글은 실행되지 않으므로 3단계가 끝난 뒤 다시 보낸다.
## 4. Herdr 서버 업데이트·복구

### 4.1 호환 클라이언트 업데이트 — 서버 유지

운영 정책상 호환 클라이언트 업데이트는 서버를 유지한 채 수행한다.

1. 업데이트 전 server ping 결과, 서버 프로세스 식별, 대상 실행 nonce·pane 상태를 기록한다.
2. 서버 서비스 정의와 서버 바이너리 경로를 유지하고 클라이언트만 교체한다.
3. 같은 관리 서버에 재연결하여 화면 관측과 AgentDesk 상태를 확인한다.
4. 서버 프로세스 식별과 실행 nonce의 연속성을 확인한다. 연결 실패나 버전 문자열 차이만으로 서버를 재시작하지 않는다.
5. 호환성이 부족하면 클라이언트를 이전 버전으로 되돌리고 서버를 유지한다.

[O-U-7] 이 저장소는 외부 Herdr 클라이언트 업데이트·attach의 호환성을 구현하지 않는다. 실제 사용할 클라이언트 버전 쌍을 격리 서버에서 측정한다. 클라이언트 분리·재연결 중 provider 프로세스와 AgentDesk 응답 회수가 유지되는지 확인한다.

Adapter의 서버 식별은 socket peer PID와 OS 시작 식별을 사용한다. metadata, pane ID 또는 버전 문자열만으로 같은 서버 프로세스라고 판단하지 않는다. 일반 handshake는 protocol만 보고, 사용자 기본 서버 판정은 protocol과 최소 버전(0.9.3)을 함께 본다.

근거: `src/services/session_host/herdr/transport.rs:106`, `:313`, `:319`, `src/services/session_host/herdr/policy/peer.rs:112`, `:117`.

### 4.2 실행 서버 교체 — 별도 승인·정리

운영 정책상 서버 교체에는 별도 승인, 대상 노드·관리 서버·영향받는 모든 pane의 목록, 종료할 실행과 보존할 기록, 교체 버전 및 되돌릴 바이너리를 명시한다. 클라이언트 업데이트 승인에 서버 교체를 포함시키지 않는다.

1. §3.1–§3.2의 **제출 중단·배출·admission 정지**를 수행한다. 같은 채널의 legacy 복귀를 시작하는 작업으로 해석하지 않는다.
2. 영향을 받는 모든 실행을 정상 종료·retire하거나 별도 승인한 종료 절차를 수행한다. 살아 있는 실행을 보존해야 하면 교체를 연기한다.
3. 서비스 관리자의 재기동 정책을 확인한다([O-U-1]). 정지 직후 자동으로 다시 뜨는 상태에서 바이너리 교체를 진행하지 않는다.
4. 지정한 관리 서버만 정지한다. 저장소의 격리 서버 코드에는 `<HERDR_BIN> server stop`과 `<HERDR_BIN> server`가 사용된다. 이를 운영 서비스의 완성된 lifecycle 절차로 간주하지 않는다.
5. 기존 바이너리와 설정·대화·배달 기록을 보존하고 새 서버를 명시적으로 기동한다. 사용자 기본 서버에는 호환 조건(protocol 22, 0.9.3 이상 안정판)이 필요하다. protocol이 바뀐 서버는 adapter 검증·변경을 별도 작업으로 다룬다.
6. **일반 제출 중단을 유지한 채 읽기 전용 검사를 마친다.** ping, socket 접근, 새 서버 식별, endpoint, 사용자 기본 서버의 프로세스 식별 정보, row·hold를 확인한다.
7. **admission stop-file과 시작 환경의 정지 조건을 해제하고 dcserver를 재시작한다.** 설정된 시험 채널의 runtime에서 `admission="open"`과 준비 상태를 확인한 뒤 승인된 시험 입력만 보낸다. 첫 입력·후속 입력·원래 요청의 응답 회수를 검증한다. 시험 통과 후 일반 제출을 재개한다.
8. 실패하면 일반 제출 중단을 유지하고 필요한 admission 정지를 다시 적용한다. 새 시험 실행의 종료·기록을 확인한 뒤 이전 바이너리로 되돌리는 절차를 적용한다. 이전 바이너리를 다시 띄웠다는 사실을 이전 provider 프로세스 복원으로 기록하지 않는다([O-U-5]).

admission을 닫은 채 시험 입력을 요구하지 않는다. latch된 프로세스에서 stop-file만 제거해도 시험은 계속 거절될 수 있다. 재시작 후 `open`을 확인한 경우와 대조하는 검증을 [O-U-1]에 포함한다.

근거: `src/services/turn_host.rs` (`configured_turn`); `src/services/session_host/herdr_gate.rs:635`; `src/services/herdr_admission.rs:40`, `:45`, `:68`; `scripts/e2e/tui_relay/herdr.py:92`; `src/server/routes/health_api/runtime_profile.rs:15`; `src/services/session_host/herdr/launch_host_real_tests.rs:48`, `:68`, `:92`; `src/services/session_host/herdr/model.rs:21`; `src/services/session_host/herdr/policy/peer.rs:112`.

[O-U-5] provider 정상 종료, Herdr 서버 완전 종료·재기동 시 provider 프로세스 소멸, 새 Herdr 프로세스에서의 대화 resume은 격리 환경에서 측정한다. experimental live handoff나 실행 중 프로세스 이동을 기본 안전성의 전제로 사용하지 않는다. 이 측정으로 같은 Claude 채널의 legacy 전환 차단을 해소했다고 판정하지 않는다.

### 4.3 서버 비정상 시 복구

1. 새 admission을 닫고 원래 요청·row·hold·대화·배달 기록을 유지한다.
2. read-only ping, snapshot, process-info와 `herdr status`로 연결 불능·pane 부재·provider 종료·교체를 구분한다. socket 연결 오류만으로 서버 종료나 작업 실패를 확정하지 않는다.
3. 서버와 pane이 살아 있으면 접속 환경·권한을 복구하고 재조회한다. 새 pane 생성·prompt 재전송·다른 노드 실행으로 우회하지 않는다.
4. dcserver만 재시작했다면 restart reader가 원래 Bound 실행을 재조회한다. 확인된 실행과 source baseline만 재연결한다. Pending은 이 패스에서 실행하지 않는다.
5. 서버가 교체되었거나 pane/root/provider 증거가 달라졌다면 원래 실행을 채택하지 않는다. 종료를 증명할 수 있으면 retire하고, 증명하지 못하면 원본을 유지하여 조사한다.
6. 서버 재기동이 필요하면 §4.2의 승인·정리 절차를 따른다. 일반 제출 중단을 유지하고 admission 재개·승인된 시험·원래 요청의 결과 및 배달 대조를 마친 후 일반 제출을 재개한다.

근거: `src/services/session_host/herdr/model.rs:206`; `src/services/discord/recovery_engine/herdr_reader.rs:26`, `:178`, `:280`; `src/services/discord/tui_prompt_relay/herdr_source.rs:271`; `src/cli/herdr.rs:199`, `:259`.

dcserver 재접속은 provider 응답을 자동으로 재실행하는 경로가 아니다. Claude 자신의 clear Pending은 source를 복원하지 않고 입력을 허용할 수 있다. 다른 실행의 Pending이나 baseline 부재를 같은 조건으로 취급하지 않는다.

근거: `src/services/discord/tui_prompt_relay/herdr_source.rs:271`, `:291`.

## 5. 확인 명령표

아래는 운영 시 사용할 명령·API다. 문서 작성 과정에서는 실행하지 않았다. API는 대상 노드의 승인된 local 접근·인증 경로를 사용한다. 인증정보는 기록하지 않는다.

### 5.1 읽기 전용 확인

| 시점·목적 | 명령 또는 API | 기대 결과와 한계 | 근거 |
|---|---|---|---|
| 서버 확인 | Socket API `ping`: `{"id":"ops-ping","method":"ping","params":{}}` | 같은 id의 `result.type="pong"`, `protocol=22`. 사용자 기본 서버는 0.9.3 이상 안정판만 받는다. ping만으로 프로세스 연속성을 증명할 수 없다. | `src/services/session_host/herdr/model.rs:208`, `:434`, `src/services/session_host/herdr/observe.rs:33`, `src/services/session_host/herdr/policy/peer.rs:112` |
| 서버 pane 목록 | Socket API `session.snapshot` | `result.type="session_snapshot"`와 snapshot. pane ID만으로 AgentDesk 실행 소유권 판단 불가 | `src/services/session_host/herdr/model.rs:169`, `:238`, `:277` |
| 대상 pane 프로세스 | Socket API `pane.process_info`, params `{"pane_id":"<verified-pane-id>"}` | shell/foreground 정보. 실행 확인에는 nonce와 OS 시작 증거가 추가로 필요 | `src/services/session_host/herdr/model.rs:173`, `:245`; `src/services/discord/recovery_engine/herdr_reader.rs:51` |
| 설정 반영·admission | `GET /api/health/detail` | `herdr.configured_channels`, endpoint `local`, `restart_required`, `admission`. `last_e7="never"`는 E7 성공이 아님 | `src/server/routes/health_api/runtime_profile.rs:15` |
| 실행·hold 현재 관측 | `<ADK> herdr status` | `executions`, `other_input_holds`; launch evidence와 pane 상태. Retired는 hold가 남을 때만 표시됨 | `src/cli/herdr.rs:299`, `:317` |
| 현재 턴 | `GET /api/health/detail` | 해당 provider·채널의 `mailboxes`에서 `has_cancel_token`, `agent_turn_status`, `queue_depth`, `queue_holds_input`, `front_wait`(아직 보내지 않은 큐 맨 앞 입력) 확인 | `src/services/discord/health/mailbox.rs`의 `MailboxHealthSnapshot` |
| 대기 intervention·relay | `GET /api/channels/<channel>/watcher-state` | `has_pending_queue`와 이용 가능한 mailbox·relay 필드. `unread_bytes=null`은 0이 아님. O drain 전체 증명 불가 | `src/server/routes/domains/runtime.rs:109`; `src/server/routes/queue_api.rs:267`; `src/services/discord/health/snapshot.rs:78`, `:117` |
| dispatch 참고 조회 | `GET /api/channels/<channel>/queue` | `dispatches` 목록. mailbox 입력 목록이나 확실한 배출 판정으로 사용하지 않음 | `src/server/routes/queue_api.rs:20` |
| 종료 session key 후보 | `GET /api/sessions` | `sessions[].session_key`, provider·instance·agent. 조회 상태 필터가 있고 channel/nonce 결합은 없음. [O-U-6] 필요 | `src/server/routes/agents_crud.rs` |

Socket API는 코드의 line-delimited JSON 방식으로 요청마다 별도 연결을 사용한다. framing 소스에는 미검증 가정이라는 주석이 남아 있다. [O-U-8] 채택 바이너리에서 실제 framing·필수 응답 필드·오류 응답을 격리 환경으로 확인한다.

근거: `src/services/session_host/herdr/wire.rs:1`, `:49`; `src/services/session_host/herdr/transport.rs:1`, `:105`.

health의 reconnect 카운터는 최신 pass의 요약이다.

- `published`: source를 복원했거나 자신의 clear를 기다리며 입력을 허용한 실행.
- `withheld`: 읽힌 불일치·부재 및 기타 보류 결과의 합계. 모두 영구 거절이라는 뜻은 아니다.
- `unknown`: 읽지 못했거나 판단할 수 없는 실행.
- `pending`: 다음 턴에 맡긴 Pending.
- `input_holds`: pass가 센 캐시. 첫 pass 전에는 `not_counted_yet`, 읽기 실패는 `unreadable`.

health 요청은 현재 hold 파일을 새로 읽지 않는다. CLI의 현재 관측을 함께 확인한다. `published>0`만으로 대상 채널이 복구됐다고 선언하지 않는다.

근거: `src/services/discord/recovery_engine/herdr_reader.rs:74`, `:178`, `:319`; `src/server/routes/health_api/runtime_profile.rs:50`.

`herdr status`의 `provider_running`은 provider가 존재한다는 뜻이다. 진행 턴 완료를 뜻하지 않는다. `root_shell_unrecorded`, `root_replaced`, `provider_unverified`, `unreadable`, `no_location`, `no_local_endpoint`를 정상 은퇴·복귀 상태로 취급하지 않는다.

근거: `src/cli/herdr.rs:259`, `:299`.

설정된 Herdr 채널이 없는 runtime의 `admission="not_evaluated"`는 정상 표현이다. Herdr 시험 입력을 수행할 runtime의 `open` 확인과 구분한다.

근거: `src/server/routes/health_api/runtime_profile.rs:20`.

### 5.2 변경 명령의 결과 확인

| 절차 | 명령 | 기대 결과·실패 시 정지 조건 | 근거 |
|---|---|---|---|
| 실행 은퇴 | `<ADK> herdr retire <channel>` | `retired`와 `no input hold is left`. row와 hold 결과 모두 확인. legacy 전환 증거로 사용하지 않음 | `src/cli/herdr.rs:139`, `:199`, `:285` |
| 명시적 강제 종료 | `<ADK> herdr terminate --session-key <key> --execution-nonce <nonce> --reason <reason>` | HTTP 200, `result="retired"`만 성공. 다른 결과나 연결 오류에서 임의 재실행 금지 | `src/cli/herdr.rs:26`, `:61`; `src/server/routes/herdr_terminate.rs:102` |
| 부팅 설정·admission latch 재평가 | 대상 runtime의 `<ADK> restart-dcserver` | CLI 결과 후 detail에서 설정·readiness 확인. Herdr 서버 식별과 실행 연속성 별도 확인. 같은 채널 복귀 수단이 아님 | `src/cli/args.rs:32`; `src/cli/dcserver.rs:430`; `src/server/routes/health_api/runtime_profile.rs:35` |
| 승인된 관리 서버 정지·기동 | 관리 서버 환경의 `<HERDR_BIN> server stop`, `<HERDR_BIN> server` | 저장소에는 격리 서버 사용만 확인됨. 운영 manager와 권한은 [O-U-1], 프로세스 소멸은 [O-U-5] 확인 | `src/services/session_host/herdr/launch_host_real_tests.rs:48`, `:68`, `:92` |

admission stop-file 설정·해제는 파일 시스템 운영 조치다. 전용 AgentDesk CLI 명령은 아니다. 실제 경로를 문서 예시에서 추정하지 않는다. 정지 해제 후 재시작과 detail 관측을 포함한다.

근거: `src/services/herdr_admission.rs:48`, `:70`; `src/server/routes/health_api/runtime_profile.rs:20`.

## 6. 시험 채널 gate와 dcserver 재시작 관측

운영 변경 후 별도로 승인된 시험 채널에서 수행한다. 아래 하네스는 입력을 보내거나 관측 파일을 생성한다. 문서 작성만을 위해 실행하지 않는다. 일반 제출 중단과 시험 입력 허용을 별도로 관리하고, 시험 전에 Herdr admission이 `open`인지 확인한다.

### 기본 endpoint 배포 검증 (#8681)

1. 배포 SHA와 실행 노드를 기록한다. Herdr 기본 배정 시험 채널은 명시 목록에서 제외하고, `tmux_channels`는 비워 둔다. 해당 provider의 실행 스위치와 O writer 준비 상태를 확인한 뒤 `agentdesk config validate <path>`을 실행한다.
2. dcserver 재시작 후 `/api/health/detail`의 `herdr.configured_channels`와 시험 채널을 대조한다. Herdr admission은 `open`이고 migration 거절 없이 후보 배정이 적용되어야 한다.
3. 기본 배정 채널에서 단일 시험 입력(E-1)을 완료한 후 실행 노드의 `<ADK> herdr status`로 같은 채널의 새 nonce를 확인한다. `provider="claude"`, `state="bound"`, `pane="provider_running"`, `launch_evidence="recorded"`, `input_hold=null`을 확인한다. pipe 셀은 비터미널 프로세스의 시험 입력 완료를 확인한다.
4. 재시작과 관측 시각, 채널과 nonce, 상태 행, E2E 리포트 경로를 남긴다.

### 6.1 첫 Claude gate

공통 인자는 다음과 같다.

```text
--cell claude-herdr
--channel-id <test-channel>
--base-url <target-node-loopback-base>
--herdr-endpoint <endpoint-key>
--herdr-status-bin <same-runtime-adk>
```

하네스와 status CLI는 API 대상 노드의 같은 runtime에서 실행한다. readiness 검사는 배포된 서버의 `herdr.channel_endpoints[채널 ID]`가 지정한 `--herdr-endpoint`와 같고 해당 endpoint의 `local`이 `true`일 때만 통과한다. 다른 채널에 원격 endpoint가 있어도 대상 채널 판정에는 영향을 주지 않는다.

근거: `scripts/e2e/tui_relay/herdr.py`의 `local_channel_endpoint`와 `ready`.

운영 정책상 첫 gate는 E-1 → E-3 → E-2 → E-15 → E-50을 순서대로 한 번씩 실행하고 시나리오별 `status=pass`를 확인한다. 종료 코드 0, `known_gap`, `unexpected_pass`, `not_applicable`을 pass로 바꾸지 않는다. 각 실행에 고유 run ID와 output을 사용한다.

```sh
python3 scripts/e2e/run_tui_relay.py <common-args> \
  --no-reset-before-each --filter <scenario> \
  --run-id <unique-run> --output <unique-output>

python3 scripts/e2e/post_deploy_turn_smoke.py judge \
  --report <output>/report.claude-herdr.json \
  --scenarios tests/e2e/tui_relay/scenarios \
  --scenario E-50 --cell claude-herdr \
  --channel-id <test-channel> --driver-rc <driver-rc>
```

단채널 시험은 detail HTTP 200, 대상 채널의 부팅 시 로컬 endpoint 배정과 현재 CLI row·hold를 확인한다. 정상 row는 Bound, 해당 provider, `provider_running`, `launch_evidence="recorded"`, 유효 nonce, hold 없음이어야 한다. cold 관측에는 row 부재가 허용된다. 공유 노드의 전체 상태는 배포 검사에서 따로 확인한다.

E-50은 지원된 `!clear` 거절 답장을 실패로 처리한다. clear 완료·거절은 해당 송신 응답 이후 답장을 기준으로 관측한다. 이 gate를 stop·terminate·전체 재시작 시나리오나 Codex·Mac 두 대 검증으로 확대 해석하지 않는다. 다른 채널의 gate 성공은 §3의 대상 채널 legacy 복귀 증거가 아니다.

근거: `scripts/e2e/tui_relay/herdr.py:25`; `scripts/e2e/run_tui_relay.py:3828`, `:4004`.

### 6.2 운영자가 수행한 dcserver 재시작 관측

살아 있는 정상 Herdr 실행에 대해 먼저 mark한다.

```sh
python3 scripts/e2e/run_tui_relay.py <common-args> \
  --herdr-restart-observe-only mark \
  --herdr-restart-mark <unique-mark.json> \
  --output <unique-mark-output>
```

운영자가 dcserver만 재시작한 뒤 같은 대상과 mark로 verify한다.

```sh
python3 scripts/e2e/run_tui_relay.py <common-args> \
  --herdr-restart-observe-only verify \
  --herdr-restart-mark <unique-mark.json> \
  --output <unique-verify-output>
```

이 모듈은 서버를 재시작하지 않는다. verify는 재접속 관측 뒤 후속 턴을 보낼 수 있으므로 admission과 제출 통제를 준비한다. `--herdr-isolated-server`, `--restart-script`, 재시작 단계가 있는 후속 시나리오를 병용하지 않는다. gate와 mark/verify의 output을 분리한다.

근거: `scripts/e2e/tui_relay/herdr_restart.py:1`, `:21`, `:105`, `:126`.

재접속은 대상 채널의 정상 CLI row와 mark의 pane ID·nonce가 일치하는지 확인한다. 타 채널의 재접속 완료를 기다리지 않는다.

근거: `scripts/e2e/tui_relay/herdr.py`의 `current_row`, `scripts/e2e/tui_relay/herdr_restart.py`의 `run`.

`server_uptime` 판정은 mark 완료 후 경과와 uptime을 비교한 추정이다. boot ID 수준의 incarnation 증명이 아니다. mark에 완료 시각·지원된 부팅 시계가 없으면 새 mark가 필요하다. uptime 부재는 `not_proven`, 충분한 재시작 증거가 없으면 `not_observed`다. 별도 운영자 재시작 증거를 보존한다. 이 관측으로 Herdr 서버 교체를 증명하지 않는다.

근거: `scripts/e2e/tui_relay/herdr_restart.py:12`, `:42`, `:81`.

## 7. 아직 운영 경로에 연결되지 않은 stop settlement

현재 생산 빌드의 provider-terminal stop settlement는 hard-false다. `runtime.herdr_cancel_enabled=true`를 설정해도 활성화할 수 없다. stop intent·terminal 정산·중단 안내 재전달 관련 코드를 현재 운영 보장으로 사용하지 않는다.

근거: `src/services/provider/cancel_token_claude_interrupt.rs` (`herdr_stop_settlement_available`, `herdr_cancel_enabled`).

채널 홈 위임의 부팅 경로와 CLI는 제거됐다. 위임 명령으로 stop settlement를 대신하지 않는다.

[O-U-9] 향후 stop settlement 활성화 시 별도 운영 문서와 검증이 필요하다. 중단 안내 송신 뒤 durable ACK 전 장애, fallback 안내 중복, receipt가 남은 상태의 재시작·롤백을 측정한다. 검증 전 정확히 한 번 안내나 안전한 자동 정산을 약속하지 않는다.

## 8. 운영 기록과 미확인 항목

### 8.1 작업 결과 기록

안전한 중단·서버 교체·장애 복구마다 다음을 기록한다.

- 대상 노드·runtime·채널과 승인 범위.
- 전후 서버 식별·버전, 실행 nonce, retire 및 hold 해제 결과.
- 진행 턴·대기 입력·배달 책임의 확인 결과와 미확인 항목.
- 위임 사용 시 반환 완료와 열린 intake 확인.
- 전후 설정 반영·readiness, admission 상태와 승인된 시험 결과.
- 적용되는 미확인 항목의 증거 위치 또는 작업 중단 사유.
- 같은 채널의 legacy 전환은 현재 미지원이라는 제한과 후속 기능 상태.

이 runbook의 존재나 초안 승인만으로 #5340의 실기기 검증·운영 책임 이전·서버 종료 승인·같은 채널 복귀가 완료된 것은 아니다.

### 8.2 미확인 항목 대장

확인 담당은 역할별 책임이다. 코디네이터가 실제 담당자를 지정하고 증거 위치를 기록한다. 담당 지정·방법·완료 증거가 빠진 항목은 완료 처리하지 않는다.

| 안정 ID | 항목 | 확인 담당 | 방법 | 완료 증거 |
|---|---|---|---|---|
| O-U-1 | 서비스 관리자·버전 고정·재기동 방지·socket 권한·admission 재개 | 노드 운영 담당 | 비밀값을 출력하지 않고 서비스 정의·파일 메타데이터 확인. 격리 환경에서 자동 재기동·비허가 연결 검사. stop-file latch 후 파일만 해제한 경우와 dcserver 재시작 후 시험을 대조 | 배포물 식별, 서비스·권한 점검 기록, latch 유지 시 입력 거절 및 재시작 후 `open`·시험 성공 기록 |
| O-U-2 | 노드별 O·프로젝트·도구·MCP·provider 준비 | O 담당과 provider·프로젝트 담당 | 각 Mac의 실제 개발 작업 확인. checkpoint 누락, writer 미선택·수락 불가, Codex hook 조건 미충족, `--no-daemon` 미지원 조건을 각각 격리해 준비 판정 확인 | 노드별 준비표, 조건별 거절 증거, cwd·도구·MCP 사용과 응답 회수 기록 |
| O-U-3 | Mac 두 대 전달·후속 입력·단절 후 결과 회수 | 다중 노드 검증 담당 | 양쪽 시험 채널 동시 실행, 연결 단절 중 완료, 재연결 후 원래 요청별 배달 대조 | 노드·provider·nonce·요청별 결과 및 배달 대조표 |
| O-U-4 | 제출 통제와 배출을 증명할 운영 관측 | intake·O 운영 담당 | intervention·pending dispatch·미배달·진행 중 POST를 각각 만들고 관측과 실제 처리 대조. 관측 실패도 포함 | 제출 중단 적용 범위, 각 미완료 책임의 관측·해소 기록. 증명 불가 시 중단 기록 |
| O-U-5 | 정상 종료·서버 종료 시 프로세스 소멸·Herdr 대화 resume | provider 검증 담당 | 격리 실행의 PID·시작 식별·대화 기록을 종료·재기동 전후 비교. 새 프로세스 resume과 기존 프로세스 보존을 구분 | 종료 확인, 전후 프로세스 식별, 기록 보존 및 새 Herdr 실행의 resume 결과. legacy 전환 해소 증거로 사용하지 않음 |
| O-U-6 | channel·session key·nonce·pane의 안전한 결합 | 종료 작업 담당 | status, sessions API, 원래 실행 생성 기록을 대조해 유일한 대상을 확인 | 대상 결합표와 확인 시각. 유일성 미확보 시 종료 중단 기록 |
| O-U-7 | 호환 클라이언트 업데이트의 서버 유지 | Herdr 클라이언트 검증 담당 | 실제 버전 쌍으로 detach/update/attach 수행, 서버 식별·nonce·응답 회수 연속성 확인 | 버전 쌍, 동일 서버·실행 증거, 연결 전후 결과 회수 기록 |
| O-U-8 | 채택 서버의 Socket API framing·필수 필드 | adapter 검증 담당 | 격리 서버의 read-only ping/snapshot/process-info와 오류 응답을 framing·schema와 대조 | 바이너리 식별, 비민감 요청·응답 검수 결과와 불일치 목록 |
| O-U-9 | 향후 stop settlement 활성화·롤백 | 취소·terminal 계약 담당 | 생산 연결 확보 후 송신→ACK 사이 장애, fallback 중복, 남은 receipt의 재시작·롤백 검증 | 활성화 구현 SHA, 계약별 결과·durable 증거. 현재 hard-false는 통과로 기록하지 않음 |
| O-U-10 | 같은 Claude 채널의 명시적 legacy 전환 | 전환 기능 담당과 독립 검수 담당 | §3.5 계약 구현 후 동일 채널의 전체 복귀·첫 턴·후속 턴·관리 명령 확인. 표식 전환 누락 및 다른 채널 성공 대체 뮤턴트 검증 | `i5340_legacy_return` 구현 SHA, 이전 기록 보존·CAS·증거 전환·중간 입력 차단 증거, 동일 채널 시험 및 두 뮤턴트 실패. 현재 `[후속 이슈 미발급]` |

## 9. Herdr 책임 이전과 연결 코드 기록 — #5340

### 9.1 기준과 판정 범위

기준 커밋 **S = `b3006723b4f0cd9d850b9a479f2f1f3a8b582166`**. 이 절의 모든 `경로:줄` 좌표는 S를 가리킨다. 변경 이력은 별도 커밋 SHA로 표시한다.

이 절은 `docs/agent-maintenance/herdr-runbook.md`의 §9 전체 교체본이다. 지정 커밋의 코드·diff를 정적으로 검토했다. 파일·브랜치를 변경하지 않았고 cargo·시험·네트워크를 사용하지 않았다. `agentdesk.yaml`, `launchd.env`, 런타임 디렉터리의 값도 읽거나 기록하지 않았다.

상태는 다음처럼 구분한다.

- **운영 연결됨**: 생산 진입점에서 소비하는 경로를 코드로 확인했다. 스위치·사전조건이 필요하며 실제 배포 활성화나 실기기 성공을 뜻하지 않는다.
- **구현 제공**: 메서드·adapter·registry 제공은 확인했다. 해당 생산 소비자 연결과 운영 이전 실적은 별도로 확인한다.
- **휴면**: 생산 경로가 명시적으로 차단되어 현재 운영 실적으로 집계할 수 없다.
- **예정**: 아직 확보하지 못한 기능이나 후속 검증 대상이다.

Claude와 Codex 실행기는 생산 dispatch에 연결되어 있지만 각각 기본 꺼짐 스위치를 사용한다. 실제 활성화와 운영에서 이전된 책임 범위는 [R-U-01], provider별 실기기 결과는 [R-U-02], [R-U-03]이다. 구현 제공·휴면·예정 상태를 이전 실적에 포함하지 않는다.

근거: `src/services/discord/router/message_handler/provider_dispatch.rs:188`, `:358`, `:416`, `:435`; `src/services/turn_host.rs:199`, `:217`.

`InteractiveSessionHost`는 관측과 비파괴 입력 경계다. 생성·종료·실행 정체성·취소 라우팅까지 하나의 trait로 통합된 것은 아니다. 생성과 명시적 종료는 별도 연결 코드가 담당한다.

근거: `src/services/session_host.rs:1`; `src/services/session_host/traits.rs:7`.

모든 미확인 항목은 안정 ID `[R-U-nn]`로 참조한다. 확인 담당·방법·완료 증거는 §9.7에서 정의한다. 역할별 담당자의 개인 지정은 [R-U-19]로 관리한다.

### 9.2 책임과 생산 소비 경로

‘이전 담당’은 비교할 legacy 구현 좌표다. legacy 구현 삭제나 전체 운영 전환을 뜻하지 않는다.

**기록된 실행의 reader/view와 Codex 창 제목 관측은 운영 연결됨이다. 공통 `HerdrHost` 관측 facade의 각 메서드는 구현 제공 상태이며 생산 소비자 연결 여부를 별도로 표시한다.**

#### 9.2.1 실제 소비 경로가 연결된 책임

| 책임 | 이전 담당 코드 | 생산 진입점 → 소비자 → Herdr API 및 소유자 경계 | 상태·실측 |
|---|---|---|---|
| 지속 실행용 workspace·pane 생성 | tmux 생성 `src/services/platform/tmux.rs:153`; provider 호출 예 `src/services/claude.rs`의 `execute_command_streaming`, `src/services/codex.rs`의 `execute_command_streaming` | provider dispatch `provider_dispatch.rs:358`, `:416`, `:435` → provider Herdr 실행기 → `src/services/herdr_launch.rs:302` → `src/services/session_host/herdr/launch_host.rs:122`의 `workspace.create`·`pane.send_input`. Herdr는 pane 실행 기반을 제공하고 AgentDesk는 실행 준비·Pending 선기록·위치·실행 증거를 소유 | **운영 연결됨**, provider 스위치 조건부. [R-U-01], [R-U-02], [R-U-03] |
| 첫 prompt·후속 입력과 키 전달 | tmux 입력 [pre-T3 tmux host L96](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/session_host/tmux_host.rs#L96), `:104`; legacy warm 소비자 `FollowupHost::legacy_tmux` ([pre-T3 warm followup](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/claude_tui/hosting/warm_followup.rs)) | provider dispatch `provider_dispatch.rs:358`, `:416`, `:435` → Claude `src/services/claude/herdr_turn.rs:166`, `:611` 또는 Codex `src/services/codex/herdr_turn.rs:147`, `:394`, `:529` → `HerdrTarget` mutation gate → `pane.send_text`·bracketed paste·`pane.send_keys`·`pane.send_input` (`src/services/session_host/herdr_gate.rs:386`, `:394`, `:404`, `:418`, `:424`). 대상 검증·입력 불명확 시 hold·턴 의미는 AgentDesk 책임 | **운영 연결됨**, admission·gate 조건부. [R-U-02], [R-U-03], [R-U-11], [R-U-13] |
| 기록된 실행의 pane 존재·root/provider 프로세스 증거 조회 | 공용 호스트 관측을 사용하는 `restart_execution_alive` (`src/services/discord/recovery_engine.rs`) | rehydration [pre-T3 rehydration L277](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/discord/tui_prompt_relay/rehydration.rs#L277), [pre-T3 rehydration L457](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/discord/tui_prompt_relay/rehydration.rs#L457) → restart reader `src/services/discord/recovery_engine/herdr_reader.rs:181`, `:295` → `SocketHerdrReader::of/read_pane` (`:36`, `:51`, `:55`) → registry view `src/services/session_host/herdr_registry.rs:251` → `HerdrPaneView::read_execution` (`src/services/session_host/herdr_gate.rs:554`) → `session.snapshot` (`:565`)·`pane.process_info` (`:481`, `:575`)と OS 시작 식별. 동일 서버와 저장된 실행의 대조는 AgentDesk 책임 | **운영 연결됨**. 공통 liveness·cwd·PID facade 전체의 이전으로 집계하지 않음. [R-U-08], [R-U-09] |
| 운영 상태·은퇴를 위한 기록된 pane 조회 | legacy 상태·종료 관측 | `<ADK> herdr status`·`retire`의 CLI 경로 (`src/cli/herdr.rs:171`, `:199`, `:299`) → registry view → `HerdrPaneView::read_execution` → `session.snapshot`·`pane.process_info`. 상태 해석·종료 증명·Retired CAS·hold 해제는 AgentDesk 책임 | **운영 연결됨**. 상태 조회와 진행 턴 완료는 구분. [R-U-02], [R-U-03], [R-U-12] |
| Claude 시작 확인과 권한·질문 창 | 화면 capture(#8081에서 삭제) | 새 세션의 첫 글은 Claude의 `SessionStart` 훅이 올 때까지 기다린다(`src/services/claude/herdr_turn.rs`의 `session_started`). 떠 있는 세션과 작업 중인 턴에는 바로 넣고, 권한·질문 창이 떠 있어도 막지 않는다. 들어갔는지는 transcript에 적힌 같은 본문으로만 확인한다. 앞 글의 전달을 확인하지 못했으면 알림을 남기고, 다음 글을 넣기 전에 입력창을 비운다. | **운영 연결됨**. 폴더 신뢰 창과 첫 실행 안내 창은 훅을 내지 않는다. 그때 첫 글은 들어가지 않고 대기열에 남아 30초~5분 간격으로 다섯 번까지 다시 시도되고, 끝내 안 되면 원문을 보관하고 알린다. 그 pane에서 창을 닫으면 글이 저절로 들어간다. 다음 시도는 Claude가 살아 있는 동안 그 pane을 닫지 않고 이어서 기다린다. Claude가 끝난 것이 확인됐을 때만 `runtime.herdr_terminate_enabled` 아래에서 정리하고 새로 띄운다(`src/services/discord/queue_io/input_owner/pending_recovery.rs`의 `qualified`). 사람이 연 메뉴(`/model`, `/status`)와 `Session paused` 창도 신호가 없어 알아보지 못한다 |
| Codex 시작·승인 창 관측 | legacy tmux 화면 capture [pre-T3 tmux host L116](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/session_host/tmux_host.rs#L116) | `src/services/codex_tui/signal.rs`의 `title`·`admit`이 공통 `window_title`로 `pane.get`의 `terminal_title`을 읽는다. 새 세션의 첫 글은 제목이 나올 때까지 기다리고, 제목에 `Action Required`가 있거나 `PermissionRequest` 훅이 2초 안에 왔으면 보류한다. 승인을 건너뛰는 기본 실행에서는 제목만으로 보류하지 않는다. 입력 전후로 화면은 읽지 않는다. 실행 명령은 띄우기 전에 제목을 비우고 `tui.terminal_title`을 `activity`·`project-name`으로 고정하므로, 사용자가 정한 Codex 제목 설정은 AgentDesk가 띄운 세션에 적용되지 않는다. | **운영 연결됨**. 신뢰·로그인·업데이트 창은 제목을 내지 않으므로 첫 글이 15초 뒤 폴더 이름과 함께 실패한다. [R-U-03], [R-U-13] |
| dcserver 재시작 후 같은 실행에 재접속 | 재시작 실행 확인 `restart_execution_alive` (`src/services/discord/recovery_engine.rs`) | rehydration [pre-T3 rehydration L277](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/discord/tui_prompt_relay/rehydration.rs#L277), [pre-T3 rehydration L457](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/discord/tui_prompt_relay/rehydration.rs#L457) → restart reader `herdr_reader.rs:181` → 위 reader/view의 Herdr 관측 → source attach `src/services/discord/tui_prompt_relay/herdr_source.rs:271`, `:300`. source 재등록·cursor·불일치 시 withholding은 AgentDesk 책임 | **운영 연결됨**. 재시작 연속성 [R-U-08]. 책임 전체가 Herdr로 이전된 것은 아님 |
| 명시적 강제 종료 | tmux kill `src/services/platform/tmux.rs` (T3 이전 399행) | 운영자 route `src/server/routes/herdr_terminate.rs:37`, `:89` → `terminate_registered_herdr`·`terminate_explicit_herdr` (`src/services/discord/herdr_terminate.rs:442`, `:299`) → nonce·owner 검증 (`:315`) → target 종료 gate `src/services/session_host/herdr_gate.rs:341`, `:352` → `pane.close`. 종료 재조회·Retired 전환·hold 해제·턴 정산은 AgentDesk 책임 (`herdr_terminate.rs:416`, `:420`, `:423`) | **운영 연결됨**, 별도 스위치·운영자 권한 조건부. [R-U-12] |
| Claude provider 대화 초기화 | 일반 Discord `/clear`·`!clear` | `src/services/discord/commands/control/clear_teardown.rs`의 일반 clear: 세션 종료·selector 초기화·전사 경계 기록 | native clear는 **은퇴(#7266)**. 일반 clear 경로 유지. [R-U-02] |

위 표의 `provider_dispatch.rs`, `rehydration.rs`, `herdr_reader.rs`, `herdr_terminate.rs` 축약 표기는 같은 행에서 명시한 전체 경로를 가리킨다. 표의 연결 증거는 `cfg(test)` 호출을 생산 연결로 집계하지 않는다.

#### 9.2.2 공통 관측 facade — 구현과 연결을 별도 판정

`host_for(Herdr)`는 등록된 단일 local endpoint의 읽기 전용 host를 선택한다. 선택할 수 없으면 fail-closed host를 반환한다. 이 registry 제공만으로 모든 공통 관측 소비자의 이전을 증명하지 않는다.

근거: `src/services/session_host/resolve.rs`; `src/services/session_host/herdr_registry.rs:48`, `:73`, `:77`, `:93`, `:101`, `:108`.

| facade 항목 | 확인한 구현 | 생산 소비자 연결 판정 |
|---|---|---|
| `presence`·pane 조회 | `HerdrHost.presence` → snapshot 관측. `src/services/session_host/herdr_host.rs:85`, `:103` | **구현 제공**. reader/view의 연결은 §9.2.1에 별도 기록. facade 자체의 생산 소비 경로는 [R-U-17]에서 확인 |
| `liveness` | snapshot·process-info를 liveness로 변환. `src/services/session_host/herdr_host.rs:107` | **구현 제공 / 공통 provider probe에는 미연결**. Herdr target은 host ref가 없어 `Unknown`, bool probe는 `Unobservable`. [pre-T3 session probe L197](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/provider/session_probe.rs#L197), [pre-T3 session probe L209](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/provider/session_probe.rs#L209), [pre-T3 session probe L266](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/provider/session_probe.rs#L266) |
| `execution_pid` | `pane.process_info` 결과 변환. `src/services/session_host/herdr_host.rs` (`execution_pid`) | **구현 제공**. 기록된 실행의 process stamp 관측과 공통 PID 소비자 연결을 구분. 후자는 [R-U-17] |
| `current_working_dir` | `pane.get` 결과 변환. `src/services/session_host/herdr_host.rs:121` | **구현 제공**. 공통 cwd 소비자의 생산 연결을 이 표에서 확보하지 않았음. [R-U-17] |
| `capture_screen` | capture request와 결과 변환. `src/services/session_host/herdr_host.rs:111` | **구현 제공**. Claude와 Codex 입력은 화면을 읽지 않는다(#8081). stop 관련 화면 소비 코드가 있어도 현재 hard-false 경로의 호출을 활성 실적으로 세지 않음. [R-U-04], [R-U-17] |

공통 provider probe는 Herdr에 `HostSessionRef`를 제공하지 않는다. 이 경로의 `Unknown`/`Unobservable`을 provider 종료나 facade 이전 완료로 해석하지 않는다.

근거: [pre-T3 session probe L197](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/provider/session_probe.rs#L197), [pre-T3 session probe L201](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/provider/session_probe.rs#L201), [pre-T3 session probe L209](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/provider/session_probe.rs#L209), [pre-T3 session probe L266](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/provider/session_probe.rs#L266).

#### 9.2.3 interrupt와 AgentDesk에 남는 책임

| 책임 | 현재 경계 | 상태 |
|---|---|---|
| interrupt·세션 보존형 stop | raw `HerdrHost.interrupt`는 `ctrl+c`를 구현하지만 registry의 읽기 전용 host는 interrupt를 거절한다. 제품 Escape 전달은 provider-terminal settlement에 묶여 있으며 생산 settlement는 hard-false | **휴면**. [R-U-04]. 근거: `src/services/session_host/herdr_host.rs:250`; `src/services/session_host/herdr_registry.rs:64`, `:89`; `src/services/provider/cancel_token_claude_interrupt.rs` (`herdr_stop_settlement_available`, `herdr_cancel_enabled`) |
| 같은 Claude 채널의 Herdr→legacy 전환 | launch의 Herdr 표식, Retired row witness, Claude tmux 시작 전 gate를 일관되게 전환하는 완료 기능이 없음 | **T3에서 퇴역**. 근거: `src/services/herdr_launch.rs:351`, `:569`; `src/cli/herdr.rs:285`; `src/services/session_host/session_record.rs:12`; [pre-T3 claude L1776](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/claude.rs#L1776) |

| AgentDesk에 남는 책임 | 근거 |
|---|---|
| 실행 노드·endpoint 선택과 잘못된 노드에서의 실행 거절 | `src/services/turn_host.rs` (`configured_turn`); `src/services/session_host/herdr_registry.rs:143` |
| 실행 admission과 O 준비 판정 | `src/services/turn_host.rs` (`configured_turn`); `src/services/herdr_launch.rs:65`, `:72` |
| Codex hook·daemon isolation 사전조건 | `src/services/codex/herdr_turn.rs:194`; [pre-T3 tui session launch L418](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/codex/tui_session_launch.rs#L418), [pre-T3 tui session launch L429](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/codex/tui_session_launch.rs#L429), [pre-T3 tui session launch L438](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/codex/tui_session_launch.rs#L438) |
| 실행 정체성: owner·nonce·노드·endpoint·named session·pane·process stamp·source | `src/db/dispatched_sessions/hosted_execution.rs:33`, `:44`, `:55`, `:64`, `:74`, `:88` |
| provider transcript/rollout과 실행의 결합 | `src/services/discord/tui_prompt_relay/herdr_source.rs:154`, `:210`, `:274` |
| 요청의 terminal·배달 증거·큐 해제 | writer가 보내기 전에 기록하고 결과를 확정하며, 강제 종료 뒤에도 AgentDesk 정산을 수행. `src/services/tui_o/writer/deliver/prepared.rs` (`record_outcome`); `src/services/discord/herdr_terminate.rs:416`, `:423` |
| 불명확한 입력의 hold와 복구 거절 | `src/services/claude/herdr_turn.rs:398`, `:417`; `src/services/discord/tui_prompt_relay/herdr_source.rs:281` |
| legacy 전환의 기록 보존·CAS·표식/row 일관성·중간 입력 차단 | 현재 기능 미확보. runbook §3.5의 후속 요구사항과 [R-U-16]으로 관리 |

### 9.3 실제로 줄어든 중복 코드

Claude의 tmux 후속 입력은 호스트가 대상 세션과 쓰기 권한을 확인한다. #9791에서 초안 정리와 초안에 따른 재생성을 제거했다.

| 확인한 변경 | 변경 좌표와 현재 위치 |
|---|---|
| Claude 후속 입력의 두 초안 정리 루프를 통합한 뒤 #9791에서 정리 경로 자체를 제거 | [`954d7a4cc8` 당시의 공통 정리 루프](https://github.com/itismyfield/AgentDesk/blob/954d7a4cc8d54f3b9e79b9bbefd8033095654b0b/src/services/claude_tui/hosting/host_draft.rs#L84-L165) |
| tmux 종료는 검증된 세션에서만 실행 | [pre-T3 warm followup](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/claude_tui/hosting/warm_followup.rs)의 `FollowupHost::retire`가 `session`과 `gate.admit`을 확인한 뒤 `src/services/claude_tui/host_input.rs`의 `legacy_retire`를 호출한다. |

H3 probe 이전은 이번 축소 실적으로 계산하지 않는다. 해당 변경은 호출 좌표를 session host adapter로 옮기면서 기존 probe·retry·fallback을 유지한 경계 추출이다. tmux probe 구현 제거의 증거로 사용할 수 없다.

이력 좌표: `a2808b8cb9eb732ee2f8b218ae98f8e97ffdefd9`의 [pre-T3 tmux diagnostics](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/tmux_diagnostics.rs) 및 [pre-T3 post stream exit](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/discord/tmux_watcher/post_stream_exit.rs) diff.

코드 줄 수나 삭제량은 성공 기준으로 삼지 않는다. 위 항목 이외의 중복 축소 실적은 [R-U-18]에서 생산 소비자·변경 diff·대체 동작을 대조한다.

### 9.4 새 연결 코드와 소유자 경계

여기서 소유자는 코드 구성요소의 책임이다. 개인 담당자와 정리 이슈 좌표는 [R-U-19]로 관리한다.

| 모듈·좌표 | 역할 | 소유자 경계 |
|---|---|---|
| `src/services/session_host/traits.rs:7`; `src/services/session_host/resolve.rs`; `src/services/session_host/consumer_guard.rs` (삭제됨) | 공통 host 관측·입력 경계, host 선택과 소비자 guard | AgentDesk 공통 경계. 메서드 구현 제공과 생산 소비자 연결을 구분. 생성·종료·배달 판정은 별도 책임 |
| `src/services/session_host/herdr/model.rs:180`; `src/services/session_host/herdr/wire.rs:99`, `:117`; `src/services/session_host/herdr/contract.rs` | Socket API 요청·응답·framing·결과 변환 | AgentDesk가 wire와 결과 의미를 해석하고 Herdr가 요청을 실행 |
| `src/services/session_host/herdr/transport.rs:80`, `:105`, `:143`, `:156` | local Unix socket, peer witness, 읽기 retry와 mutation 단발 전송 | AgentDesk 제어 연결. Herdr UI 클라이언트 재연결과 별개 |
| `src/services/session_host/herdr/launch_host.rs:122`; `src/services/herdr_launch.rs:302`, `:333`, `:346` | workspace/pane 생성·실행 명령, Pending 선기록과 host 표식 | Herdr는 pane 실행 기반, AgentDesk는 실행 식별·명령·준비·기록 책임 |
| `src/services/session_host/herdr_registry.rs:143`, `:176`, `:251`; `src/services/session_host/herdr_gate.rs:189`, `:302`, `:424`, `:554` | local endpoint, mutation target, 기록된 실행의 read-only view | AgentDesk가 실행 증거와 변경 권한을 검증하고 관측 결과를 해석 |
| `src/db/dispatched_sessions/hosted_execution.rs:88`, `:382`, `:423`, `:434` | hosted record와 Pending/Bound/Retired CAS | AgentDesk 저장·동시성 계약. pane ID가 실행 정체성을 대신하지 않음 |
| `src/services/claude/herdr_turn.rs:123`, `:439`, `:594`; `src/services/codex/herdr_turn.rs:121`, `:145`, `:435` | provider별 cold start·후속 입력·source 대기·결과 처리 | provider 대화·턴 의미는 AgentDesk adapter 책임 |
| `src/services/discord/tui_prompt_relay/herdr_source.rs:154`, `:210`, `:274`; `src/services/discord/recovery_engine/herdr_reader.rs:26` | native source 결합과 재시작 재조회·재등록 | 기존 source authority·binding 기록 재사용. 새 화면 기반 답변 저장소를 만들지 않음 (`herdr_source.rs:175`, `:186`, `:300`) |
| `src/services/discord/commands/control/clear_teardown.rs`; `src/services/discord/herdr_terminate.rs:298`; `src/server/routes/herdr_terminate.rs:37`; `src/cli/herdr.rs` | 일반 clear, 운영자 종료, 상태·은퇴 | AgentDesk가 정책·종료 확인·정산·은퇴를 소유하고 Herdr는 허가된 pane I/O 수행 |
| `src/services/cluster/intake_router_hook.rs:165`; `src/services/cluster/intake_worker.rs:550` | 기존 intake 배치·전달 | 멀티노드 배치·전달은 AgentDesk 책임. 대상 노드의 Herdr 제어는 local socket 경계 |
| `src/services/turn_host.rs:130`, `:261`; `src/services/herdr_admission.rs`; `src/config/session_hosts.rs`; `src/services/tui_o/channel_policy.rs:62` | 실행 host, admission, endpoint·writer 부팅 설정 | AgentDesk 진입 정책. 실제 설정·활성화는 [R-U-01] |
| [pre-T3 tui session launch L416](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/codex/tui_session_launch.rs#L416), [pre-T3 tui session launch L427](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/codex/tui_session_launch.rs#L427), [pre-T3 tui session launch L436](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/codex/tui_session_launch.rs#L436) | Codex hook capability와 daemon isolation 준비 | AgentDesk cold-launch 사전조건. 실제 노드 준비 결과는 [R-U-03] |

### 9.5 이중 경로 점검

| 함께 남아 있는 경로 | 확인한 경계와 유지 이유 | 정리·확인 방법 |
|---|---|---|
| tmux/process driver와 Herdr turn driver | `TurnHost`로 분기. Herdr branch는 즉시 반환하고 다른 driver로 fallback하지 않음. 살아 있는 Herdr record가 있는 미설정 채널도 tmux로 넘기지 않음. `src/services/discord/router/message_handler/provider_dispatch.rs:188`; `src/services/turn_host.rs:91`, `:140` | 기존 모드 유지 범위로 보존. 동일 요청의 이중 실행은 [R-U-05], [R-U-08], [R-U-10]에서 실측. 저장소 전체 호출부 판정은 [R-U-17] |
| 공통 `HerdrHost` 입력 메서드와 `HerdrTarget` mutation 경로 | registry의 공개 host는 입력·키·interrupt를 거절. 제품 입력은 대상 실행 gate를 소비. `src/services/session_host/herdr_registry.rs:48`, `:81`, `:89`; `src/services/session_host/herdr_gate.rs:424` | raw host 우회와 각 facade의 생산 소비자는 **호출부 감사**로 확인. [R-U-17]. 실기기 성공만으로 우회 경로 부재를 판정하지 않음 |
| legacy tmux와 Herdr 후속 입력 | [pre-T3 warm followup](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/claude_tui/hosting/warm_followup.rs)의 `FollowupHost::legacy_tmux`와 `FollowupHost::session`은 tmux 전용이다. Herdr 후속 입력은 `src/services/claude/herdr_turn.rs`와 `src/services/codex/herdr_turn.rs`에서 Bound 실행을 사용한다. | 사용처·대체 동작을 [R-U-17], [R-U-18]에서 확인한다. |
| legacy restart probe와 Herdr restart reader | 호스트 인식 복구는 실행을 확인할 수 없으면 기존 행을 보존함. Herdr reader는 기록된 local pane을 읽음. `restart_execution_alive` (`src/services/discord/recovery_engine.rs`); `src/services/discord/recovery_engine/herdr_reader.rs:26` | 코드 경계는 [R-U-17], 단절·서버 교체 시 실제 중복 복구는 [R-U-08], [R-U-09], [R-U-10]에서 확인 |
| 세션 보존형 stop과 운영자 terminate | Escape stop은 production settlement hard-false로 휴면. terminate는 별도 스위치·권한 뒤 close·종료 확인·은퇴·정산 수행. `src/services/provider/cancel_token_claude_interrupt.rs` (`herdr_stop_settlement_available`, `herdr_cancel_enabled`); `src/services/discord/herdr_terminate.rs:298`, `:417` | stop 연결과 취소 계약은 [R-U-04], terminate는 [R-U-12]. stop을 pane close로 대체하지 않음 |
| 기존 intake 전달과 delegated channel home | home row가 있으면 holder·epoch로 기존 `route_to_instance` 사용. worker는 같은 epoch의 intake open을 재확인. Herdr transport는 대상 노드의 Unix socket 사용. `src/services/cluster/intake_router_hook.rs:134`, `:232`; `src/services/cluster/intake_worker.rs:550`; `src/services/session_host/herdr/transport.rs:80` | 확인한 경로는 **기존 intake → 지정 holder → local Herdr socket**. 중앙 원격 Herdr 직접 제어의 필요·부재와 불필요한 이중 경로 여부는 저장소 전체 생산 호출부 감사 [R-U-17]로 판정 |

transport의 재접속과 prompt 재전송을 구분한다. 읽기만 retry하고 mutation은 witness가 일치하는 연결에서 한 번 교환한다. 입력 ACK 유실을 prompt 재송신의 근거로 사용하지 않는다.

근거: `src/services/session_host/herdr/model.rs:206`; `src/services/session_host/herdr/transport.rs:143`, `:156`.

채널 홈 위임의 과거 boot·reset 연결 설명은 현재 운영 절차로 사용하지 않는다. 해당 부팅 경로와 CLI는 제거됐다. 남은 일반 intake 전달의 실제 설정과 수용 결과는 [R-U-01], [R-U-05], [R-U-06]이다.

종료·retire·매핑 제거 후 같은 Claude 채널이 legacy로 복귀한다는 설명도 사용하지 않는다. 표식과 Retired row 증거를 전환하는 기능은 현재 미확보다. [R-U-16]이 해소되기 전 다른 채널의 성공으로 복귀를 완료 처리하지 않는다.

근거: `src/services/herdr_launch.rs:351`, `:569`; `src/services/session_host/session_record.rs:12`; [pre-T3 claude L1776](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/claude.rs#L1776).

### 9.6 실기기 검증 항목과 현재 결과

모든 항목은 미확인이다. 각 결과에는 실행 SHA, 노드별 provider/host, 시험 식별자, 관측 시각, 실행 nonce와 증거 위치를 남긴다. 운영 설정·인증값을 문서에 복사하지 않는다. 담당·방법·완료 증거의 상세 계약은 §9.7을 따른다.

| 측정 항목 | 확인할 내용 | 현재 결과 |
|---|---|---|
| Claude 생성·후속 입력·응답 회수·clear·종료 | 노드 준비와 각 지원 경로의 실제 동작. 첫 gate의 결과를 모든 시나리오로 확대하지 않음 | 미확인 [R-U-02] |
| Codex 생성·후속 입력·응답 회수·종료 | O 조건, hook·endpoint·capability·`--no-daemon`, composer와 source 결합. clear 지원 범위 별도 기록 | 미확인 [R-U-03] |
| 두 Mac 동시 실행·후속 대화 | 지정 노드·cwd·provider, 동일 실행의 후속 입력, 요청·답변 혼입과 이중 실행 여부 | 미확인 [R-U-05] |
| 대상 노드 부재 | 다른 노드로 조용히 대체하지 않는지. holder·required target·대기 또는 거절 결과 | 미확인 [R-U-06] |
| UI detach/reattach·통합 UI | UI 없이 provider·결과 수집 유지, 한 클라이언트에서 양쪽 관리 세션 확인 | 미확인 [R-U-07] |
| dcserver restart | nonce·root/provider stamp·pane 연속성, 재접속, cursor 회수, 중복 생성·제출 여부 | 미확인 [R-U-08] |
| Herdr server restart | 동일 pane ID를 동일 실행으로 오인하지 않는지. 바뀐 실행 증거와 복구 판정 | 미확인 [R-U-09] |
| 네트워크 단절·원격 작업 완료 | 재연결 후 원래 transcript/rollout 회수, blind 재실행·누락·중복 배달 여부 | 미확인 [R-U-10] |
| 입력 직후 ACK 유실 | API 요청·실제 provider 제출 횟수·hold·후속 입력 혼입 | 미확인 [R-U-11] |
| 세션 보존형 stop | 생산 연결·settlement를 확보한 뒤 취소 계약 검증. 현재 hard-false를 통과 처리하지 않음 | 현재 휴면, 미확인 [R-U-04] |
| 운영자 terminate | 정확한 대상·nonce, close·생존 재조회·Retired·hold·terminal 정산 | 미확인 [R-U-12] |
| 동일 pane ID·한글·긴 여러 줄 입력 | 노드·endpoint·nonce를 포함한 대상 정확성, paste/Enter, 잘림·턴 혼입 | 미확인 [R-U-13] |
| 유지보수 부담·실제 책임 감소 | 코드 호출 증거와 세션 관리·복구 단계·대응 시간의 전후 비교. daemon·socket·source 연결 비용도 포함 | 미확인 [R-U-14] |
| 실제 개발 작업 | 지정 Mac의 프로젝트·도구·MCP로 작업하고 AgentDesk 결과 확인 | 미확인 [R-U-15] |
| 같은 Claude 채널의 legacy 복귀 | T3에서 퇴역. 관리형 tmux 복귀를 수행하지 않는다. | Herdr 경로에서 정확한 종료·재시작의 증거를 확인 |

실기기 시험은 일반 제출 중단을 유지하고 admission `open`과 준비 조건을 확인한 뒤 승인된 시험 입력으로 수행한다. 닫힌 admission에서 시험 성공을 요구하거나 stop-file 해제만으로 latch가 풀렸다고 가정하지 않는다.

근거: `src/services/turn_host.rs` (`configured_turn`); `src/services/session_host/herdr_gate.rs:635`; `src/services/herdr_admission.rs:53`, `:78`; `scripts/e2e/tui_relay/herdr.py:92`.

### 9.7 모든 미확인 항목의 담당·방법·완료 증거

안정 ID는 항목이 완료되어도 유지한다. 여러 검증에 같은 증거를 사용할 때는 각 ID의 완료 조건을 충족하는 부분을 명시한다. 담당 지정, 확인 방법 또는 완료 증거가 없는 ID는 완료 처리하지 않는다.

확인 담당은 역할별 책임이다. 코디네이터는 [R-U-19]에서 개인 담당자를 지정한다. 실제 증거를 확보하기 전에는 아래 표의 방법을 수행했다고 기록하지 않는다.

| 안정 ID | 확인 대상 | 확인 담당 | 확인 방법 | 완료 증거 |
|---|---|---|---|---|
| R-U-01 | 노드별 실제 활성화와 운영에서 이전된 책임 범위 | 노드 운영 담당·코디네이터 | 노드별 배포 SHA·provider/host·스위치·endpoint locality·O 준비의 비민감 요약을 실제 실행과 대조. §9.2의 책임별 이전 여부 판정 | 노드별 활성화 확인표, 실제 실행·nonce, 책임별 이전/미이전 범위와 증거 위치 |
| R-U-02 | Claude 실기기 생성·후속 입력·응답 회수·clear·종료 | Claude 검증 담당 | 승인된 시험 채널에서 cold/warm, 답변 배달, 일반 `/clear`, 종료·은퇴 검증. runbook §6의 첫 gate와 추가 시나리오 구분 | 시나리오별 결과, 실행·source·nonce, 요청/답변 대조, clear·종료 증거 |
| R-U-03 | Codex 준비와 실기기 실행·후속·회수·종료 | Codex 검증 담당·O 담당 | 노드별 O ownership·accepting writer·checkpoint와 cold-launch 조건 확인. checkpoint 누락·writer 미선택·hook 조건 미충족·`--no-daemon` 미지원 각각의 거절 확인 후 정상 경로 검증 | 준비표·조건별 거절 결과, 정상 first/followup·source·배달·종료 증거. 지원하지 않는 clear 범위 명시 |
| R-U-04 | stop 생산 연결·활성화·취소 계약 | 취소·terminal 계약 담당 | hard-false를 대체하는 생산 연결을 먼저 확보. 세션 보존, Escape 전달, terminal settlement, 안내 송신→durable ACK 사이 장애와 재시작·롤백 검증 | 구현 SHA와 생산 호출 경로, 취소 계약별 결과·durable 증거·회귀 결과. 현재 hard-false는 완료 증거가 아님 |
| R-U-05 | 두 Mac 동시 실행·후속 대화 | 다중 노드 검증 담당 | 양쪽 시험 채널에서 구분 가능한 요청을 동시에 수행하고 후속 입력의 node·cwd·provider·nonce와 답변 대조 | 두 노드의 요청별 실행·배달표, 후속 실행 연속성, 혼입·이중 실행 검사 결과 |
| R-U-06 | 대상 노드 부재 | intake·channel-home 검증 담당 | 지정 holder/target을 사용할 수 없는 조건에서 요청 경로 관측. 원래 요청을 유지하고 다른 노드의 대체 실행 여부 대조 | holder·epoch·required target, 대기/거절 결과, 다른 노드 실행 부재 또는 발견한 위반 증거 |
| R-U-07 | UI detach/reattach와 통합 UI | Herdr 클라이언트 검증 담당 | UI를 분리한 동안 실행·결과 수집 확인. 재연결 후 한 클라이언트에서 양쪽 관리 세션 확인 | 클라이언트 버전, 전후 서버·실행 식별, UI 관측 증거와 요청별 회수 결과 |
| R-U-08 | dcserver restart 연속성 | 복구 검증 담당 | runbook §6.2의 mark→운영자 dcserver restart→verify. nonce·pane·root/provider stamp·source cursor·제출 횟수 대조 | mark/verify 결과, 별도 재시작 증거, 동일 실행·cursor 회수와 중복 생성/제출 검사 |
| R-U-09 | Herdr server restart·실행 교체 판정 | Herdr 서버·복구 검증 담당 | 격리 서버에서 승인된 종료·재기동 수행. socket peer 시작 식별과 pane/root/provider 증거 비교. 같은 pane ID 재사용도 확인 | 전후 서버 witness·process stamp, 원래 실행 채택/거절 근거, 단일 복구 판단과 기록 보존 결과 |
| R-U-10 | 단절 중 완료와 재연결 후 회수 | 다중 노드·relay 검증 담당 | 연결 단절 중 원래 작업 완료, 재연결 뒤 transcript/rollout·cursor·배달 대조. 재실행·누락·중복 확인 | 원래 요청 식별, source 구간·제출 횟수·배달 결과 대조표 |
| R-U-11 | 입력 ACK 유실과 hold | 입력 adapter 검증 담당 | 격리 환경에서 제출 직후 ACK 유실 주입. 요청 횟수·provider 수신·hold·다음 입력을 각각 관측 | 제출 횟수 대조, hold 발생·차단·해소 근거, 재제출·입력 혼입 검사 결과 |
| R-U-12 | 명시적 terminate | 종료 작업·terminal 검증 담당 | channel·session key·nonce·pane 결합을 확인하고 종료 수행. 실패·indeterminate·연결 유실도 포함해 생존·row·hold·정산 재조회 | 유일한 대상 결합표, API 결과, 종료·Retired·hold·terminal 증거와 실패 시 재조회 기록 |
| R-U-13 | 동일 pane ID·한글·긴 여러 줄 입력 | 입력 adapter·다중 노드 검증 담당 | 양쪽 서버의 같은 pane ID 조건에서 endpoint·nonce를 구분. 한글·여러 줄 입력, paste/Enter, 잘림·혼입 확인 | 서버·endpoint·nonce별 송수신 대조와 대상 정확성·입력 완전성 결과 |
| R-U-14 | 유지보수 부담·실제 책임 감소 | 운영 책임자·코드 감사 담당 | 같은 종류의 작업으로 전후 관리·재접속·복구 단계와 대응 시간 비교. legacy 생성·입력·kill 호출 여부는 호출부 증거로 대조 | 비교 범위·조건, 단계·시간 기록, 생산 호출 경로와 추가 daemon/socket/source 비용을 포함한 평가 |
| R-U-15 | 실제 프로젝트 개발 작업 | 각 노드의 프로젝트 담당 | 지정 Mac에서 실제 프로젝트·도구·MCP를 사용한 개발 작업 수행, node·cwd·provider·결과 회수 확인 | 작업 식별, 비민감 도구·MCP 성공/실패, 결과와 AgentDesk 배달 대조 |
| R-U-16 | 같은 Claude 채널의 안전한 legacy 복귀 | 전환 기능 담당·독립 검수 담당 | runbook §3.5의 배출·종료, owner/nonce·Retired CAS, 이전 기록 보존, 표식/row 일관 전환, 중간 입력 차단 구현 후 **동일 채널·실행 식별**의 전체 복귀·첫 턴·후속 턴·관리 명령 검증. 표식 전환 누락과 다른 채널 성공 대체 뮤턴트 검증 | 후속 이슈·구현 SHA, 계약별 증거, 동일 채널 전체 결과와 두 뮤턴트 실패. 현재 기능 없음·`[후속 이슈 미발급]` |
| R-U-17 | 저장소 전체 생산 이중 경로·raw host 우회·facade 소비자 연결 | 코드 감사 담당·독립 검수 담당 | 고정 SHA에서 `git grep`로 host selector, `host_for`, raw `HerdrHost`, `HerdrTarget`, provider dispatch, restart, intake/forwarding 호출을 찾고 `git show`로 caller를 추적. `cfg(test)`를 제외하고 스위치·hard-false·호출 가능성을 구분해 진입점→소비자→API 지도 작성 | 감사 SHA·검색 범위·호출부 목록·도달성 판정, 책임별 경로표, 중복의 유지 이유·정리 대상. 발견 항목의 이슈 좌표 또는 `[후속 이슈 미발급]`. twomac 성공만으로 완료 금지 |
| R-U-18 | 확인한 warm 통합 외의 중복 축소 | 코드 정리 감사 담당 | 변경 전후 `git diff`와 S의 생산 호출부 대조. 삭제·통합된 책임과 대체 경로 및 유지해야 할 정책 차이를 확인 | 변경 SHA·diff hunk·대체 소비 경로·동작 검증 연결표. 삭제량만으로 완료 금지 |
| R-U-19 | 개인 담당자와 추가 정리 이슈 좌표 | 코디네이터·운영 책임자 | 코드 소유자 역할과 실제 운영 담당자를 지정·대조. 미확인 ID별 개인 담당·증거 관리 책임을 지정하고 정리 항목의 실제 이슈 좌표 확인. 미발급은 그대로 표기 | 담당 지정 기록, ID별 담당·역할표, 실제 이슈 좌표 또는 `[후속 이슈 미발급]` 및 추적 책임. 실기기 결과로 대체 금지 |
| R-U-20 | #5071 선행조건 충족 | 선행 작업 담당·코디네이터 | #5071의 수용 기준과 완료 근거를 확보해 기준별로 구현·배포·검증 증거 대조. 이번 정적 검토에서 확보하지 못한 이슈 내용은 추정하지 않음 | #5071 수용 기준별 증거표, 관련 SHA·검증 결과와 선행 충족 판정 기록. 기준 또는 증거 미확보 시 미확인 유지 |
| R-U-21 | #5340 전체 완료 | 코디네이터·독립 수용 검수 담당 | #5340 수용 기준·DAG 요구사항별 증거 대조. [R-U-20] 선행조건, 실제 책임 범위, 실기기, 호출부 감사, 운영 문서와 [R-U-16] 복귀 계약을 확인. 초안 승인을 기능·운영 완료와 구분 | 수용 기준별 pass/block/해당 범위 밖 판정과 근거, 필수 미확인 항목 해소, 독립 검수 기록. 같은 채널 복귀 기능 미확보 상태에서는 해당 수용 기준 완료 금지 |

### 9.8 문서 검수와 완료 판정

저장소 루트에서 `python3 scripts/check_doc_path_refs.py`를 실행한다. 이 runbook과 호스트 이전 보고서가 인용한 파일과 줄 번호가 모두 유효해야 한다.

문서 검수는 다음 조건을 확인한다.

1. 모든 미확인 참조에 안정 ID가 있고 §9.7에 대응하는 행이 있다.
2. 각 행에 확인 담당·방법·완료 증거가 있다. 방법이나 증거가 없는 ID를 완료 처리하지 않는다.
3. 생산 연결 실적은 시험 호출이나 메서드 존재가 아니라 진입점→소비자→Herdr API 경로로 설명한다.
4. 코드 호출부 감사, 개인 담당자 지정, 선행조건·전체 수용 판정을 twomac 실측 성공으로 대체하지 않는다.
5. 같은 Claude 채널의 복귀는 현재 미지원으로 남긴다. 종료·retire·매핑 제거 또는 다른 채널의 성공을 완료 증거로 인정하지 않는다.
6. 기능과 검증이 확보되면 해당 ID의 증거를 갱신하고 ID·기준 SHA·판정 이력을 보존한다.

이 기록은 코드 책임 경계와 확인 계약의 초안이다. 문서 초안의 준비 완료는 실제 운영 책임 이전 [R-U-01], twomac 수용 [R-U-05]–[R-U-13], 저장소 전체 이중 경로 감사 [R-U-17], 선행조건 [R-U-20], #5340 전체 완료 [R-U-21]의 승인과 별개다.
