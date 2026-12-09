---
name: decision-forum
description: 제품 방향·완료 기준·범위 변경처럼 사용자 결정이 필요한 사안을 Discord Decision 포럼에 올릴 수 있도록 정리하고 결과를 기록한다.
---

# Decision 포럼

결정이 필요한 질문 하나를 글 하나로 정리한다. 사용자가 이슈나 로그를 따로 열지 않고도 선택할 수 있게 쓴다. 먼저 프로젝트에 기록된 기존 결정을 확인하고, 이전 결정을 바꾸려면 이유를 밝힌다.

## 글 작성

1. **무슨 일인가**: 사용자에게 보이는 문제와 해결하려는 이유를 쓴다.
2. **어디까지 했는가**: 이미 진행된 범위와 결정을 기다리는 지점을 구분한다.
3. **무엇을 고를 수 있는가**: 선택지별로 고른 뒤 달라지는 점, 비용·위험·되돌릴 수 있는지를 쓴다. 내부 약어와 이슈 번호만으로 설명하지 않는다.
4. **무엇을 추천하는가**: 추천하는 선택지와 이유를 짧게 쓴다. 이미 진행한 안이 있다면 첫 줄에 알린다. 답이 없을 때의 기본 행동은 미리 합의된 경우에만, 시간대가 명시된 기한과 함께 쓴다.

Discord에 올릴 글은 2,000자 안으로 쓴다. 자세한 근거는 필요하면 스레드에 분리한다. 선택지 밖 답변도 의도가 분명하면 그 결정을 기록하며, 불분명할 때만 확인한다.

## 현재 저장소가 지원하는 요청 등록과 조회

```bash
agentdesk decision ask --json-file decision.json
agentdesk decision get "${DECISION_REQUEST_ID:?}"
```

`decision.json`에 `agent_id`, `target.channel_id`(설정에서 가져온 요청 채널의 ID 문자열), `ref`, `title`, `context`, `options`를 넣는다. 선택지는 2~5개이고 각각 `label`과 선택적 `key`, `detail`을 가진다. 번호 자체는 `label`이나 `key`로 쓰지 않는다. 선택적 `recommendation_percent`는 모든 선택지에 넣어 합계를 100으로 맞추거나 모두 생략한다. `ref`는 요청을 구분할 짧은 값이며 기본 멱등 키이므로 같은 요청을 재시도할 때 본문과 함께 유지한다.

CLI는 `POST /api/decisions`로 요청을 저장하고 `GET /api/decisions/{id}`로 조회한다. 제출 응답의 `request_id`를 사용하며, 요청자 인증값을 보관한 같은 런타임에서 조회한다. **HTTP 202와 `publication: pending`은 저장 확인일 뿐, Discord 게시나 사용자 답변이 아니다.** 이 버전은 포럼 게시·응답 전달·종료를 이 CLI와 연결하지 않는다.

## 사용자 답변과 종료

- 실제 답변이 필요하면 승인된 Discord Decision 포럼에 수동으로 올리고 그 스레드에서 답을 확인한다. 포럼 접근 권한이 없으면 요청 채팅에 결정문을 제시한다. 등록 CLI가 대신 알리거나 답을 전달한다고 가정하지 않는다.
- 이미 채팅에서 결정이 나왔다면 새 글을 중복 게시하지 않는다. 받은 답을 반영한 뒤 선택, 이유, 후속 조치, 관련 요청 또는 글 링크를 프로젝트 결정 기록에 남긴다. 포럼에 올렸다면 스레드에 반영 결과를 남기고 운영 절차에 따라 닫는다. 공개 문서에는 개인 식별자·비밀값을 기록하지 않는다.

저장소 대조: `src/cli/decision.rs`, `src/server/routes/domains/runtime.rs`, `src/server/routes/decisions.rs`, `src/services/discord/decisions/mod.rs`.
