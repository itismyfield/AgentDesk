# 음성 비서 통합 확인

Refs #9448. [실행 설정과 전송 범위](../sidecars/voice/README.md)를 먼저 확인한다. 운영 설정과 서버를 변경하지 않는다. 결과에는 실행 버전, 표본 수, 합계와 지연 분포만 남긴다. 자격 증명, 기기 이름, 방 번호, 원음, 대화 본문은 남기지 않는다.

## 오프라인 확인

의존성이 준비된 `sidecars/voice`에서 실행한다. 로컬 시험은 외부 전송과 유료 호출이 없다.

```sh
npm start -- settings
npm test
python3 -m unittest discover -s tests -p test_endpoint.py
node bench/compare.ts
node bench/playback.ts
node tests/talk.ts 2500
```

| 환경 또는 실패 경로 | 기대 동작 | 확인 |
|---|---|---|
| 환경 변수 누락, 다른 기기, 미등록 모델, 실험 승인 누락, 외부 전송 해제 | 접속과 결제 전에 중지 | `voice_startup_isolated`, `voice_external_opt_out` |
| 음성 상태 디렉터리와 임시 디렉터리 | 정상 퇴장과 강제 종료 후 전사 원음·임시 WAV 없음 | `voice_audio_never_persisted`, `voice_kill_keeps_text`, 맥미니 파일 생성 관찰 |
| 로컬 전사 모델 부재, 미지원 형식, 예열 실패 | 실패한 전사로 턴을 만들지 않음 | `test_voice_unsupported_local_model_fails_closed`, `voice_model_readiness` |
| 동일 계정의 선입장과 세션 교체, 인증 횟수 소진 | 중복 연결 거부, 다른 세션 퇴장 명령 없음 | `voice_two_node_call`, `voice_gateway_opt_in_and_rolling_identify_limit` |
| 주인 이탈, 연결 단절, 승인 만료 | 음성 수신 종료, 뒤늦은 승인으로 게시하지 않음 | `voice_owner_departure`, `voice_approval_once` |
| 백그라운드·하위 작업과 전경 작업 교체 | 중단·최종 답 범위 유지 | `voice_stop_is_fenced`, `voice_terminal_projection` |
| 연결 장애와 프로세스 강제 종료 | 로컬 HTTP 글 처리기가 이미 받은 요청을 끝내고 결과를 반환 | `voice_gateway_failure_isolated`, `voice_kill_keeps_text` |
| 동시 예약·재시작·월 변경, 429, 시간 만료 | 한도 집행과 종료 안내, 실제 생성과 429 분리 | `voice_budget_shared`, `voice_external_failure`, `voice_limits_end_the_call` |
| 답 도중의 맞장구·기침·옆 사람 말, 답이 들리기 전의 새 질문, 결정 대기 중 대화 | 앞 답을 멈춘 자리부터 잇고 질문마다 답, 새 일만 거절 | `voice_reply_survives_a_murmur_a_cough_and_side_talk_and_resumes_where_it_paused`, `voice_question_before_the_reply_is_heard_keeps_both_answers_in_order`, `voice_waiting_decision_blocks_new_work_but_not_talk_and_spoken_approval_creates_nothing` |
| 합성 첫 조각·뒤 조각 거절, 글 게시 실패, 이미 글방에 있는 결과 | 답 하나에 합성 요청 두 번 이하, 글 한 번 이하, 글이 나간 때만 남겼다고 말함 | `voice_rejected_synthesis_leaves_the_whole_answer_in_the_room_once_and_is_never_requested_again`, `voice_rejected_result_that_is_already_in_the_room_is_not_posted_again` |
| 사전 검증한 시간벌기 문구와 한도 끝인사 | 앞 답 보존, 늦은 문구 순서·상한, 문맥 제외, 종료 뒤 추가 합성 없음 | `voice_cached_fillers_keep_the_previous_answer_and_never_enter_history`, `voice_limits_end_the_call` |
| 중간에 끊긴 답, 만료된 전사와 요청 | 송신을 마친 조각만 기록, 30일 경계에서 조회 제외 후 삭제 | `voice_interrupted_reply_is_not_heard`, `voice_transcript_expires` |

## 맥미니 실기

1. 승인된 시험 인스턴스에서만 진행한다. README의 왕복 10회를 먼저 확인하고 실패하면 중단한다. 동일한 100개 이상의 한국어 표본으로 README의 `bench.listen`과 `--queue`를 반복한다. 5분 녹음 뒤 대기 증가량과 성공·실패·중단 중 전사 라이브러리의 파일 생성을 관찰한다. 원음이 파일에 기록되면 중단한다.
2. 실험 누계와 남은 금액을 확인하고 승인받은 뒤에만 `VOICE_MODE=experiment`로 `npm start`를 실행한다. 같은 발화 순서로 Helium medium과 Flash-Lite low, `VOICE_SPLIT=0`과 기본 나눠 읽기를 비교한다. 설정을 바꿀 때마다 종료한 뒤 같은 장부로 재시작한다. 종료 보고의 생각 토큰, 429, 사용량 기준 비용과 공급자 청구를 대조한다. 다섯 조각 누적 10달러에 닿으면 즉시 중지하고 보고한다.
3. 이어폰과 스피커에서 머뭇거림·맞장구·기침·짧은 멈춤을 포함한 같은 발화 40건 이상으로 오인 중단과 끼어들기 후 재생 위치를 확인한다. 최초 글자, 말끝 판정, 합성, 실제 청취 시점을 구분해 관찰한다. 조기 종료율이 5%를 넘거나 마지막 발화부터 실제 답 첫 소리까지 p95가 5초를 넘으면 실시간 음성 API로 전환한다. 시간벌기 문구는 제외한다. 측정이 부족하면 미확인으로 남긴다. 전환 전 음성 전송에 대한 새 동의를 받는다.
4. 시험 글방에서 긴 작업이 시작된 것을 확인한 뒤 별도로 기동한 음성 Node 프로세스만 강제 종료한다. 서버 재시작 없이 기존 글 턴이 한 번 끝나는지, 다음 글 요청이 처리되는지 확인한다. 재기동 때 미확인 게시가 다시 전달되지 않고 이전 승인으로 작업이 실행되지 않아야 한다. 주인 퇴장과 시간 한도에서도 글 처리와 미결정 종료를 확인한다. 이 절차는 실제 Discord·서버에 대한 별도 실기다.
