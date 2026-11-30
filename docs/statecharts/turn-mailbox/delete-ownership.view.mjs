export const title = "Common Discord cleanup: delete a bot message only when no owner names it";
const owners = (v) => Object.keys(v.own).filter((m) => v.own[m]);
const failing = (v) => Object.keys(v.fail).filter((m) => v.fail[m]);
const where = (pc) => ({ idle: "waiting", head: "checking terminal, start and abort records",
  if: "checking the turn row", tail: "checking queue cards, anchors and notices", done: "finished" })[pc];
export const state = (v) => {
  const label = v.deleted
    ? (owners(v).length ? "Deleted while an owner still names it" : "Deleted with no owner left")
    : (owners(v).length ? "Owned" : "Unowned") + (failing(v).length ? ", a record unreadable" : "");
  return {
    Message: label,
    "Startup reclaim": v.booted ? where(v.pc.E1) : "before restart",
    "Orphan retry": v.record ? where(v.pc.E2) : "record cleared",
  };
};
export const group = (v) => (v.deleted ? (owners(v).length ? "Lost" : "Settled") : "Open");
export const colors = { Lost: "pink", Settled: "teal", Open: "blue" };
const steps = {
  Restart: "AgentDesk restarts",
  E1Plan: "startup reclaim picks the message from the channel page",
  E2Snap: "orphan retry reads the turn row",
  CheckHead: "the last check reads terminal, start and abort records",
  CheckIf: "the last check reads the turn row",
  CheckTail: "the last check reads queue cards, anchors and notices",
  GateRelease: "the queue releases its card",
  Publish: "a new owner takes the message over",
  Release: "an owner lets go",
  BreakRead: "a record becomes unreadable",
  MendRead: "the record is readable again",
  Done: null,
};
export const step = (action) => (action in steps ? steps[action] : action);
