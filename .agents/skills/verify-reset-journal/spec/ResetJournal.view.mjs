export const title = "Banked reset credits and the official Codex harness";

export const colors = {
  Available: "blue",
  Waiting: "yellow",
  Finished: "teal",
  Broken: "orange",
};

const sent = (v) => v.calls.managed + v.calls.imported;
const idle = (v) => Object.values(v.worker).every((w) => w === "idle");
const stuck = (v) => idle(v) && Object.values(v.journal).includes("Pending");

export const state = (v) => {
  if (v.lateCall) return "Reset sent after removal or hand-back";
  if (sent(v) > 1) return "Two requests for the same credit";
  if (v.journal.managed === "empty") return "One credit shared by two accounts";
  if (stuck(v)) return "Reset blocked with no worker left";
  if (idle(v)) return "Final receipts saved";
  if (v.control !== "managed") return "Account removed or handed back";
  if (v.journal.imported !== "empty") {
    if (sent(v)) return "One account has sent a request";
    return "Both accounts reserved the same credit";
  }
  if (sent(v)) return "Reset sent to Codex";
  return "Reset reserved";
};

export const group = (v) => {
  if (v.lateCall || sent(v) > 1 || stuck(v)) return "Broken";
  if (v.journal.managed === "empty") return "Available";
  return idle(v) ? "Finished" : "Waiting";
};

export const step = (action, from, to) => {
  const account = Object.keys(to.worker).find((a) => from.worker[a] !== to.worker[a]);
  switch (action) {
    case "Reserve":
      if (from.journal.managed === "empty") return "reserve the reset";
      if (from.journal.imported !== to.journal.imported) return "reserve through the imported account";
      return "return the saved receipt on retry";
    case "Release":
      return "release the service lock";
    case "Relinquish":
      return to.control === "removed" ? "remove the account" : "hand control back to Codex";
    case "Preflight":
      if (to.worker[account] === "ready") return "Codex confirms the credit is available";
      return "Codex cannot confirm the credit";
    case "Consume":
      return sent(from) ? "send with a different key" : "send the reset request";
    case "Receive":
      return to.worker[account] === "Pending" ? "lose the reply" : "receive the reset outcome";
    case "Acknowledge":
      if (stuck(to)) return "finish with an unresolved reservation";
      return to.journal[account] === "Pending" ? "leave the reset pending" : "save the final receipt";
    case "Crash":
      return "service crashes";
    case "Done":
      return "stay idle";
    default:
      throw new Error(`Unknown action: ${action}`);
  }
};
