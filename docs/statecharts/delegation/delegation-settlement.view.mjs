export const title = "Delegation: exact stop and one settlement card";
export const state = (v) => {
  if (v.phase === "settled") return v.cards > 0 ? "Result queued" : "Result recorded";
  if (v.phase === "accepted") return v.probe === "waiting" ? "Stop waiting input" : "Waiting";
  if (v.expected !== 0) return v.expected === v.execution ? "Execution verified" : "Execution replaced";
  if (v.probe === "missed") return "Queue missed; read once more";
  return v.probe === "waiting" ? "Execution claimed while stopping" : "Running";
};
export const step = (action) => ({
  ObserveWaiting: "request stop for the input",
  Start: "worker claims input",
  CancelWaiting: "drop only the matching input",
  QueueMiss: "input already left the queue",
  RefreshFence: "verify current execution",
  Rotate: "another execution takes over",
  CancelExecution: "stop only the matching execution",
  Finish: "record terminal outcome",
  Publish: "queue the sole server card",
  CheckDeadline: "schedule one reminder",
})[action] ?? action;
