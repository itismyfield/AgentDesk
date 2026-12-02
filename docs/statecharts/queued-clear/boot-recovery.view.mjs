export const title = "Queued input boot recovery";

export function state({ disk, runtime, history, delivery }) {
  if (delivery.sent === 1) return "A submitted";
  if (delivery.firstKey === 1) return "A first key approved";
  if (delivery.awake) return "Channel ready to start A";
  if (history.pin === "not-sent") return "Earlier input confirmed unsent";
  if (runtime.installed) return "Owner installed with native proof pending";
  if (disk.checked === disk.path) return "Current file confirmed";
  if (runtime.healthy) return "Storage available";
  if (runtime.failedAdopt) return "Adopt failed and retry is pending";
  if (history.pin === "boot-input") return "Earlier live pane still pins input";
  return "Restart with A waiting";
}

export const step = (action) => ({
  ObserveNativeBeforeOwner: "retain earlier input pending proof",
  BootAdoptFails: "first durability check fails",
  StorageRecovers: "storage recovers",
  CheckSameFileAndBytes: "confirm current file and directories",
  InstallOwner: "install channel owner",
  ReproveNativeFromInstalledOwner: "settle earlier input from confirmed evidence",
  WakeWhenReconciled: "wake the channel",
  ApproveFirstKey: "approve first key",
  SendFirstPhysicalInput: "submit A",
})[action] ?? null;
