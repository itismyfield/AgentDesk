export const title = "agy lost POST: absence proof and one repost";

const attempts = {
  prepared: "Ready to POST",
  handedOff: "POST result unknown",
  settled: "Receipt saved",
};
const actions = {
  Post: "save the history floor and POST",
  Land: "Discord keeps the message",
  Lose: "Discord drops the request",
  Confirm: "one exact match in history",
  CleanPass: "a full history pass finds nothing",
  Repost: "save Prepared and the spent mark together",
  RepostNotSaved: "journal write fails; nothing is spent",
  Restart: "process restart forgets only the passes",
  Follow: "the next card or piece posts",
};

export const state = (v) =>
  [
    attempts[v.attempt],
    v.wire > 0 ? "request in flight" : null,
    v.attempt === "handedOff" && v.wire === 0 ? `message ${v.remote > 0 ? "present" : "absent"}` : null,
    v.attempt === "handedOff" && v.passes > 0 ? `clean passes ${v.passes}` : null,
    v.spent ? "repost spent" : null,
    v.follower ? "next one posted" : null,
  ]
    .filter(Boolean)
    .join(" · ");
export const group = (v) => attempts[v.attempt];
export const colors = {
  "Ready to POST": "blue",
  "POST result unknown": "orange",
  "Receipt saved": "teal",
};
export const step = (action) => actions[action] ?? action;
