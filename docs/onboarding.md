# 웹 없이 처음 설정하기

서버가 꺼져 있어도 `agentdesk onboarding`으로 현재 단계와 필요한 필드를 확인할 수 있다. `field`와 `action`부터 읽는다. 종료 코드 2는 입력 오류, 1은 검사·저장 실패, 3은 승인이나 외부 작업 대기다. 0은 설정 저장과 서비스 응답을 확인했다는 뜻이다.

1. https://discord.com/developers/applications 에서 프로바이더 봇과 커맨드 봇을 만들고 서버에 초대한다. 각 봇의 Message Content Intent를 켠다. 두 봇에 채널 보기·기록 읽기·메시지 보내기, 새 채널을 만들 커맨드 봇에 채널 관리 권한을 준다.
2. PostgreSQL 데이터베이스와 사용자를 준비하고 입력한 위치를 검사하도록 설정 셸에서 DATABASE_URL을 해제한다. Claude는 `claude auth login`, Codex는 `codex login`, agy는 `agy login`으로 직접 로그인한다. 사용할 수 있는 터미널 엔진이 여러 개라면 `draft.engine`에 표시된 이름을 넣는다. 설치는 승인한 항목만 별도 요청으로 보낸다. 예를 들어 `{"install":"hc"}`로 설치하고 상태를 다시 읽는다. 권유 프로그램은 건너뛸 수 있다. OS 권한은 직접 허용한다.
3. 입력은 `agentdesk onboarding --input -`의 표준 입력 또는 Unix에서 본인 소유인 일반 파일로만 받는다. 파일은 만들기 전 `umask 077`을 설정하고 권한을 0600으로 맞춘다. `agentdesk onboarding --input ./setup.json`으로 검사한다. 토큰과 비밀번호를 인자, 로그, 대화에 쓰지 않는다. Windows에서는 표준 입력을 쓴다. 아래의 빈 비밀 칸과 예시 ID를 교체한다.

```json
{
  "draft": {
    "provider_bots": [{"provider":"codex","token":""}],
    "command_token":"",
    "selected_template":"solo",
    "agents":[{"id":"assistant","prompt":"한국어로 답하는 비서입니다.","kind":"secretary"}],
    "selected_guild":"100000000000000001",
    "channel_assignments":[
      {"agent_id":"assistant","channel_id":"100000000000000002"},
      {"agent_id":"assistant","channel_id":"100000000000000003"}
    ],
    "owner_id":"100000000000000004"
  },
  "database":{"host":"127.0.0.1","port":5432,"dbname":"agentdesk","user":"agentdesk","password":""},
  "apply":false
}
```

- 서버와 채널 ID를 모르면 먼저 `draft.command_token`만 제출하고 응답의 `discord` 목록을 읽는다. 여러 채널을 한 역할에 연결할 때는 `solo`를 쓴다. 기존 대표가 선택 목록에 있으면 유지하고 처음에는 첫 채널을 대표로 쓴다. 역할을 나누려면 `small-team`과 각 역할의 ID를 쓴다. 채널 생성은 `channel_id`를 생략하고 `channel_name`에 이름을 넣는다. 같은 이름이 있으면 재사용한다.
- CLI와 웹 모두 새 설치에서는 채널 허용 목록을 만들지 않는다. 목록이 없거나 비어 있으면 등록된 채널을 사용할 수 있고 소유자와 허용된 사용자에 대한 접근 규칙은 그대로 적용된다. 기존 목록에 항목이 있으면 온보딩은 요청한 채널만 추가한다. 대시보드에서 에이전트를 추가하면 해당 프로바이더의 기존 목록에도 새 채널이 들어간다. 이 경우 목록 변경은 서비스를 다시 시작한 뒤 적용된다.
- 프로바이더 값은 `claude`, `codex`, `antigravity` 중 하나다. `notify_token`은 선택이다. 비서의 `secretary_answers`는 호칭, 말투, 언어, 시간대, 먼저 제안하는 강도 순이다. null은 유지, 빈 문자열은 지우기다.
- 검사 후 같은 입력에서 `apply`를 true로 바꿔 제출한다. 기존 설정을 바꾸려면 변경 범위를 확인하고 `draft.confirm_rerun_overwrite`를 true로 넣는다. 비밀은 초안에 남지 않는다. 중단 뒤에는 상태를 읽고 필요한 토큰과 저장 전 DB 설정을 다시 제공한다. 부분 적용 중에는 같은 채널 계획으로 재시도한다. 오류가 있으면 해당 필드를 고치거나 로그인·권한·연결을 복구한 뒤 다시 실행한다.
- 저장 후에는 별도 입력으로 `{"memory":{"choice":"skip"}}` 또는 `{"memory":{"choice":"connect","url":"","key":""}}`를 제출한다. `agent`를 선택하면 설치 요청 문구를 받는다. 서비스 등록과 시작을 승인하면 `{"start":true}`를 제출한다. 직접 시작할 때는 `agentdesk dcserver`를 실행한다. 기동 중이면 준비된 뒤 `agentdesk onboarding`으로 재확인한다. 입력 파일은 안전하게 삭제한다.
- 선택한 채널에 고유한 질문을 보낸 뒤 `agentdesk discord read 채널ID --after 질문ID`로 해당 봇의 새 답을 읽는다. 실제 질문과 답의 작성자, 채널, 내용, 순서가 맞아야 첫 답 확인이 끝난다.
