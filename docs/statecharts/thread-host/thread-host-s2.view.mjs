export const title = "thread under a hosted parent: where its new session runs (S2)";
const at = (v) => (v.core.host === "Core" ? "Core session" : "Herdr pane");
export const state = (v) =>
  v.inq === "Refused" ? "Input refused"
  : v.inq === "Held" ? (v.entry === "UnconfiguredParent" ? "No interactive parent host" : "Parent lookup unresolved")
  : v.exec === "Unread" ? "Row unreadable"
  : v.exec === "Pending" ? (v.made !== "None" ? `${at(v)} made, location not recorded` : `${at(v)}: row Pending, not made yet`)
  : v.exec === "Placed" ? `${at(v)} placed, not bound yet`
  : v.boot === "Gate" ? "Boot waits before consumers"
  : v.exec === "Bound" ? (v.inq === "Queued" ? `${at(v)} bound, first input waiting` : v.idle ? `${at(v)} idle` : `${at(v)} running`)
  : v.exec === "Retired" ? "Execution retired"
  : v.exec === "Gone" ? "Row deleted by thread_gc"
  : "No session row";
export const group = (v) =>
  v.inq === "Refused" ? "Refused"
  : ["Pending", "Placed", "Bound", "Retired"].includes(v.exec) ? v.core.host : "None";
export const colors = { Herdr: "teal", Core: "green", None: "blue", Refused: "pink" };
const steps = {
  Launch: "a queued input starts the thread's session (turn host judges the host)",
  Create: "Bound parent → ParentTab, unbound parent → Workspace (reply may be lost)",
  Resolve: "unplaced row resolved: the pane adopted (not bound), or the row retired",
  Bind: "own SessionStart and source checked: the row binds",
  OrdinaryReady: "an ordinary adoption's writer becomes ready",
  GateRefused: "a gate refuses the unverified thread",
  ReadRecovers: "the row read recovers",
  ReadRefused: "the turn host refuses the unreadable row",
  Settle: "the submitted input settles with its receipt",
  Reserve: "the output reservation is made durable before the first key",
  DispatchReset: "the dispatch resets the provider before its turn",
  BootNoGate: "boot starts consumers without a seed gate",
  BootRetireDead: "boot retires the row whose pane is gone, then starts consumers",
  RelayRetire: "the relay's rehydrate pass retires the row whose pane is gone",
  OtherServe: "another channel's queued work runs",
  CmdRestartVacant: "/restart seeds the vacant thread",
  Rejudge: "the replayed input meets the unresolved Pending row",
  SubmitHerdr: "the first input is submitted to the Herdr pane",
  LaunchS2: "a queued input starts the thread's session where the parent runs now",
  ResolveByKey: "unplaced core launch: the session its key finds is closed, the row retired",
  ReplaceUnprompted: "after a restart the core session without a prompt is closed for a new one",
  SubmitCore: "the first input began a turn of the core session",
  LoseFirst: "the first input began no turn: the core session is closed, the input stays queued",
  ParentMoves: "/terminal moves the parent to a session core",
  JudgedByParent: "the running thread is judged by its parent's new host",
  Restart2: "AgentDesk restarts",
  Idle: "the turn ends and the thread reaches its idle threshold",
  ReleaseIdle: "idle cleanup ends the session",
  Gc: "thread_gc deletes the row",
  SlotReset: "auto-queue resets the slot thread",
};
export const step = (action) =>
  steps[action] ?? action;
