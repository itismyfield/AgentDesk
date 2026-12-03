export const title = "Session webhook dispatch link";
export const state = ({ link }) => link === "none" ? "No dispatch link" : "Linked to a dispatch";
export const group = ({ link }) => link === "none" ? "Empty" : "Linked";

const labels = {
  EmptyLink: "Link the reported dispatch",
  SameDispatch: "Accept the current dispatch",
  NewerDispatch: "Link the strictly newer dispatch on the same card",
  IgnoreReport: "Drop older, tied, unrelated, or unverified reports",
  Metadata: "Keep the link on metadata reports",
  Disconnect: "Clear the link on an accepted disconnect or abort",
  WrongNonce: "Reject a report with the wrong nonce",
};

export const step = (action) => labels[action] ?? action;
