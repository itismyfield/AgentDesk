export const title = "방식 전환 중에 받은 두 글"
export function state(v) {
    if (Object.keys(v.joined).length) return "이전 답변에 합류"
    if (v.phase === "checking" || v.phase === "opening")
        return (v.phase === "checking" ? "명령 확인" : "새 방식 열기 또는 판정 보류") + (v.arrived ? " · 입력 대기" : "")
    const mode = v.phase === "new" ? "새 방식" : "이전 방식"
    if (v.handed) return mode + " 전달"
    if (v.running) return mode + " 실행"
    if (Object.keys(v.finished).length === 2) return mode + " 두 답 완료"
    return mode + " 다음 글 대기"
}
export function step(action, from, to) {
    if (action === "Resolve") {
        if (from.phase === "checking") return "명령 거절"
        return to.phase === "new" ? "열기 성공 및 모드 확정" : "미개설 확인 및 전환 취소"
    }
    return { Accept: "글 도착", Switch: "전환 시작", Handoff: "맨 앞 글 전달", Start: "실행 시작", Finish: "답변 완료", Done: "종료" }[action]
}
