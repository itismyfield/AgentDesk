export const title = "Autonomous ACP output, its requests and the next input";
const last = (v, event) => v.log.lastIndexOf(event);
const waiting = (v) => v.log.filter((e) => e === "req").length > v.log.filter((e) => e === "ans").length;
const prompted = (v) => v.log.filter((e) => e === "prompt").length > v.log.filter((e) => e === "done").length;
const open = (v) => v.journal.some((j) => j.st === "open");
const turn = (v) => !v.alive ? "Process ended"
  : prompted(v) ? "Prompt open"
  : v.fg === "open" ? "Prompt answered, foreground settling"
  : open(v) ? "Autonomous segment open"
  : last(v, "out") > Math.max(last(v, "prompt"), last(v, "idle")) ? "Autonomous output not journaled yet"
  : "Quiet";
const input = { waiting: "input waiting", checked: "input checked", attached: "input attached" };
const watch = { run: "watcher attached", follow: "watcher reading only", off: null };
export const state = (v) => [turn(v), waiting(v) ? "request open" : null, watch[v.watch], input[v.input]].filter(Boolean).join(" · ");
export const group = (v) => !v.alive ? "Ended" : prompted(v) || v.fg === "open" ? "Foreground" : open(v) ? "Autonomous" : "Idle";
export const colors = { Ended: "tan", Foreground: "blue", Autonomous: "pink", Idle: "teal" };
const actions = {
  Done: "provider answers the prompt",
  Out: "output with no open prompt",
  Req: "provider asks for permission with no open prompt",
  Idle: "provider reports idle",
  Exit: "provider process ends",
  FgSettle: "foreground journal settles and releases the seat",
  WatchStart: "watcher recovers the vacant seat",
  WatchFollow: "watcher reads without the seat",
  WatchOpen: "reserve one journal for the segment",
  WatchAnswer: "watcher answers the request",
  WatchSeal: "seal the segment at its end in the log",
  InputArrive: "a person sends a message",
  InputCheck: "check the foreground journals only",
  InputAttach: "input takes the seat",
  InputAnswer: "input answers the request left in the log",
  InputPrompt: "session/prompt accepted",
  InputElsewhere: "input starts a new execution",
  Crash: "dcserver restarts",
};
export const step = (action) => actions[action] ?? action;
