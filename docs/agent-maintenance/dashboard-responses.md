# 대시보드 HTTP 응답 변경

핸들러가 직렬화하는 응답 구조체에 `#[cfg_attr(test, derive(ts_rs::TS))]`를 붙인다. 하위 크레이트에서는 루트의 개발 의존성이 켜는 `dashboard-ts` 기능을 쓴다. 최상위 응답을 `src/server/routes/agent_input_tests.rs`의 `bindings.response`에 등록한다. 생략되는 필드는 누락과 null을 구분한다.

저장소 루트에서 다음 명령으로 계약을 갱신한다.

```sh
WRITE_DASHBOARD_TYPES=1 cargo nextest run -p agentdesk --lib --no-tests fail -- dashboard_response_types_match_rust
```

`dashboard/src/api/generated/dashboardResponses.ts`의 변경을 확인하고 응답 코드와 함께 커밋한다. 쓰기 환경 변수 없이 같은 시험을 실행하면 파일과 생성 결과를 비교한다.

대시보드의 `request` 세 번째 인자에는 생성된 응답 이름이나 파서를 전달한다. 외부 값의 검증과 화면용 변환은 파서에서 처리한다. 계약이 없는 호출은 `requestUnchecked`로 표시한다. 전환하면 `dashboard/src/api/unparsedRequestBaseline.json`의 파일별 개수와 합계를 줄인다.

## 파서 입력을 생성 타입에 묶기

기본값을 채우거나 저장된 외부 값을 거르는 응답은 파서를 유지한다. `dashboard/src/api/httpClient.ts`의 `WireInput`으로 파서 입력을 생성 타입에 묶는다. Rust 필드가 파서와 어긋나면 `tsc -b`가 실패한다.

```ts
export type RateLimitsInput = WireInput<typeof rateLimitsResponse, Wire.RateLimitsResponse>;
```

## zod로만 검증하는 응답

다른 노드나 외부 도구가 만든 값은 빌드가 다를 수 있어 zod로만 검증한다. 아래 응답은 Rust 필드를 바꿔도 CI가 실패하지 않으므로 화면 스키마를 직접 함께 고친다.

| 응답 | 값의 출처 |
|---|---|
| `GET /api/cluster/nodes` | 다른 노드 |
| `POST /api/cluster/nodes/{id}/probe` | 다른 노드 |
| `GET /api/cluster/machine-resources/history` | 다른 노드 |
| `GET /api/sessions/{id}/output` | 다른 노드 |
| `POST /api/sessions/{id}/kill-tmux` | 다른 노드 |
| `POST /api/routines/{id}/run-now` | 다른 노드 |
| `GET /api/claude-accounts`, `POST /api/claude-accounts/switch` | 외부 도구 `cswap` |
