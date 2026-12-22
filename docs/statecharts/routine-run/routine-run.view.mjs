export const title = "루틴 조건 확인과 턴 시작";
const phases = {due:"실행 예정", claimed:"실행권 확보", ready:"대상 준비", submitted:"턴 시작 요청", admitted:"턴 수락", terminal:"종결"};
const terminal = {input_enqueued:"턴 수락 기록", script:"스크립트 종결", failed:"실패", interrupted:"중단", paused:"일시정지", skipped:"건너뜀", expired:"만료"};
export const state = ({s}) => s.closed === "expired" ? terminal.expired : s.closed === "completed" ? "일회 실행 완료" : s.phase === "terminal" ? terminal[s.outcome[s.run]] : phases[s.phase];
const steps = {Advance:null, Claim:"실행권 확보", SkipCheck:"확인 창 제한", Check:"조건 확인", Rollback:"요청 없이 종결", PostPromptOk:"알림 게시", PostPromptFailed:"알림 실패, 계속 진행", SubmitTurn:"턴 제출", AdmitTurn:"턴 수락", AdmitTurnRefused:"턴 거절", RecoverInterrupted:"실행 중단", Expire:"만료", CommitTurnStarted:"턴 수락과 체크포인트 기록", NextRun:"다음 실행", ReplayOrigin:"같은 입력 출처 재요청"};
export const step = action => Object.hasOwn(steps, action) ? steps[action] : action;
export const group = ({s}) => s.phase;
export const colors = {due:"blue", claimed:"blue", ready:"orange", submitted:"orange", admitted:"orange", terminal:"teal"};
