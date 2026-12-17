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

## 요청

```bash
python3 <skill_dir>/scripts/decision_ask.py --json-file decision.json   # 추천 %를 채워 게시
agentdesk decision get <ref|id>
agentdesk decision reply <ref|id> "추가 정보"
agentdesk decision close <ref|id> "결론"
```

`decision.json`에 `agent_id`, `target.channel_id`(설정에서 가져온 요청 채널이나 스레드의 ID 문자열), `ref`, `title`, `context`, `options`를 넣는다. 선택지는 2~5개이고 각각 `label`과 선택적 `key`, `detail`을 가진다. 번호 자체는 `label`이나 `key`로 쓰지 않는다. `ref`는 요청을 구분할 짧은 값이며 기본 멱등 키이므로 같은 요청을 재시도할 때 본문과 함께 유지한다.

`decision_ask.py`는 `gemini-decision` 스킬의 `decide.py`로 선택지별 추천 %(합계 100)를 채운다. 판정을 받지 못하면 %를 모두 빼고 게시하며 글에는 "추천 확인 불가"로 나온다. %를 손으로 지어내지 않는다.

- HTTP 201은 포럼 글이 올라갔다는 뜻이다. 202는 저장됐고 게시가 아직 확인되지 않았다는 뜻이며, 서버가 이어서 처리하므로 다시 올리지 않는다.
- 선택과 의견은 요청한 세션에 `[사용자 결정 ref=…]`, `[사용자 의견 ref=…]` 입력으로 들어온다. 폴링하거나 포럼 글을 따로 읽지 않는다.

## 사용자 답변과 종료

- 사용자는 버튼, 숫자(`2`, `2번`), 선택지 이름으로 한 번 선택한다. 그 밖의 답글은 의견으로 전달되고 글은 열려 있다.
- 선택이 전달되면 글은 스스로 닫힌다. 의견이나 채팅으로 결론이 났으면 요청한 세션이 `close`로 결론을 남긴다. `reply`는 운영자를 멘션하며 닫힌 글을 다시 열지 않는다.
- 요청한 호스트의 같은 런타임에서만 `get`·`reply`·`close`를 쓸 수 있다. 같은 `ref`가 여러 요청을 가리키면 id로 부른다.
- 이미 채팅에서 결정이 나왔다면 새 글을 올리지 않는다. 선택, 이유, 후속 조치는 프로젝트 결정 기록에 남긴다. 공개 문서에는 개인 식별자·비밀값을 기록하지 않는다.

저장소 대조: `skills/decision-forum/scripts/decision_ask.py`, `src/cli/decision.rs`, `src/server/routes/domains/runtime.rs`, `src/server/routes/decisions.rs`, `src/services/discord/decisions/mod.rs`.
