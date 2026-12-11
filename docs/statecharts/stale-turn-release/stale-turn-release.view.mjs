export const title = "Stale Herdr turn release and input receipts";

export function state({phase, host, front, receipt}) {
  return `${phase}, execution ${host}, input ${front}, receipt ${receipt ? "kept" : "evicted"}`;
}
