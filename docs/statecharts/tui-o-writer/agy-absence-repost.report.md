# agy 게시 부재 증명과 1회 재게시

[차트](agy-absence-repost.chart.mmd) · 모델 [WriterAgyAbsenceRepost.tla](WriterAgyAbsenceRepost.tla) · 기준 코드 `3711459152` (Refs #8339)

Discord가 게시 요청에 오류를 돌려주면 글이 실제로 올라갔는지 알 수 없다. 이전에는 이력을 끝까지 읽어 글이 없음을 확인해도 `matching_message_missing`으로 계속 보류했고, 뒤의 글도 함께 멈췄다. 이제 Claude·Codex가 쓰는 `ProbeSession`의 두 번 조회로 부재가 증명되면 시도를 `Prepared`로 되돌려 한 번 다시 올린다.

## 결과

TLC 1.7.4, 설정 5개가 [기대값](../expected/tui-o-writer/WriterAgyAbsenceRepost.tsv)과 모두 일치했다.

| 설정 | 뜻 | 결과 |
|---|---|---|
| `WriterAgyAbsenceRepost.cfg` | 수정 후 | 모든 규칙 유지 |
| `WriterAgyAbsenceRepostBefore.cfg` | 수정 전 | `FirstLossRecovers` 위반: 유실된 글이 영원히 보류된다 |
| `WriterAgyAbsenceRepostEarly.cfg` | 요청이 끝나기 전에 조회 | `NoDuplicate`, `RepostNeedsProof` 위반 |
| `WriterAgyAbsenceRepostUnreadable.cfg` | 읽기 실패를 빈 이력으로 취급 | `HoldsWithoutEvidence`, `NoDuplicate`, `RepostNeedsProof` 위반 |
| `WriterAgyAbsenceRepostAmbiguous.cfg` | 같은 글이 여럿인데 재게시 | `HoldsWithoutEvidence`, `NoDuplicate`, `RepostNeedsProof` 위반 |

## 전이와 코드

| 모델 전이 | 코드 |
|---|---|
| `Post` | 카드 [live.rs:560](../../../src/services/tui_o/writer/agy_delivery/live.rs#L560), 본문·footer [mod.rs:373](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L373) |
| `Confirm` | `confirm_piece`의 고유 일치 [mod.rs:516](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L516) |
| `CleanPass` | `proven_absent` [mod.rs:638](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L638) → `ProbeSession::advance` [probe.rs:165](../../../src/services/tui_o/repost/probe.rs#L165). 첫 조회는 보류를 처음 확인하고 10초 뒤, 둘째 조회는 첫 조회가 끝나고 20초 뒤부터 가능하다 [evidence.rs:14](../../../src/services/tui_o/repost/evidence.rs#L14) |
| `Repost` | 카드 [live.rs:599](../../../src/services/tui_o/writer/agy_delivery/live.rs#L599), 본문·footer [mod.rs:456](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L456) |
| `Restart` | 조회 상태와 재게시 사용 표시는 프로세스 메모리에만 있다 [mod.rs:77](../../../src/services/tui_o/writer/agy_delivery/mod.rs#L77) |
| `Follow` | `drain_all`과 `Replay::advance`가 다음 글로 진행한다 |

## 한계

- 1회 제한은 프로세스마다 적용된다. 재시작하면 다시 두 번 조회해 부재를 증명한 뒤 한 번 더 올릴 수 있다. `OncePerProcess`가 이 범위를 검사한다.
- 모델은 Discord가 본문을 바꿔 저장한 경우를 다루지 않는다. 판정은 앞뒤 공백을 뺀 본문의 완전 일치를 쓴다.
- 읽은 이력에 이 봇의 글이 하나도 없으면 읽기 권한을 증명할 수 없어 계속 보류한다.
