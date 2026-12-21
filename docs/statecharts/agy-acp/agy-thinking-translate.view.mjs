export const title = "agy thought card translation";

const card = {
  Absent: "No thought card",
  EnPending: "English POST pending",
  EnPosted: "English posted",
  EnPendingKoDesired: "English POST pending; Korean saved",
  KoEditPending: "Korean PATCH pending",
  KoPosted: "Korean posted",
};
const job = {
  Idle: "No request pending",
  InFlight: "Waiting for translation",
  ArrivedValid: "Valid translation ready",
  ArrivedInvalid: "Invalid translation ready",
  Failed: "Translation server failed",
};
const actions = {
  QueueEn: "completed thought appears",
  PostEnConfirm: "English POST confirmed",
  TranslateDone: "translation completes",
  ApplyValid: "save and schedule an edit while open",
  Discard: "ignore failed, invalid or late result",
  EditKoConfirm: "PATCH same message",
  RecaptureOrRestart: "recapture original thought",
  SealTurn: "seal without waiting on HTTP",
  CompleteBody: "finish output after existing card writes settle",
};

export const state = (v) => [card[v.card], job[v.job], v.bodyDone ? "Body delivered" : v.turn, v.damage ? "Journal damaged" : null].filter(Boolean).join(" · ");
export const group = (v) => v.turn;
export const colors = { Open: "blue", Sealed: "teal" };
export const step = (action) => actions[action] ?? action;
