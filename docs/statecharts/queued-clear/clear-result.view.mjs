export const title = "Clear retains the original removal result";

export function state({ command, queue }) {
  if (command.phase === "new" && command.rolledBack) return "Old queue confirmed after failed removal";
  if (command.phase === "new") return "Caller requests clear";
  if (command.phase === "planned") return "Original removal captured";
  if (command.phase === "pending" && !queue.writable) return "Removal visible, sync unconfirmed";
  if (command.phase === "pending") return "Storage available for recovery";
  if (command.phase === "durable") return "Original removal confirmed";
  if (command.phase === "ack-pending") return "Postprocessing complete";
  return "Caller receives original IDs";
}

export const step = (action) => ({
  CaptureOriginalClearPlan: "plan removal",
  ReadoptStaleBaseWithoutPending: "readopt current queue after write conflict",
  PublishClearCandidate: "publish planned removal",
  StorageBecomesWritable: "storage recovers",
  ConfirmOldDuringLiveRecovery: "recover the old queue",
  ConfirmOriginalCandidate: "confirm published bytes",
  PublishPostprocessingAck: "publish postprocessing acknowledgement",
  ConfirmAckAndReturnExactResult: "confirm acknowledgement and return result",
})[action] ?? null;
