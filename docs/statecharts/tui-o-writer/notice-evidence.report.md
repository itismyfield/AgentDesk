# Notice evidence lifetime: implementation contract

Baseline: `79bebdd4eaa29b289bf88412825baa7d70a6ac77`.
Independent design review: CLEAN; the four P2 decisions are reflected in the implementation and model.
Model SHA256: `81650dfe9027d46a9378e66925f63b0a635afb156007527761da46b2c7084988`.
[설계와 진입점 전수표](../../notice-settle.design.md).

NoticeEvidence EXTENDS the existing WriterWake Route model. Notice transitions leave bootAll
unchanged, preserving custody/checkpoint/execute-once and blocked self-wake rules. The existing
WriterWake BootDesign/RouteDesign and InputNoticeSettlement Before/After were also rerun unchanged.
The Mermaid chart is a hand-authored overview. Raw traces and counts below come from TLC.

## 수정 전/후 cfg 표

| Config | D1 결과 | 구현 계약 결과 | 기대와 실제 |
|---|---|---|---|
| NoticeEvidenceAfterDirect.cfg | GREEN | GREEN | 일치 |
| NoticeEvidenceAfterOwned.cfg | GREEN | GREEN | 일치 |
| NoticeEvidenceAfterPolicy.cfg | GREEN | GREEN | 일치 |
| NoticeEvidenceBefore.cfg | EveryPendingTerminates | EveryPendingTerminates | 일치 |
| NoticeEvidenceBoundary.cfg | 신규 | GREEN | 일치 |
| NoticeEvidenceDropLog.cfg | PendingLoggedOnce | GREEN | 일치 |
| NoticeEvidenceDropReplay.cfg | ReplayKeepsTerminal | ReplayKeepsTerminal | 일치 |
| NoticeEvidenceExpireUnproven.cfg | DirectEventuallyPosted, NoExpireOwedDirect, NoQuietLoss | DirectEventuallyPosted, NoExpireOwedDirect, NoQuietLoss | 일치 |
| NoticeEvidenceNoSettle.cfg | EveryPendingTerminates | EveryPendingTerminates | 일치 |
| NoticeEvidenceReasonLog.cfg | PendingLoggedOnce | PendingLoggedOnce | 일치 |
| NoticeEvidenceSameSource.cfg | 신규 | GREEN | 일치 |
| NoticeEvidenceUnavailable.cfg | EveryPendingTerminates | EveryPendingTerminates | 일치 |
| NoticeEvidenceWaitBoundary.cfg | 신규 | EveryPendingTerminates | 일치 |

초기 구현 검증은17 config, TLC59회+fairness precheck17회에서 예상과 다른 실패0이었다.
수리 후 변경 모델의15 cfg 결과는 아래 보완 절에 기록한다.
RED가 예상대로 나온 것은 checker 성공이며 production의 liveness PASS라는 뜻이 아니다.
각 temporal property는 singleton run으로 검증했고 SYMMETRY를 사용하지 않았다.

## 독립 리뷰 후 바뀐 계약

- NoticeSpec에서 WF(CloseSession)을 제거했다. SameSource는 SessionBoundary=FALSE라 source가
  영원히 유지되어도 정상 Settle이 GREEN이다. WaitBoundary는 Settle에 closed를 잘못 요구하는
  원인 제거 뮤턴트로 EveryPendingTerminates가 RED다.
- Boundary config만 별도 BoundarySpec의 WF(CloseSession)을 사용하며 BoundaryHappens도 검사한다.
  경계 전/후 직접 입력은 NoExpireOwedDirect와 DirectEventuallyPosted로 계속 보호한다.
- logged bit는 프로세스 메모리다. Crash는 logged와 bootLogs를 초기화하고 누적 logs는 유지한다.
  PendingLoggedOnce는 실행별 최대1회이며 모델의 한 번 restart 뒤 누적최대2회를 허용한다.
  DropLog는 이 수용 계약에서 GREEN이고, reason마다 다시 로깅하는 ReasonLog는 계속 RED다.
- 증거가 영구히 사라지는 Unavailable은 여전히 RED이다. no-obligation proof 없는 직접 입력을
  만료시키지 않으면서 무조건 pending0을 보장한다고 주장하지 않는다.

## 7일 만료 (#10394)

