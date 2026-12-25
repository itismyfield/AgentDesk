export const title = "One input path for a Claude TUI channel, issue 7272 (landed code + 4f design)";

const busy = (v) => (v.prov === "busy" ? "Claude busy" : "Claude idle");
const drive = (v) => Object.values(v.drv).find((pc) => pc !== "idle");

export const state = (v) => {
  if (v.booting) return `Server restarting, line kept on disk`;
  switch (drive(v)) {
    case "reserved": return `Input taken, composer being read (${busy(v)})`;
    case "direct": return `Ready to paste`;
    case "keyed": return `Keys started, pasting`;
    case "pasted": return `Pasted, Enter next`;
  }
  if (v.head === "MayHaveSent") return `Maybe sent, nobody watching it`;
  if (v.head === "Unknown") return `Write uncertain, waits for the deadline`;
  if (v.queue.length > 0 || Object.keys(v.queue).length > 0)
    return v.heldWait ? `Held, waits for the hold to clear` : `Inputs wait, no drive running (${busy(v)})`;
  return `No input waiting (${busy(v)})`;
};

export const group = (v) => {
  if (v.booting) return "Restart";
  if (drive(v)) return "Driving";
  if (v.head !== "none") return "Unsure";
  return "Waiting";
};

export const colors = { Driving: "teal", Unsure: "pink", Waiting: "blue", Restart: "orange" };

const labels = {
  Arrive: "a Discord input is admitted",
  DriveFindsNothing: "the drive wakes and finds nothing it may take",
  DriveTakesFront: "the drive takes the first input",
  Prepare: "the drive reads the composer",
  ArmAndKey: "the attempt is armed",
  Paste: "the input is pasted",
  WriteUncertain: "the paste or Enter is uncertain",
  Enter: "Enter is applied, settled as sent",
  DeadlinePasses: "30 s pass",
  Backstop: "the backstop retains it with a notice",
  Restart: "the server restarts",
  Boot: "boot recovery runs",
  Absorb: "Claude takes the queued prompt into this turn",
  TurnEnds: "the turn ends",
  Stop: "you /stop the turn",
  HumanTypes: "you type a draft",
  ModalOpens: "a modal opens",
  ModalCloses: "the modal closes",
  HoldRetries: "the hold clears",
  LegacyStarts: "a non-owner start runs the same input",
  Done: null,
};


export const step = (action, from, to) => {
  if (action === "Prepare") {
    const pc = Object.values(to.drv).find((p) => p !== "idle");
    return pc === "direct" ? "paste directly" : "held for a modal";
  }
  return action in labels ? labels[action] : action;
};
