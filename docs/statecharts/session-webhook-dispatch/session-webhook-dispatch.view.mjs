export const title = "Session webhook dispatch link";
export const state = ({ link }) => link === "none" ? "No dispatch link" : "Linked to a dispatch";
export const group = ({ link }) => link === "none" ? "Empty" : "Linked";

const labels = {
  EmptyLink: "Link the reported dispatch",
  SameDispatch: "Accept the current dispatch",
  IgnoreReport: "Drop reports naming another dispatch",
  Metadata: "Keep the link on metadata reports",
  Disconnect: "Clear the link on an accepted disconnect or abort",
  WrongNonce: "Reject a report with the wrong nonce",
};

export const step = (action) => labels[action] ?? action;
