# 설치 준비부터 첫 답변까지

## 환경을 바꾸지 않고 준비 확인하기

1. **기존 PostgreSQL을 쓸 때**는 호스트, 포트, DB 이름과 사용자를 확인한다. 새 설치에 쓰는 연결 주소는 비공개 환경 변수 `AGENTDESK_INSTALL_DATABASE_URL`로 제공한다. 주소는 `postgres://user:password@host:port/dbname` 형식으로 옵션 없이 쓰고 특수 문자는 퍼센트 인코딩한다. **전용 로컬 DB를 쓸 때**는 관리자가 PostgreSQL 서비스를 직접 준비하고 전용 DB와 그 DB에서 스키마를 만들 수 있는 계정을 만든다. 서비스 기동 후 같은 방식으로 연결을 점검한다.
2. 저장소에서 `bash scripts/install.sh --diagnose`를 실행한다. 기존 설치라면 저장된 설정을 우선하며 설치용 주소로 덮어쓰지 않는다. 이전 실행 파일이 진단 입력을 거절하면 AgentDesk를 업데이트하고 다시 검사한다. 인증 실패는 사용자와 비밀번호를, DB 부재는 이름과 생성 여부를 확인한다. 새 설치에서 실행 파일이 없으면 libpq로 접속만 확인한다. 클라이언트 라이브러리를 찾지 못하거나 접속에 실패하면 표시된 조치를 하고 다시 검사한다. 일반 macOS 설치도 설정 파일을 쓰고 서비스를 등록하기 전에 검증한 실행 파일로 접속을 검사한다. Linux 설치 파일은 압축을 푼 뒤 아래 CLI 절차로 설정한다.
3. 실행 파일이 있다면 서버를 켜기 전에 `agentdesk onboarding --input -`에 `{"diagnose":"database"}`를 표준 입력으로 보낼 수 있다. 새 DB는 아래 예시의 `database` 객체를 함께 넣는다. 셸에서 상속된 `DATABASE_URL`이 다른 연결을 가리킬 수 있으면 먼저 해제한다. `{"diagnose":"providers"}`는 로그인된 AI를 하나 찾을 때까지 확인한다. 하나만 확인하려면 `{"diagnose":"agy"}`, `{"diagnose":"codex"}`, `{"diagnose":"claude"}`를 쓴다. 진단의 종료 코드 0은 해당 준비 항목이 확인됐다는 뜻이다. 진단은 설정이나 초안을 저장하지 않고 설치·로그인·서버 기동을 요청하지 않는다.
4. 웹의 **AI 서비스 확인**에서 선택한 공급자가 모두 준비됐는지 확인한다. 미설치는 안내된 도구를 설치하고, 로그인 필요는 표시된 명령으로 로그인한다. 확인 불가는 실행 경로와 권한, Claude의 경우 첫 설정까지 확인하고 **다시 확인**을 누른다. 로그인된 AI가 없으면 이 단계로 돌아온다. 서버 건강 상태와 첫 답변은 따로 확인한다.

## 새 설치와 기존 설치의 검증 순서

처음 설정에서는 에이전트 하나와 Discord 채널 하나를 정한다. Claude, Codex, Antigravity 중 지금 쓸 AI마다 봇 하나를 준비한다. AI 봇은 한 개부터 세 개까지 같은 채널에 연결한다. 커맨드 봇 한 개가 더 필요하고 알림 봇은 선택이다. 모두 서로 다른 토큰을 사용한다.

1. 모든 봇을 같은 Discord 서버에 초대하고 토큰을 확인한다. 첫 AI 봇의 서비스가 기본 AI가 된다. 선택한 모든 AI의 CLI 설치와 로그인을 확인한다.
2. 대시보드에서 역할 하나를 고르거나 직접 만든다. 기존 채널 하나를 선택하거나 새 채널 하나를 만든다. 터미널에서도 에이전트와 채널을 하나씩 입력한다. 모든 봇의 서버 가입과 권한을 확인한 뒤 커맨드 봇이 새 채널을 만들고 각 봇의 권한을 다시 확인한다.
3. 재시작 안내가 나오면 재시작한다. 채널에 질문을 보내 첫 번째 봇의 AI가 답하는지 확인한다.

채널에서 AI를 바꾸는 기능은 기본으로 꺼져 있다. 봇을 여러 개 연결해도 이 설정은 바뀌지 않는다. 전환을 허용할 에이전트의 이름(`agents[].id`)을 서버 설정의 `discord.channel_ai_switch` 목록에 추가한다. 예를 들어 `channel_ai_switch: ["example-agent"]`로 쓰면 그 에이전트만 AI를 바꿀 수 있다. 이름을 추가한 뒤에는 서버를 다시 시작한다. 새 설치에서는 그 전까지 첫 번째 AI의 봇만 실행된다. 채널이 여러 개인 에이전트는 목록에 있어도 각 채널의 담당 AI가 답한다.

같은 채널에서 `/model`로 다른 AI를 고르고 새 질문을 보내 선택한 봇이 답하는지 확인한다. 연결하지 않은 AI를 고르면 봇 연결을 확인하라는 안내가 나온다. 목록에서 이름을 빼면 서버를 다시 시작하지 않아도 그 채널과 스레드에서 원래 담당 AI가 답한다. 설정을 생략하거나 `[]` 또는 예전 값 `false`를 쓰면 모두 꺼진다. 예전 값 `true`는 서버를 시작하기 전에 이름 목록으로 바꾼다.

- **새 설치**에서 DB와 AI를 확인한 뒤 봇 토큰, 서버, 에이전트와 채널을 정한다. 저장 뒤 재시작 안내가 나오면 `agentdesk restart-dcserver`를 실행하고 설정을 다시 연다. **첫 답변 확인**에 표시된 에이전트와 채널을 확인하고 **시험 전송**을 한 번 누른다. 짧은 인사 요청에 AI 사용량이 발생할 수 있다. 같은 요청에서 받은 답변 본문을 읽는다.
- **기존 설치**에서는 처음 설정을 다시 실행해도 채널을 더 만들지 않는다. AI 봇을 나중에 추가할 때는 기존 에이전트와 채널 ID를 선택하고 계속 쓸 봇과 새 봇을 모두 입력한 뒤 변경을 승인한다. 빠뜨린 봇은 연결이 해제된다. 다른 에이전트가 필요하면 설정을 마친 뒤 에이전트 관리에서 추가한다. 기존에 여러 채널을 쓰는 에이전트는 채널별 담당 AI를 유지한다.
- **중단 후 재개** 시 토큰을 다시 입력하고 채널 목록을 새로 읽는다. 생성이 거절됐고 아직 채널이 없으면 권한을 고쳐 다시 시도한다. 같은 이름이 보이면 소유와 권한을 확인하고 실제 채널을 선택한다. 생성한 ID가 저장됐다면 같은 설정으로 이어서 마친다. 목록을 읽을 수 없으면 봇 권한부터 확인한다.
- 화면을 열거나 건강 상태를 갱신해도 전송하지 않는다. 현재 연결된 채널로 전송한다. 대기 중인 요청 ID와 만료 시각만 브라우저에 보관한다. 다시 열었거나 전송 응답이 끊겼거나 조회가 일시적으로 실패한 경우 같은 요청을 남은 시간 동안 조회한다. 대기 한도는 2분이다. 결과가 확정되면 대기 기록을 지운다. **다시 전송**은 새 요청을 만든다. 서버가 전송을 거절하면 바로 안내가 나온다. 봇 재시작, 로그인, 권한을 확인한 뒤 다시 보낸다. 전송 수락, 실행 중, 보류, 실패, 빈 답변, 다른 채널과 이전 요청의 결과는 성공으로 표시하지 않는다. 사용 권한과 Discord 채널 연결 요건은 기존 턴 API와 같다.

