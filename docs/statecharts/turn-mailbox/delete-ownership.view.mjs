export const title = "Common Discord cleanup: delete a bot message only when no owner names it";
const owners = (v) => Object.keys(v.own).filter((m) => v.own[m]);
const failing = (v) => Object.keys(v.fail).filter((m) => v.fail[m]);
const where = ["waiting for the next drain", "reading the pending start", "reading the queue card in memory",
  "reading the queue card on disk", "reading the bound notice"];
export const state = (v) => {
  const label = v.deleted
    ? (owners(v).length ? "Deleted while an owner still names it" : "Deleted with no owner left")
    : (owners(v).length ? "Owned" : "Unowned") + (failing(v).length ? ", a record unreadable" : "");
  return {
    Message: label,
    "Orphan retry": v.record ? where[v.pc] : "record cleared",
  };
};
export const group = (v) => (v.deleted ? (owners(v).length ? "Lost" : "Settled") : "Open");
export const colors = { Lost: "pink", Settled: "teal", Open: "blue" };
const steps = {
  Restart: "AgentDesk restarts",
  Visit: "orphan retry takes up the message",
  Check: "the last check reads the next owner record",
  GateRelease: "the queue releases its card",
  Publish: "the queue card is saved to disk",
  Release: "an owner lets go",
  BreakRead: "a record becomes unreadable",
  MendRead: "the record is readable again",
  Done: null,
};
export const step = (action) => (action in steps ? steps[action] : action);
