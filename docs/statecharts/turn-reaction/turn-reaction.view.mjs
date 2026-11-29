export const title = "Claude O channel: who turns an input's hourglass into done";
const word = { wait: "waiting", run: "running", ended: "TUI ended", final: "row cleared" };
const turn = (v, t) =>
  `turn${t} ${word[v.st[t]] ?? v.st[t]} ${v.view[t]}${v.pb[t] ? " pathB-ran" : ""}${v.posted[t] ? " posted" : ""}${v.work[t] === "owed" ? " owed" : ""}`;
export const state = (v) => `${v.watcher ? "watcher" : "no watcher"}${v.rs ? " restarted" : ""} | ${turn(v, 1)} | ${turn(v, 2)}`;
export const colors = { "Watcher attached": "blue", "No watcher": "tan" };
export const group = (v) => (v.watcher ? "Watcher attached" : "No watcher");
const steps = {
  Start: "mailbox starts the next input (hourglass on a user input)",
  EndTui: "the native Claude turn ends",
  Attach: "the legacy tmux watcher attaches (late or never)",
  PathB: "watcher Path B completes from the row or its pre-relay copy",
  Record: "the native settlement captures the O pending entry before its row clear",
  BridgeClear: "the bridge's early neutral clear (only if the bridge runs delivery)",
  Finalize: "the row is cleared (native cleanup or the bridge's end)",
  Post: "O posts the run's last piece",
  React: "the owner completes the input",
  Restart: "dcserver restarts (memory lost, durable work kept)",
  Evict: "the reconciler evicts the finished target",
};
export const step = (action) => steps[action] ?? action;
