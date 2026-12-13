# Common native release artifacts

The same binary and dashboard package serves a Hub and its Runners.
Runtime configuration, credentials and workspaces stay outside the archive.
Packaging uses tracked, explicitly selected runtime assets.

## Build and inspect

Python 3.11+, the repository Rust toolchain, and the Node version in `.nvmrc`
are required. Build on the target operating system:

```sh
bash scripts/build-release.sh --profile release-fast
python -m unittest tests.test_package_release
```

`--target <rust-target>` selects the Cargo target explicitly. The shared script
uses the build token, verifies migration checksums, builds the binary and verifies
the dashboard before packaging. `--prebuilt-dashboard` uses an already verified
`dashboard/dist`; `--skip-dashboard` deliberately makes a package without UI.
Published common releases require the dashboard.

Each archive has a SHA-256 sidecar and a `release-manifest.json` recording the
source commit, checkout cleanliness, version, build profile, target architecture
and every included file digest. `runtime/release-source.json` preserves the
existing runtime provenance format. `checksums.txt` preserves installer lookup.

```sh
python scripts/verify_release_artifacts.py dist --commit "$COMMIT" \
  --version "$VERSION" --profile release-fast \
  --target aarch64-apple-darwin --target x86_64-pc-windows-msvc \
  --target x86_64-unknown-linux-gnu
```

Verification rejects missing or duplicate targets, dirty source identity, wrong
commit/version/profile, unsafe archive paths, links, missing files and changed
digests. The packaging tests create real tar/zip fixtures; their binary headers
are fixtures and do not establish native runtime execution.

## CI and publication

PRs validate packaging and build macOS ARM64, Windows x64 and Linux x64 artifacts
without publishing. A matching `vVERSION` tag or explicit publish dispatch must
identify the selected commit. Publication waits for every native build and the
complete artifact verification. Creating an existing release fails; existing
assets are not overwritten. Local execution of these packaging tests does not
replace the three native CI builds.

### Windows 사용자 실행 노드

`scripts/install-windows-runtime-task.ps1`은 기존 `%USERPROFILE%\.adk\release` 레이아웃의
`bin\agentdesk.exe`와 `config\agentdesk.yaml`을 확인하고, 해당 사용자로 로그온할 때
`agentdesk dcserver`를 직접 실행하는 작업을 등록한다. PowerShell launcher를 상주시키지
않는다. 중복 시작은 무시하고, 비정상 종료 후 1분 간격으로 최대 999회 재시도한다.
제한된 권한의 `Interactive` principal을 사용하며 암호나 provider 인증 파일을 복사하지 않는다.

```powershell
# 파일과 기존 작업 소유권 확인 후 변경 내용을 미리 보기
.\scripts\install-windows-runtime-task.ps1 -DatabaseSshAlias agentdesk-db -WhatIf
# 설치된 설정·DB migration 검증 이후 등록하고 시작
.\scripts\install-windows-runtime-task.ps1 -DatabaseSshAlias agentdesk-db -Start
```

`agentdesk-db`는 예시 이름이며 사용자의 SSH 설정에 등록한 별칭으로 바꾼다.
SSH alias를 지정하면 PostgreSQL 터널도 별도 작업으로 등록한다. 기본값은 Windows의
`127.0.0.1:15433`에서 SSH 서버의 `127.0.0.1:5432`로 전달하는 연결이다. SSH는 기존
사용자 설정과 고정된 host key를 사용하며, 비대화식 인증 실패와 포트 충돌 시 종료한다.
실행 노드 DB 설정은 이 로컬 포트를 가리켜야 한다. 터널과 실행 노드 시작 순서의 일시적인
경쟁은 실행 노드의 실패 후 재시도로 복구한다. PostgreSQL LAN listen/HBA 변경은 필요 없다.

이 방식은 사용자가 로그인한 Windows PC의 실행 노드에 적합하다. 재부팅 후 로그온 전이나
로그아웃 상태에서의 실행은 제공하지 않는다. 항상 무인 실행해야 하는 Windows 서버는
별도 서비스 계정과 검증된 service host가 필요하다. 일반 console 실행 파일을 `sc create`에
등록하는 것만으로 서비스 계약이 생긴다고 가정하지 않는다. 설정에 service host가 없는 이
설치 경로의 재시작은 `Stop-ScheduledTask`와 `Start-ScheduledTask`로 관리한다.

