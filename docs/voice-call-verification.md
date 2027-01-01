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
| 동시 예약·재시작·월 변경, 429, 시간 만료 | 한도 집행과 종료 안내, 실제 생성과 429 분리 | `voice_budget_shared`, `voice_google_speech_contract`, `voice_limits_end_the_call` |
| 답 도중의 맞장구·기침·옆 사람 말, 답이 들리기 전의 새 질문, 결정 대기 중 대화 | 앞 답을 멈춘 자리부터 잇고 질문마다 답, 새 일도 받음 | `voice_reply_survives_a_murmur_a_cough_and_side_talk_and_resumes_where_it_paused`, `voice_question_before_the_reply_is_heard_keeps_both_answers_in_order`, `voice_waiting_decision_holds_back_neither_talk_nor_the_next_request_and_spoken_approval_creates_nothing` |
| 합성 첫 조각·뒤 조각 거절, 글 게시 실패, 이미 글방에 있는 결과 | 답 하나에 합성 요청 두 번 이하, 글 한 번 이하, 글이 나간 때만 남겼다고 말함 | `voice_rejected_synthesis_leaves_the_whole_answer_in_the_room_once_and_is_never_requested_again`, `voice_rejected_result_that_is_already_in_the_room_is_not_posted_again` |
| 질문 직후와 다음 답을 듣는 중에 한 짧은 말 | 질문과 겹친 답은 전달하고 평서문 중의 맞장구 뒤에는 그 지점부터 재개 | `voice_short_answer_over_the_end_of_a_question_is_heard`, `voice_short_answer_over_the_end_of_a_question_is_answered`, `voice_murmur_after_an_answered_question_keeps_the_next_reply` |
| 중간 입장, 정상 퇴장, 재연결 | 먼저 말하지 않음, 정상 종료 실패 0, 전사 작업자 장애 때 중지 | `voice_joining_and_a_later_arrival_say_nothing_aloud`, `voice_normal_departure_is_clean_and_rejoin_checks_the_workers` |
| 글 생성 응답 유실·편집 실패·삭제 제한 | 새 글 중복 없이 복구, 마지막 편집 한 번 재시도, 만료 글 삭제와 입장 분리 | `voice_chat_recovers_one_lost_creation_and_the_last_edit`, `voice_chat_retries_the_final_patch_at_shutdown`, `voice_expired_post_delete_limit_does_not_delay_the_next_call` |
| 끝인사, 질문 뒤 진행 안내 | 진행 뒤에도 마지막 질문을 기억하고 끝인사를 한 번 들려줌 | `voice_question_survives_progress_in_the_shared_record`, `voice_limits_end_the_call` |
| 시간벌기 문구 | 말끝에서 4초가 지나도 답 글이 없을 때만 하나, 멈춤 요청에는 없음, 묶음을 다 돌 때까지 되풀이하지 않음 | `voice_waiting_phrase_plays_once_only_after_four_silent_seconds_and_goes_round_its_whole_group`, `voice_ready_answer_is_not_held_back_by_a_waiting_phrase` |
| 말끝 확인 중에 미리 만든 답 | 말끝이 애매해도 확정되면 바로 들려줌, 말이 이어지면 앞 답은 소리·글로 나가지 않고 이어진 말에 한 번 답함 | `voice_answer_is_heard_within_three_seconds_even_when_the_ending_is_unsure`, `voice_speculative_classification_cannot_dispatch_after_continuation_or_lost_authority` |
| 끼어들기 | 맞장구 뒤 다시 끊겨도 송신한 문장을 순서대로 채팅과 다음 분류·답에 반영 | `voice_interrupted_reply_reaches_chat_and_the_next_question_in_spoken_order` |
| 여러 문장이 든 합성 묶음 | 조각을 합쳐 송신 비율로 추정한 문장까지 기록하고 전체 길이를 모르면 첫 문장만 기록 | `an interrupted clip keeps every sentence already sent`, `streamed text is acknowledged only after all audio and the final marker are sent` |
| 첫 질문과 작업 접수 | 첫 비대상·맞장구에도 답함, 접수는 수신을 확인한 뒤 한 번 | `voice_first_owner_question_gets_answered`, `voice_handoff_is_claimed_only_after_the_receipt` |
| 음성방 채팅과 30일 만료 | 게시 권한 없으면 입장 중지, 같은 글 편집, 2,000자를 넘으면 이어 쓰고 만료 글 삭제 | `voice_room_requires_consent_and_publish_authority_before_listening`, `voice_room_edits_one_post_through_bursts_and_reconnect`, `voice_transcript_expires` |
| 끊긴 답과 작업 인용 | 끊긴 문장과 중단 표시 보존, 미송신한 답·모호한 발화 제외, 승인 본문 유지 | `voice_interrupted_reply_keeps_the_started_sentence_on_departure`, `voice_handoff_quotes_recent_call_and_preserves_the_approved_request` |
| 맡긴 일의 기억 | 끝난 일도 결과와 함께 남기고 물으면 장부로 답함 | `voice_call_remembers_what_it_started_from_handoff_to_the_question_after_the_result` |
| 이름을 부른 요청 | 그 에이전트에게만 보내고, 후보가 둘이거나 없으면 되묻고 보내지 않음 | `voice_named_agent_gets_the_request_and_its_progress_and_result_come_back_to_the_ledger`, `voice_unclear_agent_name_is_asked_once_and_nothing_is_sent_until_it_is_resolved` |
| 이름 없는 요청 | 담당의 확률이 0.6을 넘을 때만 보내고 나머지는 연결된 에이전트가 직접 함, 비서 목록에 없는 에이전트에는 보내지 않음 | `voice_nameless_request_goes_to_a_sure_specialist_and_otherwise_stays_with_the_bound_agent` |
| 삭제·결제·외부 발송·공개 | “응, 알겠어.”를 먼저 말하고 판정이 온 뒤 결정 글만 올림, 넷이 아니거나 애매하면 맡김. 10초 안에 답이 없으면 조사 요청만 맡기고 나머지는 결정 글. 기다리는 동안 취소할 수 있음. 통화가 끝난 뒤 맡겨도 되면 한 번 맡기고, 결정 글이 필요하면 올리지 않고 보내지 않았다는 카드를 남김 | `voice_grave_request_goes_to_a_decision_post_and_is_not_handed_over`, `voice_request_is_acknowledged_at_once_and_handed_over_once_after_a_slow_verdict`, `voice_request_without_a_verdict_is_handed_over_only_when_it_is_surely_an_inquiry`, `voice_cancel_reaches_a_request_that_still_waits_for_its_verdict`, `voice_request_waiting_for_its_verdict_when_the_call_ends_is_settled_exactly_once` |
| 음성방 채팅의 기록 | 말한 사람은 Discord 표시 이름, 답은 인용, 맡긴 일·결과·결정 글은 굵은 줄, 맞장구와 기다림 문구는 뺌 | `voice_chat_record_sets_the_speaker_the_reply_and_the_entrusted_work_apart`, `voice_owner_is_called_by_the_name_discord_gives` |
| 적어 달라는 부탁 | 맡겨진 때만 맡겼다고 말함 | `voice_note_request_is_claimed_only_when_an_agent_took_it` |
| 이어 말해서 쓸모없어진 전사 | 시작하지 않은 것은 버림 | `voice_superseded_transcription_is_dropped_before_it_starts` |
| 결과 읽기 | 기호를 빼고 누구의 추정인지 말함 | `voice_result_is_read_without_marks_and_says_whose_guess_it_is` |
| 위임 거절·무응답 | 맡겼다고 말하지 않음 | `voice_refused_or_unanswered_handoff_is_never_claimed` |
| 통화가 끝난 뒤 온 결과 | 재시작해도 음성방에 카드 한 번 | `voice_result_after_the_call_becomes_one_card_in_the_voice_room` |
| 합성 비용 | 월 100만 자까지 0원, 그 뒤 글자 단가 | `voice_speech_cost_counts_characters_and_is_free_up_to_a_million_a_month` |

