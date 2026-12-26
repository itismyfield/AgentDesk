# TUI 도구 카드 투영

기존 표시·정산 모델의 구현 SHA는 `cbf774ef29ea9f332b1bb1ffc7dc59bf08387035`다. #8800의 수정 전 코드 기준은 `1413be18c6c87e408fa3f7f640a1674d68a500b3`다.

[상태 차트](tool-card-projection.chart.mmd) · [TLA+ 모델](WriterToolCardProjection.tla) · [TLC 구성](WriterToolCardProjection.cfg)

## #11416 minimal 표시와 빈 카드

`minimal`은 부모가 확인된 REPL 내부 호출을 결과 도착 전부터 숨긴다. REPL 줄에 표시되는 수는 같은 묶음 안의 개수다. 묶음이 나뉘면 다른 묶음의 호출은 합산하지 않고, REPL이 여럿이면 개수를 표시하지 않는다.

`WriterToolCardProjection`은 성공한 Poll을 빈 투영의 대표 입력으로 사용한다. 숨김 사유가 달라도 최초 게시 내용이 비면 동일하게 `ExcludeEmpty`로 끝나며 편집할 메시지가 생기지 않으므로 전이와 모델 변수는 유지한다. 모델이 다루지 않는 성공한 Poll과 진행 중인 내부 호출의 조합은 `minimal_empty_poll_and_inner_call_settle_after_late_result`에서 늦은 결과까지 검증한다.

## #8800 호출 시간과 편집 · #8964 2초 공통 창

Claude와 Codex 모두 첫 호출이 2초 마감을 시작한다. 여덟 번째 호출, 마감, 본문 또는 기존 전사 경계에서 묶음을 닫는다. 닫힌 묶음의 멤버를 원장에 먼저 저장한다. 결과는 원장의 `Posted` 메시지 ID에 같은 2초 창으로 묶어 반영한다. 재생으로 복구한 묶음 경계와 메시지 ID는 그대로 유지되며 묶음당 게시 횟수는 최대 한 번이다.