코드 SHA: 수정 전 `181d01422ba627ced0bbe37ac4465af8d20d7929`, 수정 후 `b858c5811c7a5d38a2a6cc0b0de115ac87248931`.
`RowAges`는 행이 7일을 넘기는 일, `SourceQuiets`는 원본의 마지막 사본 기록이 7일을 넘기는 일이다. `retention`으로 시작하는
모드에서만 일어나므로 위 구성의 `NoExpireOwedDirect`, `NoQuietLoss`, `DirectEventuallyPosted`는 그 7일 안의 규칙이다.
만료는 의무가 없다는 증명(`expired`)과 구분하려고 `lapsed`라는 별도 종결로 둔다.

| 모델 동작 | 제품 코드 |
|---|---|
| `Prepare`의 `~aged` | `writer/input_notices/admission.rs`. 7일이 지난 행은 게시만 거절하고 장부에 남긴다. |
| `Lapse` | `writer/actor/expiry.rs`의 `expire_sources`가 끝난 원본의 미정산 기록을 `Settled::Retention`으로 닫는다. |

| cfg | 조건 | 결과 |
|---|---|---|
| NoticeEvidenceRetention.cfg | 끝난 원본, UUID가 끝내 오지 않음 | GREEN |
| NoticeEvidenceRetentionLate.cfg | 끝난 원본, UUID가 종결 전에 늦게 옴 | GREEN |
| NoticeEvidenceRetentionKeyed.cfg | UUID가 있어야만 닫음(수정 전) | EveryPendingTerminates RED |
| NoticeEvidenceRetentionRow.cfg | 행의 나이만 보고 닫음(수정 전) | LapseNeedsEndedSource RED |
| NoticeEvidenceRetentionLatest.cfg | 최신 원본의 7일 지난 행 | EveryPendingTerminates RED |

`RetentionLatest`의 RED는 받아들인 한계다. 최신 원본의 오래된 행은 게시되지 않고, 그 원본이 끝나 7일이 지날 때까지 장부에 남는다.
TLC 1.7.4, 이 모델의 구성만: **22/22 일치, 미완료 0, STEP_RC=0**. 기존 17개 구성의 결과는 바뀌지 않았다.
바인딩 적용 순서, 조각 회수, 종결 뒤에 온 UUID는 [끝난 세션 출력 사본 정리](spool-gc.report.md)의 모델이 확인한다.

## Counterexample 대응과 증명 범위

Before/NoSettle은 retained mismatch/incomplete record의 종결 연결 부재를 나타낸다.
메모리 세대 캐시는 증거를 만들지 않으며 이 한계를 숨기지 않는다. ExpireUnproven은 source 경계만
보고 direct를 지우는 금지안이며 NoQuietLoss/NoExpireOwedDirect/DirectEventuallyPosted가 모두 RED다.
DropReplay는 durable Settled를 재시작 때 잃는 금지안이다. 모델의 proof 값은 실제 source/UUID
검증 결과를 추상화한다. 실제 파서·append 오류·snapshot/context 경쟁·cache 비용·구 reader 거절은
Rust 회귀/뮤턴트 시험으로 확인하며 모델 GREEN만으로 그 시험을 대체하지 않는다.

GREEN은 필요한 귀속 증거가 결국 복구되고, 기존 actor/권한/전송 확인이 공정하게 진행하며,
재시작이 유한하다는 환경 전제를 둔다. 정상 정착에는 source 교체의 공정성 전제가 없다.
Prepared/history confirmation은 기존 계약의 추상화이며 네트워크 전체를 다시 증명하지 않는다.

## 소유 근거를 읽는 곳 (#9054)

기록의 정본은 채널 기록 하나다. 공용 입력 기록(`history/v2`의 `Registry`)과 그 census를 지웠다.
모델의 `owned`·`direct`는 판정 결과만 다루므로 전이와 cfg 결과는 바뀌지 않는다.

| 모델 동작 | 수정 전 | 수정 후 |
|---|---|---|
| 소유 판정 | 채널 기록을 먼저 묻고, 답이 `Other`이면 공용 기록의 `Batch`를 읽었다. 운영 응답에는 `Other`가 없었다. | `writer/input_notices.rs`의 `notice_owner`가 채널 기록(`discord/turn_finalizer/active_supply.rs`의 `notice_owner`)만 묻는다. |
| `Settle`의 소유 정산 | `notice_settlement.rs`가 공용 기록의 `Owned` 증명으로 닫았다. | `writer/input_notices/admission.rs`의 `admit_notice`가 `Injected`를 받아 `input_notice_source`로 제외한다. |
| 재시도 기상 | 공용 기록·context 파일의 변경도 다시 보게 했다. | `admission.rs`의 `WorkCache`가 원본·바인딩 로그·커서의 변경과 5초에서 60초까지의 재시도만 본다. |