## 맥미니 실기

1. 승인된 시험 인스턴스에서만 진행한다. README의 왕복 10회를 먼저 확인하고 실패하면 중단한다. 동일한 100개 이상의 한국어 표본으로 README의 `bench.listen`과 `--queue`를 반복한다. 5분 녹음 뒤 대기 증가량과 성공·실패·중단 중 전사 라이브러리의 파일 생성을 관찰한다. 원음이 파일에 기록되면 중단한다.
2. 누계와 승인을 확인한 뒤에만 `VOICE_MODE=experiment`로 `node src/main.ts phrases`를 한 번 실행한다. 37개가 준비되고 미준비 수가 0이면 `node bench/playback.ts --mix <비공개폴더>/voice-check.wav`를 실행한다. 안내·시간벌기·끝인사를 이어 듣는다. 목소리가 한 사람인지는 같은 문장을 되풀이해 만든 소리의 높이와 화자 비교로 판정한다. 시험 통화는 `npm start`로 실행한다. 종료 보고의 생각 토큰, 429, 사용량 기준 비용과 공급자 청구를 대조한다. 누적 10달러에 닿으면 즉시 중단하고 보고한다. 답 모델과 생각량은 먼저 지연을 확인한 뒤 결정한다.
   입장 직전·도중 질문, 재연결, 작업을 맡기는 대화를 확인한다. 채팅에서 실제 순서, 끊긴 문구, 앞 대화와 이어진 글을 대조한다. 누락·중복·다른 화자 노출은 없어야 한다. 종료 시 `timing`의 다섯 수치와 무응답 사유를 확인한다. 작업 접수와 실제 답의 지연을 구분한다. 종료 보고의 `connection`에서 판본, 세대별 DAVE 값, 재연결 시도 수를 적는다. `dave`는 첫 송신 때 보낸 쪽의 상태이므로, 왕복 성공은 답을 실제로 들었는지와 함께 판정한다. null은 “모름”이지 통과가 아니다.