열린 묶음, 기록 전 닫힌 묶음, 보내지 못한 편집은 [pieces.rs:457](../../../src/services/tui_o/writer/pieces.rs#L457)의 `tool_card_debt`로 세어 [actor.rs:622](../../../src/services/tui_o/writer/actor.rs#L622)의 진행 부채와 [actor.rs:634](../../../src/services/tui_o/writer/actor.rs#L634)의 미전달 부채에 더한다. 편집이 남은 채널은 전달 완료로 보이지 않는다. TLA+ 모델은 게시와 메시지 ID 정산, 편집과 편집 정산을 아직 한 전이로 묶는다.

| 전이 | 코드 |
| --- | --- |
| `ObserveCall` | [tool_cards.rs:174](../../../src/services/tui_o/writer/tool_cards.rs#L174)에서 첫 호출의 마감과 멤버를 기록한다. 여덟 번째 호출은 기존 `close`로 곧바로 닫는다. |
| `AdvanceTime`, `CloseOnTime` | [publishing.rs:100](../../../src/services/tui_o/writer/actor/publishing.rs#L100)에서 기존 폴 타이머를 묶음 마감까지 당긴다. [tool_cards.rs:90](../../../src/services/tui_o/writer/tool_cards.rs#L90)에서 전사 이벤트 없이도 닫고, [tool_cards.rs:98](../../../src/services/tui_o/writer/tool_cards.rs#L98)에서 전사 시각으로 재생 경계를 적용한다. |
| `CloseOnBody` | [pieces.rs:350](../../../src/services/tui_o/writer/pieces.rs#L350)과 [pieces.rs:545](../../../src/services/tui_o/writer/pieces.rs#L545)에서 턴 경계와 게시할 본문이 묶음을 닫는다. |
| `PublishCallCard` | [cards.rs:40](../../../src/services/tui_o/writer/actor/cards.rs#L40)에서 닫힌 멤버를 내구 기록한다. 기존 게시 경로가 [ledger.rs:600](../../../src/services/tui_o/store/ledger.rs#L600)에 Discord 메시지 ID를 정산한다. |
| `CrashCallCard`, `ReplayCallCard` | [publishing.rs:197](../../../src/services/tui_o/writer/actor/publishing.rs#L197)에서 원장과 보관 전사를 재생한다. [tool_cards.rs:69](../../../src/services/tui_o/writer/tool_cards.rs#L69)에서 원장 멤버와 게시 여부로 새 게시 work의 생성 여부를 결정한다. |
| `ObserveResult` | [tool_cards.rs:239](../../../src/services/tui_o/writer/tool_cards.rs#L239)과 [edits.rs:55](../../../src/services/tui_o/writer/tool_cards/edits.rs#L55)에서 도구 호출 ID를 따라 결과를 반영하고 편집 시간을 잡는다. |
| `EditCallCard` | [card_edits.rs:5](../../../src/services/tui_o/writer/deliver/card_edits.rs#L5)에서 원장의 메시지 ID로 요청을 보낸다. [o_writer_io.rs:158](../../../src/services/discord/outbound/o_writer_io.rs#L158)에서 공통 [http.rs:333](../../../src/services/discord/http.rs#L333) `dispatch_channel_edit` 경계로 Discord PATCH를 실행한다. 원장은 [tool_cards.rs:139](../../../src/services/tui_o/store/ledger/tool_cards.rs#L139)에서 반영된 상태를 기록한다. |

| 진입점 | 코드 |
| --- | --- |
| 시작 | [publishing.rs:7](../../../src/services/tui_o/writer/actor/publishing.rs#L7)의 채널 actor가 캡처와 게시 루프를 연다. 1초 폴 계약은 [actor.rs:23](../../../src/services/tui_o/writer/actor.rs#L23)에 있다. |
| 부팅 및 새 실행 범위 | [fresh_resume.rs](../../../src/services/tui_o/writer/actor/fresh_resume.rs)의 공통 deriver가 원장 상태를 복구한다. |
| 전사 캡처 및 재생 | [retained_capture.rs:112](../../../src/services/tui_o/writer/rotation/retained_capture.rs#L112)와 [readers.rs:135](../../../src/services/tui_o/writer/rotation/readers.rs#L135)가 공통 파생 경로를 사용한다. |
| 이벤트 없는 재개 | [publishing.rs:299](../../../src/services/tui_o/writer/actor/publishing.rs#L299)에서 기한이 지난 묶음을 기존 게시 대기열에 넣는다. |

[수정 전 구성](WriterToolCardCallsBefore.cfg)은 `CallDeadline` 반례를 재현한다. [수정 후 구성](WriterToolCardCalls.cfg)에서는 `CallDeadline`, `ReplayKeepsBoundary`, `ReplayKeepsMessage`, `CallCardPostsOnce`가 성립한다. 기존 표시·저장 payload 모델도 같은 선택 범위에서 통과했다.

## #7651 보내지 못한 카드와 끝나지 않는 편집

수정 전 코드 기준은 `3ea608c8c5`다. 응답이 모두 429였거나 PostgreSQL이 답하지 않아 요청이 나가지 않은 게시는 `NotSent`로 기록한다. 이 카드는 부재가 확정된 상태이므로 30초와 Discord가 지정한 `Retry-After` 중 늦은 시각 뒤에 같은 저장 바이트로 다시 보낸다. 요청이 나간 뒤 부재가 확인된 게시의 추가 시도는 한 번이며, 그 시도가 `NotSent`로 끝나도 횟수는 다시 채워지지 않는다. 요청이 한 번이라도 나갔고 응답을 잃은 게시는 이전처럼 이력으로만 부재를 확인한다. 편집은 게시가 `Unresolved`·`Ambiguous`·`NotFound`로 끝났거나 PATCH가 400·403·404로 거절되면 끝난다. 다시 보낼 게시가 남은 동안에는 편집도 남는다.

| 전이 | 코드 |
| --- | --- |
| `ThrottlePrepared` | [o_writer_io.rs:309](../../../src/services/discord/outbound/o_writer_io.rs#L309)과 [o_writer_repost_io.rs:360](../../../src/services/discord/outbound/o_writer_repost_io.rs#L360)가 보내지 못한 게시를 가르고, [prepared.rs:131](../../../src/services/tui_o/writer/deliver/prepared.rs#L131)가 `NotSent`를 기록한다. |
| `ResendUnsent` | [piece.rs:37](../../../src/services/tui_o/store/ledger/piece.rs#L37)가 다시 보낼 게시와 남은 횟수를 정하고, [local_retry.rs:153](../../../src/services/tui_o/writer/local_retry.rs#L153)가 저장 바이트로 보낸다. |
| `CountBudget` | [ledger.rs:644](../../../src/services/tui_o/store/ledger.rs#L644)가 직전 시도에서 이어지지 않는 추가 시도를 거절한다. |
| `ExcludeStaleUnsent` | [deliver.rs:339](../../../src/services/tui_o/writer/deliver.rs#L339)가 재시작 뒤 오래된 진행 카드를 제외한다. |
| `LosePrepared`, `HistoryUnproved` | [deliver.rs:755](../../../src/services/tui_o/writer/deliver.rs#L755)가 이력을 읽고 확정하지 못한 게시를 `Unresolved`·`Ambiguous`로 끝낸다. |
| `ObserveEdit`, `EndEdit` | [card_edits.rs:10](../../../src/services/tui_o/writer/deliver/card_edits.rs#L10)가 끝난 게시의 편집을 끝낸다. [card_edits.rs:115](../../../src/services/tui_o/writer/deliver/card_edits.rs#L115)는 거절된 PATCH를 끝낸다. 모델은 PATCH 응답을 따로 두지 않는다. |

[수정 전 구성](WriterToolCardUnsentBefore.cfg)은 두 규칙을 어긴다(TLC `-continue` 보고 횟수: `UnsentStaysOwed` 165번, `EditDebtEnds` 193번). [추가 시도 횟수를 다시 채우던 구성](WriterToolCardRefillBefore.cfg)은 `OneCountedRetry`를 어긴다. [수정 후 구성](WriterToolCardProjection.cfg)에서는 이 세 규칙과 기존 네 규칙이 모두 성립한다.

## 기존 표시와 정산 모델

TLC 2.19 (tla2tools 1.7.4)는 도달 상태 8,564개를 검사했다. 실패 Poll 표시, 새 빈 카드의 게시 0건, 기존 Prepared 저장 바이트 보존, 카드 키별 게시 최대 1건이 모두 성립했다. 모델은 고정된 카드 키 하나에 Poll과 선택적인 REPL을 두고 처음 게시와 크래시 재생을 검사한다. 저장 바이트는 줄의 튜플로 추상화한다. 재전송은 읽을 수 있는 이력에서 부재를 확인했거나 요청이 나가지 않은 `NotSent`인 경우를 모델링한다. 콘텐츠 마스킹과 일반 Claude 카드 바이트는 Rust 회귀 시험에서 비교한다.

## 모델 전이와 코드 좌표

| 모델 전이 | 구현 |
| --- | --- |
| `Observe` | [tool_cards.rs:60](../../../src/services/tui_o/writer/tool_cards.rs#L60)에서 Claude 도구 이름과 요약을 읽는다. [tool_cards.rs:109](../../../src/services/tui_o/writer/tool_cards.rs#L109)에서 기존 카드 멤버 처분을 낸다. |
| `Resolve` | [identity.rs:237](../../../src/services/tui_o/shadow/identity.rs#L237)에서 native 결과의 ID와 실패를 읽는다. [pieces.rs:400](../../../src/services/tui_o/writer/pieces.rs#L400)과 [tool_cards.rs:144](../../../src/services/tui_o/writer/tool_cards.rs#L144)에서 같은 ID의 행을 확정한다. |
| `Project` | [tool_cards.rs:163](../../../src/services/tui_o/writer/tool_cards.rs#L163)에서 마지막 멤버로 `#card` 키를 만들고, [tool_cards.rs:206](../../../src/services/tui_o/writer/tool_cards.rs#L206)에서 성공·무요약 Poll을 표시에서 거른다. 확정되지 않은 행은 `?`로 남는다. |
| `ExcludeEmpty` | [usage_footer.rs:73](../../../src/services/tui_o/writer/deliver/usage_footer.rs#L73)에서 새 빈 카드를 `tool_card_empty`로 정산한다. [삭제 전 owed L102](https://github.com/itismyfield/AgentDesk/blob/3ff3cd9e3c346ed1bbde46b285a226433c966f71/src/services/tui_o/writer/owed.rs#L102)에서 키를 기준으로 전체 멤버를 닫고 [삭제 전 owed L274](https://github.com/itismyfield/AgentDesk/blob/3ff3cd9e3c346ed1bbde46b285a226433c966f71/src/services/tui_o/writer/owed.rs#L274)에서 exclusion을 확인한다. |
| `PrepareVisible`, `PostPrepared` | [usage_footer.rs:85](../../../src/services/tui_o/writer/deliver/usage_footer.rs#L85)에서 일반 발송으로 들어간다. [deliver.rs:565](../../../src/services/tui_o/writer/deliver.rs#L565)에서 Prepared를 기록하고 같은 요청 바이트로 POST한다. 재시도도 [local_retry.rs:22](../../../src/services/tui_o/writer/local_retry.rs#L22)에서 기존 저장 바이트를 불러온다. |
| `Crash` | [readers.rs:135](../../../src/services/tui_o/writer/rotation/readers.rs#L135)에서 재시작 후 보관 레코드를 기존 투영에 다시 넣는다. |
| `RecordPosted`, `ConfirmMissing` | [deliver.rs:696](../../../src/services/tui_o/writer/deliver.rs#L696)에서 응답을 정산한다. [deliver.rs:763](../../../src/services/tui_o/writer/deliver.rs#L763)에서 열린 Prepared는 저장 바이트로 이력을 대조한다. 외부 재시도에는 기존 재시도 판단이 적용된다. |
| `SkipAcked` | [replay.rs:15](../../../src/services/tui_o/writer/replay.rs#L15)와 [삭제 전 owed L274](https://github.com/itismyfield/AgentDesk/blob/3ff3cd9e3c346ed1bbde46b285a226433c966f71/src/services/tui_o/writer/owed.rs#L274)에서 Posted·Excluded를 걸러낸다. 직접 전달에서도 [usage_footer.rs:31](../../../src/services/tui_o/writer/deliver/usage_footer.rs#L31)의 기존 처분을 먼저 확인한다. |

## 진입점 전수표

| 진입점 | 코드와 적용 |
| --- | --- |
| 라이브 native 레코드 캡처 | [retained_capture.rs:112](../../../src/services/tui_o/writer/rotation/retained_capture.rs#L112)에서 [rotation/owe.rs:111](../../../src/services/tui_o/writer/rotation/owe.rs#L111)의 공통 파생을 거친다. |
| 보관 레코드 재생 및 Claude 경계 확정 | [readers.rs:135](../../../src/services/tui_o/writer/rotation/readers.rs#L135), [claude_boundary.rs:61](../../../src/services/tui_o/writer/rotation/claude_boundary.rs#L61), [claude_boundary.rs:130](../../../src/services/tui_o/writer/rotation/claude_boundary.rs#L130)이 같은 파생을 사용한다. |
| 도구 추가 | [tool_cards.rs:109](../../../src/services/tui_o/writer/tool_cards.rs#L109)에서 14개·1,800 UTF-16 단위 제한 또는 panel 처분으로 기존 그룹을 닫는다. 경계의 길이 계산은 이전 바이트를 사용한다. |
| 결과 확정 | 수정 전 `tool_cards.rs:152`에서는 8개 이상이고 전부 결과가 붙었으면 그룹을 닫았다. |
| 턴 경계 또는 게시할 본문 | [pieces.rs:281](../../../src/services/tui_o/writer/pieces.rs#L281)의 prompt·turn start·idle, [pieces.rs:413](../../../src/services/tui_o/writer/pieces.rs#L413)의 게시 대상 본문이 그룹을 닫는다. |
| 재시작에 의한 물리 종료 | [pieces.rs:173](../../../src/services/tui_o/writer/pieces.rs#L173)와 [tool_cards.rs:190](../../../src/services/tui_o/writer/tool_cards.rs#L190)에서 종료 키에 해당하는 멤버만 닫는다. |
| 일반 전달 및 검증된 owed 전달 | [actor.rs:458](../../../src/services/tui_o/writer/actor.rs#L458)과 [삭제 전 owed L289](https://github.com/itismyfield/AgentDesk/blob/3ff3cd9e3c346ed1bbde46b285a226433c966f71/src/services/tui_o/writer/owed.rs#L289)는 [deliver.rs:488](../../../src/services/tui_o/writer/deliver.rs#L488)로 합류한다. 열린 Prepared를 정산한 후 카드의 전달 처분을 확인한다. |
| 저장된 payload 재시도 | [local_retry.rs:83](../../../src/services/tui_o/writer/local_retry.rs#L83)의 단일 로컬 재시도와 [usage_footer.rs:52](../../../src/services/tui_o/writer/deliver/usage_footer.rs#L52)의 승인된 재전송은 저장 바이트를 사용한다. |

회귀 시험 `claude_repl_card_hides_only_empty_successful_poll`은 ① 이슈 RED→GREEN, ② 전달 보장, ④ 자격 증명 보호에 해당한다. 한 시험에서 게시 경계와 업그레이드 재생을 함께 검증하므로 제품 코드보다 시험 줄이 많다. [시험](../../../src/services/tui_o/writer/tool_card_replay_tests.rs#L315)
