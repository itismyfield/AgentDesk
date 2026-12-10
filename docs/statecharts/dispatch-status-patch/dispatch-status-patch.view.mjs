export const title = "Default dispatch status PATCH";

export const state = ({ status }) => status;
export const group = ({ status }) =>
  status === "pending" || status === "dispatched" ? "Active" : "Terminal";

const labels = {
  Apply: "Apply a different status",
  RejectTerminal: "Reject a change to a terminal dispatch",
  SameStatus: "Acknowledge the reported status with zero writes",
};

export const step = (action) => labels[action] ?? action;
