export const title = "Project lane: one detached session through quota and recovery";
const labels = {
  CheckingCI: "Check required CI",
  CiPassed: "Required CI passed",
  CiFailed: "CI failed",
  MainWait: "Wait for main to recover",
  Implement: "Return to implementation",
  Reserved: "Run reserved",
  Ready: "Resource held, account check",
  Running: "One detached turn running",
  Unknown: "Host unknown, ownership kept",
  Deferred: "Resource released, same session waits",
  Review: "Exit recorded, validate result",
  Stopping: "Cancellation awaits proof",
  Fallback: "No account left, another candidate may run",
  Passed: "Result submitted",
  Failed: "Quota counted as failure (mutant)",
  Errored: "Execution error",
  Cancelled: "Cancellation confirmed",
};
const actions = {
  CiFail: "observe CI failure and current main status",
  CiPass: "required check passes",
  CiRetry: "retry once through the configured owner",
  CiMainWait: "same tests failing on main",
  CiReturn: "send failure to implementation",
  Acquire: "reserve resource",
  NoAccount: "no eligible account",
  NoSeat: "no host space",
  Launch: "launch or resume on same session",
  ChangeTarget: "a file of the target changes",
  RefuseChanged: "review target changed, no result",
  RepeatPoll: "poll existing lock",
  LostContact: "host stops answering",
  RecoverContact: "observe owner again",
  QuotaExit: "quota exit, block account",
  QuotaReset: "account reset",
  ProcessExit: "process exits, or lingers after its submission",
  Orphan: "session vanished without a signal",
  ValidReport: "valid result",
  InvalidReport: "invalid result",
  FinishAssigned: "finish the assigned work without launching another turn",
  FinishSettled: "finishing with no live turn",
  Cancel: "cancel requested",
  StopExit: "lock proves process has stopped",
};
export const state = ({lane}) => labels[lane.phase];
export const group = ({lane}) => ["Reserved", "Ready", "Deferred", "MainWait"].includes(lane.phase)
  ? "Waiting" : ["Running", "Unknown", "Review", "Stopping", "CheckingCI", "CiFailed"].includes(lane.phase) ? "Active" : "Settled";
export const colors = {Waiting:"blue", Active:"tan", Settled:"teal"};
export const step = (action) => actions[action] ?? action;
