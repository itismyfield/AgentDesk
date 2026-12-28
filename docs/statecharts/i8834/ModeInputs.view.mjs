export const title = "방식 전환 중과 거절 뒤 받은 두 글"
export function state(v) {
    const pending = Object.keys(v.queued).length
    const joined = Object.keys(v.joined).length
    if (v.phase === "checking" || v.phase === "opening")
        return (v.phase === "checking" ? "명령 확인" : "새 방식 열기") + (pending ? " · 입력 대기" : "")
    const mode = v.phase === "new" ? "새 방식" : "이전 방식"
    if (v.oldBusy)
        return "이전 답변 진행" + (joined ? (joined === 2 ? " · 두 글 합류" : " · 한 글 합류") : "") + (pending ? (pending === 2 ? " · 두 글 대기" : " · 앞 글 대기") : "")
    if (v.handed) return mode + " 전달"
    if (v.running) return mode + " 실행"
    if (Object.keys(v.finished).length === 2) return mode + " 두 답 완료"
    return mode + " 다음 글 대기"
}
export function step(action, from, to) {
    const accept = Object.keys(to.joined).length > Object.keys(from.joined).length ? "새 글 합류" : "글 대기"
    return { Accept: accept, UnreadableQueue: "대기열 판독 실패 · 글 대기", Switch: "전환 시작", Resolve: to.phase === "new" ? "성공" : "거절 또는 열기 실패", OldEnds: "이전 답변 완료", Handoff: "맨 앞 글 전달", Start: "실행 시작", Finish: "답변 완료", Done: "종료" }[action]
}
