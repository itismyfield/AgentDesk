# #8526 조각 1 큐 파일 확정과 clear 복구

코드 기준 SHA는 `ffa29e3b6d009f7e061328aab32c3c416919ff3f`이며 구현 브랜치의 병합 기준은
`424b2c544253876594b3936866d43f0375139032`다. `drev-8526-5`의 R34–R39와
`rx-drev-8526-5`의 native 재검사를 모델링했다.

## 모델 경계

| 모델 | 상태와 전이 | 구현 경계 |
|---|---|---|
| `CapBootRead` | 열린 파일, 현재 경로의 파일, 파일 sync, 디렉터리 sync, 같은 파일 확인을 구별한다. 프로세스 종료 후 남은 old 또는 candidate를 읽는다. 이름과 내용이 같은 다른 파일도 탐색한다. | `queued_head/v2/{file,commit,origin}.rs`, `pending_queue_persistence/queued_recovery.rs` |
| `CapBootRead` 부팅 | 최초 adopt 실패와 native 최초 판독만 실패하는 경로를 각각 탐색한다. X는 live pane의 boot input으로 남고 설치된 owner로 재검사한다. exact no-key만 정산하고 채널을 깨워 A의 승인과 물리 제출을 각각 한 번 관측한다. 다른 채널의 진행은 별도 전이다. | `runtime_bootstrap/queued_recovery_owner.rs`, `provider_dispatch/owner_input/native_input.rs`, `turn_finalizer/native_restore_reprove.rs` |
| `CapClearRecovery` | 활성 caller, scratch actor, 채널 registry 슬롯, 파일의 의무를 별개로 둔다. 원래 plan으로 복구하고 보호된 head를 남기며 queue·dispatch 중복 ID를 합친다. 스냅샷과 marker와 두 checkpoint의 확정 상태가 독립적이다. | `clear_channel.rs`, `queued_head/v2/{clear_recovery,clear_disk}.rs`, `runtime_bootstrap/recovery_flush.rs` |

모델에 하나의 큐와 각 clear 중 최대 한 번의 프로세스 종료를 둔다. 이미 계산한 제거 집합은 재시작 뒤에도
검증 변수로 남지만, 종료한 caller에게 결과를 반환하거나 메모리 후처리를 실행하는 데 쓰이지 않는다.
native 부팅은 같은 pane이 계속 살아 있고 신규 ingress가 없는 경우를 다룬다. 진행 성질은 저장소 회복,
안정된 소유권, 실행 가능한 actor와 worker를 전제로 한다. 경로 잠금은 같은 큐 writer가 참여한다.
파일 시스템과 실제 네트워크 I/O, 운영 중의 구 writer 인계, 뒤 조각의 PG·cap·S3는 모델 밖이다.
다른 노드 원본의 판정·종결은 구현 범위에서 제외한다.

## 검증

Java TLC 1.7.4와 저장소 checker로 32개 cfg를 검증했다. 정상 cfg 8개에서 모든 규칙이 성립했고,
뮤턴트 cfg 24개는 지정한 규칙에서 반례가 났다. Checker 종료 코드는 0이고 실행 시간은 47.3초였다.

| 정상 cfg | 검증한 계약 |
|---|---|
| `CapBootAdoptRetry` | 최초 adopt 실패 뒤 채널별 회복, 새 입력 없는 A 물리 제출, 별도 채널 진행 |
| `CapNativeSettlement` | 최초 판독만 실패한 뒤 설치된 owner로 정확한 no-key ticket을 정산, any-key·outcome·다른 attempt 보존 |
| `CapUnconfirmedExternalReaders` | 미확정 파일로 HTTP terminal, native NotSent, catch-up 경계 전진을 허용하지 않음 |
| `CapRestartAdoptDurability` | 재시작·동일 바이트·파일 교체에서도 파일 및 디렉터리 sync와 동일 파일 확인 후 설치 |
| `CapClearFormatDispatch` | 정상 legacy만 호환 clear, 형식 불명과 미지원 flush에서 큐 및 marker 보존 |
| `CapCommitPendingReadopt` | pending owner를 건너뛰거나 미확정 제거의 후처리를 실행하지 않음 |
| `CapRecoveredClearResult` | 실제 publish 표현으로 원래 명령 복구, 보호된 head 보존, 원래 제거 ID 반환과 중복 제거 |
| `CapPendingClearOwnerLifetime` | caller와 scratch 소멸 후에도 복구, 원래 marker·checkpoint를 완료한 뒤 입장 및 replay, successor 격리 |

