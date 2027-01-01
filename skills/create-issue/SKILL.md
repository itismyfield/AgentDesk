---
name: create-issue
description: AgentDesk의 표준 본문과 완료 기준으로 GitHub 이슈를 등록한다. 새 일감이나 선행 작업을 이슈로 요청할 때 사용한다.
---

# GitHub 이슈 등록

1. 대상 저장소, 제목, 배경, 작업 목록, 완료 기준을 확인한다. `repo`는 `ADK`, 서버가 정한 `CH` 별칭, 또는 `owner/repo` 형식이다. 불명확한 범위와 기존 계획과의 충돌은 먼저 사용자에게 확인한다.
2. 열린 이슈와 닫힌 이슈를 검색해 같은 범위의 작업이 있는지 확인한다. 본문과 완료 기준은 [포맷 명세](references/format-spec.md)를 따른다.
3. `agent_id`는 담당 에이전트가 정해졌을 때만 넣는다. API는 이 값을 `agent:<id>` 라벨로 요청한다. 같은 라벨을 `labels`에도 적으면 한 번만 붙는다. 담당자가 서로 다르면 HTTP 422가 반환된다. `applied_labels`로 적용된 라벨을 확인하며, 라벨만 보고 작업이 시작됐다고 보고하지 않는다.
4. 제목은 사용자에게 달라지는 점을 한 문장으로 쓴다. 분류는 `labels`로 보낸다. 사용자가 직접 부탁한 일이고 저장소에 `내 부탁` 라벨이 있으면 여기에 포함한다. 첫 줄은 요약만 두고 출처와 날짜는 필요한 경우에만 상세에 넣는다. 공개 저장소에 대화 원문과 개인 사정을 옮기지 않는다.

## 정본: AgentDesk API

`POST /api/github/issues/create`에 JSON을 보낸다. 인증이 설정된 환경에서는 `server.auth_token`에 해당하는 값을 안전한 로컬 환경에서 `AGENTDESK_API_TOKEN`으로 제공한다. 토큰을 본문·로그·셸 추적 출력에 남기지 않는다.

```bash
curl -sS --max-time 30 -w '\nHTTP %{http_code}\n' \
  -H 'Content-Type: application/json' \
  -H "Authorization: Bearer ${AGENTDESK_API_TOKEN:?}" \
  --data-binary @issue.json \
  "${AGENTDESK_API_URL:-http://127.0.0.1:8791}/api/github/issues/create"
```

`issue.json` 입력 예시(검증 전용):

```json
{
  "repo": "ADK",
  "title": "대기열 길이를 상태 화면에서 확인한다",
  "summary": "상태 화면을 열면 대기 중인 메시지 수가 보인다.",
  "background": "운영자가 메시지 대기 여부를 한눈에 확인하기 어렵다.",
  "content": ["상태 화면에 대기 중인 메시지 수를 표시한다."],
  "dod": ["메시지를 하나 대기시켰을 때 상태 화면에 1이 표시된다.", "대기 중인 마지막 메시지의 전달이 끝나면 화면을 새로 열지 않아도 대기 수가 0으로 바뀐다."],
  "dod_summaries": {"2": "마지막 메시지 전달 뒤 새로고침 없이 대기 수가 0이 된다."},
  "dry_run": true
}
```

- 필수: `repo`, `title`, `background`, `content`, `dod`. 작업과 완료 기준은 빈 배열일 수 없고 완료 기준은 최대 10개다.
- `dod`에는 원문을 적는다. 체크 기호를 포함해 100자를 넘거나 내부 이름이 들어간 항목은 `dod_summaries`에 1부터 시작하는 순번과 94자 이내의 표시문을 넣는다. 원문은 자동으로 접힌다.
- 선택 값은 `summary`(생략 시 제목), `labels`, `agent_id`, `dependencies`(본문 참조), `block_on`(선행 이슈 번호 배열), `risks`, `hints`, `target_files`(고칠 파일의 저장소 상대 경로 배열. 본문 맨 아래 `## 대상 파일`에 적히고, 같은 파일을 적은 일감끼리만 차례로 시작한다). `auto_dispatch`는 이 API에서 지원하지 않는다.
- `dry_run: true`는 HTTP 200과 `rendered_body`, `validation_warnings`를 반환하며 이슈를 만들거나 중복을 판정하지 않는다. 실제 등록 요청에서는 `dry_run`을 제거한다. 발행 전에 `rendered_body`의 기준 개수와 순서, 접힌 원문, `applied_labels`를 대조한다. HTTP 201이면 `issue.url`을 반환하고 `announcement_sync_error`가 있으면 이슈 생성과 공지 결과를 구분해 보고한다. HTTP 422는 지적된 필드와 순번을 고쳐 다시 미리 본다. 오류를 직접 발행으로 우회하지 않는다.

## API 사용이 불가능할 때만: 레거시 `gh`

API가 설치되지 않았거나 사용할 수 없고, 기존 요청이 성공하지 않았음을 확인한 경우에만 쓴다. 응답 유실·타임아웃이면 GitHub에서 생성 여부부터 확인한다. 인증·입력 오류나 중복 후보 응답을 우회할 목적으로 사용하지 않는다.

```bash
gh issue create --repo "${ISSUE_REPO:?}" --title "${ISSUE_TITLE:?}" --body-file issue.md
```

`ISSUE_REPO`에는 별칭이 아닌 `owner/repo`를, `issue.md`에는 포맷 명세에 맞춘 본문을 넣는다. 분류와 담당 라벨은 등록된 이름을 사용해 각각 `--label`로 전달한다. 이 경로는 AgentDesk의 생성 시점 칸반 동기화나 알림을 직접 수행하지 않는다. 어떤 경로를 사용했든 이슈 URL과 완료 기준을 보고한다.

저장소 대조: `src/server/routes/domains/integrations.rs`, `src/server/routes/github.rs`, `src/services/github_issue_creation.rs`, `src/github/mod.rs`.
