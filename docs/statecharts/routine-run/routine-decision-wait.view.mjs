export const title = "루틴의 결정 대기";
const runs = {running:"실행 중", failed:"질문 없이 실패", paused:"결정 대기", succeeded:"선택으로 종결", rejected:"거절로 종결", expired:"만료로 종결"};
export const state = ({s}) => runs[s.run];
const steps = {Ask:"요청 저장과 멈춤", AskLate:"멈춘 뒤 요청 저장", Refuse:"요청 없이 실패", Choose:"운영자 선택", Due:"기한 경과", Read:"답 확인", Settle:"대기 종결", ManualResume:"운영자 수동 재개", StartTick:"답을 받은 실행", EndTick:"실행 종료", Crash:"재시작"};
export const step = action => Object.hasOwn(steps, action) ? steps[action] : action;
export const group = ({s}) => s.run;
export const colors = {running:"blue", paused:"orange", succeeded:"teal", rejected:"teal", expired:"teal", failed:"teal"};
