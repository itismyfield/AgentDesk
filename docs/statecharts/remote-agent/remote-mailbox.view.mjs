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
export const state = (v) => !v.partCount ? labels[v.phase]
  : v.inFlightPart ? "Awaiting receipt or history"
  : v.confirmedPrefix.length === v.partCount ? "All parts confirmed" : "Ready for next part";
export const group = (v) => v.partCount ? "Delivery" : ["registered","sending"].includes(v.phase) ? "Handoff"
  : ["progress","accepted"].includes(v.phase) ? "Awaiting" : "Settled";
export const colors = {Handoff:"blue",Awaiting:"tan",Settled:"teal",Delivery:"blue"};
const actions = {
  Reserve: "reserve whole publication",
  QueueAnswer: "original destination",
  BeginPart: "persist attempt",
  Receipt: "confirm next receipt",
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