[부팅 차트](boot-recovery.chart.mmd)는 모델 상태 42개와 전이 75개를 독자 상태 10개와 화살표 9개로
그린다. 별도 채널의 제출과 각 파일 barrier의 중간 단계는 화살표에서 생략한다.
[clear 결과 차트](clear-result.chart.mmd)는 모델 상태 59개와 전이 61개를 독자 상태 8개와 화살표 11개로
그린다. commit 이후 marker 단계는 완료로 묶으며 같은 독자 상태를 유지하는 외부 append와 메모리 처리를
생략한다.

## 뮤턴트 반례

TLC의 초기 상태 이후 전이를 표시한다. `stutter`는 공정성 조건을 만족하면서도 다음 입력 또는 다른 채널이
진행하지 않는 상태에 머무르는 반례다.

| cfg | 깨진 규칙 | 반례 경로 |
|---|---|---|
| `CapAdoptIdenticalWithoutBarrier` | `IdenticalBytesCannotBypassAdoptBarrier` | ProcessExitsAfterRename → RestartReadsSurvivingFile → OpenCurrentFile → InstallOwner → CommitIdenticalBytes |
| `CapAdoptTreatsUnflushedAsSuccess` | `AdoptedSnapshotMustBeDurable` | ProcessExitsAfterRename → RestartReadsSurvivingFile → StorageRecovers → OpenCurrentFile → SyncOpenFile → CheckSameFileAndBytes → InstallOwner |
| `CapAdoptWithoutDirectorySync` | `AdoptedSnapshotMustBeDurable` | ProcessExitsAfterRename → RestartReadsSurvivingFile → StorageRecovers → OpenCurrentFile → SyncOpenFile → CheckSameFileAndBytes → InstallOwner |
| `CapAdoptWithoutIdentityCheck` | `AdoptedSnapshotMustBeDurable` | ProcessExitsAfterRename → RestartReadsSurvivingFile → StorageRecovers → OpenCurrentFile → SyncOpenFile → ReplaceByAnotherFileWithEqualBytes → SyncParentAndAncestors → CheckSameFileAndBytes → InstallOwner |
| `CapBootAdoptGlobalRetry` | `UnconfirmedAdoptDoesNotBlockPeer` | OpenCurrentFile → ObserveNativeBeforeOwner → BootAdoptFails → stutter |
| `CapBootAdoptWithoutRetry` | `AdoptEventuallyRecoversAfterStorageRecovery` | ObserveNativeBeforeOwner → OpenCurrentFile → BootAdoptFails → PeerChannelProgresses → StorageRecovers → SyncOpenFile → SyncParentAndAncestors → CheckSameFileAndBytes → stutter |
| `CapBootNativeWithoutReproof` | `BootEventuallySendsWithoutIngress` | ObserveNativeBeforeOwner → OpenCurrentFile → PeerChannelProgresses → StorageRecovers → SyncOpenFile → SyncParentAndAncestors → CheckSameFileAndBytes → InstallOwner → CommitIdenticalBytes → stutter |
| `CapClearAdmitsBeforeFinalizing` | `NextAdmissionWaitsForClear` | CaptureOriginalClearPlan → PublishClearCandidate → AdmitFollowingInput |
| `CapClearCountsDuplicateIds` | `DeduplicateReportedIds` | CaptureOriginalClearPlan → PublishClearCandidate → StorageBecomesWritable → ConfirmOriginalCandidate → FinalizeOriginalClearInMemory → UnlinkOnlyOriginalMarker → ConfirmAbsentMarkerAfterParentSync → PublishPostprocessingAck → ConfirmAckAndReturnExactResult |
| `CapClearDropsOriginalIds` | `RecoveredClearReturnsOriginalResult` | CaptureOriginalClearPlan → PublishClearCandidate → StorageBecomesWritable → ConfirmOriginalCandidate → FinalizeOriginalClearInMemory → UnlinkOnlyOriginalMarker → ConfirmAbsentMarkerAfterParentSync → PublishPostprocessingAck → ConfirmAckAndReturnExactResult |
| `CapClearDropsRestartIntent` | `DurableEffectsNotLostOnRestart` | CaptureOriginalClearPlan → PublishClearCandidate → CrashProcess → RestartWithCandidate |
| `CapClearDropsScratchPlan` | `PendingPlanOutlivesScratch` | CaptureOriginalClearPlan → PublishClearCandidate → ReturnFailureWhilePending → DisposeScratchWithoutMailbox |
| `CapClearReadoptsPending` | `PendingOwnerCannotBeBypassed` | CaptureOriginalClearPlan → PublishClearCandidate → SkipPendingWithNewActor |
| `CapClearRecomputesResult` | `RecoveredClearReturnsOriginalResult` | CaptureOriginalClearPlan → PublishClearCandidate → StorageBecomesWritable → ConfirmOriginalCandidate → FinalizeOriginalClearInMemory → UnlinkOnlyOriginalMarker → ConfirmAbsentMarkerAfterParentSync → PublishPostprocessingAck → ConfirmAckAndReturnExactResult |
| `CapClearReplaysBeforeEffects` | `FinishClearBeforeBootCatchUp` | CaptureOriginalClearPlan → PublishClearCandidate → CrashProcess → RestartWithCandidate → ResumeBootCatchUp |
| `CapClearRevokesSuccessorGrant` | `ClearFinalizationIsExact` | CaptureOriginalClearPlan → PublishClearCandidate → StorageBecomesWritable → ConfirmOriginalCandidate → InstallSuccessorGrant → FinalizeOriginalClearInMemory |
| `CapClearTreatsUnflushedAsSuccess` | `UnsupportedClearPreservesFiles` | CaptureOriginalClearPlan → PublishClearCandidate |
| `CapClearTrustsEnoent` | `MarkerTrustRequiresDurableAbsence` | CaptureOriginalClearPlan → PublishClearCandidate → StorageBecomesWritable → ConfirmOriginalCandidate → FinalizeOriginalClearInMemory → UnlinkOnlyOriginalMarker → MarkerDirectoryFlushFails → ConfirmAbsentMarkerAfterParentSync |
| `CapClearUnknownLegacyFallback` | `UnknownFormatNeverReachesLegacy` | ClearLegacy |
| `CapClearUnlinksSuccessorMarker` | `ClearFinalizationIsExact` | CaptureOriginalClearPlan → PublishClearCandidate → StorageBecomesWritable → ConfirmOriginalCandidate → ReplaceMarker → FinalizeOriginalClearInMemory → UnlinkOnlyOriginalMarker |
| `CapClearUsesUnnormalizedFingerprint` | `CandidateFingerprintMatchesPublishedBytes` | CaptureOriginalClearPlan → PublishClearCandidate |
| `CapReadRawCatchUp` | `NoUnconfirmedCatchUpAdvance` | ReadCatchUpFrontier |
| `CapReadRawHttp` | `NoUnconfirmedHttpTerminal` | ReadHttpOrigin |
| `CapReadRawNative` | `NativeSettlementRequiresExactDurableProof` | ObserveNativeBeforeOwner |

## 재현

저장소 루트에서 모델만 복사하여 Java로 검사한다. 차트는 같은 scratch의 모델 파일로 새 출력 디렉터리에
생성한다.

```sh
model_dir=$(mktemp -d)
cp -R docs/statecharts/queued-clear "$model_dir/"
awk -F '\t' '$1 ~ /^queued-clear\//' docs/statecharts/expected.tsv > "$model_dir/expected.tsv"
export JAVA=/opt/homebrew/opt/openjdk/bin/java
export TLA2TOOLS="$HOME/.local/share/tla2tools/tla2tools-1.7.4.jar"
python3 scripts/ci/statecharts_tlc.py --root "$model_dir" --jobs 4

cd "$model_dir/queued-clear"
"$HOME/.codex/skills/statechart/scripts/statechart" CapBootRead.tla \
  --config CapBootAdoptRetry.cfg --view boot-recovery.view.mjs --out "$model_dir/boot-chart"
"$HOME/.codex/skills/statechart/scripts/statechart" CapClearRecovery.tla \
  --config CapRecoveredClearResult.cfg --view clear-result.view.mjs --out "$model_dir/clear-chart"
```
