# 턴 도중 흡수된 사람 입력의 공지
<!-- doc-path-refs: removed src/services/tui_input/human_frame/history/notice_owner.rs src/services/tui_input/human_frame/history/notice_owner/absorption.rs src/services/tui_input/human_frame/history/v2/read_stamp.rs src/services/tui_o/writer/input_facts/native/projection/notice_absorption.rs src/services/tui_o/writer/input_notices/absorption.rs -->

코드 기준은 `b04ea56650e5397989d33f1be199be21a83c8d0e`와 #8437 수리다.
[기존 공지 정산 모델](notice-evidence.report.md)은 Materialized 이후의 소유권과 보류를 검증한다.
[WriterAbsorbedNotice](WriterAbsorbedNotice.tla)는 해당 근거가 생기기 전부터 관측기 인계, 원본 행 캡처,
Materialized append, Posted 확인과 재시작 재생을 연결한다.

## 진입점

소유 판정이 지금 읽는 곳은 [소유 근거를 읽는 곳](notice-evidence.report.md#소유-근거를-읽는-곳-9054)에 있다.
아래 표는 기준 SHA의 동작을 기록한다. writer 좌표는 publishing 모듈 분리를 반영한다.

| 모델 행동 | 코드 진입점과 효과 |
| --- | --- |
| Handoff | `src/services/tui_o/writer/actor/notice_work.rs:132–169`의 `start_notice_migration`이 `MigrationStarted`를 append한다. `src/services/tui_o/store/input_notice_floor.rs:55–76`이 그 기록을 확인한다. |
| Observe | `src/services/discord/tui_prompt_relay.rs` (T3 이전 416–442행)가 observer 결정을 전달한다. `src/services/discord/tui_prompt_relay/synthetic_start_wiring.rs:141–149,170–181`은 durable 인계 후 announced prompt ID를 기록하고 반환한다. |
| Capture | `src/services/tui_o/writer/actor.rs:629`의 `read_sources`가 source poll을 시작한다. `src/services/tui_o/writer/rotation/retained_capture.rs:35–119`가 완전한 행을 spool에 append하고 `owe`로 전달한다. |
| Project | `src/services/tui_o/writer/rotation/owe.rs:110–135` → `src/services/tui_o/writer/pieces.rs:127` → `src/services/tui_o/writer/input_notices/evidence.rs:8–54`. `src/services/tui_o/writer/input_notices.rs:114,149–215`와 `src/services/tui_prompt_dedupe/extract.rs:165–187`에서 후보와 키를 정한다. `src/services/tui_o/writer/actor/notice_work.rs:213–261`이 Materialized를 기록하고 `src/services/tui_o/store/ledger/input_notices.rs:131–176`이 원본 행과 키를 대조한다. |
| Prepare | `src/services/tui_o/writer/actor/notice_work.rs:285–495`의 `prepare_notices`가 게시 가능 근거를 모은다. `src/services/tui_o/writer/deliver.rs:550–586`가 같은 키와 근거의 Prepared를 POST 전에 기록한다. |
| Post, Confirm | `src/services/tui_o/writer/deliver.rs:592–606,690–714`에서 POST를 시작하고 확인된 결과를 Posted로 기록한다. |
| Restart, Replay | `src/services/tui_o/writer/actor/publishing.rs:165–205` → `src/services/tui_o/writer/rotation/readers.rs:94–123`에서 저장된 spool을 같은 `owe`로 재생한다. 보존된 ledger와 `src/services/tui_o/writer/replay.rs:15–48`의 정산 여부가 이미 게시된 키의 재게시를 막는다. |

관측기가 writer에 넘긴 뒤의 적격 인간 입력 하나에 일반 `user` 행만, 흡수된
`queued_command`만, 또는 두 형태가 남을 수 있다. 첫 두 가지는 11-26 트랜스크립트에서 관찰됐다.
두 형태의 경우 큐 행의 `attachment.source_uuid`와 user 행의 native UUID가 같은 입력을
식별하는 전제로 테스트한다. 관측한 busy 입력에서 `source_uuid`는 `remove.commandUuid`와 같고
attachment 최상위 UUID는 달랐다. 같은 본문이라는 사실은 이 모델의 식별 근거가 아니다.
이미 인계된 채널의 대상 입력으로 한정했으므로 인계 전에 별도로 발송한 hook POST의 교차 경계는
[예약 공지 모델](scheduled-notice.report.md)의 기존 범위다.

## 규칙과 결과

- `NoticeExactlyOnce`는 게시가 1건을 넘으면 즉시 깨지고, 관측·행 처리·재생·확인이 끝났을 때 1건보다 적어도 깨진다.
- `EventuallySettles`는 완료 조건이 실제로 도달 가능하도록 검사한다. 원본 행이 도착하고
  각 분류와 게시 단계가 진행되며 한 번의 재시작이 결국 일어난다는 약한 공정성을 둔다.
- `NoDeadlock`은 완료 뒤 정상 대기를 허용한다. 모델에는 바인딩 오류, 소유권 미확정, 영구적인
  Discord 전송 미확인, spool GC, 프로세스 무한 재시작이 없다. Prepared 뒤 재시작에서는 history 확인으로 재게시 없이 정산할 수 있는 POST를
  보존한다.

| Config | 도달 상태 | 실제 결과 |
| --- | ---: | --- |
| Current | 147 | RED. `NoticeExactlyOnce`가 command-only에서 깨진다. 권한 인계 → 흡수 행 보존 → 관측기가 직접 게시를 생략 → 재시작 → 재생이 행을 건너뛰어 최종 게시 0건. 최단 5단계. |
| Target | 197 | GREEN. 두 형식을 같은 입력 키로 분류한다. 일반 입력, 흡수 입력, 두 형태가 남는 경우의 게시와 재생을 모두 탐색했다. |
| SplitKey | 349 | RED. `NoticeExactlyOnce`가 두 행을 물리 키로 분리할 때 깨진다. 권한 인계 → 두 원본 행 보존 → 각 행에서 Materialized·Prepared·POST → 게시 2건. 최단 9단계. |

대응 Rust 시험은 `absorbed_human_command_posts_one_writer_notice_across_restart`와
`queued_command_and_user_with_the_same_input_id_share_one_notice`다. 상태 차트는
같은 표시 상태에 머무는 전이를 접는다. Target은 417단계 중 표시 상태가 같은 180단계를 접어
11개 상태와 20개 화살표로 그린다. [Target 차트](absorbed-notice.chart.mmd).

## 재현

TLC 1.7.4, single worker. CI checker의 3개 설정 선택은 8회 TLC 검사에서 예상과 일치(7.0초, rc 0).
Statechart 실행은 Current/SplitKey rc 1, Target rc 0이다. 위 상태·단계 수는 Statechart의 전체 그래프다.

    unset TMUX TMUX_PANE
    export TLA2TOOLS="$HOME/.local/share/tla2tools/tla2tools-1.7.4.jar"
    export JAVA=/opt/homebrew/opt/openjdk/bin/java
    cd docs/statecharts/tui-o-writer
    "$HOME/.codex/skills/statechart/scripts/statechart" WriterAbsorbedNotice.tla \
      --config WriterAbsorbedNoticeTarget.cfg --view absorbed-notice.view.mjs --out /tmp/sc-absorbed-notice

## W2 리뷰 재현과 수리

W1 기준 `819d1338a5a37cf74342b084816c07987ab4e282`. 위 W1 초기 3개 설정은
`Scope="w1"`으로 보존한다. W2는 두 종류의 기록을 검사한다.

- **흡수 완료 기록만 있음.** `Enqueue`는 대기 입력의 존재만 모델링한다. 준비 가능한 공지는
  `remove(reason=absorbed_mid_turn)`을 캡처해 근거로 기록한 뒤 생긴다. `remove.commandUuid`,
  `attachment.source_uuid`, `user.uuid`가 같은 입력을 지칭하면 하나의 논리 키를 사용한다.
  단독 remove와 후속 command/user가 합류하는 경우를 검사한다.
- **물리 receipt가 선착함.** `RecordPhysicalReceipt`는 command의 물리 UUID에 대한
  검증된 소유권 기록이며 논리 키의 영구 제외와는 별도다. receipt는 command 근거보다 앞이나
  뒤에 올 수 있다. W1은 receipt가 앞서면 `Known → Ok(None)`으로 근거를 잃는다.
  W2는 해당 원본 행과 논리 키를 함께 보존하고, 정산 때 물리 증거를 근거로 논리 키를
  `Excluded`로 기록한다. 재시작과 후속 user는 동일 ledger 제외를 사용한다.

### W2 진입점

가운데 좌표는 W1 기준이다. W2 진입점은 대응 함수 이름을 적었다.

| 행동 | W1 file:line | W2 대응 |
| --- | --- | --- |
| Handoff / Capture | `src/services/discord/tui_prompt_relay/synthetic_start_wiring.rs:141–149`, `src/services/tui_o/writer/actor.rs:442–450`, `src/services/tui_o/writer/rotation/retained_capture.rs:35–119` | 동일 handoff·capture·spool 경계 |
| Enqueue / native absorption | `src/services/tui_o/writer/input_facts/native.rs:20–68` | `claude_absorbed_input`이 적격 remove의 `commandUuid`를 읽는다. `may_be_input`이 흡수 행을 선별하며 enqueue의 게시 의무는 0건이다. |
| Project / command / user | `src/services/tui_prompt_dedupe/extract.rs:176–236`, `src/services/tui_o/writer/input_notices.rs:95–106,192–217`, `src/services/tui_o/writer/input_notices/evidence.rs:8–54` | `extract_claude_writer_input_with_entry_id`, `Projection::project`, `project_record`가 writer 후보·raw range·키를 보존한다. Known command는 evidence를 경유한다. |
| RecordPhysicalReceipt | `src/services/tui_o/writer/rotation/owe.rs:589–631`, `src/services/tui_input/human_frame/history/notice_owner.rs:288–304,589–645` | 기존 `offer_native`와 owner census. receipt는 실제 command 행의 물리 UUID에 묶인다. |
| SettleOwned | `src/services/tui_o/writer/actor/notice_settlement.rs`, `src/services/tui_o/writer/actor/notice_work.rs:285–437`, `src/services/tui_o/store/ledger/input_notices.rs:215–230` | `settle_notice`의 `Settled::Owned`와 기존 ledger exclude. `NoticeEvidence::validate`가 raw evidence와 canonical key를 대조한다. |
| Prepare / first drain | `src/services/tui_o/writer/actor.rs:389–405,442–450`, `src/services/tui_o/writer/input_notices/admission.rs:121–133` | `prepare_notices`는 known-owner proof를 정산한다. 다음 native receipt 보완 전에도 같은 canonical key의 제외가 준비·전송을 막는다. |
| Replay | `src/services/tui_o/writer/rotation/readers.rs:94–123`, `src/services/tui_o/writer/replay.rs:15–48` | 기존 raw spool 재생과 Posted·Excluded 확인 |

### W2 TLC 결과

`NoticeExactlyOnce`는 writer가 담당하는 direct 입력의 0건 또는 2건을 검출한다.
`NoOwnedExtraPost`는 이미 다른 입력 경로가 소유한 입력의 writer 추가 POST를 금지한다.
`CanonicalOwnedExclusion`은 owned 입력에서 재생이 끝난 뒤 논리 키의 제외가 원장에 남아야
한다는 규칙이다. 두 scope 모두 `EventuallySettles`를 검사한다.

| cfg (`WriterAbsorbedNotice` 접두사) | 도달 상태 | 결과 |
| --- | ---: | --- |
| W1Remove | 584 | RED `NoticeExactlyOnce`. Enqueue, remove 캡처, 재생 뒤 게시 0건. 최단 6단계. |
| W2Remove | 654 | GREEN. remove만 있어도 1건, 같은 ID의 command/user가 붙거나 재생돼도 1건. |
| W2NoRemove | 584 | RED `NoticeExactlyOnce`. remove 지원만 되돌리면 같은 6단계 유실. |
| W1Owner | 56 | RED `NoOwnedExtraPost` 8단계, `CanonicalOwnedExclusion` 10단계. 물리 receipt 선착으로 command 근거가 빠져 late user가 추가 POST하고 논리 키 제외가 없다. |
| W2Owner | 30 | GREEN. receipt가 전후 어느 쪽에 와도 영구 제외로 수렴하며 재생 후 추가 공지 0건. |
| W2DropOwnedEvidence | 56 | RED `NoOwnedExtraPost` 8단계 및 `CanonicalOwnedExclusion` 10단계. Known command 근거만 버리는 뮤턴트. |

CI checker는 기존 3개와 신규 6개 총 9개 설정에서 통과했다. TLC 26회, 24.5초, rc 0.
예상 RED의 Statechart rc는 1, 두 W2 Target rc는 0이다. [흡수 입력 유실 경로](absorbed-notice-remove-loss.chart.mmd)
와 [물리 수신 근거의 Target 차트](absorbed-notice-owned.chart.mmd)를 생성했다. W2Remove
Target은 500 상태의 차트 한도를 넘겨 전체 그래프를 그리지 않았다. 원문은 레인
`logs/fix-w2-model.log`, `fix-w2-model-*.tlc.out`에 있다.

Owner 반례는 다른 입력의 user receipt가 같은 source의 native offer 한 자리를 먼저 사용해
대상 user receipt를 다음 poll까지 남긴다는 실행 조건을 둔다. 모델은 이 조건에서 다음 drain이
허용되는지 검사한다. 대응 Rust 회귀는
`absorbed_remove_without_command_posts_once_across_restart`와
`known_command_receipt_excludes_logical_notice_across_restart`다. 입력 소유권 판정,
본문 동치, 기계·철회 행의 parser 분류는 코드 시험 범위다.

## W3 등록 입력의 remove-only 정산

W2 기준 `67f5d283e6a32b07d7731d3964343387cfcab8e0`. 기존 설정은 direct remove와
물리 receipt가 있는 owned command를 각각 검사했다. `Scope="owned-remove"`에서 등록 입력의
enqueue→remove-only와 같은 논리 ID의 후속 command/user가 오는 경우를 추가했다. 이 scope에서는
물리 receipt가 없는 상황을 유지한다. native 실행 경로의 `Executed` 및 공지 소유권 재평가는
별개 행동이다. 재평가는 같은 source/range와 등록 identity에 대해 정확한 귀속 근거가 있는
입력에서만 모델링하며, 등록이나 본문이 일치한다는 사실만으로 이 행동을 가능하게 두지 않는다.

`ReviewAbsorption`은 공지 owner 재평가와 성공 시 `Settled::Owned` 기록까지를
하나의 모델 행동으로 표현한다. `ReadRetirement`는 native 실행 종료, 재생 완료, 동일 입력에 대한
공지 재평가 뒤의 부채 조회다. 다른 출력과 바인딩 부채가 0이고 child 은퇴의 나머지 전제가
갖춰진 상황에서 공지 부채가 은퇴를 가로막는지 검증한다.

### W3 모델 전이와 코드 진입점

W3의 소유권 정산과 기존 기록·재생 경로를 함께 연결한다.

| 행동 | 코드 좌표 | 효과 |
| --- | --- | --- |
| Handoff, Observe | `src/services/tui_o/writer/actor/notice_work.rs:132–169`, `src/services/discord/tui_prompt_relay/synthetic_start_wiring.rs:141–149` | durable 인계와 direct 관측의 hook POST 생략 |
| Enqueue | `src/services/tui_o/writer/input_facts/native.rs:41–47,682–697` | 대기 입력과 source-bound 등록을 연결한다. enqueue의 공지 부채는 0건이다. |
| Capture | `src/services/tui_o/writer/actor/publishing.rs:248–252`, `src/services/tui_o/writer/actor.rs:629`, `src/services/tui_o/writer/rotation/retained_capture.rs:35–119` | 일치하는 source의 완전한 remove 행을 spool에 보존한다. |
| Project | `src/services/tui_prompt_dedupe/extract.rs:244–270`, `src/services/tui_o/writer/input_notices.rs:97–141,175–222`, `src/services/tui_o/writer/input_notices/evidence.rs:8–54`, `src/services/tui_o/writer/actor/notice_work.rs:213–261` | remove의 commandUuid를 논리 공지 키로 기록한다. 등록 소유권이 미확정인 원본이 Materialized 된다. |
| RecordPhysicalReceipt | `src/services/tui_o/writer/input_facts/native/receipt.rs:49–75`, `src/services/tui_o/writer/rotation/owe.rs:618–655` | 기존 command/user receipt 경로를 보존한다. W3 교차 scope에 필요한 remove 근거는 새 물리 receipt를 기록하지 않는다. |
| NativeExecuted | `src/services/tui_o/writer/input_facts/native/projection/fold.rs:140–214,316–355,391–414`, `src/services/tui_o/writer/rotation/owe.rs:699–730` | 원본 등록이 해당 턴에 흡수된 사실과 정상 종료를 실행 경로에 제안한다. |
| ReviewAbsorption, SettleOwned | `src/services/tui_input/human_frame/history/notice_owner/absorption.rs:12–91`, `src/services/tui_o/writer/input_notices/absorption.rs:11–94`, `src/services/tui_o/writer/input_facts/native/projection/notice_absorption.rs:11–69`, `src/services/tui_input/human_frame/history/notice_owner.rs:338–390,627–701`, `src/services/tui_o/writer/actor/notice_settlement.rs` | W3는 source가 검증한 등록과 remove 범위를 흡수 증거로 대조한다. 일치하면 `settle_notice`에서 같은 논리 키의 `Settled::Owned`를 기록한다. |
| Prepare, Post, Confirm | `src/services/tui_o/writer/actor/notice_work.rs:285–495`, `src/services/tui_o/writer/input_notices/admission.rs:121–135`, `src/services/tui_o/writer/deliver.rs:550–606,690–714` | 등록 Pending은 POST를 막는다. 정산된 키도 이후 준비와 게시에서 배제한다. |
| Restart, Replay | `src/services/tui_o/writer/actor/publishing.rs:165–205`, `src/services/tui_o/writer/rotation/readers.rs:94–123`, `src/services/tui_o/store/ledger/input_notices/settlement.rs:72–85,87–142,146–183` | 원본을 재생하고 durable terminal 및 canonical 제외를 보존한다. |
| ReadRetirement | `src/services/tui_o/writer/actor/notice_work.rs:541–564`, `src/services/tui_o/writer/actor.rs:580–595`, `src/services/tui_o/writer/host/child_retirement.rs:112–129` | fresh `notice_owed`가 0일 때 공지 부채 거부를 피한다. |
| Done | 기존 완료 상태의 모델용 대기 | POST와 debt가 추가로 바뀌지 않는 종결을 표현한다. |

### W3 TLC 결과

| cfg (`WriterAbsorbedNotice` 접두사) | 도달 상태 | Debt 0 / 은퇴 / liveness | writer 추가 POST 0 |
| --- | ---: | --- | --- |
| W2OwnedRemove | 110 | RED. `OwnedAbsorptionDebtCleared` 5단계, `NoticeDoesNotBlockRetirement` 8단계, `EventuallySettles` 위반. | GREEN |
| W3OwnedRemove | 110 | GREEN. durable Excluded와 debt 0을 확인하고 재시작 뒤에도 은퇴를 공지 부채로 막지 않는다. | GREEN |
| W3DropAbsorptionSettlement | 110 | RED. remove 소유권의 정산 연결만 없애면 W2와 같은 세 규칙이 깨진다. | GREEN |

W2와 뮤턴트 모두 정상 native Executed → writer 재시작 → 원본 재생 → 소유권 정산 시도 →
공지 부채 1로 은퇴 거부가 남는 경로를 탐색했다. Target은 [W3 차트](absorbed-notice-owned-remove.chart.mmd)에
110 상태·223 전이를 10 상태·20 화살표로 묶었다. CI checker는 이전 9개 설정을 포함한 12개 설정과
36 TLC 실행에서 예상 결과와 일치했다(28.5초, rc 0). 원문은 레인 `logs/fix-w3-model.log`,
`fix-w3-model-*.tlc.out`이다.

이 scope는 정확히 귀속 가능한 등록 입력 하나와 같은 논리 ID인 후속 표현을 탐색한다.
모호한 등록이나 동일 본문을 가진 다른 ID에서 증거를 거부하는지는 파서·소유권 회귀 시험에서
검증한다. 은퇴 행동은 공지 부채 외의 차단 조건을 검증하지 않는다.

## W4 소비된 등록의 후속 귀속과 종료 전제

기준 `817982f76e14256ec24b4c023dba7ec5392a3552`.
[후속 입력 모델](WriterAbsorbedNoticeReuse.tla)은 하나의 source에서 본문이 같은 서로 다른 입력을
검사한다. A의 공지는 native 종료 근거로 이미 제외됐다. 물리 receipt를 요구하는 실행 원장에는
A가 여전히 열린 등록이다. 공지 전용 귀속은 durable 소비 범위의 끝을 exclusive 상한으로 사용한다.
A의 과거 membership을 보존하고 이후 행의 경쟁에서는 A를 제외한다. 새 B는 Excluded, 별도
미소유 C는 실제 POST 1건, 실제 경쟁 등록 또는 검증할 수 없는 source는 Pending이다.
재생은 같은 source의 정산과 전송 기록을 보존한다.

단일 입력 모델에도 native 종료 근거를 필수로 두고 command/user 캡처와 공지 정산의 순서를
독립시켰다. `NativeExecuted`는 읽기 전용 분석의 `Executed | Cancelled` 근거를 표현한다.

### W4 전이와 코드 진입점

좌표는 W3 기준이며 W4 신규 연결은 함수 이름으로 표시했다.

| 행동 | 코드 위치와 결과 |
| --- | --- |
| FirstCapture, NextCapture | `src/services/tui_o/writer/actor.rs:442–450` → `src/services/tui_o/writer/rotation/retained_capture.rs:35–119` → `src/services/tui_o/writer/actor/notice_work.rs:213–261`에서 캡처하고 공지 근거를 기록한다. |
| FirstClose, NextClose, NativeExecuted | `src/services/tui_o/writer/input_facts/native/projection/fold.rs:140–214,287–340`와 `src/services/tui_o/writer/input_facts/native/projection/notice_absorption.rs:30–92`에서 해당 턴의 종료와 흡수 membership을 확인한다. 실행 원장의 receipt 요구는 `src/services/tui_input/human_frame/history/v2/native.rs`다. |
| FirstSettle, ReviewAbsorption | `src/services/tui_o/writer/actor/notice_settlement.rs` → `src/services/tui_o/store/ledger/input_notices/settlement.rs:87–142,146–183`가 remove 원본의 논리 키를 제외하고 등록 identity와 범위를 durable하게 남긴다. |
| NextEnqueue | `src/services/tui_input/human_frame/history/v2/read_stamp.rs:174–195`가 열린 등록을 제공하며 `src/services/tui_o/writer/input_facts/native/projection/fold.rs:218–254`가 해당 범위의 enqueue를 귀속한다. |
| ReviewNext | `src/services/tui_input/human_frame/history/notice_owner/absorption.rs:23–83`의 `collect`가 이미 소비된 범위를 인증 경로에 전달한다. `src/services/tui_o/writer/input_notices/absorption.rs`의 `authenticated_proofs` → `src/services/tui_o/writer/input_facts/native/projection/notice_absorption.rs`의 `notice_absorptions` → `src/services/tui_o/writer/input_facts/native.rs`의 `reduce`가 공지 전용 상한을 적용한다. `src/services/tui_input/human_frame/history/notice_owner.rs:627–680`의 일반 census 예약 계약과 함께 확인한다. |
| PrepareNext, PostNext, ConfirmNext | `src/services/tui_o/writer/input_notices/admission.rs:121–136`에서 `Batch::absorbed_unowned`가 허용한 입력이 `src/services/tui_o/writer/deliver.rs:550–606,690–714`의 Prepared·POST·Posted를 거친다. |
| Restart, Replay, Done | `src/services/tui_o/writer/rotation/readers.rs:94–123`와 `src/services/tui_o/writer/replay.rs:15–48`이 spool을 재생하고 durable Excluded·Posted를 확인한다. `collect`가 이전 소비 범위를 복원한다. Done은 모델의 종결 대기다. |
| W4 alias Capture | `src/services/tui_o/writer/rotation/retained_capture.rs:35–119`의 일반 캡처이며 공지 정산 완료를 전제로 삼지 않는다. |

### W4 TLC 결과

| cfg (`WriterAbsorbedNotice` 접두사) | 실제 결과 |
| --- | --- |
| ReuseBefore | RED `RegisteredSecondSettles`, `SeparateInputCanPost`, `EventuallyHandled`. 이미 소비된 A가 B/C 귀속을 막는다. |
| ReuseTarget | GREEN. B 제외와 C POST 1건, debt 0, 재생 중복 0. 경쟁·증거 부재는 Pending으로 유지한다. |
| ReuseDropConsumedRange | RED. 소비 상한 적용만 제거하면 Before와 같은 세 규칙이 깨진다. |
| ReuseDropUnowned | RED `SeparateInputCanPost` 및 `EventuallyHandled`. 소유 후보가 없는 C가 공지를 못 받는다. |
| W4OwnedRemove | GREEN `NoEarlyAbsorptionSettlement` 및 기존 정산 규칙. |
| W4DropNativeEnd | RED `NoEarlyAbsorptionSettlement`. native 종료 전의 제외를 검출한다. |
| W4AliasInterleaves | 도달 확인용 `AliasCaptureWaitsForReview` RED. 정산 전에도 후속 표현을 캡처할 수 있고 종료 규칙은 GREEN이다. |

기존 12개와 신규 7개를 포함해 19개 설정, TLC 57회에서 expected와 일치했다.
원문은 레인 `logs/fix-w4-model.log`, `fix-w4-model-*.out`에 있다. 모델의 범위는
같은 source의 두 논리 입력이며 파일 변경, receipt 전송, 실행 원장의 상태 변경은 별도 계약이다.

최종 TLC checker rc 0, 48.4초. 후속 입력 RED는 각각 6단계, 종료 누락 및
정산 전 후속 행 캡처의 도달 경로는 각각 5단계다.
[후속 입력 Target 차트](absorbed-notice-reuse.chart.mmd)와
[단일 입력 종료 Target 차트](absorbed-notice-native-close.chart.mmd).
