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

PRs that change the packaging scripts or the release workflow build macOS ARM64,
Windows x64 and Linux x64 artifacts without publishing. A PR that changes only the
packaging tests runs them in the PR script checks without the native builds.

A matching `vVERSION` tag or explicit publish dispatch must identify the selected
commit. Publication waits for every native build and the
complete artifact verification. Creating an existing release fails; existing
assets are not overwritten. Local execution of these packaging tests does not
replace the three native CI builds.

### Windows 사용자 실행 노드

`scripts/install-windows-runtime-task.ps1`은 기존 `%USERPROFILE%\.adk\release` 레이아웃의
`bin\agentdesk.exe`와 `config\agentdesk.yaml`을 확인하고, 해당 사용자로 로그온할 때
`agentdesk dcserver`를 직접 실행하는 작업을 등록한다. 실행 노드와 터널 작업은 로그온할 때와
5분마다 시작을 요청한다. 실행 중인 작업은 중복으로 시작하지 않는다.
제한된 권한의 `Interactive` principal을 사용하며 암호나 provider 인증 파일을 복사하지 않는다.

```powershell
# 파일과 기존 작업 소유권 확인 후 변경 내용을 미리 보기
.\scripts\install-windows-runtime-task.ps1 -DatabaseSshAlias agentdesk-db -WhatIf
# 설치된 설정·DB migration 검증 이후 등록하고 시작
.\scripts\install-windows-runtime-task.ps1 -DatabaseSshAlias agentdesk-db -Start
```

`agentdesk-db`는 예시 이름이며 사용자의 SSH 설정에 등록한 별칭으로 바꾼다.
SSH alias를 지정하면 PostgreSQL 터널도 별도 작업으로 등록한다. 설치할 때 `tailscale.exe`와
`ssh.exe`를 찾을 수 있어야 한다. 터널 작업은 시작하자마자 Tailscale 상태를 확인하고
연결이 확인된 경우에만 SSH를 실행한다. 준비되지 않았거나 SSH가 끝나면 5초 뒤에 다시 확인한다.
새 노드는 터널을 열기 전에 런타임 루트에서 `.\scripts\install-windows-runtime-task.ps1 -FindDatabaseLocalPort`로 빈 포트를 확인한다.
기본값과 다르면 합류 안내에 결과를 넣고 위 두 명령에도 `-DatabaseLocalPort <번호>`를 붙인다. 기본값은 Windows의
`127.0.0.1:15433`에서 SSH 서버의 `127.0.0.1:5432`로 전달하는 연결이다. DB가 다른 루프백 주소에서만
들으면 `-DatabaseRemoteHost`로 바꾼다. SSH는 기존
사용자 설정과 고정된 host key를 사용하며, 비대화식 인증 실패와 포트 충돌 시 종료한다.
기존 작업은 같은 사용자 SID와 SSH 별칭, 원격 주소·포트를 유지한 채 로컬 포트만 바꿀 수 있다.
작업 소유자가 짧은 이름으로 보이면 작업 정의의 사용자 ID를 확인하며 신원을 확정할 수 없으면 등록을 거절한다.
포트를 바꿀 때는 진행 중인 작업을 마치고 러너와 터널의 자동 재시작을 일시 중지한 뒤 둘 다 안전하게 종료한다.
실행 중이거나 시작 대기 중이면 포트 변경을 거절한다. 등록 명령은 설정 파일을 수정하지 않는다.
`config\agentdesk.yaml`의 `database.port`를 새 번호와 맞추고 같은 `-DatabaseLocalPort`로 다시 등록한 뒤 두 작업을 활성화하고 시작한다.
터널과 실행 노드 시작 순서의 일시적인
경쟁은 실행 노드의 실패 후 재시도로 복구한다. PostgreSQL LAN listen/HBA 변경은 필요 없다.

이미 등록한 노드가 시작할 때 데이터베이스에 더 새로운 마이그레이션이 적용된 것을 확인하면
해당 노드의 오프라인 사유를 보고한다. 컴퓨터 설정과 `/node`에 ‘옛 판이라 붙지 못함’이
표시되면 배포한 판으로 실행 파일을 갱신한다. 정상 등록되면 사유는 사라진다.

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

