export const title = "P 재시작 뒤 클러스터 리더 반환";

export function state(v) {
  if (v.holder === "P") return v.boot === 1 ? "P가 리더" : "복귀한 P가 리더";
  if (v.holder === "free") {
    if (!v.up) return "P 종료 · 대행 가능";
    return v.boot === 1 ? "첫 획득 대기" : "반환 완료 · A와 B는 획득 자제";
  }
  if (v.phase === "drain") {
    if (v.unit.A === "hook") return "A가 잔존 훅 종료 대기";
    if (v.unit.A === "work") return "A가 진행 중 작업 종료 대기";
    return "A의 작업과 훅 종료";
  }
  if (!v.up) return v.unit.A === "work" ? "A가 작업 수행" : "A가 대행 리더";
  if (v.samples === 1) return "A가 첫 표본 확인";
  return v.row.waiting ? "복귀한 P가 대기 광고" : "P 재부팅";
}

const arrival = {
  "P가 리더": "P가 lock 획득",
  "P 종료 · 대행 가능": "프로세스 종료로 세션 해제",
  "A가 대행 리더": "A의 다음 획득 시도 성공",
  "A가 작업 수행": "A가 새 단위 시작",
  "P 재부팅": "P가 같은 ID로 재시작",
  "복귀한 P가 대기 광고": "P의 획득 시도가 경합으로 끝남",
  "A가 첫 표본 확인": "A가 신선한 대기 행을 읽음",
  "A가 진행 중 작업 종료 대기": "같은 부팅의 전진 표본 확인 후 입장 닫음",
  "A가 잔존 훅 종료 대기": "호출자가 시간 초과로 돌아옴",
  "A의 작업과 훅 종료": "마지막 단위 종료",
  "반환 완료 · A와 B는 획득 자제": "P의 대기 행 재확인 후 unlock",
  "복귀한 P가 리더": "P가 다음 tick에 획득",
};

export const step = (_action, _from, to) => arrival[state(to)];
