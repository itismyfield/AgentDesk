# 판정 API 격리 수용 측정기

macOS/Linux 저장소 루트에서 실행한다. 기본 시험에는 실행되지 않는 example이다.

키 없이 먼저 빌드한다.

```sh
unset TMUX TMUX_PANE
unset GEMINI_API_KEY ADK_CARGO_CLASS
export CARGO_PROFILE_DEV_STRIP=none CARGO_PROFILE_TEST_STRIP=none
cargo build --offline -p agentdesk --example decision_gate_acceptance
```

그다음 코디네이터가 키를 주입한 격리 프로세스에서 빌드된 바이너리를 실행한다.

```sh
target/debug/examples/decision_gate_acceptance --out /absolute/output/directory
```

키는 실행 프로세스에 주입된 `GEMINI_API_KEY`에서만 읽는다. 없거나 비어 있으면
`SKIPPED_NO_KEY`와 rc 0으로 종료하며 출력 디렉터리도 만들지 않는다.
키 조회 CLI, 운영 설정, 실제 GitHub, DB, issue 생성은 사용하지 않는다.
코디네이터가 승인된 격리 실행 환경에서 키를 주입한다. 키를 인자에 넣지 않는다.

다음 명령은 키를 읽지 않고 loopback 가짜 서버로 전체 출력 경로를 검증한다.

```sh
unset TMUX TMUX_PANE
unset GEMINI_API_KEY ADK_CARGO_CLASS
export CARGO_PROFILE_DEV_STRIP=none CARGO_PROFILE_TEST_STRIP=none
cargo run -p agentdesk --example decision_gate_acceptance -- --self-test --out /absolute/loopback-output
```

출력은 `--out`에 지정한 디렉터리에만 기록한다. 서로 다른 실행에는 새 디렉터리를 쓴다.

| 파일 | 내용 |
| --- | --- |
| `raw-rest-body.json` | 네 질문을 한 REST 요청으로 보낸 성공 응답 JSON body |
| `comment_shape.json` | 기존 fixture와 같은 provenance/choice/noul/score/choice_255 구조 |
| `capture-manifest.json` | 모델, template, 수집 시각, 요청·fixture·body SHA256, 질문 대응 |

원시 캡처는 30초 상한의 batch 1요청이다. 누락 필드는 채우지 않으며 재시도와 redirect는 없다.
실측 모드의 외부 목적지는 Gemini Decisions REST 주소다. 오류 body와 헤더는 기록하지 않는다.

`sources.rs`는 공통 판정 API의 요청 직렬화와 redact 구현을 포함한다. 비Unix 빌드는 harness 모듈을 제외한다.
`capture_parser.rs`는 네 view를 기록하기 전에 서비스 parser로 검증한다.
서비스 타입이나 parser를 수정한 뒤 `python3 examples/decision_gate_acceptance/sync_runtime.py`로 시험용 사본을 갱신한다.

loopback은 `LOOPBACK_E2E_OK requests=1`, 실측은 `CAPTURE_MEASURED raw_requests=1`을 출력한다.

기존 tracked `comment_shape.json`은 수정하지 않는다. 캡처 fixture의 분류는
코디네이터 대조 대기이며 fake 출력에는 `loopback_fake_only`가 남는다. 실제
REST의 값·필드와 기존 parser 시험의 고정값 단언을 코디네이터가 대조한 뒤
fixture를 교체한다. 현재 시험은 합성 표식과 정확한 관측 예시 수치를 단언하므로
형식이 같은 실제 응답이라도 수치·표식 대조 없이 그대로 통과한다고 보장하지 않는다.

로컬 회귀 검증은 `cargo test --offline -p agentdesk --test decision_gate_capture_parser`로 실행한다.