1. Before `scripts/deploy-release.sh` calls `_prepare_release_migrations` or
   `release-migrate-postgres`, stop schedulers and new launches on **all** nodes
   through cutover. Confirm shared schema 0229, zero future fires (migrated or
   user-confirmed) and zero active deliveries. Include every node and socket
   that ran snapshots, even former channel owners. Keep unreachable nodes out
   of service and hold the upgrade until checked.
2. On each node, use the service account and its actual tmux socket. Record the
   server PID, session ID, creation time and name with
   `tmux -S "$socket" list-sessions -F '#{pid} #{session_id} #{session_created} #{session_name}'`.
   A failed listing or partial cluster registry counts as unresolved, never zero.
3. Before DROP, an authorized operator runs this once on the quiesced shared
   database via stdin to `psql -X -qAt -v ON_ERROR_STOP=1`. Stop on any error or a
   first line other than `229|t|0|0|0`. After successful commit save only the
   remaining CSV, excluding bodies and tokens. Reuse only a verified export
   from this same freeze with identical fields, coverage and preflight results.

   ```sql
   BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
   SELECT max(version), bool_and(success),
          (SELECT count(*) FROM scheduled_messages
           WHERE status IN ('scheduled', 'firing') OR in_flight_delivery_id IS NOT NULL) AS pending,
          (SELECT count(*) FROM scheduled_message_deliveries WHERE status = 'running') AS running,
          (SELECT count(*) FROM scheduled_external_delivery_outbox
           WHERE status IN ('pending', 'processing')) AS external_active
   FROM _sqlx_migrations;

   COPY (
     SELECT m.id AS definition_id, d.id AS delivery_id, d.turn_id,
            t.provider, t.channel_id, t.session_key, t.session_id AS native_session_id,
            d.launch_committed_at, d.turn_outcome, d.turn_outcome_at
     FROM scheduled_messages m
     LEFT JOIN scheduled_message_deliveries d
       ON d.scheduled_message_id = m.id AND d.delivery_kind = 'agent'
     LEFT JOIN LATERAL (
       SELECT provider, channel_id, session_key, session_id FROM turns WHERE turn_id = d.turn_id
       UNION
       SELECT provider, channel_id, session_key, session_id FROM turns_archive WHERE turn_id = d.turn_id
     ) t ON true
     WHERE m.context_strategy = 'snapshot'
     ORDER BY m.id, d.id
   ) TO STDOUT WITH (FORMAT CSV, HEADER);
   COMMIT;
   ```

   Retention moves turns after 90 days. `UNION` merges identical identities only.
   Require one delivery and one complete identity per turn ID. Check **all**
   siblings by definition. Missing or blank fields, conflicts, unmatched panes,
   unfinished attempts or failed reads block retirement. Record them as unresolved.
   Only `delivered`, `no_reply`, `provider_error` and `empty_response` are terminal.

   On each node match the dedicated session to the definition, provider, channel
   and full session key. Require a unique execution whose native session ID
   matches the transcript and latest binding for that session, with
   `launch_committed_at <= binding.committed_at <= turn_outcome_at`.
   Match the nonempty current spawn nonce to the binding's execution nonce.
   Confirm no inflight turn, attached user or other owner.
4. Immediately before retirement recheck the socket, server PID, session ID,
   creation time, name and all ownership and inactivity checks above. Stop on
   any change, ambiguity or failed check. The operator ends only the
   verified dedicated session with `tmux -S "$socket" kill-session -t "$session_id"`
   using its literal tmux ID. Never select by name pattern or remove binding
   history, inflight files, ordinary sessions, routine sessions or hosted sessions.
5. Repeat the inventory. Record node, socket, UTC time, before and after counts,
   retired IDs and unresolved count in the deployment record. Require zero
   remaining and zero unresolved on **every** node and verify ordinary and
   routine sessions are unchanged. Only then approve the first deployment and
   apply 0230. On the designated smoke channel confirm a single ordinary
   `/turn/start` reaches one provider execution.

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
