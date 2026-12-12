export const title = "A standby node briefly holds the gateway: what it queues and what it leaves";
const standby = {
  standby: "standby node waits",
  prov: "standby node holds the gateway for now",
  settled: "standby node took over for good",
};
const queued = (v) => {
  const q = Object.values(v.nQ);
  if (q.includes("mem")) return "an input is in its queue";
  if (q.includes("disk")) return "an input is left on its disk";
  return "its queue is empty";
};
const main = {
  serving: "main node serves",
  down: "main node restarts",
  booting: "main node boots",
  waiting: "main node asks for the gateway",
  refused: "main node is up but its provider refused to start",
  dead: "main node is gone",
};
export const state = (v) =>
  `${standby[v.nRt]}${v.nLost ? " (lock lost)" : ""}; ${queued(v)}; ${main[v.pRt]}`;
export const group = (v) =>
  v.bDup || v.bRerun ? "Ran twice"
    : v.bDrop || v.lr === "blocked" ? "Dropped or blocked"
    : v.bRequeue || v.bResidue ? "Queued again or left behind" : "Clean";
export const colors = { "Ran twice": "pink", "Dropped or blocked": "orange", "Queued again or left behind": "yellow", Clean: "teal" };
const steps = {
  PRestart: "the main node restarts",
  PDie: "the main node goes down for good",
  PUp: "the main node process comes back",
  PAdvertise: "the main node asks for the gateway",
  PRefuse: "the main node's provider refuses to start",
  PAcquire: "the main node takes the gateway",
  PWork: "the main node starts an input",
  PDone: "the main node finishes an input",
  Post: "a person posts a new message",
  NAcquire: "the standby node takes the free gateway and restores its disk queue",
  NSettle: "the standby node has held the gateway long enough with nobody asking for it",
  NCatchUp: "the standby node queues an input from channel history",
  NExec: "the standby node starts a queued input",
  NYield: "the standby node hands the gateway back and restarts",
  NLose: "the standby node's lock socket hits EOF while its old backend still holds the lock",
  NBackendEnd: "PostgreSQL ends the old backend and frees the lock",
  NReacquire: "the standby node wins the lock back",
  NTaken: "the standby node finds the lock taken and restarts",
  NCrash: "the standby node dies without a hand-back",
  LeaselessRetry: "a runtime without a lease takes its catch-up retry",
  D5Archive: "the one-time cleanup archives a queue file",
};
export const step = (action) => steps[action] ?? action;
