export const title = "Admission receipt of a queued input when the receipt budget is full";
const input = { Queued: "waiting in the queue", Retained: "sent, delivery not confirmed", Delivered: "delivered" };
export const state = (v) => ({ Input: input[v.front], Receipt: v.receipt ? "kept" : "evicted" });
export const group = (v) => (v.front === "Delivered" ? "Done" : v.receipt ? "Held" : "Lost");
export const colors = { Done: "teal", Held: "blue", Lost: "pink" };
const steps = {
  Retain: "the attempt ends without proof",
  Overflow: "the budget overflows",
  Deliver: "delivery is confirmed",
};
export const step = (action) => steps[action] ?? action;