채널 기록이 아직 답하지 못하면 `Pending`이고 안내는 나가지 않는다. 채널 기록 연결이 없는 실행에서는 `Unowned`다.
[흡수 입력 모델](absorbed-notice.report.md)의 `ReviewAbsorption`·`SettleOwned`·`ReviewNext`도 같은 곳에서 채널 기록을 읽는다.

## 재현과 원문

TLA2TOOLS `/home/example/.cache/tla2tools/tla2tools.jar`, SHA256
`936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`.
Java21.0.13, jar1.7.4(TLC banner2.19), worker1/config, 동시 config2.

    unset TMUX TMUX_PANE
    python3 /home/example/adk/lane-runs/i8112/logs/impl-b1/check_models.py

이 wrapper는 repository check_cfg/check_fairness를 호출하며 각 raw stdout와 PROCESS_EXIT를 보존한다.
`/home/example/adk/lane-runs/i8112/logs/impl-b1/model-matrix.log`, `model-results.json`,
`*_NoticeEvidence*-NN.log`가 위17-config 결과의 정본이다. commit 뒤 변경 선택을 검증하는 공식 명령:

    TLA2TOOLS=/home/example/.cache/tla2tools/tla2tools.jar python3 scripts/ci/statecharts_tlc.py --base origin/main --jobs 2

최종 Rust 바이너리·선택 모듈·PG·뮤턴트·clippy/static/source-scan 증거는 외부 report-impl-b1.md에 기록한다.


## Frame별 context 판정 수리

retired execution context는 정상7일 sweep 뒤 없어질 수 있다. source A의 등록/직접 twin과 다른
frame B의 context 부재를 같은 scope의 실패로 보지 않는다. `otherContext`는 B 경로의
present/missing 관측이며 NoticeEvidence에 `LoseOtherContext`를 추가했다. Rust의 `ContextObservation`
경로 fingerprint는 유지하고 frame hash별 Related/Unrelated/Uncertain을 `Blocked`로 투영한다.

| cfg | 수리 전 계약 | 수리 후 실제 |
|---|---|---|
| NoticeEvidenceContextBefore.cfg | scope-context 전역 가드, B 소실 뒤 A 영구 Pending | EveryPendingTerminates / DirectEventuallyPosted RED |
| NoticeEvidenceContextAfter.cfg | B 소실이 A를 막지 않음 | GREEN, OtherContextLost도 GREEN |

ContextSpec만 WF(LoseOtherContext)를 사용해 실제 B 소실을 검사한다. 정상 NoticeSpec의 source 경계
fairness는 추가하지 않았다. 기존13 NoticeEvidence cfg의 기대 결과는 위 표 그대로 유지되며,
이번에는 변경 모델을 사용하는15 cfg 전체를 재실행해 예상과 다른 실패0을 확인했다.
원문: `/home/example/adk/lane-runs/i8112/logs/impl-b1r1/model-results.json`, `model-matrix.log`, 각 TLC trace.
기존4 boot/input-single-path cfg는 전이가 변하지 않아 앞선 결과를 재사용한다(전체 모델 집합은 이제19 cfg).

## Retained legacy source retry debt

Code input: merged f7047a7cd4e42917ac278db888806e5abbe11670. A saved budget root is retried only after NotFound (writer/local_retry/notice_selection.rs:13); its Prepared audit row is distinct from an uncertain effect. The legacy source policy must run again before the first POST poll, through writer/input_notices/admission.rs. Native projection already rejects the same pre-v1 source frame.

NoticeEvidenceLegacyRetryBefore.cfg expects LegacyRetryNoPost and NoPostExempt safety RED, and LegacyRetryExcluded liveness RED. NoticeEvidenceLegacyRetryAfter.cfg is GREEN. The new source exclusion permits only a known-effect-free legacy retry to leave Prepared as Excluded; uncertain/direct Prepared keeps its prior rule. All previous fifteen configs retain their expected results. The checked seventeen-config prototype is copied byte-for-byte; the source and data row evidence is in the lane report.

## 턴 도중 흡수 행의 Materialize 경계

`NoticeEvidence`의 기존 설정은 Materialize가 진행된 뒤의 정산을 다룬다.
[흡수 입력 모델](absorbed-notice.report.md)이 인계 이후의 원본 캡처와 Materialize 후보 판정을
분리해 command-only 유실 및 user/command 쌍의 중복을 재시작 재생과 함께 검증한다.
