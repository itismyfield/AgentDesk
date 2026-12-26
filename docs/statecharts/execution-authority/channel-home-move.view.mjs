export const title = "채널 실행 노드와 첫 답";

export const state = ({ pc, oldGate, replies }) => {
  switch (pc) {
    case "select": return "실행 노드 선택";
    case "invalid": return "비선호 agy 설정 차단";
    case "default": return "미지정 · 선호 gateway";
    case "channel": return "채널 우선";
    case "agent": return "에이전트 우선";
    case "parent": return "부모 설정 상속";
    case "held": return "전환 중 · 입력 보류";
    case "spawned": return "워커가 가져간 미시작 입력";
    case "started": return "현재 세대에서 실행 시작";
    case "retired": return oldGate === "closed" ? "옛 노드 차단" : "옛 권한 잔존";
    case "install": return "새 세대 인수";
    case "admitted": return "현재 세션에 입력 허용";
    case "answered": return replies.length > 1 ? "두 답" : "첫 답";
    case "refused": return "입력 거절";
    default: return pc;
  }
};

export const step = action => ({
  Resolve: "설정 판정",
  NextMessage: "다음 메시지",
  Retire: "옛 실행 권한 회수",
  Transfer: "세대 증가",
  Install: "새 세션 연결",
  Start: "현재 소유자가 한 번만 시작",
  FirstPost: "본문 게시",
  Refuse: "실행 주체 없음",
})[action] ?? action;
