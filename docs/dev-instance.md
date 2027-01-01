# 독립 시험 인스턴스 선언

`scripts/dev-instance.sh`는 파일 준비·검증, 명시적으로 승인한 격리 runtime 기동,
종료·삭제를 제공한다. 준비만 한 선언은 `status=DECLARED`, `live_ready=false`다.
실제 live readiness는 네 시험 앱의 identity와 실행 중 health를 대조한 뒤 게시한다.

```sh
scripts/dev-instance.sh prepare /absolute/clean/worktree \
  --profile /absolute/non-secret/profile.json
scripts/dev-instance.sh validate --instance <canonical-uuid>
```

root는 `$HOME/.adk/dev/instances/<canonical-uuid>`로 고정된다. root·config·DB
주소를 프로필이나 argv로 override할 수 없다. 시험 포트 풀은 API 18791–18806,
PG 25432–25447이며 loopback만 사용한다. prepare/validate 시 점유를 확인하지만
예약하지 않으므로 launcher가 bind 직전 다시 확인해야 한다. PG data/socket/DB/role은
인스턴스별 선언이며 `up --resources`의 keeper가 cluster 생성·전용 권한을 확인한다.
상속 `DATABASE_URL`·`PG*`는 빈 값이어도 거부한다.
prepare는 기본 파이프라인 정책 파일 없이 인스턴스를 생성한다.
등록된 HEAD의 `prompts/` 전체를 시험 root의 `prompts/`에 설치하고,
누락이나 설정 폴더의 덮어쓰기 없이 해당 커밋의 템플릿을 쓰는지 기동 전에 검증한다.

시험 인스턴스는 Discord 길드에 슬래시 명령을 등록하지 않으며 전역 명령을 조회하거나
삭제하지 않는다. 채널과 스레드의 입력 필터는 계속 봇 내부의 명령 목록을 쓴다.
이전 빌드로 기동하면 다시 등록될 수 있으므로 모든 레인이 새 빌드로 전환한 뒤
운영자가 시험 봇에 남은 등록을 한 번 지운다.

Claude와 Codex의 공식 통신 방식을 시험하려면 Node.js 22 이상과 npm이 있는 환경에서
`prepare`에 `--acp-agents`를 붙인다. 작업 트리의 잠금 파일에 고정된 두 연결 프로그램을
인스턴스 안에 설치하고 초기화까지 확인한다. 착지 검증에서 아래 목록에 `switch`가 있으면
Claude 채널에서 Codex로 전환할 때 공식 연결을 쓰므로 이 옵션을 자동으로 켠다.
전환 시험은 두 프로그램을 모두 실행할 수 있어야 시작한다. 그 외에는 옵션을 생략하면 설치하지 않는다.
버전 확인, 설치, 초기화는 단계마다 180초 안에 끝나야 한다. 실패하면 한 줄로
단계와 원인을 알리고 준비하던 폴더를 지운다.
기동 후 `live_ready`가 참이어도 복구 중에는 전환이 거절될 수 있다.
`logs/dcserver.stdout.log`에서 Claude와 Codex 양쪽의
`Reconcile complete — intake open`을 확인한 뒤 전환한다.
시험 서버에서만 채널이나 스레드에 `!tuimode`로 현재 방식을 조회하고,
`!tuimode off`로 공식 통신 방식, `!tuimode on`으로 화면 방식을 선택할 수 있다.
같은 자리에서 `!terminal hc`와 `!terminal rex`는 `/terminal`처럼 터미널 엔진을 바꾼다.

외부 JSON 프로필에는 시험 봇 세 개, 채널 두 개(Claude, Codex 순서), 카테고리의 ID를
넣는다. 사람 계정이 필요하면 `human_user`를 추가한다. 모든 ID는 서로 다른 양의
u64 문자열이다. 아래 자리표시자를 시험용 ID로 바꾸고 운영 env 파일은 복사하지 않는다.

```json
{
  "schema_version": 1,
  "name": "tui-live",
  "bots": {"claude": "<claude-bot>", "codex": "<codex-bot>", "driver": "<driver-bot>"},
  "channels": ["<claude-channel>", "<codex-channel>"],
  "category_id": "<test-category>"
}
```

`prepare`는 지정한 작업 트리의 HEAD에서 [기능 선언](../scripts/dev_instance/features.json)을
읽는다. `ADK_BUSY_INJECT_DISCORD_CHANNELS`의 `"all"`은 프로필의 두 시험 채널로만
풀어 쓴다. `tui_writer`와 `tui_turn`도 같은 채널 목록에 적용한다. 본 채널과
그 아래의 스레드는 같은 선언을 쓴다.

