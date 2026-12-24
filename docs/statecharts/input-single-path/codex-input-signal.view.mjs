export const title = "Codex input on Herdr: start signal, approval hold and the rollout as the receipt";
const front = (r) => (r.q[1] === "queued" ? "first" : r.q[2] === "queued" ? "next" : null);
export const state = (v) => {
  const r = v.r;
  if (r.badStart) return "RED: keys sent before Codex took keys";
  if (r.badAsk) return "RED: Enter reached an approval window and ran the pending command";
  if (r.badNext) return "RED: next input typed while the earlier one is not in the rollout";
  const input = front(r);
  if (r.mode === "before" && !r.readable) {
    return input ? "Codex takes keys, but the screen parser cannot read its new status line" : "Both inputs refused, nothing typed";
  }
  if (r.q[1] === "refused" || r.q[2] === "refused") return "No start signal or no receipt: input refused with a reason";
  if (r.pane === "launching") return "Codex starting: no window title yet, input waits";
  if (r.hold) {
    if (r.reader[r.hold] === "none") return "Restarted: the hold file still names the typed input";
    return r.rec[r.hold] ? "Typed input is in the rollout" : "Input typed: held until the rollout shows it";
  }
  if (!input) return "Both inputs typed and answered";
  if (r.ask !== "none" || r.hook) return "Approval window: the hook or the title says so, input waits";
  return input === "first" ? "Codex takes keys: type the first input at once" : "Codex takes keys: type the next input at once";
};
const steps = {
  Boot: "Codex writes its first window title",
  AskOpens: "a command asks for approval",
  AskTitled: "the title shows Action Required",
  AskAnswered: "a person answers",
  Record: "the rollout records the text",
  HookExpires: "the hook grows 2 s old",
  Type: "paste and Enter",
  ReaderSees: "the reader finds the text, or its read ends",
  ReadEnds: "the reader finds the text, or its read ends",
  Restart: "dcserver restarts",
  NextFinds: "the next input finds the text",
  NextSettles: "15 s without the text: one not-delivered notice, the hold ends",
  Refuse: "the wait times out: refused with a reason",
};
export const step = (action) => (action === "Wait" ? null : steps[action] ?? action);