```mermaid
stateDiagram-v2
    [*] --> Draft
    Draft --> Check : AI 봇 1~3개와 커맨드 봇 입력
    Check --> Draft : 입력 누락 또는 DB·AI 준비 필요
    Check --> Match : 모든 AI 로그인 확인
    Match --> Draft : 토큰 중복·오류 또는 서버 미가입
    Match --> Match : 모든 봇의 채널 권한 재확인 또는 직접 선택
    Match --> Create : 새 공유 채널 하나의 생성 의도 기록
    Create --> Match : 중단 후 기록과 목록 대조
    Create --> Save : ID 기록과 모든 봇의 권한 재확인
    Match --> Save : 기존 자원 재사용
    Save --> Bound : 같은 채널에 모든 AI 봇 연결
    Save --> Match : 재진입 또는 반복 제출
    Bound --> Send : 사용자 시험 전송
    Send --> Wait : 새 요청 ID
    Send --> Failed : 서버가 전송 거절
    Wait --> Wait : 다시 열면 현재 요청만 조회
    Wait --> Success : 대상과 요청 일치·성공 종료·답변 본문
    Wait --> Expired : 시간 초과
    Wait --> Failed : 실패·보류·답변 부재
    Expired --> Send : 사용자 재시도
    Failed --> Send : 사용자 재시도
```

## 도입 범위

PostgreSQL 서비스 생성·업데이트에는 시스템 관리 권한이, 백업·복구에는 DB 접근 권한과 보관 위치 관리가 필요하다. 운영 주체와 권한, 업데이트 및 복구 정책이 정해질 때까지 자동 설치를 도입하지 않는다. 웹 단독 대화는 #11788의 사용자 식별, 대화 권한 확인, 결과 전달 방식 결정에 의존한다. 그때까지 PostgreSQL과 Discord를 사용한다. 이 절차에는 Windows 실기 검증(#11360)이 포함되지 않는다.

## 웹 없이 처음 설정하기

서버가 꺼져 있어도 `agentdesk onboarding`으로 현재 단계와 필요한 필드를 확인할 수 있다. `field`와 `action`부터 읽는다. 종료 코드 2는 필수 입력 누락이나 입력 오류, 1은 검사·저장 실패, 3은 승인이나 외부 작업 대기다. 0은 설정 저장과 서비스 응답을 확인했다는 뜻이다.

1. https://discord.com/developers/applications 에서 사용할 봇을 만들고 서버에 초대한다. 각 AI 봇의 Message Content Intent를 켠다. 모든 봇에 채널 보기·기록 읽기·메시지 보내기, 새 채널을 만들 커맨드 봇에 채널 관리 권한을 준다.
2. PostgreSQL 데이터베이스와 사용자를 준비한다. 입력한 위치를 검사하려면 설정 셸에서 `DATABASE_URL`을 해제한다. AgentDesk를 실행할 OS 계정에서 사용할 공급자별로 아래 명령을 실행해 `READY`라는 답을 받는다. 로그인을 요구하면 해당 줄의 안내를 따라 로그인하고 다시 묻는다.

   - Codex — `codex exec --skip-git-repo-check "READY 한 단어로 답해 줘"`. 처음에는 `codex login`으로 로그인한다. 다시 로그인하라고 나오면 `codex logout` 뒤에 `codex login`을 실행한다.
   - Claude — `claude -p "READY 한 단어로 답해 줘"`. `claude auth login`으로 로그인한다.
   - agy — `agy -p "READY 한 단어로 답해 줘"`. `agy login`으로 로그인한다.

   hc와 rex 중 하나만 응답하면 그 엔진을 선택한다. 둘 다 응답하면 hc가 먼저 표시된다. 이때 `draft.engine`에 표시된 이름을 넣는다. 설치는 승인한 항목만 별도 요청으로 보낸다. 예를 들어 `{"install":"hc"}`로 설치하고 상태를 다시 읽는다. hc는 macOS와 Linux에서 설치 스크립트를 실행한다. rex는 macOS에서 앱을 내려받고 Linux에서는 사용자 계정에 설치한다. 선택 프로그램은 건너뛸 수 있다. OS 권한은 직접 허용한다.

3. 입력은 `agentdesk onboarding --input -`의 표준 입력 또는 Unix에서 본인 소유인 일반 파일로만 받는다. 파일은 만들기 전 `umask 077`을 설정하고 권한을 0600으로 맞춘다. `agentdesk onboarding --input ./setup.json`으로 검사한다. 토큰과 비밀번호를 인자, 로그, 대화에 쓰지 않는다. Windows에서는 표준 입력을 쓴다. 아래의 빈 비밀 칸과 예시 ID를 교체한다.

```json
{
  "draft": {
    "provider_bots": [
      {"provider":"codex","token":""},
      {"provider":"claude","token":""},
      {"provider":"antigravity","token":""}
    ],
    "command_token":"",
    "selected_template":"solo",
    "agents":[{"id":"assistant","prompt":"한국어로 답하는 비서입니다.","kind":"secretary"}],
    "selected_guild":"100000000000000001",
    "channel_assignments":[
      {"agent_id":"assistant","channel_id":"100000000000000002"}
    ],
    "owner_id":"100000000000000004"
  },
  "database":{"host":"127.0.0.1","port":5432,"dbname":"agentdesk","user":"agentdesk","password":""},
  "apply":false
}
```

- 서버와 채널 ID를 모르면 먼저 `draft.command_token`만 제출한다. 다른 필수 입력이 빠져 종료 코드 2가 나와도 `discord.guilds`에 서버와 채널 목록이 있으면 그 ID를 사용한다. 봇 수와 관계없이 `agents`와 `channel_assignments`에 한 항목씩만 넣고 같은 에이전트 ID를 쓴다. 채널 생성은 `channel_id`를 생략하고 `channel_name`에 이름을 넣는다. 새 채널 이름에서 하이픈과 밑줄을 제외한 문장 부호를 빼고 소문자로 바꾸며, 연속된 공백은 하이픈 하나로 바꾼다. 예를 들어 `Dev.CC`는 `devcc`로 생성하고 조회한다. 이름이 비면 다른 이름을 입력한다. 같은 이름만으로 소유를 판단하지 않는다. 기존 연결이 확인되지 않으면 채널 ID를 지정한다.
- AI 봇을 한두 개만 쓰려면 `provider_bots`에서 쓰지 않는 항목을 뺀다. `channel_assignments`는 그대로 둔다. 기존 초안을 다시 열면 봇 선택은 유지되며 토큰은 다시 입력해야 한다. 다시 설정할 때는 계속 사용할 봇을 모두 입력한다.
- CLI와 웹 모두 새 설치에서는 채널 허용 목록을 만들지 않는다. 목록이 없거나 비어 있으면 등록된 채널을 사용할 수 있고 소유자와 허용된 사용자에 대한 접근 규칙은 그대로 적용된다. 기존 목록에 항목이 있으면 각 봇의 목록에 요청한 채널만 추가한다. 대시보드에서 에이전트를 추가하면 처음 설정으로 연결한 모든 AI 봇의 기존 허용 목록에도 새 채널이 들어간다. 이 경우 목록 변경은 서비스를 다시 시작한 뒤 적용된다.
- 프로바이더 값은 `claude`, `codex`, `antigravity` 중 하나다. `notify_token`은 선택이다. 비서의 `secretary_answers`는 호칭, 말투, 언어, 시간대, 먼저 제안하는 강도 순이다. null은 유지, 빈 문자열은 지우기다.
- 검사 후 같은 입력에서 `apply`를 true로 바꿔 제출한다. 기존 설정을 바꾸려면 변경 범위를 확인하고 `draft.confirm_rerun_overwrite`를 true로 넣는다. 일반 설정 제출 시 필수 입력이 갖춰지면 외부 검사 전에 에이전트와 채널을 초안에 저장한다. 별도 진단은 초안을 저장하지 않는다. 중단 뒤에는 상태를 읽고 토큰과 저장 전 DB 설정을 다시 제공한다. 덮어쓰기 승인도 다시 확인한다. 채널을 만들었거나 설정 파일을 저장한 뒤 중단됐다면 같은 채널 계획으로 재시도한다. 첫 생성이 거절됐다면 다른 채널 ID와 이름을 입력할 수 있다. 오류가 있으면 해당 필드를 고치거나 로그인·권한·연결을 복구한 뒤 다시 실행한다.
- 저장 후에는 별도 입력으로 `{"memory":{"choice":"skip"}}` 또는 `{"memory":{"choice":"connect","url":"","key":""}}`를 제출한다. `agent`를 선택하면 설치 요청 문구를 받는다.
- 서비스 등록과 시작을 승인하려면 `{"start":true}`를 제출한다. 설치 프로그램이 봇 없이 서비스를 먼저 띄웠다면 저장한 봇 설정을 반영하도록 서비스를 재시작한다. 이미 같은 설정으로 기동 중이면 시작을 다시 요청해도 재시작하지 않는다. 준비된 뒤 `agentdesk onboarding`으로 재확인한다. 직접 시작할 때는 `agentdesk dcserver`를 실행한다. 입력 파일은 안전하게 삭제한다.
- 선택한 채널에 고유한 질문을 보낸 뒤 `agentdesk discord read 채널ID --after 질문ID`로 해당 봇의 새 답을 읽는다. 실제 질문과 답의 작성자, 채널, 내용, 순서가 맞아야 첫 답 확인이 끝난다.

