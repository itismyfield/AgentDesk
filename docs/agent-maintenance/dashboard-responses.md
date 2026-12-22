# 대시보드 HTTP 응답 변경

핸들러가 직렬화하는 응답 구조체에 `#[cfg_attr(test, derive(ts_rs::TS))]`를 붙인다. 하위 크레이트에서는 루트의 개발 의존성이 켜는 `dashboard-ts` 기능을 쓴다. 최상위 응답을 `src/server/routes/agent_input_tests.rs`의 `bindings.response`에 등록한다. 생략되는 필드는 누락과 null을 구분한다.

저장소 루트에서 다음 명령으로 계약을 갱신한다.

```sh
WRITE_DASHBOARD_TYPES=1 cargo test -p agentdesk --lib dashboard_response_types_match_rust
```

`dashboard/src/api/generated/dashboardResponses.ts`의 변경을 확인하고 응답 코드와 함께 커밋한다. 쓰기 환경 변수 없이 같은 시험을 실행하면 파일과 생성 결과를 비교한다.

대시보드의 `request` 세 번째 인자에는 생성된 응답 이름이나 파서를 전달한다. 외부 값의 검증과 화면용 변환은 파서에서 처리한다. 계약이 없는 호출은 `requestUnchecked`로 표시한다. 전환하면 `dashboard/src/api/unparsedRequestBaseline.json`의 파일별 개수와 합계를 줄인다.

## 파서를 남기는 응답

저장된 JSON을 그대로 내보내는 필드는 Rust 타입이 모양을 보장하지 않으므로 파서로 검증한다. 이때 파서 입력을 `dashboard/src/api/wireInput.ts`의 `WireInput`으로 생성 타입에 묶는다. Rust 필드가 바뀌면 `tsc`가 실패한다.

```ts
export type AgentTranscriptsInput = WireInput<typeof transcriptsResponse, Wire.AgentTranscriptsResponse>;
```

지금 이렇게 묶인 응답은 캠페인 목록·상세·저장, 에이전트 transcripts, rate-limits다.

## 생성 타입에 묶지 않는 응답

다음 응답은 이 노드의 Rust 타입이 본문을 정하지 않는다. zod 파서만 두며, Rust 필드를 바꿔도 CI가 잡지 못한다.

- 다른 노드가 만든 값을 전달하는 응답: `cluster/nodes`, 노드 probe, `machine-resources/history`, `sessions/{id}/output`, `kill-tmux`, 루틴 `run-now`
- 외부 도구 출력을 전달하는 응답: `claude-accounts`
- JSON이 아닌 응답: handoff 이미지
