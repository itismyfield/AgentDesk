export const title = "A queued Claude input completes across !clear";
export const state = (v) => {
  const effect = v.checks.old === 1 ? "A has ✅" : "A has ⏳";
  const next = v.row === "next" ? "new session running" :
    v.row === "empty" ? "new session can open" : "old row still present";
  if (!v.cleared) {
    return v.proof === "none" ? effect : `${effect}, terminal evidence seen`;
  }
  if (v.ack) return `${effect}, cleanup acknowledged, ${next}`;
  if (v.retained) {
    const duty = v.terminal === "none" ? "old result unresolved" : "exact result recovered";
    return `${effect}, ${duty}, ${next}`;
  }
  return `${effect}, ${next}`;
};
export const step = (action) => ({
  AcquireProof: "terminal evidence arrives",
  Clear: "!clear commits",
  DetachAfterCustody: "detach the old inflight row",
  StartSuccessor: "next input starts",
  Restart: "restart keeps old duty",
  ResolveRetained: "recover exact native outcome",
  RecordBeforeRetire: "old ⏳ removed, ✅ added",
  RetireBeforeSettlement: "clear discards the old duty",
  Finish: "cleanup acknowledged",
})[action] ?? action;