## Linux 처음부터 끝까지 점검표

2026년 12월 26~28일 Linux(WSL)에서 격리 홈과 임시 PostgreSQL을 사용했다. Claude와 Codex의 첫 답은 시험 봇과 시험용 일반 채널에서 확인했다. 시험 인스턴스는 파일 기억만 허용하므로 AnchorMind 연결과 회수는 봇이 없는 별도 격리 홈에서 시험용 MCP 서버로 확인했다.

12월 28일 일회용 Ubuntu 24.04 러너(빌드 `d46a1a100a`)의 서비스 점검도 15번에 추가했다. 이 러너는 가짜 Discord 서버와 버전·로그인 확인에만 답하는 Claude·Codex 대역을 사용했고 실제 공급자 세션은 띄우지 않았다.

| 단계 | 한 일 | 본 것 | 문제와 처리 |
|---|---|---|---|
| 1. 초안 재개 | 빈 홈에서 CLI로 에이전트만 입력하고 다시 열었다. | 봇 정보 누락으로 종료 코드 2가 나왔다. 재실행하면 초안이 남고 봇 입력을 기다렸다(3). | 필수 입력을 이어서 받는 정상 동작이다(PR #11609). |
| 2. 있으면 좋은 프로그램 | GitHub CLI와 Tailscale의 용도를 확인하고 둘 다 건너뛰었다. | 설치하지 않아도 설정이 완료됐다(0). | 두 프로그램은 선택 사항이다(PR #11573). |
| 3. 로그인 | Claude와 Codex의 시험 로그인을 확인하고 Claude를 터미널에서 처음 실행했다. | Claude는 로그인 검사만 통과한 상태에서 첫 설정 화면에 멈춰 답하지 못했다. | PR #11640 이후 첫 설정 안내가 나왔다. 터미널에서 마친 뒤 입력 검사를 통과했다. |
| 4. 엔진 설치 | hc와 rex가 모두 없는 홈에서 CLI와 웹으로 각각 hc를 설치했다. | 웹에 설치 명령이 보였고 두 경로 모두 hc를 기본값으로 정했다. | 사용 가능한 엔진이 하나라 선택을 묻지 않았다(PR #11374, #11386, #11490). |
| 5. 설치 재시도 | 웹에서 hc와 rex 각각 첫 다운로드에 503, 재시도에 502를 반환했다. | 원인과 수동 명령이 보였다. 같은 단계에서 고른 엔진만 한 번씩 다시 요청했다. | 의도한 실패다. 재시도 때 오류 원인도 바뀌었다. |
| 6. rex 사용자 서비스 | systemd 사용자 관리자에 연결할 수 없는 환경에서 rex를 설치했다. | 실행 파일은 설치됐지만 사용자 서비스 등록에서 멈췄다(종료 코드 1). | PR #11676 이후 원인과 수동 명령이 보였다. 안내대로 `rex server start`를 실행해 목록 조회와 첫 답을 확인했다. 재부팅하면 다시 시작해야 한다. |
| 7. 채널과 기본값 | 웹에서 시험 봇 두 개를 검증하고 에이전트와 채널을 연결했다. CLI에서는 엔진 하나만 두고 지정을 생략했다. | 웹 저장은 부분 적용 없이 끝났다. CLI는 hc와 rex를 각각 자동 선택했다. 옛 `session_hosts.herdr` 항목은 없었다. | `herdr_core`는 hc의 저장 이름이므로 유지한다. |
| 8. 기억 건너뛰기 | CLI와 웹에서 건너뛰고 서버를 기동했다. | 파일 기억을 사용했다. 웹은 처음 설정을 다시 열도록 안내했지만 CLI에는 연결 방법이 빠졌다. | PR #11676 이후 CLI를 다시 실행해도 표준 입력으로 연결하는 예가 보였다. |
| 9. 재시작 | hc와 rex가 모두 있는 홈에서 rex를 선택하고 서버를 재시작했다. | rex가 유지됐고 rex에서만 답이 한 번 왔다. CLI 완료 재확인에서는 `bindings` 오류가 났다. | PR #11640에서 프로바이더별 채널 조회를 고쳤다. rex 단독 재검사에서 기동 중 대기(3), 재연결 후 완료(0)를 확인했다. |
| 10. Claude 첫 답 | CLI 두 경로와 웹에서 새로 연결한 채널에 한 번씩 질문하고 hc 세션을 확인했다. | 폴더 신뢰·권한 확인 후 경로별 답 한 건을 받았다. 일부 시작·전송 시간 초과는 재전송 없이 복구됐다. | 시간 초과 원인은 미확정이다. 별도 웹 재검사의 인증 오류는 시험 로그인 경로 누락 때문이었다. 같은 세션에서 입력을 재실행해 복구했고 이후 hc 기동 전에 경로를 연결했다. |
| 11. Codex 첫 답 | rex 단독 홈에서 세션이 없는 채널에 한 번 질문했다. | rex 세션 하나가 생기고 요청한 답 한 건을 보낸 뒤 대기 상태로 돌아갔다. | CLI의 `first_reply`는 질문을 보낼 차례다. 상태 글과 오류 글은 답에서 뺐다. |
| 12. AnchorMind 연결 | 온보딩에서 시험 서버에 연결하고 AgentDesk를 재시작해 상태를 다시 읽었다. | `connected`가 `false`에서 `true`로 바뀌고 재시작 후에도 유지됐다. | 새 MCP 클라이언트 두 개에서 같은 기억을 찾은 뒤 실제 CLI 세션에서도 아래 절차로 확인했다(PR #11490). |
| 13. 접속 키 | 웹 화면과 브라우저 콘솔, Claude·Codex 터미널 화면과 표준 출력·오류, 서버 콘솔과 전체 로그, 온보딩·설정·런타임 설정 응답에서 시험 키를 찾았다. | 각각 0건이었다. 웹 입력란은 가려졌고 연결 뒤 사라졌다. | 첫 답 시험에서는 기억 연결을 건너뛰었다. 키를 사용한 세션은 Discord에 글을 보내지 않아 글 노출 건수는 미확인이다. |
| 14. 종료 | 격리 서버와 엔진, 임시 DB를 종료하고 소켓과 잠금을 확인했다. | 임시 소켓이 사라지고 시험 자리와 채널 잠금이 풀렸다. | 잠금 보조 프로세스가 오류로 끝난 경우에도 실제 해제를 따로 확인했다. |
| 15. 서비스 등록 | 12월 28일 Ubuntu 24.04 일회용 러너(`d46a1a100a`)에서 `start=true`로 등록·기동하고 지운 뒤 재등록했다. | 강제 종료 후 정상 응답까지 5.8초, 서비스 기동 상태에서 `agentdesk doctor` 실패 0건이었다. | 제품에 지우는 명령이 없어 운영체제 명령을 썼다. `enable-linger`는 미리 켰고 재부팅 후 자동 기동은 관찰하지 않았다. |

Linux agy 첫 답은 시험 자리에 agy 로그인이 없어 12월 28일 점검에서 확인하지 않았다.

### 새 세션에서 기억 확인

Claude와 Codex에 서로 다른 임의의 낱말을 하나씩 저장하게 했다. 저장 세션을 끝내고 새 세션에는 낱말을 빼고 주제만 줬다. CLI와 MCP 세션 식별자가 모두 바뀌고 시험 서버의 `remember`·`recall` 기록과 화면에 나온 낱말이 일치해야 통과로 판정했다. 아래 저장·조회 시각은 12월 27일 시험 서버가 호출을 받은 시각이다(한국 시간).

| 대상 | 한 일 | 본 것 | 문제와 처리 |
|---|---|---|---|
| Claude | 시험 로그인 경로를 격리 홈에 연결한 뒤 hc를 기동했다. 저장 후 새 hc 세션에서 찾았다. | 01:06:42.151 저장, 01:06:48.948 조회. 낱말이 일치했다. | 처음에는 시험 명령이 격리 홈의 MCP 설정까지 제외해 도구가 보이지 않았다. 해당 설정을 읽도록 시험 명령을 고쳤다. |
| Codex | rex에서 저장하고 새 rex 세션에서 찾았다. | 01:05:35.435 저장, 01:05:57.516 조회. 낱말이 일치했다. | CLI 종료 뒤에도 시험 터미널이 남아 해당 rex 세션을 종료했다. |
| Claude → Codex | 별도 rex 세션에서 Claude가 저장한 주제로 조회했다. | 01:06:58.009에 Claude의 낱말을 찾았다. | 두 CLI가 같은 시험 저장소를 사용했다. |
| agy | PR #11676 이후 로그인 응답을 모의해 ACP 활성화와 옛 Herdr 채널 지정이 없음을 확인했다. 12월 28일에는 격리 홈에서 실제 로그인을 검사하고 ACP 세션을 요청했다. | ACP 초기화는 성공했지만 `session/new`가 인증을 요구했다(`-32000`). | 시험 계정으로 `agy login`을 마친 뒤 저장과 새 세션 조회를 확인해야 한다. |
| 스레드 | 해당 없음 | 첫 답은 일반 채널, 기억은 CLI 세션에서 확인했다. | 스레드에 따로 질문하지 않았다. |

## macOS 처음부터 끝까지 점검표

2026년 12월 27일 macOS 27.3(arm64)에서 배포본 0.1.3을 복사해 봇 없이 엔진 선택·로그인 안내까지 확인했다. 화면과 브라우저를 열지 않고 HTTP 응답을 읽었다. 12월 28일 빌드 `d46a1a100a`로 다음 두 환경을 다시 점검했다.

- 일회용 러너(macOS 15.8.3): 가짜 Discord 서버와 버전·로그인 확인에만 답하는 Claude·Codex 대역을 사용했다. 실제 공급자 세션은 띄우지 않았다.
- 맥 실물(배포본 0.1.3, 시험 봇, hc만 확인): 명령으로 봇 두 개와 일반 채널 하나의 설정을 완료했다(종료 0). 웹으로 설정을 끝내는 것은 미확인이다. **Claude·Codex·agy의 Discord 첫 답은 확인하지 않았다.** Claude 폴더 신뢰 창을 누르지 않았고 격리 홈에는 Codex·agy 로그인이 없었다. 사용자가 12월 28일 Linux 결과로 이번 점검을 끝내기로 했다. 기억 연결·키 노출 검사는 봇 없는 별도 홈에서 수행했다.

| 단계 | 한 일 | 본 것 | 판정 |
|---|---|---|---|
| 1. 시작과 초안 재개 | 빈 홈에서 `agentdesk onboarding`으로 시작한다. | `init`은 없는 명령이다(종료 1). `onboarding`은 `none`(3), 비서만 입력하면 `provider_bots`(2), 다시 열면 `checking`(3)이었다. | HTTP로도 초안에서 같은 비서를 확인했다. `b1dad914ae`에서 실행 순서를 고쳤다. |
| 2. 있으면 좋은 프로그램 | 선택 항목을 설치하지 않았다. | gh, cua-driver, ego lite, Tailscale 모두 `required=false`였다. | 네 항목 없이 엔진 검사까지 진행했다. |
| 3. 로그인 | CLI 사본을 두기 전후에 두 공급자를 각각 검사했다. | 처음에는 둘 다 `not_found`였다. 이후 Claude 2.1.358은 첫 설정, Codex 0.180.0은 `codex login`을 안내했다. | 둘 다 `installed=true`, `logged_in=false`였다. |
| 4. 엔진 설치 | 12월 27일에는 hc·rex가 모두 없는 상태에서 설치를 요청했다. 12월 28일 일회용 러너(`d46a1a100a`)에서 CLI·웹으로 hc를 다시 설치했다. | 27일에는 rex 앱 다운로드 주소를 받았고 hc는 격리 홈 밖 임시 폴더 오류로 수동 설치했다. 28일에는 CLI와 웹 모두 hc 자동 설치에 성공했다. | 임시 경로 고침(`b1dad914ae`, #11845)을 28일 러너에서 재확인했다. rex 앱 신규 설치는 미확인이다. |
| 5. 설치 재시도 | 12월 28일 일회용 러너(`d46a1a100a`)에서 다운로드를 막았다가 풀고 같은 요청을 다시 보냈다. | 막으면 까닭과 직접 칠 명령이 나왔고, 풀면 같은 요청으로 설치됐다. 초안도 남았다. | 27일에는 HTTP 200 본문에 DNS 실패, CLI에 임시 폴더 오류가 있었다. HTTP 상태 코드만으로 설치 성공을 판단할 수 없다. |
| 6. rex 기동 | 기존 앱의 서명된 서버 번들 사본만 격리 홈에 두고 서버를 직접 시작했다. | 정지 시 `recheck`와 `unanswered`, 기동 후 `chosen`과 `selected=rex`였다. | rex 1.0.1 동작을 확인했다. 새 앱 설치와 로그인 항목은 미확인이다. |
| 7. 채널과 기본값 | 12월 27일 초안에서 엔진 조합을 바꿨고, 28일 실물(`d46a1a100a`, 0.1.3)에서 시험 봇 두 개와 채널 하나를 CLI로 연결했다. | 27일에는 엔진 하나면 자동 선택, 둘이면 `ask`와 hc 사전 선택이었다. 28일에는 종료 0, hc 자동 선택, 옛 Herdr 항목 없음이었다. | 실물의 CLI 저장 완료를 확인했다. 실물의 웹 저장 완료는 미확인이다. |
| 8. 기억 건너뛰기 | 12월 27일 설정 완료 전 CLI·HTTP에서 요청했고, 28일 실물(`d46a1a100a`)에서 CLI 저장 후 건너뛰었다. | 27일에는 CLI가 초안을 요구하고 HTTP는 `connected=false`를 반환했다. 28일에는 나중에 기억을 연결하는 명령이 나왔다. | 저장 후 CLI 안내를 실물에서 확인했다. |
| 9. 서버 재기동 | 12월 27일 격리 홈에서 재기동했고, 28일 일회용 러너와 실물(`d46a1a100a`)에서 다시 확인했다. | 27일에는 초안이 남고 API가 응답했지만 시작 안내가 잘못됐다. 28일 러너에서는 기동 안내 고침을 재확인했다. 실물에서는 재시작 앞뒤 hc 설정과 세션이 유지됐다. | 기동 안내 고침(`c51dbdb395`, #11767)은 러너에서 재확인했다. 안내된 웹 화면은 열지 않았고, 실물 재시작 뒤 답도 보지 못했다. |
| 10. Claude 첫 답 | 12월 28일 실물(`d46a1a100a`)에서 시험 봇과 hc 세션으로 시작했다. | 폴더 신뢰 물음에서 멈췄다. 약 1분 15초 동안 Discord에는 반응 표시만 있었고 그 뒤 서버를 껐다. 첫 답을 받지 못했다. | 물음을 누르지 않기로 한 조건이었다. 사용자가 12월 28일 Linux 결과로 끝내기로 해 추가 시험을 하지 않았다. |
| 11. Codex·agy 첫 답 | 12월 28일 실물(`d46a1a100a`, hc만 확인)에서 격리 홈의 두 공급자를 확인했다. | 로그인이 없어 `codex login`, `agy login` 안내까지만 봤다. | 격리 홈에 로그인이 없어 첫 답을 확인하지 않았다. 12월 28일 사용자 결정에 따라 추가 시험을 하지 않았다. |
| 12. 기억 연결과 조회 | 12월 28일 실물(`d46a1a100a`)의 봇 없는 별도 홈에서 웹으로 시험용 기억 서버에 연결하고 재시작했다. | 연결 상태가 유지됐고 틀린 키는 401로 거절됐다. `claude -p` 세션 둘에서 기억 낱말이 일치했다. | 실제 CLI 세션의 기억 조회를 확인했다. Discord 세션이나 Codex·agy의 기억 조회는 미확인이다. |
| 13. 접속 키 | 12월 27일에는 키를 넣지 않았고, 28일 실물(`d46a1a100a`)의 기억 연결 시험에서 노출을 확인했다. | 접속 키는 웹 화면, 응답, 로그, Claude 출력 각각 0건이었다. | 기억 시험은 봇 없는 별도 홈이었다. Discord 글 노출은 미확인이다. |
| 14. 종료 | 12월 27일 격리 주소의 rex와 hc를 멈추고 직접 띄운 서버와 PostgreSQL을 종료했다. | 격리 홈의 열린 파일과 소켓, HTTP 수신 프로세스가 각각 0개였다. | 27일 시험 프로세스가 남지 않았다. |
| 15. 서비스 등록 | 12월 28일 macOS 15.8.3 일회용 러너(`d46a1a100a`)에서 `start=true`로 등록·기동하고 지운 뒤 재등록했다. | 강제 종료 후 정상 응답까지 3.6~4.4초, 서비스 기동 상태에서 `agentdesk doctor` 실패 0건이었다. | 제품에 지우는 명령이 없어 운영체제 명령을 썼다. 재부팅 뒤 자동 기동은 관찰하지 않았다. |

### 12월 27일 실행 순서와 관측 범위

`$W`는 `mktemp -d /private/tmp/i11359-mini.XXXXXX`로 만든 전용 홈이다. 실행 환경은 `env -i`로 비우고 `HOME=$W`, `TMPDIR=$W/tmp`, `AGENTDESK_ROOT_DIR=$W/root`, `AGENTDESK_CONFIG=$W/root/config/walk.yml`을 지정했다. XDG 경로, `HC_SOCKET=$W/run/hc.sock`, `REX_SERVER=$W/run/rex/rex.sock`도 이 홈 아래에 뒀다. 시험 프로세스는 macOS 샌드박스에서 실행해 사용자 홈, 기존 앱, 키체인과 launchctl 접근 및 격리 홈 밖 쓰기를 차단했다. 아래 포트는 이번 실행에서만 쓴 번호다.

1. `cp "$HOME/.adk/release/bin/agentdesk" "$W/bin/agentdesk"` 후 사본으로 `agentdesk --version`, `agentdesk build-info`, `agentdesk onboarding --help`, `agentdesk onboarding`을 실행했다.
2. `agentdesk onboarding --input -`에 `{"draft":{"agents":[{"id":"assistant","prompt":"한국어로 답합니다.","kind":"secretary"}]}}`를 보내고 `agentdesk onboarding`을 다시 실행했다. 같은 표준 입력 명령으로 `{"install":"rex"}`와 `{"memory":{"choice":"skip"}}`을 따로 보냈다.
3. PostgreSQL 17.11의 `initdb -D "$W/pg" -U walk --locale=C -E UTF8 --auth-local=trust --auth-host=reject --no-sync` 후 `postgres -D "$W/pg" -h '' -k "$W/run" -p 63679 -c shared_buffers=16MB -c max_connections=40`을 실행했다. DB는 전용 유닉스 소켓만 열었다. 별도 설정에 이 주소와 HTTP 수신 주소 `127.0.0.1:63678`을 지정하고 `agentdesk dcserver`를 직접 실행했다.
4. `GET /api/health`, `GET /`과 `/api/onboarding/` 아래의 `GET status`, `GET draft`, `GET engines`, `GET memory`, `POST check-provider`를 요청했다. `POST install-engine`에 rex, hc 순으로 요청하고 `GET engines`로 재확인했다.
5. `agentdesk onboarding --input -`에 `{"install":"hc"}`를 보냈다. 실패 후 공식 배포 목록에서 macOS arm64 압축 파일을 내려받아 SHA-256을 대조하고 홈 안에 풀어 앱 서명을 검증했다. 번들 실행 파일을 `$bundled`로 두고 `"$bundled" --hc-install-bundle "$bundled" "$W/.local/bin/herdr-core"`, `hc --version`, `hc server status`를 실행했다. launchd 사용이 차단되자 hc가 직접 기동했다.
6. 배포본의 `dashboard/dist`를 격리 루트에 복사하고 3번의 서버들을 다시 띄워 HTTP로 확인했다. `hc ls`, `hc server stop` 후 인증 정보 없이 Claude와 Codex 실행 파일만 복사했다. `claude --version`과 `codex --version`으로 버전을 확인했다.
7. `~/.adk/dev/i8653-profiles/tui-live.json`의 `channels` 순서대로 `solo` 비서에 두 채널을 지정했다. 토큰을 비운 초안으로 `agentdesk onboarding --input -`에 `apply=false`를 보내고 상태를 재조회한 뒤 `apply=true`와 기억 건너뛰기를 따로 보냈다. 검사와 적용 모두 필수 입력에서 멈췄다(2). 서버를 다시 띄워 두 공급자를 재검사하고 `POST /api/onboarding/memory`에 `{"choice":"skip"}`을 보냈다.
8. `Rex Server.rex` 사본에서 `rex version`, `rex -S "unix://$REX_SERVER" --autostart=false ls`를 실행했다. 격리 홈의 hc 링크를 잠시 PATH 밖에 두고 `rex -S "unix://$REX_SERVER" server start` 후 같은 목록 조회를 실행했다. 시작 전후와 hc 링크를 되돌린 뒤 각각 서버를 다시 띄워 `GET /api/onboarding/engines`를 확인했다. `rex -S "unix://$REX_SERVER" --autostart=false server stop`, `hc server stop` 후 소켓과 `lsof` 결과를 확인했다.

### 재현한 문제와 환경 제약

코드 위치는 점검 당시 소스 `e138155a78` 기준이다.

| 재현 순서 | 관측과 원인 | 코드 위치 |
|---|---|---|
| 빈 홈에서 `agentdesk init`을 실행한다. | `unrecognized subcommand 'init'`이 나온다. 첫 설정 명령은 이미 `agentdesk onboarding`이다(`3d18fc923e`). `init`은 점검 때 시도한 명령이라 추가하지 않고 `b1dad914ae`에서 실행 순서에서 뺐다. | `src/cli/args.rs:28`, `src/cli/run.rs:195` |
| 격리 홈 밖 쓰기를 차단하고 `{"install":"hc"}`를 제출한다. | `TMPDIR`을 지정해도 설치 스크립트의 `mktemp -d`가 macOS 사용자 임시 경로를 골라 거절됐다. 같은 환경에서 경로를 명시한 `mktemp -d "$TMPDIR/isolated.XXXXXX"`는 성공했다. `b1dad914ae`에서 hc 설치 시 지정한 `TMPDIR` 아래에 임시 폴더를 만들도록 했다(#11845). 12월 28일 macOS 일회용 러너에서 CLI·웹 자동 설치를 재확인했다. | `src/services/session_host/registry.rs:74,115,280`, 당시 외부 `core/install.sh:39,101–103` |
| macOS에서 rex 설치를 요청한다. | CLI는 종료 1, HTTP는 200과 수동 설치 안내를 반환한다. 서버 실행 파일만 복사하면 서명 검사에서 `invalid Info.plist`가 나왔다. `Rex Server.rex` 번들 전체를 복사하면 검사를 통과했다. | `src/services/session_host/registry.rs:85,284`, `src/server/routes/onboarding.rs:73` |
| 바이너리만 복사하고 빌드 폴더를 볼 수 없는 홈에서 `GET /`을 요청한다. | 404였다. 배포 정적 파일까지 복사한 뒤 200과 HTML 1,758바이트를 받았다. API는 복사 전에도 응답했다. | `src/server/dashboard_provision.rs:86–92,157–179` |
| 샌드박스에서 수신을 막고 `agentdesk dcserver`를 실행한다. | `listening` 출력 뒤 `HTTP server error: Operation not permitted`가 나왔다. `c51dbdb395`에서 포트를 연 뒤에만 수신 안내를 출력하도록 고쳤다. 격리 포트의 루프백 통신을 허용하고 다시 확인했다. | `src/cli/dcserver.rs:808–822`, `src/server/mod.rs:194–202` |
| 봇 없이 DB와 HTTP를 설정해 기동하고 시작 안내 직후 상태를 조회한다. | 약 15초 뒤 `onboarding mode unavailable`이 나왔지만 `GET /`과 `GET /api/onboarding/status`는 200이었다. 기동 판정에 쓰는 `/api/health`만 봇 부재로 503과 `no_providers_registered`를 반환했다. `c51dbdb395`에서 온보딩 안내 기준을 `/api/onboarding/status` 응답으로 바꿨다(#11767). 12월 28일 macOS 일회용 러너에서 기동 안내 고침을 재확인했다. 안내된 웹 화면은 열지 않았다. | `src/cli/dcserver.rs`, `src/cli/dcserver/startup.rs:105–116`, `src/services/chat/status/snapshot/provider_status.rs:8–14` |
| 빈 홈에 포트와 DB 설정만 먼저 넣고 CLI 초안을 다시 검사한다. | HTTP 상태가 `fresh`여도 CLI는 설정 파일이 있어 `confirm_rerun_overwrite`를 추가로 요구했다. | `src/services/onboarding/init.rs:11–13`, `src/services/onboarding/steps.rs:98,394` |
| 저장 전 CLI와 HTTP에 같은 기억 건너뛰기 선택을 보낸다. | CLI는 초안 완료를 요구한다. HTTP는 이 단계에서도 선택을 받아들인다. | `src/services/onboarding/steps.rs:364`, `src/server/routes/onboarding.rs:87–89`, `src/services/onboarding/memory.rs:69–80` |

### 12월 28일 새로 찾은 문제와 고침

아래 다섯 문제의 고침은 모두 main에 있다. A, B, D, E는 12월 28일 PR #12333의 CI 빌드(`8fe4004e36`)로 Linux(WSL)에서 다시 확인했다. E는 시험 봇을 쓴 시험 인스턴스, A·B·D는 봇 없는 임시 홈에서 봤다. macOS에서는 다시 확인하지 않았다.

| 문제 | 고침 | 상태 |
|---|---|---|
| A. 봇이 없을 때 `doctor`가 켜진 서버에 닿지 않는다고 했다. | `2df13c4a72`: 형식이 맞는 비정상 상태 응답(HTTP 503)의 상태 필드를 읽어 서버 응답 여부와 실제 건강 상태를 구분한다(`src/cli/doctor/orchestrator/health_snapshot.rs`). | 12월 28일 Linux 재확인(`8fe4004e36`). 봇 없는 서버의 503 응답을 `unhealthy`와 까닭(`no_providers_registered`)으로 표시했고 상태 JSON을 그대로 찍지 않았다. |
| B. 키 폴더 권한이 넓게 만들어질 수 있었다. | `2df13c4a72`: 키 폴더를 일반 폴더 생성에서 분리하고 Unix에서 생성 때와 기존 키 폴더의 권한을 0700으로 맞춘다(`src/runtime_layout/mod.rs`, `src/utils/secret_file.rs`). | 12월 28일 Linux 재확인(`8fe4004e36`). `umask 022`에서 새로 만든 키 폴더가 0700이었다. |
| C. macOS에서 뜨는 중에 `start=true`를 다시 넣으면 서버가 재시작됐다. | `9f9cb6fda8`, `487a80629f`: 같은 런타임의 실행 중 서버를 식별하고, 기동 중인 서버에는 저장한 봇 설정이 달라진 경우에만 재시작을 요청한다(`src/services/dcserver_singleton.rs`, `src/cli/init.rs`). | 고침, 재확인 기록 없음 |
| D. `DATABASE_URL`만 주면 31초 뒤 까닭 없이 꺼졌다. | `9f9cb6fda8`, `487a80629f`: DB 비활성 상태는 연결 재시도 없이 종료하며, `database.enabled`를 true로 설정할 파일을 안내한다(`src/cli/dcserver_pg_bootstrap.rs`). | 12월 28일 Linux 재확인(`8fe4004e36`). 0.1초 만에 종료 코드 1로 끝났고 `agentdesk.yaml`의 `database.enabled`를 켜라고 안내했다. |
| E. 첫 Claude 세션이 폴더 신뢰 창에서 멈췄는데 채널에 안내가 없었다. | `c92854c730`(PR #12161): 첫 실행 기록이 `Pending`이어도 막힌 창을 관측한다. `a74e6201d8`(PR #12318): 일반 채널에서도 신뢰 확인에서 멈췄다는 안내와 해당 세션을 여는 방법을 표시한다(`src/services/discord/session_choice.rs`). | 12월 28일 Linux 시험 인스턴스 재확인(`8fe4004e36`, hc). 신뢰 창을 화면으로 확인한 3번(채널 2, 스레드 1) 모두 안내가 한 번 왔다. 서버를 재시작하면 옛 안내가 닫히고 새 안내가 하나 왔다. rex는 설치돼 있지 않아 보지 않았다. |

앞서 실물 기록을 찾지 못한 두 문제는 12월 28일에 코드로만 확인했다.

- **재시작 뒤 노드 이름이 바뀜:** 고쳐져 있다. 온보딩에서 엔진을 정하면 노드 이름을 `cluster.instance_id`에 저장하고(`src/config/session_hosts.rs`의 `configure_onboarding_core`) 재시작 때 그 값을 먼저 쓴다. 호스트 이름과 프로세스 번호로 만드는 이름은 이 값과 `AGENTDESK_INSTANCE_ID`가 모두 없을 때만 쓴다(`src/services/cluster/node_registry.rs`의 `resolve_instance_id`).
- **웹 설정이 실패하면 Discord 채널만 남음:** 기존 연결과의 충돌은 채널을 만들기 전에 확인한다. 그 뒤에 실패해도 만든 채널을 자동으로 지우지는 않는다. 채널을 만들 때마다 번호를 저장하고, 같은 내용으로 다시 시도하면 그 채널을 다시 쓰기 때문이다(`src/services/onboarding/mod.rs`, `src/services/onboarding/channel.rs`의 `resolve_targets`). 채널 구성을 바꿔 다시 시도하면 새로 만들기 전에 멈추고 까닭을 알려 준다.

알려진 한계: 하루 안에 DB를 비우고 다시 설치하면 앞 글에 답이 한 번 더 올 수 있다. 잃는 것이 없고 드물어 막지 않는다.

### 사람이 새 맥에서 봐야 함

- **다운로드와 첫 실행** — 사본의 `com.apple.quarantine`은 rex에만 있었다. 속성을 지우지 않았다. 새로 받은 AgentDesk, hc, Rex 앱을 처음 열 때 보안 확인 창이 뜨는지, 앱 설치와 로그인 항목 등록을 묻는지 확인한다. 이번에는 창의 표시 여부를 관찰하지 않았다.
- **로그인과 권한** — Claude의 첫 터미널 설정, `claude auth login`, `codex login`, `agy login`에서 키체인 접근과 브라우저 인증이 언제 필요한지 확인한다. 첫 세션의 폴더 신뢰 물음은 보았으나 누르지 않았다. 12월 28일 사용자 결정으로 이번 점검에서는 추가 로그인을 하지 않는다. 이후 실제 권한 요청은 미확인이다. 선택 도구를 쓴다면 cua-driver의 손쉬운 사용·화면 기록과 Tailscale의 네트워크 권한을 따로 확인한다.
- **설정 완료와 첫 답 받기(#11514)** — 12월 28일 실물에서 CLI 설정 완료(0)와 재시작 뒤 hc 설정·세션 유지는 확인했다. 실물에서 웹으로 설정 완료, rex를 고른 때의 재시작 전후 유지, 재시작 뒤 실제 답은 여전히 확인해야 한다. 시험 채널의 다른 호스트 사용 여부를 확인하고 사용할 채널 잠금을 확보한다. Claude·Codex·agy 첫 답은 이상의 이유로 미확인이다. 12월 28일 사용자 결정에 따라 맥의 첫 답 재시험을 이번 점검에 포함하지 않는다. 이후 확인할 때는 각 공급자에게 고유한 질문을 한 번 보내고 `agentdesk discord read 채널ID --after 질문ID`로 해당 봇의 답 한 건과 글 번호를 기록한다.
- **서비스 자동 기동** — 일회용 러너에서 등록·기동·삭제·재등록 및 강제 종료 후 복구는 확인했으나, 재부팅 후 자동 기동은 보지 못했다. 실물의 서비스 등록·자동 기동은 따로 확인한다.
- **기억과 접속 키** — 실물에서 봇 없는 홈의 웹 연결 및 Claude CLI 기억 조회와 해당 화면·응답·로그·출력의 키 미노출은 확인했다. Discord 세션, Codex·agy의 기억 조회와 해당 표시 경로는 확인해야 한다.

<!-- doc-path-refs: removed core/install.sh -->

## Windows ACP and runner join

이 컴퓨터에 AgentDesk를 새로 단독 설치한다면 아래 러너 절차를 쓰지 않는다. 압축을 푼 폴더에서 [Claude와 Codex 연결 프로그램 설치](native-installation.md#install-the-claude-and-codex-connection-programs)를 마친 뒤 처음 설정 화면에서 다시 확인한다.

Windows 실행 노드는 직접 중계 실행과 노드 배정 지원이 모두 포함된 배포본에서 준비한다. [Windows 압축 파일의 해시 검사](native-installation.md#verify-a-windows-archive)를 따른다. 공개 릴리스가 없으면 운영자가 같은 커밋의 Release 워크플로를 `publish=false`로 실행해 성공한 `agentdesk-x86_64-pc-windows-msvc` 산출물의 ZIP과 대응하는 `.sha256` 파일을 준비한다. 공개 릴리스의 `checksums.txt` 대신 그 파일에서 한 개의 정확한 ZIP 이름과 SHA-256 값을 대조한다. 산출물은 14일 보관되므로 만료됐거나 커밋이 다르면 다시 준비한다.

WSL이나 별도 터미널 엔진을 설치하지 않는다. 자동 기동에 쓸 Windows 계정으로 Node.js 22 이상과 세 제공자 CLI를 설치한다. 새 PowerShell 창에서 `where.exe node`, `where.exe npm`, `where.exe claude`, `where.exe codex`, `where.exe agy`를 차례로 실행해 Windows 실행 경로를 확인한다. 설치했는데도 찾지 못하면 사용자와 시스템의 `PATH`를 각각 백업하고 누락된 폴더나 닫히지 않은 따옴표가 있는 항목만 바로잡는다. 새 창에서 다시 확인한다.

같은 계정으로 [웹 없이 처음 설정하기](#웹-없이-처음-설정하기) 2단계의 제공자 명령을 실행한다. 각 CLI에 로그인하고 세 곳 모두에서 `READY` 답을 받는다. Claude와 Codex는 공식 통신 방식이 기본이다. 기존 허브에서 시험할 채널은 `/tuimode`로 확인하고 화면 모드라면 `/tuimode off`로 바꾼다. agy는 ACP가 활성화돼 있어야 한다.

합류할 러너의 런타임은 처음부터 `%USERPROFILE%\.adk\release`여야 한다. 자동 기동이 이 자리만 받는다. 이미 `.adk\release`가 있으면 여기서 멈추고 별도 백업 및 정리 여부를 운영자와 확인한다. 기존 파일이나 WSL의 런타임·설정은 덮어쓰지 않는다. 아래는 사용자가 직접 하는 준비 절차다. 순서대로 한다.

Windows에서는 화면 모드를 실행할 수 없어 Claude와 Codex도 공식 통신 방식으로 답한다. 단독 허브에서도 따로 고를 것이 없고, `/tuimode`는 이 안내만 보여 준다.

1. **저장된 환경 변수.** PowerShell에서 아래 명령으로 이름만 확인한다. 자동 기동 등록도 사용자와 컴퓨터 범위에 저장된 값을 다시 읽으므로 지금 창에서만 지워서는 안 된다. 나온 이름이 있으면 무엇이 쓰는지 확인하고 운영자와 정리한 뒤 새 창을 연다. 아무것도 나오지 않아야 다음으로 간다. 직접 접속으로 합류하는 러너는 `DATABASE_URL`을 남긴다.

   ```powershell
   foreach ($scope in 'Process', 'User', 'Machine') {
     foreach ($name in 'AGENTDESK_ROOT_DIR', 'AGENTDESK_CONFIG', 'AGENTDESK_TOKEN', 'DATABASE_URL') {
       if ([Environment]::GetEnvironmentVariable($name, $scope)) { "$scope $name" }
     }
   }
   ```

2. **배치.** 검증한 ZIP의 `agentdesk.exe`는 표준 루트 아래 `bin`에, 나머지 파일과 `scripts` 폴더는 그대로 루트에 둔다. `acp-agents`와 `credential` 폴더를 루트에 만든다. **같은 릴리스의 소스**에 있는 `sidecars/acp-agents`에서 `package.json`, `package-lock.json`, `.npmrc`, `verify.mjs` 네 파일을 `acp-agents`로 복사한다.
3. **어댑터 설치와 확인.** 매니페스트와 잠금 파일은 Claude ACP 및 Codex ACP의 정확한 버전을 고정한다. 별도의 최신 버전을 가져오거나 어댑터에 딸린 CLI를 설치하지 않는다. `verify.mjs`는 모의 CLI로 두 어댑터의 이름과 재개 기능을 포함한 초기화 응답만 확인하며 실제 제공자 계정 로그인이나 답변 성공을 증명하지 않는다. 실패하거나 버전이 다르면 해결한 뒤 다음으로 간다.

   ```powershell
   Set-Location "$env:USERPROFILE\.adk\release\acp-agents"
   npm ci --omit=dev --omit=optional --ignore-scripts --no-audit --no-fund
   node .\verify.mjs .
   ```

4. **필수 프로그램 확인.** 루트로 돌아와 실행하고 `programs`에서 Node.js, Claude ACP, Codex ACP, ACP 초기화 상태를 읽는다. CLI가 답하지 않거나 어댑터 초기화에 실패하면 합류를 중단한다. 이후 합류와 자동 기동 명령도 모두 이 루트에서 실행한다.

   ```powershell
   Set-Location "$env:USERPROFILE\.adk\release"
   .\bin\agentdesk.exe onboarding
   ```

`dev-instance.sh`는 Windows 네이티브를 지원하지 않는다. 실제 Windows 검사는 운영과 분리한 별도 시험 환경에서 진행한다.

기존 묶음에 붙는 Windows 러너는 독립 허브 온보딩을 적용하지 않는다. [합류의 공통 신원 검사와 HTTPS 준비](operations/cluster-node-observability.md#adding-a-device)를 먼저 읽고 아래 순서로 진행한다.

Windows에서 같은 비공개 네트워크에 연결한 뒤 `tailscale serve status`로 기존 경로를 확인한다. 승인된 빈 HTTPS 포트와 AgentDesk의 로컬 HTTP 포트를 차례대로 넣어 `tailscale serve --bg --https=<approved-port> <local-server-port>`를 실행한다. 기존 경로를 덮어쓰거나 DB를 노출하지 않는다. 허브의 **컴퓨터 추가**에 새 러너 ID와 Serve가 표시한 HTTPS 주소를 입력한다. 기본 포트가 아니면 포트 번호까지 `--runner-origin`에 들어갔는지 확인한다.

1. **봇 열쇠.** 운영자가 승인한 봇 열쇠 세 개를 새 런타임의 `credential` 폴더에 직접 둔다. 파일 이름은 `claude_bot_token`, `codex_bot_token`, `antigravity_bot_token`이다. 폴더 권한은 이 사용자와 SYSTEM, Administrators만 남기고 직접 확인한다. 합류 명령은 열쇠를 옮기거나 출력하지 않으며, 빠졌거나 비었거나 읽을 수 없거나 값이 서로 같은 파일의 경로를 모두 말하고 멈춘다. 사용자 환경 변수의 `AGENTDESK_TOKEN`은 지운다. 남아 있으면 터널 합류는 멈추고, 직접 접속 합류는 파일을 보지 않고 그 봇 하나로만 시작한다.
2. **DB 터널.** 터널이 필요하면 새 컴퓨터의 런타임 루트에서 `.\scripts\install-windows-runtime-task.ps1 -FindDatabaseLocalPort`를 먼저 실행한다. WSL·Linux는 **컴퓨터 추가**에 표시된 Perl 명령을 해당 환경에서 실행한다. 결과를 **확인한 로컬 포트**에 넣으면 터널 열기, 합류, 자동 기동에 같은 번호가 적용된다. 빈칸은 15433을 쓴다. 확인 명령은 포트를 예약하지 않는다. Windows와 WSL을 함께 쓰면 한쪽이 꺼져 있더라도 그쪽에 설정한 번호를 피한다.

   `<database-ssh-alias>`를 이 사용자의 SSH 설정에 있는 DB 컴퓨터 별칭으로 바꾼다. 확인한 호스트 키를 고정하고 이 계정에서 암호 입력 없이 SSH 인증이 되는지 확인한다. 새 PowerShell 창에서 안내의 터널 명령을 실행하고 그 창을 열어 둔다. 터널이 종료되면 합류를 멈추고 번호를 다시 확인한다. 다른 창에서 `Test-NetConnection 127.0.0.1 -Port <local-tunnel-port>`에 안내의 로컬 포트를 넣어 `TcpTestSucceeded`가 참인지 확인한다. DB 비밀번호를 옮기거나 DB 수신 범위를 넓히지 않는다. DB가 루프백 접속을 비밀번호 없이 받지 않으면 여기서 멈춘다. `DATABASE_URL`도 지운다. 남아 있으면 합류가 멈춘다.
3. **합류.** 안내가 만든 명령의 `agentdesk`를 `.\bin\agentdesk.exe`로 바꿔 실행한다. 터널로 붙을 때는 `--pg-tunnel`이 붙는다. 이 표시가 없으면 루프백 주소를 거절하고, 표시가 있으면 루프백 주소만 받는다. 터널이 닿은 DB에 요청한 허브가 같은 주소로 온라인이 아니면 다른 DB로 보고 설정을 쓰지 않는다. 러너 이름에 `single-node`를 적으면 합류할 때 이 컴퓨터의 짧은 이름으로 저장한다.
4. **자동으로 받는 설정.** 합류는 `role: runner`로 설정하고 제공자 셋의 봇 항목, 켜진 `agy_acp`, 러너용 DB 접속 수(`pool_max: 8`, `foreground_reserve: 2`)를 쓴다. 허브에서 프로젝트의 Claude 계정 별칭과 사용 순서, 자원 설정을 받는다. `cluster.gateway_preferred_instance_id`가 비어 있으면 허브의 값을 받는다. 배정된 작업공간이 있는 Linux와 macOS 러너에 `session_hosts` 설정이 없으면 허브와 같은 종류의 기본 터미널 엔진을 이 컴퓨터에서 찾아 적는다. 엔진이 답하지 않으면 시작 로그의 경고가 이름을 알린다. 엔진을 켠 뒤 러너를 다시 시작한다. 작업공간은 허브의 `nodes`에 이 러너 ID가 적힌 것만 받는다. 해당 작업공간의 도구 정의와 `decision_agent`로 지정된 에이전트의 제공자별 채널도 함께 받는다. `nodes`가 비어 있으면 그 작업공간으로는 배정되지 않는다. 배정된 작업공간이 하나도 없으면 합류 안내와 시작 로그의 경고가 이를 알린다. 허브의 `workspaces.<작업공간 ID>.nodes`에 이 러너 ID를 넣고 러너를 다시 시작한다. 다시 시작할 때는 빠진 항목만 채운다. 같은 이름의 작업공간이 허브와 다르면 경고에 나온 이름으로 두 설정을 비교한다. 러너의 기존 값은 유지된다.
5. **채널을 맡기기 전.** 합류 안내에 나온 이름으로 이 컴퓨터에서 cswap에 로그인하고, 없는 작업 폴더가 표시되면 폴더를 준비하거나 채널의 `workspace`를 이 컴퓨터의 경로로 고친다. 도구 파일은 직접 `tools_dir`에 설치한다. 실행할 파일이 없으면 이 러너가 새 실행을 맡지 않는다. `discord.owner_id`와 봇의 허용 사용자는 러너에 직접 설정한다. agy를 쓰려면 agy 채널을 확인한다. 권한은 합류로 옮겨지지 않는다. 설정을 바꾼 뒤 러너를 다시 시작한다. 터널로 합류한 러너는 환경 변수 없이 이 설정과 열쇠 파일로 다시 뜬다.
6. **게이트웨이 설정.** 대기 중인 컴퓨터를 포함해 **게이트웨이가 될 수 있는 모든 컴퓨터**(`runtime_profile: full`)에서 기존 항목을 유지하고 `cluster.nodes.<runner-id>.trusted_forward_origin`에 승인한 러너 HTTPS 주소를 포트까지 똑같이 적는다. 합류 명령은 러너 쪽에만 허브 주소를 쓴다. 각 컴퓨터에서 차례로 AgentDesk를 안전하게 다시 시작하고 신뢰할 주소가 일치하는지 확인한다. 대시보드와 `GET /api/cluster/nodes`에서 러너가 온라인이고 제공자들이 준비됐는지 확인한다.

노드가 온라인이고 세 제공자가 준비된 것을 확인한 뒤 자동 기동을 등록한다. 직접 띄운 러너와 터널을 먼저 끄고, 같은 루트에서 안내의 `.\scripts\install-windows-runtime-task.ps1` 명령을 실행한다. 이 스크립트는 터널과 러너를 로그인 시 실행되는 현재 사용자의 예약 작업으로 등록한다. 일반 온보딩의 `start=true`는 NSSM 서비스를 등록하므로 이 러너에서는 사용하지 말고 둘을 동시에 실행하지 않는다. 기존 작업이라면 소유자·실행 파일·대상을 먼저 확인하고 답변 진행 중에는 멈추지 않는다. 일반 서버 재시작 명령은 이 예약 작업 방식의 재시작을 지원하지 않는다. 운영자가 작업 스케줄러에서 정확한 사용자 작업을 선택해 안전한 종료 뒤 다시 시작하고 준비 상태를 확인한다.

다음 로그인 후 러너가 다시 온라인인지 확인한다. 터널을 쓴다면 터널 작업도 실행 중이어야 한다. Claude·Codex·agy 각각의 시험 채널에서 답변이 끝난 뒤 상위 채널의 `/node`로 Windows를 선택한다. 짧은 질문을 한 번 보내 Windows에서 답이 한 번만 오고 중단 알림이 없는지 확인한다. 스레드에서는 상위 채널의 배정을 확인한다. 배정을 자동으로 되돌린 뒤 기본 컴퓨터에서 다시 답하는지 확인한다.

갱신은 허브와 러너의 호환 커밋·DB 스키마를 먼저 확인하고 동일 커밋의 검증된 바이너리와 ACP 잠금 파일을 준비한다. 실행 중인 입력이 모두 정리될 때 기존 작업을 안전하게 종료한 다음 런타임 파일만 교체한다. 기존 설정·키·대기열·대화는 보존한다. 노드 종료 격리·복귀와 WSL 빌드·시험 불변은 별도 실제 기기 검증에 남는다.
