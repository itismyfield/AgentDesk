# 명령봇 음성 왕복 실험

Refs #9448. Rust 서버와 별개로 실행하는 Node 프로세스다. 기본값은 꺼짐이다. 왕복 실험 명령은 음성 파일을 만들지 않고 STT, LLM, TTS를 호출하지 않는다.

## 설치와 오프라인 시험

`sidecars/voice`에서 Node 24.17.0 이상을 쓴다. 저장소 루트의 Node 버전과 다르다. `npm ci --ignore-scripts --no-audit --no-fund`로 잠금 파일을 설치한다. `npm test`는 타입을 검사하고 가짜 Gateway와 실제 Opus 코덱을 사용한다. Discord 연결이나 자격 증명이 필요 없다.

사람이 먼저 입장했을 때의 수신 문제([discord.js #11653](https://github.com/discordjs/discord.js/issues/11653)) 때문에 `@discordjs/voice`를 `1.0.0-dev.1798070534-0dd570ad2`로 고정했다. `@snazzah/davey`는 `0.2.1`, `@evan/opus`는 `1.0.3`이다.

## 추후 승인된 실채널에서만 실행

1. 명령봇이 볼 수 있고 연결과 발언이 허용된 일반 음성 채널을 준비한다. 참여자 모두에게 되돌려 주는 소리가 방 전체에 들린다는 점을 알리고 동의를 받는다. 헤드셋을 사용한다.
2. 실행 환경에 명령봇의 `DISCORD_BOT_TOKEN`, 대상 서버의 `VOICE_GUILD_ID`, 대상 음성 채널의 `VOICE_CHANNEL_ID`를 주입한다. 토큰에 `Bot ` 접두어를 붙이지 않는다. 값은 명령행, 파일, 셸 기록, 공개 기록에 쓰지 않는다. 같은 계정으로 음성 실험을 동시에 실행하지 않는다.
3. 사람이 먼저 방에 들어간다. 봇이 방에 없는 상태에서 아래 명령을 한 번 실행한다.

```sh
VOICE_ENABLED=1 npm --silent run roundtrip
```

4. 봇이 보이는 즉시 한 사람이 1~2초 동안 짧게 말하고 멈춘다. 봇은 첫 화자의 발화 중 처음 5초까지 한 번 재생하고 퇴장한다. 본인의 목소리가 온전히 들렸는지와 송신 결과를 함께 확인한다. 복구로 재입장하면 즉시 다시 말한다. 중도 종료는 Ctrl+C를 쓴다.
5. 사람은 계속 방에 남고 봇이 퇴장한 것을 확인한 뒤 3~4단계를 반복한다. **사람 선입장 → 봇 입장 직후 발화**를 총 10회 확인한다. 복구 후에만 들린 경우는 첫 시도 실패로 센다. 10회를 시작하기 전 최근 24시간의 실험 예산을 확인하고 한도에 걸리면 중단한다.

공개 기록에는 전송 성공 수, 청취까지 성공한 왕복 수, 지연 집계와 구간별 오류 합계만 쓴다. `sent`는 모든 패킷의 로컬 송신 요청이 성공했음을 뜻한다. 청취는 사람이 별도로 확인한다. `latencyMs`는 처음 디코딩된 프레임부터 첫 송신까지의 시간으로 발화 길이도 포함한다. 첫 송신 전 실패하면 `null`이다.

| 오류 집계 | 확인할 구간 |
| --- | --- |
| `negotiation` | 환경 변수, IDENTIFY 예산과 상태 파일, 명령 Gateway, 최초 음성 연결과 DAVE 협상. 최초 연결은 20초까지 기다린다. |
| `receive` | 사용자별 스트림, Opus 디코딩, 발화 신호 뒤 6초간 디코딩 정지. 실험에서는 입장 후 30초 안에 발화가 끝나지 않아도 실패한다. |
| `send` | 재생 요청, 48 kHz 인코딩, DAVE 송신 가능 여부와 패킷 전달 |
| `reconnect` | 퇴장 확인과 재입장에 20초 초과, 세 차례 복구 소진, 접속 중단 |

## 연결과 데이터 수명

- `VOICE_ENABLED=1`일 때만 연결한다. [Discord Gateway](https://docs.discord.com/developers/events/gateway)의 IDENTIFY 전송 전에 최근 24시간의 예약 시각을 `~/.local/state/agentdesk-voice/identifies.json`에 기록한다. 같은 OS 계정의 실험 프로세스 전체에 20회를 적용한다. 다른 호스트나 글 처리기의 사용량은 포함하지 않는다. 한 호스트와 동일한 홈 디렉터리를 유지한다. 잠금 충돌, 기록 오류, 한도 소진 시 새 인증을 보내지 않는다. 명령 Gateway가 끊기면 종료한다.
- 발화 신호가 있는 사용자별로 6초 동안 디코딩이 멈추면 음성 연결을 끊고 본인의 퇴장 확인 뒤 새로 입장한다. 무음 종료 패킷으로 기한을 연장하지 않는다. 같은 명령 Gateway를 유지하며 한 통화에서 최대 세 번 복구한다. 이후 다시 막히면 오류를 집계하고 종료한다.
- `src/events.ts`의 `VoiceCall`과 `VoiceEvent`가 후속 조각의 경계다. `startVoice`의 수신 콜백은 연결 세대별로 `joined`, `frame`, `speechEnd`, `sent`, `playbackStopped`, `left`, `reconnecting`, `error`를 전달한다. 프레임에는 `generation`, `userId`, 16 kHz 모노 signed PCM16LE 버퍼 `pcm16`이 있다. 이벤트 원문은 기록하지 않는다.
- `play`는 현재 세대의 한 발화만 받아 48 kHz 스테레오 Opus를 20 ms 단위로 보낸다. [Discord 음성 전송 규약](https://docs.discord.com/developers/topics/voice-connections)에 따라 정상 재생 끝에 무음 다섯 프레임을 붙인다. `stopPlayback`은 재생을 중단하고 `leave`는 연결을 정리한다.

## B. 로컬 듣기 경계

음성 왕복 실험과 별도 부품이다. 아직 실제 채널에 연결하지 않는다. C/D/E를 연결하기 전에 글 채널에서 참여자마다 먼저 아래 내용을 알리고 명시적인 동의를 받아야 한다.

> 이 방에서는 발화를 기기에서 받아쓸 수 있습니다. 동의한 경우에만 음성 전용 글 기록이 최대 30일 남습니다. 주인이 별도로 동의한 경우에만 받아쓴 글이 외부 분류·답변 생성·합성 서비스로 전달될 수 있습니다. 음성 원본은 저장하지 않습니다. 동의하지 않거나 철회한 사람의 음성은 처리하지 않습니다.

30일은 음성 전용 글 기록의 상한이다. 실제 작업으로 넘긴 글은 연결된 글 채널과 기존 세션 기록에도 남는다. `docs/storage-retention.md`의 PostgreSQL 세션 기록 90일(보관본 포함 최대 180일) 규칙이 그대로 적용된다. 외부 서비스 및 전달할 내용은 최종 설정에서 별도로 표시하고 기본은 모두 거절한다. 비용 확인과 예약, 통화 한 번 60분·월 $20 기본 상한은 E에서 적용한 뒤에만 실제 호출을 허용한다.

- `createListener`는 A의 `VoiceEvent`를 소비한다. 게이트웨이의 발화자 ID를 인증된 통화 참가자와 대조한 뒤 현재 연결 세대의 개별 동의를 `consent(userId, generation)`에 제공한다. `verified`, `local`, `record`, `external`은 각각 별도의 확인값이며 기본 참을 제공하지 않는다. 철회/참가자 이탈 때 즉시 `revoke(userId)`한다. 주인이 아니면 로컬 전사와 동의한 로컬 기록으로만 끝난다. 불명·미확인·동의 없음은 PCM도 누적하지 않는다.
- `record`는 로컬 전용 데이터이며 절대로 분류·답변·합성 API로 넘기지 않는다. `expiresAt` 이후 삭제를 보장하는 E의 기록 저장소에만 연결한다. B 자체가 파일·DB에 쓰지 않는다. `classify`는 비용이 제한된 분류 전용 콜백이고 턴 시작·말하기·도구 실행을 하면 안 된다. `request`는 말끝 확정과 현재 세대·주인·동의·전사 신뢰도 확인 뒤에만 나온다. D에서 사용자 글/버튼 승인 등 기존 권한 규칙을 추가로 적용한다. 신뢰도 없음 또는 0.8 미만은 `clarify`만 전달한다.
- 재생하기 전에 D가 `playback(text)`에 실제 재생 문장을 넘기고 중단/종료 때 `playback()`을 호출한다. 현 발화와 겹친 재생 문장 및 마지막 1초의 에코를 공백·문장부호 제거 뒤 비교한다. 같은 문장/부분문장 또는 글자쌍 유사도 0.8 이상은 버린다. 재생 문장을 받지 못한 동안의 입력도 버린다. 스피커 환경에서 실제 오탐·누락은 아직 측정하지 않았다.
- 16 kHz mono signed PCM16LE, RMS 500 이상을 발화로 보는 로컬 VAD, 200 ms 무음 또는 A의 `speechEnd`에서 Smart Turn 판정을 시도한다. 30초 초과 발화/모델 예열 중 시작한 발화/잘못된 프레임은 다음 발화 경계까지 폐기하고 부분 인식을 요청하지 않는다. 최대 16명의 임시 버퍼 및 모델 요청 4개이며 원음은 메모리에만 둔다. 말이 이어지거나 연결이 바뀌면 기존 전사·분류 결과를 버리고 진행 중 분류의 취소 신호를 보낸다. 이미 시작된 분류에 소비된 비용이 반환된다는 뜻은 아니다. 연결을 닫을 때 로컬 모델 프로세스도 `close()`한다.
- `localModels(python, modelPath, verifiedLoopbackAdapter)`는 고정 Smart Turn CPU 파일을 해시로 확인하고 모델을 메모리에 올린다. POST 전사는 기존 로컬 서버를 쓰도록 어댑터를 명시 주입한다. 현재 공개 AgentDesk 소스에는 기존 Transcribe 2.0 서버의 요청/응답 계약이 없어 운영 호환성은 확인되지 않았다. 예시 어댑터의 계약은 **검증된 동일 호스트 127.0.0.1 HTTP 경로**, in-memory `audio/wav` POST, JSON `{"text":"...", "confidence":0.9}`이다. 신뢰도 필드가 없으면 추측하지 않는다. 자동 발견, 환경 토큰, 프록시, 외부 호스트, 리다이렉트, 장애 시 외부 전사 대체를 금지한다. 기존 서버가 외부로 재전송하지 않고 원음 및 임시 WAV를 쓰지 않는다는 것도 확인해야 한다. 실제 계약이 다르면 기존의 검증된 로컬 클라이언트로 `ListenModels`를 주입하고, 서버 자체에 조각 B 전용 예외를 추가하지 않는다.
- 위 어댑터 핸드셰이크와 Smart Turn 실행, 기존 전사기에 합성 무음 한 건을 보내는 예열이 모두 통과해야 작업 입력을 허용한다. 새 B 경계의 전사 HTTP 타임아웃은 20초, 자식 프로세스 요청 타임아웃은 30초다. A의 기존 연결·디코딩·재생 계약은 변경하지 않았다. 말끝 모델과 전사기의 로컬 대기열은 분리했지만 다른 요청을 처리 중인 기존 서버의 큐 순서에는 개입하지 않는다.

오프라인 시험: `npm test` 및 `PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s tests -p test_endpoint.py`. 실제 모델/Discord/외부 서비스를 호출하지 않는다.

### 코디의 맥미니 실측 계획 (아직 미실행)

별도 실험 폴더에 아래 승인된 모델·데이터만 준비한다. 의존성은 검토된 Python 가상환경에 한정하고 Qwen 비교에만 `qwen-asr`를 사용한다. [Qwen 공식 프로젝트](https://github.com/QwenLM/Qwen3-ASR/blob/main/pyproject.toml)의 0.0.6은 transformers 4.57.6을 요구한다. 런타임과 비교 환경의 의존성을 혼용하지 않는다. 기존 설치가 없거나 승인 목록 외 모델/자료가 필요하면 진행하지 않고 보고한다.

```sh
hf download pipecat-ai/smart-turn-v3 smart-turn-v3.2-cpu.onnx --local-dir "$VOICE_BENCH/smart-turn"
hf download Qwen/Qwen3-ASR-0.6B --local-dir "$VOICE_BENCH/Qwen3-ASR-0.6B"
hf download google/fleurs data/ko_kr/audio/test.tar.gz data/ko_kr/test.tsv --repo-type dataset --local-dir "$VOICE_BENCH/fleurs"
HF_HUB_OFFLINE=1 TRANSFORMERS_OFFLINE=1 PYTHONDONTWRITEBYTECODE=1 \
  python bench/listen.py "$VOICE_BENCH/smart-turn/smart-turn-v3.2-cpu.onnx" \
  "$VERIFIED_LOCAL_STT_URL" "$VOICE_BENCH/Qwen3-ASR-0.6B" \
  "$VOICE_BENCH/fleurs/data/ko_kr/audio/test.tar.gz" "$VOICE_BENCH/fleurs/data/ko_kr/test.tsv" \
  "$PUBLIC_TASK_TERM"
```

`VERIFIED_LOCAL_STT_URL`은 위 어댑터 계약과 로컬 처리·보관 조건을 확인한 뒤에만 사용한다. `PUBLIC_TASK_TERM`은 해당 공개 시험 자료에서 확인한 작업명 또는 고유명사이며 여러 개 전달할 수 있다. 실제 개인 작업명과 발화를 넣지 않는다. 모델 파일·tar는 저장소에 넣지 않는다. [Smart Turn v3.2 CPU](https://huggingface.co/pipecat-ai/smart-turn-v3/blob/main/smart-turn-v3.2-cpu.onnx) SHA256은 코드에 고정했다. [공식 추론 예제](https://github.com/pipecat-ai/smart-turn/blob/main/inference.py)의 16kHz, 끝쪽 8초, Whisper 특징 및 확률 >0.5 계약을 따랐다. [Qwen 모델](https://huggingface.co/Qwen/Qwen3-ASR-0.6B)의 PCM 배열 입력으로 비교하고, [FLEURS 한국어 test 목록](https://huggingface.co/datasets/google/fleurs/tree/main/data/ko_kr)과 tar를 메모리에서 읽는다. 맥 CPU 비교는 완성 클립 기준이며 실시간 스트리밍 성능이라고 주장하지 않는다. 실험 후 고른 전사기 한 개만 제품에 유지한다.

- 1~29.8초의 16kHz mono PCM16 클립을 동일하게 두 모델에 넣는다. 참조 문자 수 대비 편집 거리(CER), 아라비아 숫자 문자열이 다른 클립/숫자 있는 클립, 지정 명칭 누락/명칭 등장, 첫 호출·중앙값·p95 초를 집계한다. 숫자를 한글로 바꾸는 정규화는 아직 하지 않으므로 별도 표기 차이도 숫자 오류로 잡힌다. FLEURS에 해당 작업명이 없으면 분모 0을 미측정으로 보고한다. tar 전체 항목 수, 읽은 수, 길이 제외 수를 같이 기록한다.
- 25%, 50%, 75% 잘린 발화 뒤 200ms 무음을 붙인 조기 확정을 전체 클립 종료 확정 실패와 별도로 센다. 읽기 자료의 잘린 문장은 실제 대화 말끝의 정답이 아니므로 proxy 결과다. 실제 중간 쉼·맞장구·끼어들기 판정은 코디의 동의가 확인된 실기만으로 평가한다.
- 기존 서버를 유휴 상태로 두고 짧은 클립 처리 시간을 잰 뒤, 별도 시험 인스턴스에서 기존 5분 녹음 처리 중 같은 클립을 같은 전사 경로로 보낸다. 두 시나리오의 전사 요청-응답 중앙값·p95와 차이, 서버가 큐 대기 시각을 제공하면 큐만 따로 기록한다. 긴 녹음의 기존 처리 시간을 추정해 빼서 큐 지연으로 단정하지 않는다. 필요하면 후속 서버 개선안을 별도로 낸다.
- 조합형 유지의 사전 제안 기준: 한국어 proxy 조기 확정 ≤5%, 실제 중간 쉼 조기 종료 ≤2%, 실제 종료 감지 실패 ≤5%, 종료→첫 실제 응답 음성 중앙값 ≤1.5초/p95 ≤3초. 모델 예열·시간벌기 문구는 첫 실제 답으로 세지 않는다. 종료부터 판정·답 첫 문장·합성 시작/첫 PCM·재생 첫 소리를 분리 기록하고, 두 전사 후보 중 CER/숫자·명칭 오류 및 지연으로 선정한다. proxy 또는 실기 기준 미달이고 후보 교체·조율 후에도 불충족이면 조합형 대신 실시간 음성 API 전환안을 실행할 단계로 판정한다. 실제 음성 외부 전송에 대한 별도 동의·승인과 비용 제한은 여전히 필요하다. 미측정이면 통과로 쓰지 않는다.

A의 실험 버전은 개발판 DAVE/수신 문제 해결 때문에 Node 24.17 이상을 요구한다. 안정판 `@discordjs/voice@0.19.2`의 엔진 조건은 Node 22.12 이상이며 루트 `.nvmrc` 22.22.0과 맞는다. 이 둘을 혼동하거나 B에서 A의 잠금 버전을 변경하지 않는다.
