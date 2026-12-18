export const title = "루틴 조건 확인과 입력 적재";
const phases = {due:"실행 예정", claimed:"실행권 확보", ready:"입력 준비", terminal:"종결"};
const terminal = {input_enqueued:"Announce 입력 적재", script:"스크립트 종결", failed:"실패", interrupted:"중단", paused:"일시정지", skipped:"건너뜀"};
export const state = ({s}) => s.phase === "terminal" ? terminal[s.outcome[s.run]] : phases[s.phase];
const steps = {Advance:null, Claim:"실행권 확보", SkipCheck:"확인 창 제한", Check:"조건 확인", Rollback:"입력 없이 종결", CommitAnnounce:"입력과 체크포인트를 함께 저장", NextRun:"다음 실행", SplitEnqueue:"종결 없이 입력만 적재", Resend:"같은 입력 다시 적재"};
export const step = action => Object.hasOwn(steps, action) ? steps[action] : action;
export const group = ({s}) => s.phase;
export const colors = {due:"blue", claimed:"blue", ready:"orange", terminal:"teal"};
