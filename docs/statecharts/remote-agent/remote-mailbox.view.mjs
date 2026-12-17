export const title = "Remote mailbox: one handoff, one durable result";
const labels = {
  registered: "Waiting for the home node",
  sending: "Handoff fenced against retries",
  accepted: "Mailbox accepted",
  progress: "Progress recorded",
  registration_failed: "Rejected, notice queued",
  delivery_unknown: "Unknown, notice queued",
  timed_out: "Expired, notice queued",
  final: "Final answer queued",
};
export const state = (v) => labels[v.phase];
export const group = (v) => ["registered","sending"].includes(v.phase) ? "Handoff"
  : ["progress","accepted"].includes(v.phase) ? "Awaiting" : "Settled";
export const colors = {Handoff:"blue",Awaiting:"tan",Settled:"teal"};
const actions = {
  Claim: "home reserves the only attempt",
  Accepted: "HTTP success",
  Rejected: "definite registration failure",
  Unknown: "uncertain outcome or lost worker",
  Progress: "new progress or replay",
  Final: "first final",
  Duplicate: "repeated final ignored",
  Timeout: "deadline",
};
export const step = (action, from, to) => action === "Resolve"
  ? (to.phase === "timed_out" ? actions.Timeout : actions.Unknown) : actions[action] ?? action;
