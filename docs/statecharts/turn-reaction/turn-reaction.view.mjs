export const title = "Claude O channel: who turns an input's hourglass into done";
const word = { wait: "waiting", run: "running", ended: "TUI ended", final: "row cleared" };
export const state = (v) => `turn1 ${word[v.st[1]] ?? v.st[1]} ${v.view[1]} | turn2 ${word[v.st[2]] ?? v.st[2]} ${v.view[2]}`;
export const colors = { "Watcher attached": "blue", "No watcher": "tan" };
export const group = (v) => (v.watcher ? "Watcher attached" : "No watcher");
const steps = {
  Start: "mailbox starts the next input (hourglass on a user input)",
  EndTui: "the native Claude turn ends",
  Attach: "the legacy tmux watcher attaches (late or never)",
  PathB: "watcher Path B completes a live committed row",
  Finalize: "turn_bridge clears the inflight row",
  WriterEnd: "the O writer posts the anchor's answer and turn end",
  PresenceIdle: "turn_presence reads idle and completes",
  Evict: "the reconciler evicts the finished target",
};
export const step = (action) => steps[action] ?? action;
