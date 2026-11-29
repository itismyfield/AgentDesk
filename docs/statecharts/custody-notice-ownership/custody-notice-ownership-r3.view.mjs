export const title = "입력 미전달 공지 r3: standby 소유 노드도 부모 채널 정책으로 발송 runtime을 고른다";
const at = (o, k) => o[k] ?? o[String(k)];
const who = (lease) => ({ Amain: "A leader loop", Aown: "A 소유 drain", Bmain: "B leader loop", Bown: "B 소유 drain" }[lease] ?? lease);
const row = (v, n) => {
  const st = at(v.st, n), own = at(v.own, n), lease = at(v.lease, n), fenced = at(v.fenced, n);
  if (st === "none") return "행 없음";
  if (st === "pending") return own === "A" ? "대기(소유 A)" : "대기(미확정)";
  if (st === "processing") return lease === "stale" ? "잡힘(lease 만료)" : `${who(lease)}가 잡음${fenced ? "·fence 통과" : ""}`;
  if (st === "held") return own === "A" ? "보류(소유 A)" : "보류(미확정)";
  return { sent: "발송됨", cancelled: "취소됨", failed: "실패(retry 소진)", deleted: "GC 종결" }[st] ?? st;
};
export const state = (v) => {
  const parts = [];
  for (const n of [1, 2, 3]) if (at(v.st, n) !== undefined) parts.push(`공지${n} ${row(v, n)}`);
  parts.push(`일반 ${v.gst === "sent" ? "발송됨" : v.gst === "processing" ? "잡힘" : "대기"}`);
  parts.push(`leader ${v.leader}`, v.aGateway ? "A gateway" : "A standby");
  return parts.join(" · ");
};
export const group = (v) => (v.upA ? (v.aged ? "기한 지남" : "A 살아 있음") : "A 내려감");
export const colors = { "A 살아 있음": "blue", "A 내려감": "tan", "기한 지남": "orange" };
export const step = (action) => ({
  BootA: "A 부팅 pass 판정(enqueue·Keep·Cancel)", Claim: "loop가 id 순 배치를 잡음",
  Fence: "발송 직전 판정", Post: "fence 통과 행 POST", PostFail: "채널 runtime 선택 실패(503) → retry 또는 failed", GC: "leader GC가 기한 지난 행 종결",
  Tick: "할 일 없는 채 7일 경과", Delivered: "입력이 다른 시도로 전달됨",
  CrashA: "A 내려감", StartA: "A 같은 키로 재기동", RestartB: "B 재기동", LeaderMove: "leader 바뀜",
}[action] ?? action);
