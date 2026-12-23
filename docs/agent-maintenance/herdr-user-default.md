# herdr 사용자 기본 서버

`mode: user_default`는 실행 노드 사용자의 기존 herdr 서버에 연결한다. 기본 서버가 꺼져 있으면 그 서버가 필요한 입력 시점에 AgentDesk가 띄울 수 있다(조건은 아래 [서버 자동 기동](#서버-자동-기동)). 살아 있는 서버는 멈추거나 재시작하지 않는다. Herdr endpoint는 `user_default`만 지원한다.

## 설정 예시

```yaml
cluster:
  instance_id: worker
agents:
  - id: example
    name: example
    channels:
      claude: {id: "123456789", runtime: tui}
session_hosts:
  herdr:
    endpoints:
      personal:
        mode: user_default
        execution_node: worker
    channels:
      "123456789": personal
```

socket을 생략하면 **실행 노드**의 실행 사용자 HOME에서 `.config/herdr/herdr.sock`을 선택한다. gateway의 HOME으로 원격 경로를 채우지 않는다. 원격 endpoint의 생략된 경로는 실행 노드가 해석한다. 기본 selector는 `default`다. named/비표준 socket은 `socket_path` 절대경로와 `herdr_session`을 명시한다. `~`나 `$HOME` 문자열을 직접 넣지 않는다. `herdr_home`은 UserDefault config를 대신 지정하지 않는다.

config는 socket peer의 실제 HOME/XDG/config 환경과 실행 파일 identity를 확인한 뒤 선택한다. 기본 config와 다른 override, 지원하지 않는 서버, 불명확한 peer는 거부한다. 지원 서버는 protocol 22의 0.9.3 이상 안정판이다(E7과 같은 `supported_herdr_server`). 버전이 낮거나 protocol이 다른 서버가 pong에 답하면 `reason`은 `next_restart_policy_unverified:Unsupported`이고, 진단의 `server`에 그 socket이 마지막 pong에 답한 버전·protocol이 남는다. 연결·응답 형식이 깨진 경우만 `Peer`다. macOS loaded-image identity adapter는 native arm64 단일 아키텍처·기본 pagezero 레이아웃·APFS의 실행 파일만 판정한다. 근거는 매핑 vnode `(dev, ino)`, 한 관측 안의 같은 exec 세대, 실행 파일 ctime(ns) ≤ 서버 시작(µs)이다. 그 밖의 레이아웃·파일시스템, 서버 시작 뒤 실행 파일 변경, 시작 µs 안의 순서 불명은 원인별 `reason`으로 거부한다. 설치 경로의 stat이나 버전 문자열로 이 판정을 풀지 않는다.

설정 validator는 실행 노드가 이 노드(`cluster.instance_id`가 없거나 비어 원격임을 확인할 수 없으면 이 노드로 본다)이고 이 플랫폼에 loaded-image adapter가 없을 때(linux·macOS 밖)만 UserDefault를 `이 플랫폼 미지원`으로 거부한다. 다른 노드의 endpoint는 그 노드의 부팅 검증이 판정한다. 모드 변경이나 실행 노드 변경은 카나리 승인 사항이다.

## 설정과 진단

실행 사용자의 실제 config에 `session.resume_agents_on_restore = false`를 명시하고 전체 config 검증을 통과해야 신규 실행을 생성할 수 있다. AgentDesk는 사용자 config를 자동으로 변경하거나 승인 카드를 게시하지 않는다. 정책을 검증하지 못하면 원 입력을 보존하며 기존 실행의 허가는 내구 grant와 정확한 owner·세대·witness를 확인한다.

`agentdesk doctor --json`과 `/api/health/detail`의 `herdr`를 확인한다. endpoint별 `next_restart_ready`, `startup_proof`, `reason`, `action`, 제한된 checker stdout/stderr, candidate/applied mapping과 migration 진단을 구분한다. health는 마지막 관측을 읽기만 하며 현재 파일을 재검증하거나 create 권한을 주지 않는다. 마지막 fence가 실제 권한을 다시 확인한다.

현재 false가 검증돼 fresh가 준비되어도 `startup_proof=awaiting_server_restart`일 수 있다. 즉시 launch를 위해 서버를 재시작하지 않는다. true/invalid로 바뀌면 신규 create는 막히지만 같은 witness와 정확한 execution의 이미 승인된 입력·Cancel·Terminate 허가는 별도 증거로 유지된다.

## 서버 자동 기동

실행 노드의 AgentDesk는 로컬 user_default 입력이 서버를 필요로 할 때 실행 사용자의 기본 서버(`~/.config/herdr/herdr.sock`)가 꺼져 있으면 직접 띄운다. 띄우는 지점은 intake admission과 fresh launch의 create permit이다. health·doctor·probe·주기 작업은 띄우지 않는다.

- 부재 판정: 소켓이 없거나 연결이 거부되는 판독이 3회 연속이고, 소켓 디렉터리가 APFS이며, 이 사용자의 herdr 중 이 소켓을 고르는 server·launcher가 없어야 한다. 막 실행된 TUI client(launcher)는 약 10초 유예를 받는다. 그동안 서버가 뜨면 띄우지 않는다. 유예 뒤에도 서버 없이 남아 있는 client는 제외하고 진행한다. 유예 중 새 launcher가 나타나면 이번 시도는 띄우지 않는다.
- 사전 조건: macOS, 기본 소켓, 실행 사용자 소유이고 group·other 쓰기가 없는 디렉터리, `session.resume_agents_on_restore = false`가 명시된 config, 그 config를 통과시키는 `herdr config check`. 바이너리는 PATH, Homebrew, `/usr/local/bin`, `~/.local/bin`, `~/.cargo/bin` 순으로 찾는다. `~/.adk` 아래 사본은 쓰지 않는다. native arm64 단일 아키텍처 이미지이고 APFS에 있으며 `--version`이 0.9.3 이상 안정판이어야 한다.
- 기동: 소켓 디렉터리 `flock`과 프로세스 안 잠금 아래에서 다시 판정한 뒤 `herdr server`를 자체 세션(setsid)으로 실행한다. 환경은 HOME·USER·LOGNAME·SHELL·고정 PATH·TERM·TMPDIR·LANG·LC_ALL·SSH_AUTH_SOCK만 넘긴다. AgentDesk가 끝나도 서버는 남는다. AgentDesk는 서버를 멈추거나 신호를 보내거나 소켓을 지우지 않는다.
- 상한: 같은 소켓은 10분에 3번까지만 띄운다. 기록과 서버 출력은 runtime 아래 `runtime/herdr_autostart/`에 남는다.
- 기동은 권한이 아니다. fresh launch는 새 서버에서도 기존 next-restart 판정과 create fence를 통과해야 한다.
- 이전 실행이 남은 채널: 이전 프로세스의 inflight가 남았으면 큐 hold가 서버를 요청하고, row-end owner가 기존 종료 증명으로 끝낸다. 주기 pass·leaked-row sweep은 띄우지 않는다. inflight 없이 Bound·Pending 행이 grant와 다른 서버(또는 서버 없음) 위에 있으면 입력을 큐에 보존한 채 replaced-server owner가 서버를 띄우고 새 서버의 정책(startup proof)을 관측한 뒤 기존 증명으로 retire한다. 그 뒤 원래 입력이 한 번 실행된다. 기록된 프로세스의 pid를 재부팅 뒤 다른 프로세스가 쓰고 있어도, 서버가 바뀌었고 기록된 시작 시각이 이번 부팅보다 앞서면 끝난 것으로 본다. 판정이 서지 않으면(정책 실패, 원 provider 생존·판독 불가, 재부팅 없는 교체의 placed Pending) retire하지 않고 입력을 보존한다. 로그 `herdr_server_replaced`에 이유가 남는다.
- 진단: health의 endpoint `autostart`에 마지막 판정(`presence`, `reason`, `action`)이 남는다. `agentdesk herdr probe-user-default`는 같은 판정을 dry run으로 보여 주며 아무것도 띄우지 않는다. 사용자가 `herdr server stop`으로 멈춘 서버도 다음 입력 때 다시 띄운다.

## 카나리 순서

1. 코디네이터가 실행 노드·사용자·시험 채널·rollback 설정을 별도 승인한다. 이 문서는 운영 설정 변경을 승인하지 않는다. 첫 카나리는 시험 채널 intake를 실행 노드 gateway가 처리하는 로컬 경로로 한정한다.
2. 실행 노드에서 실행 사용자로 `agentdesk herdr probe-user-default [--socket <절대경로>]`를 돌린다. 읽기 전용이며 설정·DB·서버를 건드리지 않는다. exit 0은 검사가 돌았다는 뜻일 뿐이다. 판정은 출력 JSON으로 한다.
   - 진행: `next_restart_ready`가 `true`일 때만. `reason`이 `next_restart_resumes`이면 실행 사용자가 config를 수정한 뒤 다시 검사한다.
   - `next_restart_image_changed_since_start`: owner가 herdr 재시작 여부를 결정한 뒤 다시 검사한다. AgentDesk는 재시작하지 않는다.
   - `next_restart_image_layout_unsupported`: 중단한다. 그 밖의 `reason`은 `action`대로 고친 뒤 다시 검사한다.
   - exit가 0이 아니면(HOME 없음, 상대 socket 등) 검사가 돌지 않은 것이므로 준비되지 않은 것으로 본다.
3. 바이너리를 교체하기 전에 옛 버전에서 미결 동의 카드와 반환 대기 입력을 정산하고, 전용 모드의 live row와 옛 모드를 가리키는 승인 스냅샷이 없는지 확인한다. 남았다면 원 기록을 지우지 말고 배포를 보류한다. 새 버전은 옛 카드의 재시도·복구를 제공하지 않는다. 이동 대상의 live row가 없는지도 확인한다. migration 거부와 restart_required를 구별하고 old applied mapping이 유지되는지 확인한다.
4. 실행 사용자가 실제 config의 경로·내용을 확인하고 false 전체 config 검증을 마친다. 부팅 직후 doctor는 `not_observed`이므로 첫 관측을 일으킨 뒤 본다. 첫 입력과 다음 FIFO 입력을 확인하고 draft/modal/busy 상태에서 paste/Enter가 없는지 확인한다.
   실제 Claude cold start 한 번에서 SessionStart hook 수신부터 빈 ready composer marker 관측까지의 지연을 기록한다.
5. 실패 시 원 입력을 지우거나 서버를 재시작하지 않는다. `reason/action` 및 row id를 보존한다. 정리되지 않은 참조는 clear 성공으로 가정하지 않는다.
