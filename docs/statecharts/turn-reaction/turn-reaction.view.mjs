export const title = "Claude O channel: who turns an input's hourglass into done";
const word = { wait: "waiting", run: "running", ended: "TUI ended", final: "row cleared" };
const turn = (v, t) =>
  `turn${t}${v.native[t] ? "" : " non-native"}${v.fail[t] ? " error" : ""} ${word[v.st[t]] ?? v.st[t]} ${v.view[t]}` +
  `${v.pb[t] ? " pathB-ran" : ""}${v.post[t] !== "none" ? ` posted-${v.post[t]}` : ""}` +
  `${v.sett[t] ? " settled" : ""}${v.work[t] === "owed" ? " owed" : ""}${v.work[t] === "owedR" ? " owed-recovered" : ""}${v.xc[t] ? " cleared-outside" : ""}`;
export const state = (v) =>
  `${v.watcher ? "watcher" : "no watcher"}${v.rs ? " restarted" : ""}${v.rb ? " rolled-back" : ""}` +
  `${v.ep === 2 ? ` rerun-${v.rr}` : ""}${v.og < v.eg ? " promoted-head" : ""} | ${turn(v, 1)} | ${turn(v, 2)}`;
export const colors = { "Watcher attached": "blue", "No watcher": "tan" };
export const group = (v) => (v.watcher ? "Watcher attached" : "No watcher");
const steps = {
  Start: "mailbox starts the next input (hourglass on a user input)",
  EndTui: "the Claude turn ends",
  Attach: "the legacy tmux watcher attaches (late or never)",
  PathB: "watcher Path B runs from the row or its pre-relay copy",
  Record: "the native settlement is durable; its owed-work write may fail",
  Recover: "the recovery scan rebuilds owed work from the settlement",
  BridgeClear: "the bridge's early neutral clear (only if the bridge runs delivery)",
  Finalize: "the row is cleared (native cleanup or the bridge's end)",
  PostPart: "O posts part of the run",
  PostAll: "O posts the rest of the run",
  React: "the owner completes the input",
  Rerun: "a new episode of turn 1's message starts",
  RerunEnd: "that episode ends",
  RerunDone: "that episode's owner completes it",
  Restart: "dcserver restarts (memory lost, durable work kept)",
  Rollback: "the previous binary runs its catch-up projection once",
  OutsideClear: "the watchdog or the 7-day sweep clears the hourglass",
  Evict: "the reconciler evicts the finished target",
};
export const step = (action) => steps[action] ?? action;