Windows 방화벽이 API 수신을 차단하면 관리자 PowerShell에서 패키지의
`scripts/install-windows-worker-firewall.ps1`을 한 번 실행한다. 실행 노드 실행 계정에는
관리자 권한이 필요하지 않다. 규칙은 실행 파일·TCP 포트·허브 IP 주소로 범위를
제한한다. 다른 관리자 계정에서 실행할 수 있으므로 runtime 경로를 명시한다.

```powershell
# Runner 실행 사용자로 연 PowerShell에서 설치 경로를 확인한다.
$runtimeRoot = Join-Path $env:USERPROFILE '.adk\release'
# 다른 관리자 계정에서 실행한다면 위에서 확인한 경로를 전달한다.
$hubAddress = [System.Net.IPAddress](Read-Host 'Hub IP address')
.\scripts\install-windows-worker-firewall.ps1 -RuntimeRoot $runtimeRoot -HubAddress $hubAddress -WhatIf
.\scripts\install-windows-worker-firewall.ps1 -RuntimeRoot $runtimeRoot -HubAddress $hubAddress
```

포트는 실행 노드의 `server.port`와 같아야 한다. 허브의 고정 IP가 바뀌면 같은 명령을
새 주소로 다시 실행한다. 네트워크 프로필 전체의 기본 수신 정책은 변경하지 않는다.

## Before the first deployment of PostgreSQL migration 0230

**Hold the first startup or migration against a shared database until every
execution node has reported zero remaining scheduled snapshot sessions.**
Migration 0230 drops the delivery records that identify completed snapshots.
A surviving pane can then cause HTTP 409 `turn_activity_unknown` on an ordinary
channel after its primary session disconnects (#7513, #8710).

1. Keep the old scheduler stopped across all nodes. Confirm that future fires
   and active deliveries have drained. Include every node and tmux socket that
   ran snapshots, even if the node no longer owns the channel. Keep any
   unreachable node out of service and hold the upgrade until it is checked.
2. On each node, use the service account and its actual tmux socket. Record the
   server PID, session ID, creation time and name with
   `tmux -S "$socket" list-sessions -F '#{pid} #{session_id} #{session_created} #{session_name}'`.
   Match the inventory against the pre-upgrade snapshot execution records.
   A failed listing, a partial cluster registry or zero future fires cannot
   establish absence.
3. For each candidate, use the pre-upgrade AgentDesk API evidence or its saved
   export to match the snapshot definition, agent delivery and terminal turn
   by turn ID, provider, channel, session key and native session ID. Require a
   terminal outcome with a finish time, no later active attempt, and the latest
   binding for that session committed between launch and finish. Verify the
   native transcript identity, current spawn nonce and binding execution nonce
   agree. Require a successful read showing no inflight turn, no attached user
   and no other owner. If evidence is missing or ambiguous, stop here.
4. With launches quiesced, recheck the server, session ID, creation time,
   binding and nonce immediately before retirement. The operator ends only the
   verified dedicated session with `tmux -S "$socket" kill-session -t "$session_id"`
   using its literal tmux ID. Never select by name pattern or remove binding
   history, inflight files, ordinary sessions, routine sessions or Herdr panes.
5. Repeat the inventory. Record node, socket, UTC time, before and after counts,
   retired IDs and unresolved count in the deployment record. Require zero
   remaining and zero unresolved on **every** node and verify unrelated sessions
   are unchanged. Then apply 0230. On the designated smoke channel confirm a
   single ordinary `/turn/start` reaches one provider execution.

The isolated PostgreSQL and tmux regression
`snapshot_cutover_before_0230_unblocks_turn_start_pg` exercises both deployment
orders. Its inventory belongs only to the test.

## Deployment validation and local restart probes

Set `AGENTDESK_POST_DEPLOY_SMOKE_SCOPE=api` to validate API contracts without
sending provider turns or Discord test messages. The default `full` retains
conversation roundtrips. The report explicitly marks omitted coverage.

Only `claude` and `codex` support multiple account profiles. The deployment
smoke test accepts HTTP 503 only from `/api/claude-accounts`, and only when
the response code is `not_installed` and `/api/health/detail` confirms that
Claude is not configured.

Release deployment preserves existing launchd `StandardOutPath` and
`StandardErrorPath`; missing values use the generated defaults. Local restart
probes send an Origin containing the actual loopback listener port. These probes
use the existing local maintenance authentication contract.
