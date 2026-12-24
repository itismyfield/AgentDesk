export const title = "Claude input on Herdr: SessionStart, the hold file and the transcript";
const ENDED = ["done", "told", "refused"];
const front = (r) => (r.q[1] === "queued" ? "first" : r.q[2] === "queued" ? "next" : null);
export const state = (v) => {
  const r = v.r;
  if (r.badStart) return "RED: keys sent before Claude took keys";
  if (r.badKey) return "RED: a key approved what a permission window asked";
  if (r.badTwice) return "RED: the same input typed twice";
  const input = front(r);
  if (r.mode === "before" && input && r.win !== "none") {
    return "Permission or question window read from the screen: the input waits";
  }
  if (r.pane === "launching") {
    return input ? "Claude starting: no SessionStart yet, input waits" : "No SessionStart: inputs refused, nothing typed";
  }
  if (r.step !== "none") return "Hold file written, text pasted into the idle composer";
  if (r.hold) return "Held: Claude may or may not have the typed text";
  if (!input) {
    return ENDED.includes(r.q[1]) && ENDED.includes(r.q[2])
      ? "Both inputs ended"
      : "Both inputs typed: the transcript decides";
  }
  if (r.win !== "none") return `Permission or question window open: type the ${input} input at once`;
  return r.turn ? `A turn runs: type the ${input} input at once` : `Claude is idle: type the ${input} input at once`;
};
const steps = {
  Boot: "Claude reports SessionStart",
  WindowOpens: "a window opens",
  WindowAnswered: "a person answers at the pane",
  Record: "the transcript records the text",
  TurnEnds: "the turn ends",
  TypeBusy: "paste and Enter into the turn",
  Paste: "write the hold file and paste",
  Enter: "Enter",
  EnterUnclear: "the reply to the Enter is lost",
  Outcome: "the Enter is confirmed, the hold ends",
  Restart: "dcserver restarts",
  Settle: "the text is found in the transcript",
  Tell: "15 s without the text: one not-delivered notice",
  Note: "the hold file records that notice",
  Release: "the next input ends the hold, no key deletes text",
  Refuse: "the wait times out: refused with the folder's name",
};
export const step = (action) => (action === "Wait" ? null : steps[action] ?? action);