외부 `features`는 생략할 수 있다. 남아 있으면 실행마다 바꾸는 `claude_agent`, `codex_agent`,
`peer_agents`, `project_goals`, `config_hot_reload`, [`routines`](routines/runtime-reliability.md#isolated-verification)만
덮어쓰고 옛 `env` 등 나머지 칸은 무시한다. 예를 들어 비서와 일반 에이전트를
비교할 때는 외부 프로필의 `features`에 다음 객체를 넣는다.

```json
{
  "claude_agent": {"kind": "secretary", "model": "sonnet", "role_file": "tests/fixtures/dev_instance_roles/secretary.md"},
  "peer_agents": true
}
```

Claude만 비서가 되며 두 시험 에이전트만 동료 목록에 참여한다.
`kind`는 `general`(기본)·`secretary`, Claude 모델은 `haiku`(기본)·`sonnet`이다. 역할 파일은 같은 폴더의 해당 HEAD에 커밋된 64 KiB 이하 일반 UTF-8 Markdown만 인스턴스로 복사하며, 항목 생략 시 기존 역할과 설정을 유지한다.

`"config_hot_reload": true`를 넣으면 켜진 인스턴스가 설정 변경을 바로 읽는다.
이때 `tui_o.tool_cards`의 `default_level`과 `default_thinking`만 바꿀 수 있고, 다른 키가 달라지면 검증이 거절한다.

숫자 목표를 수동으로 점검할 때는 외부 프로필의 `features`에 `"project_goals": true`를 지정한다.
착지 검증에서는 `prepare`가 `tui-live.json`과 같은 폴더의 `preland.files`에서
`goal-restart-once`, `goal-second-opinion`, `goal-short-more` 중 하나가 선택되면
이 기능을 켠다. 목록은 NUL로 구분한 `키:시나리오`와 실행 경로의 쌍이다.
경로 끝이 `키/preland/시나리오`와 일치해야 하며 실행 파일은 열지 않는다.
프로필에 `project_goals`를 직접 지정하면 그 값이 우선한다.

목표 점검을 켜면 Claude 담당자 한 명이 Claude와 Codex 채널을
각각의 모델과 인증 프로필로 사용한다. 서버가 두 인증 경로를 확인할 수 있도록
조직 목록에는 Claude와 Codex 항목을 모두 유지한다. 두 담당자가 필요한 `peer_agents`와는 함께 쓸 수 없다.
`goalcheck` 작업공간의 `draft`는 첫 일감(`first`)에 한 쪽, 나머지에 두 쪽을 만들고
`count`는 산출물의 쪽수(`pages`)를 잰다. 기본 프로필은 두 담당자와 `lab`만 사용한다.

preferred execution node는 DB 값이므로 config에 가짜 필드를
추가하지 않고 `preferred_node_seed_required=true`로 기록한다. 후속 seed는 receipt의
`execution_node_id`를 사용해야 한다. 저장소 선언의 플래그 누락 및 실제 witness 누락/불일치/필수
기능 off는 exit 3, `UNEVALUABLE(precondition)`이며 제품 RED에 합산하지 않는다.

`manifest.json`과 비밀 없는 `receipt.json`에 canonical root, clean worktree/HEAD,
API/PG 선언, 앱/채널 ID, 적용 env와 config 기능값을 기록한다. validate는 정확한
config 파일과 manifest/receipt를 재구성해 비교하므로 파일 누락, sibling fallback,
DSN·경로·inline token 추가를 거부한다. receipt의 적용값은 **생성된 선언값**이다.
실행된 daemon의 적용 확인은 별도 precondition witness로 받아야 한다.

```sh
scripts/dev-instance.sh validate --instance <uuid> --witness /absolute/witness.json
```

witness는 `instance_id`, `head`, `applied_env`, `features`, `host`, `execution_node`를
모두 포함한다. `host`는 현재 I1에서 `local`, `execution_node`는 receipt의
`execution_node_id`다. witness 검사는 관측값의 일치 확인이며 관측/실행 자체를
만들지 않는다. 임의 JSON을 증거로 생성해서 live PASS로 처리하면 안 된다.

credential은 stdin만 받는다. 운영 credential을 복사하지 않는다. 공급자가 준비된
시험 비밀을 pipe로 보내도록 연결하며 값은 argv·env·manifest·receipt에 넣지 않는다.

시험 봇 토큰 출처는 1Password 금고 `AgentDesk`의 아래 항목이다.

| credential 이름 | 1Password 항목 |
|---|---|
| `claude_bot_token` | `Test-ClaudeCode` |
| `codex_bot_token` | `Test-Codex` |
| `command_bot_token` | `Test-Announce` |
| `notify_bot_token` | `Test-Notify` |

필드 라벨은 한글('자격 증명')이지만 CLI가 한글 라벨을 거부하므로 필드 ID `credential`로 읽는다.
값은 화면·로그·인자·파일에 남기지 않고 stdin 파이프로만 넘긴다.

```sh
agent-op read "op://<vault>/<item>/credential" | scripts/dev-instance.sh credential --instance <uuid> --name codex_bot_token
scripts/dev-instance.sh validate --instance <uuid> --require-credentials
```

허용 파일명은 `claude_bot_token`, `codex_bot_token`,
`command_bot_token`, `notify_bot_token`이다. live admission과 `validate --require-credentials`는
claude·codex·command·notify 네 credential을
서로 다른 값으로 요구한다.
PATH 첫 디렉터리의 레인 바이너리 `agentdesk dev-instance credential-write`가 stdin을
받아 기존 Rust `write_secret_file`의 공유 정책·저장 코어로 쓴다. 디렉터리0700/
파일0600·fsync 및 fresh leaf를 적용하며 Python 직접 쓰기 fallback은 없다.
바이너리가 없으면 `BLOCKED_BINARY`(exit 4)다. root/ancestor/leaf symlink·hardlink credential·
외부 절대경로·unknown credential·legacy credential subtree를 거부한다. 기존
reader의 migration은 사용하지 않는다. 정리도 링크를 따라가지 않으며 소유권이 불확실하면 root를 보존한다.

`child_environment()`는 고정 PATH/locale 및 검증된 시험 선언으로 새 env를 만든다.
Discord token·agent-op 자격·Memento key 및 임의 ADK env를 상속하지 않는다.
HOME/provider 인증, hc socket, launchd label, 공유 Memento 접근 차단의
실행 증거는 I2 범위다. 같은 UID의 임의 파일읽기를 막는 OS sandbox가 아니다.

## 시험 Claude 로그인 슬롯

`prepare --claude-login`은 로그인 자리 `$HOME/.adk/dev/claude-login/slot-<N>`마다 시험용 프로필
`profile` 하나와 작업 폴더 `workspace` 하나를 계속 쓴다. 새 인스턴스도 이 둘을 다시 쓰며, 서버와 도구는
작업 폴더 신뢰와 권한 생략 확인을 대신 적거나 누르지 않는다. 사람이 자리마다 한 번 직접 답한다.

| | 자리 번호 | 로그인 저장소(`CLAUDE_SECURESTORAGE_CONFIG_DIR`) |
|---|---|---|
| macOS | 지금 활성 개인 로그인(2 또는 3) | 기존 Keychain(빈 값) |
| Linux | `--claude-slot 2\|3`(기본 2) | `slot-<N>`의 `.credentials.json` |

`CLAUDE_CONFIG_DIR`, `test-claude` 인증 프로필 home, 대화 기록은 모두 `slot-<N>/profile`을 쓴다. 다른 경로,
심볼릭 링크, 운영 `~/.claude`는 거절한다. 운영 `~/.claude`·`~/.claude-swap-backup`은 읽거나 복사하지 않는다.
Linux의 로그인은 슬롯 디렉터리(0700, 소유)와 `.credentials.json`(0600 이하, 소유, 단일 링크, 비어 있지 않음)의
메타데이터만 확인하며 파일 내용은 열지 않는다. prepare는 `profile/.claude.json`이 없을 때만 처음 설정 화면을
넘기는 값을 적는다. 답했는지는 `profile/.claude.json`의 `hasTrustDialogAccepted`와 `profile/settings.json`의
`skipDangerousModePermissionPrompt`를 읽어서만 안다.

로그인이나 답이 없으면 prepare와 up이 exit 4로 `{"status":"BLOCKED","login":[...]}`를 출력하고 멈춘다.
`login`의 첫 줄이 사람이 실행할 명령이다. 슬롯 2라면 다음 순서다.

```sh
# 1. Linux의 명령. macOS는 출력된 명령을 그대로 쓴다(CLAUDE_SECURESTORAGE_CONFIG_DIR가 빈 값이다).
SLOT="$HOME/.adk/dev/claude-login/slot-2"
install -d -m 700 "$SLOT" "$SLOT/profile" "$SLOT/workspace" && cd "$SLOT/workspace" && \
  CLAUDE_CONFIG_DIR="$SLOT/profile" CLAUDE_SECURESTORAGE_CONFIG_DIR="$SLOT" \
  "$HOME/.local/bin/claude" --dangerously-skip-permissions
# 2. 폴더 신뢰와 권한 생략 물음에 직접 답한다. 로그인이 없으면 시험 계정으로 /login 한다.
# 3. /exit 한 뒤 저장소 폴더로 돌아가 다시 준비한다.
scripts/dev-instance.sh prepare /absolute/clean/worktree --profile /absolute/profile.json \
  --claude-login --claude-slot 2
```

`down`은 프로필, 작업 폴더, 답한 기록을 지우지 않는다. 같은 자리를 쓰는 인스턴스끼리는 작업 폴더의 파일도 함께
본다. 모델, 생각 수준, 권한 물음 시험, 훅은 인스턴스가 실행 인자로 넘기고 `--setting-sources ""`로 프로필과
작업 폴더의 설정을 읽지 않으므로 다음 인스턴스에 영향을 주지 않는다. 프로필에는 대화 기록과 Claude가 스스로
적는 값(사용 횟수, 화면에서 바꾼 `/model`·`/effort` 등)이 쌓인다. 이 변경 전에 만든 인스턴스는 기동할 수 없고
`down`으로 정리만 할 수 있다.

같은 슬롯을 쓰는 인스턴스는 자격 저장소와 OAuth 갱신을 공유한다. WSL의 두 시험 자리는 슬롯 2를 함께 쓴다.

Claude 화면 방식에서 권한 물음을 시험할 때는 시험 프로필의
`features.claude_agent.ask_permission`에 `true`를 지정한다. 시험 Claude로 로그인한
첫 번째 등록 채널에서만 권한 생략 인자를 빼고 `printf adk-card-check`에
권한을 묻도록 지정한다. 스레드와 다른 채널은 이 설정을 물려받지 않는다.
시험 드라이버는 물음을 띄우고 카드 상태만 관측한다.

Codex에서 명령 권한을 시험하려면 시험 프로필의 `features`에
`"codex_agent": {"ask_permission": true}`를 넣고 `--codex-login`으로 준비한다.
두 번째 등록 채널과 그 아래 스레드에서만 Codex가 `--sandbox read-only --ask-for-approval on-request`로
시작한다. Codex가 쓰기 권한 등 추가 권한을 요청할 때 물음이 뜬다.
`ask_permission`을 생략하거나 `false`로 두면 기존 실행 방식을 쓴다.

## Linux/WSL의 Codex 시험 로그인

운영 `~/.codex`를 열거나 복사하지 않는다. 운영자가 레인의 Codex 계정으로 시험 전용
슬롯에서 한 번 로그인한다. 브라우저 승인이 필요하면 운영자가 승인한다.
설치·로그인·권한 변경 전에 슬롯과 상위 경로, `auth.json`에 심볼릭 링크가 없고
기존 파일이 하드링크로 공유되지 않는 시험 전용 경로인지 확인한다.
`BLOCKED` 응답의 `login`이 비어 있으면 아래 명령을 실행하지 않는다. 링크 대상을
변경하지 말고 전용 경로와 소유권·권한을 먼저 바로잡는다. 인스턴스 사본이 손상된
경우에는 `down` 후 다시 준비한다.

```sh
umask 077
install -d -m 700 "$HOME/.adk/dev/codex-login/slot-1"
CODEX_HOME="$HOME/.adk/dev/codex-login/slot-1" codex login
chmod 600 "$HOME/.adk/dev/codex-login/slot-1/auth.json"
scripts/dev-instance.sh prepare /absolute/clean/worktree \
  --profile /absolute/tui-live-profile.json --codex-login --codex-slot 1
```

슬롯 번호는 1~3(기본 1)이다. 소유자 전용 0700 디렉터리 안의 링크 없는 0600
일반 파일 `auth.json`만 허용한다. 선언과 영수증에는 경로만 남는다. 인스턴스의
`CODEX_HOME`은 `<root>/home/.adk/profiles/codex/test-codex`이며, 동명의 0600
사본만 사용한다. 슬롯이 없거나 안전하지 않으면 준비가 `BLOCKED`(exit 4)가 되고
새 인스턴스는 생기지 않는다. 준비 뒤 슬롯이 사라져도 기동 전에 막히며 keeper나
lease를 남기지 않는다. 등록된 인스턴스는 이 경우에도 `down`으로 정리할 수 있다.
두 공급자를 확인할 때는 같은 준비 명령에 `--claude-login`도 준다.

기동한 뒤 `python3 -m scripts.dev_instance.driver --instance <uuid> --provider codex`로
확인한다. 기본 관측 창은 300초다. 이번 입력의 접수, 생성된 시험 스레드의 Codex 봇
응답, 해당 입력의 ✅, 같은 스레드·턴·마커를 담은 로컬 대화 기록이 모두 있어야
`OBSERVED`다. 결과에는 입력·응답 메시지 ID가 남고 로그 사본은 공급자와 실행별로 분리된다.
모의 시험 통과는 실제 WSL 응답이나 양 공급자 HIGH 검증을 대신하지 않는다.

## 드라이버 입력 대상과 한 실행에서의 두 관측

`tui-live`에서 Claude와 Codex의 기본 입력 대상은 `thread`다. 드라이버가 해당
공급자의 시험 부모 아래에 새 스레드를 만든다. `--input-target channel`은 스레드
없이 **선언된 부모 자체**에 한 번 보낸다(Claude는 `channels[0]`, Codex는
`channels[1]`). 임의 채널 ID는 받지 않으며 직접 입력이 실패해도 스레드로 다시 보내지 않는다.

같은 인스턴스에서 Claude 다음에 Codex를 확인할 수 있다. 드라이버는 실행할 때마다
현재 실행의 nonce로 keeper에 `witness`를 요청해 새 pane 소켓까지 검증한다. 응답이
없거나 소켓 신원이 다르면 입력을 보내지 않는다. 한 공급자의 부모와 스레드를 모두
확인하려면 아래처럼 실행한다. Codex는 `--provider codex`와 준비 단계의 `--codex-login`을 쓴다.

```sh
python3 -m scripts.dev_instance.driver --instance <uuid> --provider claude --input-target both
```

`both`는 부모에 먼저 보내고 전체 `--timeout`(기본 600초)이 남으면 새 스레드에
별도 마커로 보낸다. 각 관측은 기본 120초, 로그인한 공급자는 300초까지다.
`observations.channel`과 `observations.thread`에 각각 판정과 증거를 남긴다.
시간이 소진되면 두 번째 입력은 전송하지 않고 `UNEVALUABLE(timeout)`으로 표시한다.
둘 다 성공해야 전체가 `OBSERVED`다. 스레드 생성과 후속 입력, 멈춤, 초기화, 초기화 뒤 입력을 포함해 `transmissions`는 7이다.
시험 인스턴스는 토큰을 `credential/`에서 읽고 레거시 링크를 만들지 않는다.
관측 뒤 `dev-instance.sh down`으로 종료와 폴더 삭제를 확인한다. keeper는 hc
서버의 하위 프로세스에 속한 Claude 소켓을 기기·inode로 확인하고 종료 뒤 정리한다.
소유권을 확인하지 못한 소켓은 계속 거부한다.

시험 부모 두 곳은 모두 `session_hosts.herdr_core`의 인스턴스 전용 엔진을 쓴다.
드라이버는 hc 소켓의 상대 PID와 시작 시각을 대조한 뒤 `terminal.list`로 실행 중인
터미널을 조회한다. 공급자, 채널, 대화 기록의 논리 세션과 일치하는 터미널이 하나여야 한다.
스레드에서는 부모 채널도 대조한다. 기존 세션이 답해도 같은 기준을 적용한다.

스레드에서는 해당 입력의 전달 성공 로그와 마커가 담긴 공급자 원본 요청 기록이
한 세션에서만 확인되어야 한다. 두 대상 모두 인스턴스의 대화 기록에서 채널·입력 ID, 요청과 응답의 실행별
마커를 확인하고, Discord에서도 해당 공급자 봇의 응답을 확인한다. Codex의 ✅ 조건도
같다. 결과 JSON은 `input_target`, `message_id`, `response_ids`와 실제 대상의
`thread_id` 또는 `channel_id`를 구분한다. `hc_session`은 터미널 대조 결과다.
Discord 답이나 해당 입력의 대화 기록이 없으면 통과하지 않는다.

## 호스트 선언과 기동 전 경계

v1 manifest와 receipt의 `hosts.hc.socket`은 `runtime/hc/socket`으로 고정한다.
`session_hosts.herdr_core`와 `HC_SOCKET`은 인스턴스 루트 바로 아래 `hc`를 쓴다.
macOS에서 holder 이름까지 포함한 소켓 경로가 103바이트 이내여야 한다.
실행 노드와 선호 노드 모두 인스턴스 UUID를 쓴다. 바이너리는
`AGENTDESK_TEST_MANIFEST`로 지정한 선언을 루트, 설정, receipt와 대조한다.

시험용 이름 공간 `AdkTest-<uuid>`와 격리 경로 `runtime/tmux`는 유지한다.
keeper는 tmux 서버를 띄우지 않으며 그 소켓을 소유한 것으로 인정하지 않는다.
keeper는 `HC_SOCKET`을 지정하고 `herdr-core serve`를 직접 실행한다.
이미 소켓이나 소유 기록이 있으면 기동을 거부한다. macOS에서 launchd가 서버를
맡으면 실행기의 정상 종료와 서버 실행 파일을 확인한다. keeper는 소켓 상대 PID와 시작 시각을
`runtime/hc-owner.json`에 보관한다. 종료할 때 기록과 연결 상대를 대조한 뒤
`server.stop`으로 터미널과 holder를 함께 종료하고 서버 PID가 사라졌는지 확인한다.
hc 프로세스에만 종료 신호를 보내면 holder가 서버를 다시 띄울 수 있다.

## 명시적 기동과 정리

깨끗한 worktree의 HEAD와 PATH 첫 디렉터리의 레인 바이너리 SHA256을 지정한다.
resources JSON은 `postgres_bin`, `initdb_bin`, `psql_bin`, `hc_bin`의 안전한 절대경로와
`startup_timeout`, `stop_grace`, `max_aux`, `pg_pool=4`, `pg_reserve=1`을 선언한다.
`hc_bin`에는 심볼릭 링크를 모두 해석한 `herdr-core` 실행 파일의 절대경로를 적는다.
`max_aux`는 인스턴스 PATH에 실행 가능한 tmux가 있으면 3, 없으면 2로 선언한다.
`manifest.resource_plan(child_environment(manifest, {}))`의 첫 값과 다르면 기동을 거절한다.
어느 경우든 keeper가 동시에 실행하는 보조 프로세스는 최대 두 개다. 상주하는 서버는 PG와 hc뿐이다.
`--wall-timeout`은 필수이며 상한은 `up` 5400초, `measure` 600초다.
600초를 넘기는 `up`은 두 자리 중 한 곳에서만 허용한다. 합치기 전 검증을 위해
다른 자리가 이미 장시간 시험 중이면 사유를 표준 오류에 알리고 이번 기동을 처음부터
600초로 제한한다. 공유 자리 관리 프로세스가 기존 풀 디렉터리를 잠그므로 새 상태 파일은
생기지 않는다. Gateway만 재시작해도 이 잠금과 시간 제한은 유지된다.
`startup_timeout` 상한은 600초다. `--stop-grace`는 30초 이내로 resources의 `stop_grace`와 일치해야 한다.
stdin 첫 줄에 아래 형식의 비밀 없는 admission JSON을 미리 넣어 live 검증을 명시한다.
네 application ID는 서로 달라야 하고 준비한 시험 앱과 일치해야 한다.
서버가 건강 확인을 통과하지 못하면 `up`의 거절 응답에 `gateway_log_tail`이 포함된다.
서버 표준 오류의 마지막 40줄을 줄마다 최대 1,024자로 제한하고 시험 봇 열쇠와 민감한 값을 가린다.
인증 파일의 동일성을 재확인할 수 없으면 빈 목록을 반환한다.

```json
{"kind":"admission","schema":1,"identities":{"claude_bot_token":"900001","codex_bot_token":"900002","command_bot_token":"900006","notify_bot_token":"900003"}}
```

```sh
scripts/dev-instance.sh up --instance <uuid> --head <sha40> \
  --binary-sha256 <sha256> --wall-timeout 420 --stop-grace 20 \
  --resources /absolute/resources.json < /absolute/admission.json
# 다른 셸에서 준비한 시험 인스턴스의 턴 하나를 관측한다.
python3 -E -s -m scripts.dev_instance.driver --instance <uuid> --provider codex --timeout 180
scripts/dev-instance.sh restart --instance <uuid>
scripts/dev-instance.sh down --instance <uuid>
```

빌드 산출물에 그룹·기타 쓰기 비트가 있으면(Ubuntu 기본 `umask 0002`의 `0775`) `up`은
lease를 잡은 뒤 `runtime/agentdesk`에 소유 `0755` 사본을 만들고 SHA256을 다시 대조해
그 사본으로 검증·실행한다. 원본 권한은 바꾸지 않으며 `0755` 산출물은 그대로 실행한다.

시험 자리는 `profile.channels` 묶음마다 하나다. 한 채널은 컴퓨터가 달라도 한 번에 한 인스턴스만 쓴다.
`up`은 자리 lease(`.gateway.seat-<해시>.lease`) 다음에 채널마다 `.gateway.channel-<채널>.lease`를 잡고, 하나라도
이미 잡혀 있으면 Gateway를 띄우지 않고 `DEFERRED_BUSY`(exit 5)로 끝난다. 같은 봇의 Gateway는 재기동을 포함해
앞 실행보다 5초 이상 늦게 실행한다. 여러 컴퓨터가 봇을 함께 쓰면 한 대를 리스 호스트로 정한다. 리스 호스트는 설정하지 않고,
나머지 컴퓨터는 `~/.adk/dev/instances/.lease-host`에 그 SSH 이름을 한 줄로 적는다
(`AGENTDESK_TEST_LEASE_HOST`가 있으면 그 값을 먼저 쓴다). 비밀번호 없는 SSH와 리스 호스트의
`python3`가 필요하다. 접속하지 못하면 로컬 잠금으로 대신하지 않고 거절한다. 보유자나 연결이 끝나면
커널이 잠금을 풀며, 실행 중 연결을 잃은 `up --resources`는 Gateway를 멈추고 `HOLD`로 끝난다.
Linux에서는 채널 묶음이 다른 인스턴스를 함께 띄울 수 있다. 다른 자리가 떠 있으면 `MemAvailable`이
8 GiB를 넘을 때만 띄우고, 아니면 `DEFERRED_BUSY`(exit 5)로 끝난다. macOS에서는 묶음이 달라도 하나만 뜬다.

`up`은 foreground에서 Gateway 하나와 keeper가 소유한 PG·hc 서버만 실행한다.
Claude 또는 Codex 로그인이 선언된 인스턴스는 `--resources` 없이 기동하지 않는다.
완료 시 `STOPPED`, 기한 초과 시 `TIMEOUT`, 회수 불확실 시 `HOLD`를 반환한다.
`runtime/instance-run.json`의 verified/live_ready는 현재 실행의 검증 결과다.
실행 확인서를 쓸 때 서버가 교체한 자료의 옛 이름이 사라져도 검증을 계속한다.
자격 파일과 설정, 실행 소켓과 그 상위 경로는 이 처리에서 제외한다.
Discord identity와 Driver는 공통 `DiscordBot (https://github.com/itismyfield/AgentDesk, 0.1)`
User-Agent를 사용한다.

`restart`는 위와 같이 인증을 마친 `up --resources`에서 Gateway만 다시 띄운다.
PG·hc와 중계는 유지되며 전체 기한은 늘어나지 않는다. 최대 180초 동안 새 Gateway의
`live_ready`를 기다려 이전 PID와 새 PID를 출력한다. 재시작 후에는 Claude와 Codex 양쪽 로그에서
`Reconcile complete — intake open`을 다시 확인한 뒤 글을 보낸다.

`down`은 살아 있는 keeper에 먼저 `witness`를 요청해 최신 socket 기록을 받는다.
keeper는 hc의 `server.status`에 나온 holder PID와 소켓 상대 PID를 대조하고 기기와 inode를 기록한다.
holder 소켓은 hc가 종료하면서 지운다. keeper는 자기 hc 서버의 하위 프로세스가 만들었거나
주인 PID가 이미 끝난 `tmp/cc-socks/<pid>.sock`을 기록하고, 하위 프로세스 종료 뒤 같은 기기와 inode의 소켓만 지운다.
공식 방식의 중계도 hc가 띄운 프로세스의 PID별 소켓을 쓴다. 시험 서버의
`ar/<실행 번호>/relay/control.sock`은 PID와 소켓의 기기 번호·inode를 담은 비공개 일반 파일이다.
중계는 종료할 때 자신이 만든 소켓만 지운다. 강제 종료로 남은 소켓은 같은 확인을 거쳐 keeper가 정리한다.
도구는 `tmp/agentdesk-<채널 번호>`에 만든 비공개 디렉터리를 쓴다.
그다음 기존 nonce/socket을 대조한 종료 요청을 보내고 원래 핸들의 회수를 기다린다. supervisor가 죽은 기록 PID는 기존 root/cwd 검사로만 회수한다.
자식 종료·keeper 종료·pool lease 해제를 확인한 뒤 credential을 포함한 canonical
`$HOME/.adk/dev/instances/<uuid>` 하나를 삭제하고 `REMOVED`를 반환한다.
Driver는 시험 스레드를 만들기 전에 `outputs/created-thread-<uuid>.json`을 열고, 만든 뒤 인스턴스·부모·스레드 ID를 적는다.
스레드 이름은 CLI 셀까지 모두 `adk-test-<인스턴스 ID>`이며, 보관 전에 Discord의 실제 이름이 현재 인스턴스의 이름과 같은지 대조한다.
생성과 `down`의 기록 수집·삭제는 `outputs` 디렉터리의 잠금 하나로 차례를 지킨다. 생성이 기한 안에 끝나지 않으면 `down`은 `HOLD`로 끝난다.
`down`(종료가 `HOLD`여도)과 `STOPPED` 밖으로 끝난 `up`은 이 기록이 현재 인스턴스 및 Discord 응답과 일치하고,
Driver 봇이 만들었고 사람 글이 없는 스레드만 보관 처리한다. 메시지 기록을 다 읽었는지 확인할 수 없으면 `unconfirmed`로 남긴다.
삭제하지 않으며, 429를 받으면 바로 멈추고 남긴 스레드와 이유를 stderr와 `down` 결과의 `threads`에 적는다.
root 밖 경로, release 경로, 임의 symlink, 다른 사용자의 파일과 확인되지 않은 특수 파일을 거절한다.
종료 후 하드링크는 소유한 일반 파일의 이름 두 개가 같은 하위 디렉터리에 모두 있을 때만 지운다.
root 바로 아래와 `config`, `credential`, `runtime` 안에서는 이 짝도 거절한다.
제품 호환 alias `config/credential`만 단일 owned symlink이고 대상이 root 내부의
다른 symlink 없는 디렉터리로 해석될 때 허용한다. 검증은 대상을 순회하지 않으며
down은 링크 자체만 unlink한다.
Claude가 하위 에이전트마다 만드는 `tmp/claude-<uid>/<프로젝트>/<세션>/tasks/<번호>.output` 링크도 허용한다.
공식 방식에서는 `tmp/agentdesk-<채널 번호>` 아래의 같은 자리다. 대상이 이 시험 서버가 쓰는 Claude 프로필에 있는
`projects/<프로젝트>/<세션>/subagents/agent-<번호>.jsonl`과 정확히 같을 때만 허용하며, 대상이 이미 지워졌어도 링크만 지운다.
종료/소유권이 불확실하면 `HOLD`(exit 6)로 파일을 보존한다. manifest와 receipt는 선언과 일치해야 한다.
재기동과 경합하지 않도록 pool의 고정 close-only lease inode는
삭제하지 않으며 잠금만 해제한다. 다른 인스턴스와 운영 자원은 삭제 대상이 아니다.

시험 PG 서버 상한은 runtime pool + `max(ceil(max(pool_max,1)×3/2),2)` warmup pool +
설정된 Discord bot 수의 전용 advisory 연결 + 활성 hub/auto cluster lease + reserve로 계산한다.
현재 프로필은 4 + 6 + 2 + 1 + 1 = 14다. runtime/warmup의 동시 보유와 pool 밖
advisory 연결을 포함하며 `pg_pool=4`, `pg_reserve=1` 계약은 유지한다.
Rust warmup 계산식과 Python 식의 일치는 소스 계약 시험으로 확인한다.

기동은 clean HEAD와 현재 생성 규칙에 맞는 config·org를 요구한다. `down`은 config·org를 읽지 않으므로
worktree의 HEAD나 설정 형식이 나중에 바뀌어도 같은 인스턴스를 정리할 수 있다. 오래된 RUNNING/HOLD receipt는 canonical nonce,
자원 종류(PG·hc), keeper와 기록 자식 PID의 부재를 확인하고 pool lease를 획득한
경우에만 회수한다. 살아 있거나 소유 증거가 부족한 기록은 계속 HOLD다.

## 운영 크기 사본에서 조회 비용 측정

`measure`는 자격증명과 로그인 선언이 없는 새 `tui-live` 인스턴스를 한 번 사용한다.
측정이 끝나면 사본을 포함한 인스턴스 전체를 삭제한다. 전후 측정마다 `prepare`로 새 UUID를 만든다.
비교할 각 worktree의 실제 HEAD와 그 빌드의 SHA256을 지정한다. 일반 `up`과 같은 자원 한도와
lease를 사용하며 Gateway, intake·outbox 소비자, provider는 시작하지 않는다.

Unix에서는 깨끗한 작업 나무 루트에서 `python3 scripts/build_token.py --measure-source`로
빌드한다. 허용하는 측정 시나리오는 `activation-queue` 하나다. 래퍼는 같은
build-token을 보유한 채 이전 기록을 제거하고
`cargo build --locked --bin agentdesk --message-format=json`을 실행한다.
이번 Cargo 출력에 루트 Cargo.toml의 비시험 agentdesk bin 산출물이 정확히 한 건 있고
`build-finished.success=true`와 종료 코드 0이 모두 확인되어야 한다. Cargo가 보고한
실행 파일이 `target/debug/agentdesk`의 정규 파일과 일치하면 열린 파일의 SHA256을 구한다.
빌드 전후 깨끗한 HEAD가 같을 때만 `target/debug/agentdesk.source.json`을 원자적으로 발급한다.
이번 빌드가 확인한 `fresh=true`도 유효하다. 다른 target으로 빌드하면 기존 파일이 남아도
발급하지 않는다.

측정은 `cargo-bin-artifact-v1` 기록의 `source_sha`와 `sha256`을 각각 깨끗한 작업 나무의
HEAD와 열린 실행 이미지에 대조한다. 기록 누락, 이전 형식, 일반 릴리스 seal, HEAD 또는
해시 불일치는 자원 기동 전 `UNEVALUABLE`이다. 이 기록은 신뢰하는 로컬 Cargo와 작업 나무를
전제로 해당 빌드가 확인한 바이트를 식별한다. 배포 서명이나 복원 권한을 제공하지 않는다.

`--source`는 인스턴스 밖에 보관하는 비공개 JSON 파일이다. 아래 값은 격리 fixture 예시다.
`runtime`에는 일관된 시점에 별도로 내보낸
`discord_pending_queue/<provider>/[<token>/]<channel>.json`을 둔다.
원본 DB와 파일 사이의 동시성은 내보내는 쪽에서 관리한다. 운영 서비스를 정지하지 않는다.

```json
{
  "host": "/absolute/fixture-socket", "port": 25431,
  "database": "fixture", "role": "reader", "runtime": "/absolute/runtime-export",
  "local_instance": "gateway", "provider": "claude", "channel": "7", "generation": 4,
  "origins": ["a", "b", "absent"]
}
```

원본에 SELECT 권한만 있는 계정을 사용한다. 필요하면 `passfile`과 `sslrootcert`의 절대경로를
지정한다. 원격 호스트는 `sslrootcert`와 `verify-full`이 필수다. 원본 연결에는
`default_transaction_read_only=on`을 적용하고 모든 테이블을 하나의
`BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY` 안에서 읽는다. keeper가 소유한 Unix
socket과 PG의 role, database, port, data directory를 확인한다. 측정용 PG는 TCP를 열지 않는다.
재사용하지 않는 측정용 PG는 종료 체크포인트 없이 즉시 종료하고 원래 프로세스 핸들로
종료 코드 0을 확인한다. 일반 `up`의 PG는 기존처럼 빠른 종료와 체크포인트를 사용한다.
시험 DB에만 `release-migrate-postgres`를 적용하고 사본을 적재한다. SHARE fence와
custody lock도 시험 DB에서만 사용한다. migration, 복사, psql, 측정은 공통 wall deadline을 사용한다.
대상 intake는 receipt와 참조 행을 같은 그룹에 넣어 최대 128그룹씩 커밋한다. 전체 적재와
행 수 확인이 끝난 뒤에만 `STATE_COPY`를 출력할 수 있다. 큐의 사용자·메시지 번호는 가명화하고
admission 문맥에서는 판정에 필요한 두 origin 경로만 남긴다. SnapshotV2의 `source_bindings`는
필수 pin과 선택적 selected·file의 유무를 유지하고 Ticket의 식별자에도 같은 가명화를 적용한다.
경로와 파일 식별자는 무력화하고 추가 필드는 버린다.
필수 구조를 투영할 수 없거나 opaque admission bind가 있으면 게시 전 `UNEVALUABLE`이다.

SIGINT·SIGTERM은 자식 생성과 원래 핸들 회수, 종료 처리 중에는 취소 요청으로 기록한다.
실행 중인 keeper의 nonce를 확인하고 probe 종료 ACK를 한 번 보낸 뒤 `STOPPED` 수신,
원래 keeper 핸들 회수, 인스턴스 삭제 순으로 끝낸다. 정리가 완료된 취소는 `UNEVALUABLE`이며
`DEV_VERIFY`를 출력하지 않는다. 소유권이나 회수가 불명확하면 `HOLD`를 유지한다.

```sh
scripts/dev-instance.sh measure --instance "$uuid" --head "$head" \
  --binary-sha256 "$sha256" --wall-timeout 420 --stop-grace 20 \
  --resources /absolute/resources.json --source /absolute/source.json \
  --key i9064 --scenario activation-queue --cache cold
```

마지막 JSON 한 줄을 별도 파일에 보관하고 다음 실행에 `--before /absolute/before.json`을 추가한다.
`cold`는 새 측정 프로세스의 첫 조회다. `warm`은 같은 프로세스에서 동일한 조회를 한 번 먼저
수행한다. OS 파일 캐시와 PG 버퍼 캐시는 비우지 않는다. 입력 식별값은 가명화된 테이블과
runtime 파일의 내용·상대 위치, 조회 인자를 합친 SHA256이다. 원본 시각은 비교 키에서 제외한다.

* `STATE_COPY rows=… tables=… source_at=…`는 적재가 끝났다는 뜻이다. 이후 측정은 실패할 수 있다.
* `MEASURED`의 `activation_ns`는 일반 조회, 일반·선점 전 fence, owner facts와 해제 시간을 합친다.
  `facts.activation`은 이 순서로 열린 intake와 외부 세션 수를 기록하고 fence가 있는 세 행에는
  대기 본문 수도 기록한다. 지정한 세대의 active owner가 필요하다.
* `queue_ns`는 일반·빈 토큰 경로의 제품 reader 조회 시간이다. `facts.queue`는 요청 순서대로
  `Accepted`, `Owed`, `None`을 담는다. 판독 오류는 `UNEVALUABLE`이다.
* 키, 시나리오, 입력 식별값과 캐시 조건이 같은 성공 결과 쌍에만 `SCENARIO`와 지표별
  `DEV_VERIFY i9064 <head10> OBSERVED metric=activation_ns before=<값> after=<값> state=prod-copy`
  형식의 줄을 출력한다. 비교 파일은 신뢰하는 실행의 마지막 JSON을 그대로 사용한다.

사본 밖 receipt 참조, 다른 입력·캐시 조건, `--scenario replay` 등은 `UNEVALUABLE`이다.
기한 초과는 `TIMEOUT`, 소유권이나 회수가 불명확한 경우는 `HOLD`로 남긴다.
어느 경우에도 성공 증거를 내지 않는다. `probe=not_started`는 측정 자식을 시작하지 않은 경우,
`probe=reaped`는 원래 handle로 회수한 경우다. 두 경우 모두 `gateway_exit_confirmed=false`다.
이 측정의 범위에는 replay·retry 계보, native 재시작, transcript I/O, notice 성공 귀속,
채널 입력부터 게시까지의 전달, live readiness가 포함되지 않는다.
