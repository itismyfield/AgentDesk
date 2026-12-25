# #8803 속성 시험과 야간 퍼징 실행 기록

## 기준 1 · 속성 시험 3건 통과, 합계 2.029초

[PR #9719의 CI PR 실행 50319384185](https://github.com/itismyfield/AgentDesk/actions/runs/50319384185)는 성공했다. PR head는 `445aed7af4f3cc02387ad4bd9d68ce5fa01d15ed`였다. 12개 `nextest-worker-*-attempt-1` 산출물에서 각 worker의 `junit.xml`만 읽어 아래 시험이 한 번씩 실행됐고 실패·오류·건너뜀이 없음을 확인했다. 합계는 각 testcase의 time을 더한 값으로 60초 이하다.

| 시험 | crate | worker | 초 |
| --- | --- | ---: | ---: |
| queued_head_admission_order_survives_duplicate_and_reopen | adk-engine | 11 | 0.690 |
| a_durable_card_disposition_survives_channel_off_before_restart | adk-runtime | 9 | 0.414 |
| restart_replay_host_reuses_source_keys_and_preserves_settlement_order | adk-discord | 1 | 0.925 |

## 기준 3 · 야간 퍼징 두 대상 모두 충돌 0건

2026-12-18 UTC에 schedule로 시작한 [CI Nightly 실행 50390882190의 Parser fuzz 잡](https://github.com/itismyfield/AgentDesk/actions/runs/50390882190/job/155468230589)은 성공했다. 워크플로 전체는 실패했다. 21:28:40 UTC에 출력된 아래 한 줄은 [parser-fuzz-1](https://github.com/itismyfield/AgentDesk/actions/runs/50390882190/artifacts/17268791727)의 `event.json`과 일치했다. 각 대상의 실행 수는 `run.log`의 `stat::number_of_executed_units`와 대조했고 두 `run.rc` 모두 0이었다.

```json
{"event":"nightly_parser_fuzz","sha":"644606515a3d3a7e37d3435590df2b0001bf8967","targets":{"claude_jsonl":{"state":"ok","runs":134929,"crashes":0,"exit":0},"discord_message":{"state":"ok","runs":615682,"crashes":0,"exit":0}}}
```

## 기존 변이 반례

이전 리뷰 `rv-i8803-26ff15d`에서 확인한 기록에 따르면 queued_head의 `fresh_candidate`에서 일부 출처만 겹쳐도 전체 중복으로 처리한 변이는 seed 8803에서 축소 입력 `(1, [Overlap])`으로 실패했다. 기대한 `Ok(RetainedOpaque)` 대신 `Err(SourceAlreadyKnown)`이 나왔고 원복 후 통과했다. 이 입력은 `conservation_tests.rs`에 고정돼 있다. 이번 확인에서는 변이를 다시 실행하지 않았다.
