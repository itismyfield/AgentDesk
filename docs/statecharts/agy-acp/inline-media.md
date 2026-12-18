# Refs #9367 누적 미디어 오류 복구

경로는 저장소 루트 기준이다. 아래 표에서 ACP는 `src/services/agy_acp`, Discord는 `src/services/discord`, O는 `src/services/tui_o`를 가리킨다.

| 모델 전이 | 진입점과 코드 좌표 | 판정 및 결과 |
|---|---|---|
| Session · MediaError | Discord/turn_bridge/stream_loop/content_arms.rs:459, Discord/turn_bridge/stale_resume.rs:1 | agy 재개, 본문·도구·활성 자식 없음, 취소 및 보호된 입력 제외 |
| Session · FreshPrompt | Discord/turn_bridge/terminal_outcome_delivery.rs:498, Discord/turn_bridge/retry_state.rs:184, Discord/turn_bridge/recovery_text.rs:489 | selector를 비우고 최근 텍스트 최대 10건, 각 300자로 인계 |
| Session · MediaError | ACP/mod.rs:96, ACP/turn.rs:27, ACP/actor.rs:330,445, ACP/turn_outcome.rs:261,276 | 상주 RPC 및 현재 trajectory에서 누적 초과 식별 |
| Session · FreshPrompt | ACP/wire.rs:189, ACP/actor.rs:346,462,370, ACP/turn.rs:124,160 | 같은 입력의 재시도 권한을 소비하고 세션·모델을 새로 준비한다. 최초 본문에서 spool의 대화를 확정한다 |
| Session · ClearSelector | src/server/routes/dispatched_sessions.rs:78, src/db/dispatched_sessions/provider_session_selector.rs:133, Discord/health/channel_clear.rs:23, ACP/mod.rs:141, ACP/actor.rs:193 | 잠근 discord_channel 행의 교체 전 ID와 현재 selector를 대조한다. 런타임 해석 또는 무효화 실패 시 트랜잭션을 커밋하지 않는다 |
| Relay · RelayMedia 오류·복구 | ACP/relay/recorded_turn.rs:54, ACP/relay/inline_media_recovery.rs:118,169,212, ACP/relay/mod.rs:416,441 | 같은 TurnKey의 foreground intent와 별개인 단일 복구 키를 사용한다 |
| Relay · RelayMedia 재연결 | ACP/relay/recorded_turn.rs:196,495, ACP/relay/recorded_output.rs:62,194,251,353 | 재생은 기존 입력과 복구 action의 원인·epoch·응답·쓰기 확정을 검증한다 |
| RecordedPrep · MediaRetry | O/writer/agy_delivery/producer.rs:760-762,798-815, O/writer/agy_delivery/live.rs:297-299 | 미봉인, 빈 슬롯, 효과 전으로 제한한다. 새 selector 저장에도 같은 소유권 조건을 적용한다 |
| RecordedPrep · MediaEnd, Relay · RelayMedia 봉인·게시 | O/writer/agy_delivery/producer.rs:818, O/writer/agy_delivery/live.rs:173, O/store/agy_delivery.rs:389, Discord/outbound/o_writer_io/agy.rs:271, ACP/steering.rs:146 | 기존 저널과 게시 확인, steering 정리 경계를 유지한다. 게시 여부가 불명인 경우 영수증을 대조한다 |
| Session · ClearSelector 이후 턴 종료 | Discord/health/state/session.rs:30, Discord/router/message_handler.rs:141,172, Discord/router/message_handler/intake_turn.rs:1845, Discord/router/message_handler/headless_turn.rs:301,1341, Discord/turn_bridge/completion_postlude.rs:338, Discord/adk_session_selector.rs:94, src/db/dispatched_sessions/provider_session_selector.rs:92 | 시작 세대가 바뀐 턴은 대화 기록만 남긴다. 저장 시 PG 행 잠금 뒤 세대와 selector를 재확인한다. |

<!-- doc-path-refs: removed ACP/actor.rs ACP/mod.rs ACP/relay/inline_media_recovery.rs ACP/relay/mod.rs ACP/relay/recorded_output.rs ACP/relay/recorded_turn.rs ACP/steering.rs ACP/turn.rs ACP/turn_outcome.rs ACP/wire.rs Discord/adk_session_selector.rs Discord/health/channel_clear.rs Discord/health/state/session.rs Discord/outbound/o_writer_io/agy.rs Discord/router/message_handler.rs Discord/router/message_handler/headless_turn.rs Discord/router/message_handler/intake_turn.rs Discord/turn_bridge/completion_postlude.rs Discord/turn_bridge/recovery_text.rs Discord/turn_bridge/retry_state.rs Discord/turn_bridge/stale_resume.rs Discord/turn_bridge/stream_loop/content_arms.rs Discord/turn_bridge/terminal_outcome_delivery.rs O/store/agy_delivery.rs O/writer/agy_delivery/live.rs O/writer/agy_delivery/producer.rs -->