3. 이어폰과 스피커에서 머뭇거림·맞장구·기침·짧은 멈춤을 포함한 같은 발화 40건 이상으로 오인 중단과 끼어들기 후 재생 위치를 확인한다. 최초 글자, 말끝 판정, 합성, 실제 청취 시점을 구분해 관찰한다. 조기 종료율이 5%를 넘거나 마지막 발화부터 실제 답 첫 소리까지 p95가 5초를 넘으면 실시간 음성 API로 전환한다. 통화마다 바로 답할 물음의 말끝부터 실제 답 첫 소리까지만 재며 시간벌기·접수 말은 빼고 맡긴 일·맞장구·비대상·말만 멈춤의 제외 건수는 따로 적는다. 늦은 답도 포함하고 못 낸 답은 가장 느린 순위로 분모에 남겨 사유별로 센다. 실제 답을 들은 물음이 5건 이상이고 가운데값이 들은 답에 속하며 3초 이하여야 통과다. 표본 부족은 판정 불가이고 가운데 순위가 미청취이면 통과하지 못한다. 이 가운데값 기준은 위 p95 전환 기준과 별개다. 전환 전 음성 전송에 대한 새 동의를 받는다.
4. 시험 글방에서 긴 작업이 시작된 것을 확인한 뒤 별도로 기동한 음성 Node 프로세스만 강제 종료한다. 서버 재시작 없이 기존 글 턴이 한 번 끝나는지, 다음 글 요청이 처리되는지 확인한다. 재기동 때 미확인 게시가 다시 전달되지 않고 이전 승인으로 작업이 실행되지 않아야 한다. 주인 퇴장과 시간 한도에서도 글 처리와 미결정 종료를 확인한다. 이 절차는 실제 Discord·서버에 대한 별도 실기다.
