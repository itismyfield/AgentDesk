# 명령봇 음성 왕복 실험

Refs #9448. Rust 서버와 별개로 실행하는 Node 프로세스다. 기본값은 꺼짐이다. 음성 파일을 만들지 않고 STT, LLM, TTS를 호출하지 않는다.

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
