export const title = "끝난 답 뒤 괄호 밖 꼬리와 늦게 도착하는 여는 레코드";
export const state = ({ r }) => {
  if (r.pasteOnOpen) return "열린 턴 위에 Idle 붙여넣기";
  if (r.idleVerified && r.openerVisible && !r.continuationComplete)
    return "Idle 증명 뒤 여는 레코드 도착, 재검증 전";
  return ({
    "before-tail": "끝답변 end_turn 기록",
    tail: r.openerVisible ? "꼬리 뒤 새 턴이 열림" : "끝답변 뒤 괄호 밖 꼬리 기록",
    queued: "같은 owner front의 입력 도착",
    "busy-ready": "열린 턴의 기존 Busy 프레임 경로",
    held: r.verdict === "Keep" ? "재관측 Unknown, Keep" : "Idle 제출 거절, watch 보존",
    woken: "공유 probe Ready, owner 깨움",
    "idle-driver": "idle driver가 증명을 기다림",
    "driver-held": r.rewoken ? "driver 보류, 경계 wake를 이미 씀" : "driver 보류, 증명만 보는 watch",
    "idle-ready": "Idle 제출 준비, 첫 키 전 재검증 대기",
    done: r.explainedEnd ? "재전송 안내로 종결" : r.idlePastes ? "Idle 입력 한 번 전달" : "기존 Busy 프레임 한 번 전달",
  })[r.phase];
};
export const step = (action) => ({
  AppendNeutralTail: "끝답변 뒤 꼬리 레코드 기록",
  TailOpener: "예고 없는 여는 레코드 도착",
  ContinuationFinishes: "그 턴의 새 완료 기록",
  TurnEnds: "단단한 끝 기록",
  TurnSpeaks: "열린 턴의 첫 대화 기록",
  UnprovenEntry: "미증명 Idle로 진입",
  StartEntry: "합류하지 않는 시작의 진입",
  StartWatch: "합류하지 않는 시작의 대기",
  DriverProves: "driver가 증명을 얻음",
  DriverRefuses: "증명 없음, driver 보류",
  DriverRetains: "움직임 없음, 재전송 안내",
  DriverWatch: "증명만 다시 봄",
  BoundaryWake: "턴 경계·새 입력의 wake",
  OwnerInput: "owner 입력 도착",
  CheckAdmits: "현재 source와 턴 재독",
  HeldWatch: "같은 probe로 Keep 또는 Wake",
  OwnerRetry: "같은 owner 재개",
  IdlePaste: "첫 키 전 재검증 후 Idle 붙여넣기",
  BusyFrame: "기존 Busy 프레임 전달",
  RevalidateIdle: "그 사이 열린 턴을 첫 키 전에 거절",
  RevalidateBusy: "그 사이 변한 source를 첫 키 전에 거절",
  Done: "완료",
}[action] ?? action);
