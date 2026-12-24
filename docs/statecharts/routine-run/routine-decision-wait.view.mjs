export const title = "루틴의 결정 대기";
const runs = {running:"실행 중", failed:"질문 없이 실패", paused:"결정 대기", succeeded:"선택으로 종결", rejected:"거절로 종결", expired:"만료로 종결"};
const screens = {running:"실행 중", waiting:"화면 요청 대기", linked:"링크 결합", ready:"재개 준비", resuming:"같은 실행 선점", finished:"종결", interrupted:"중단", expired:"만료", decision_wait:"결정 대기"};
export const state = ({s}) => s.phase ? screens[s.phase] : runs[s.run];
const steps = {Ask:"요청 저장과 멈춤", AskLate:"멈춘 뒤 요청 저장", Refuse:"요청 없이 실패", Choose:"운영자 선택", Due:"기한 경과", Read:"답 확인", Settle:"대기 종결", ManualResume:"운영자 수동 재개", StartTick:"답을 받은 실행", EndTick:"실행 종료", Crash:"재시작", AskScreen:"화면 요청 저장과 멈춤", BindScreen:"화면 링크 결합", ClaimViewer:"첫 기기 귀속", ReadScreen:"완료 요청 읽기", CompleteScreen:"완료 확정", RejectDuplicate:"중복 거절", RejectOldGeneration:"옛 세대 거절", ExpireLink:"링크 기한 경과", ExpireRoutine:"루틴 기한 경과", ExpireScreen:"대기 만료", Restart:"재시작", RecoverWaiting:"대기 정산", RecoverReady:"준비된 실행 복구", ReRequest:"미결합 화면 링크 발급", ResumeClaim:"같은 실행 재개 선점", ResumeTick:"화면 결과로 스크립트 계속", FinishScreenRun:"실행 끝", RecoverInterrupted:"중단으로 정산", AskDecision:"결정 요청", FinishDecision:"결정 종결", CompleteGeneral:"일반 사용자 입력 전달"};
export const step = action => Object.hasOwn(steps, action) ? steps[action] : action;
export const group = ({s}) => s.phase ?? s.run;
export const colors = {running:"blue", paused:"orange", succeeded:"teal", rejected:"teal", expired:"teal", failed:"teal", waiting:"orange", linked:"orange", ready:"orange", resuming:"blue", finished:"teal", interrupted:"teal", decision_wait:"orange"};
