export const title = "Account sign-in and profile isolation";
export const colors = { Ready: "blue", Pending: "yellow", Closed: "teal", Conflict: "orange" };

const live = (p) => ["running", "written", "stopping"].includes(p);
const closed = (p) => ["idle", "completed", "stale", "cancelled"].includes(p);

function describe(v) {
  const { w1, w2 } = v.phase;
  if (v.simulated === "completed") return ["Closed", "Simulated sign-in complete"];
  if (!v.managed) {
    if (w1 === "idle") return ["Ready", "Simulated account"];
    if (w1 === "creating") {
      return v.disk === "absent"
        ? ["Pending", "Conversion requested"]
        : ["Conflict", "Retry needs a new directory"];
    }
    if (w1 === "ready") return ["Pending", "Profile directory created"];
    if (w1 === "completed") return ["Closed", "Account converted to managed"];
    if (w1 === "failed" || w1 === "cancelled") return ["Conflict", "Simulated account with leftover directory"];
    return ["Pending", "Conversion in progress"];
  }
  if (w1 === "idle") return ["Ready", "Managed account"];
  if (live(w1) && live(w2)) return ["Conflict", "Two processes share one profile"];
  if (closed(w1) && closed(w2)) {
    if (v.disk !== v.db) return ["Conflict", "Profile and saved identity disagree"];
    return ["Closed", "Profile and saved identity agree"];
  }
  if (v.db !== "original") return ["Pending", "One identity saved, another sign-in pending"];
  return ["Pending", "Managed sign-in in progress"];
}

export const state = (v) => describe(v)[1];
export const group = (v) => describe(v)[0];

export function step(action, from, to) {
  const first = from.phase.w1 !== to.phase.w1;
  const who = first ? "first" : "second";
  switch (action) {
    case "Start":
      if (!from.managed) return from.disk === "absent" ? "request managed sign-in" : "retry managed sign-in";
      return first ? "read the account version" : "read the same version for a different request";
    case "CreateProfile":
      return from.disk === "absent" ? "create the directory" : "creation fails because the directory exists";
    case "Spawn":
      return from.managed ? `start the ${who} process in the profile` : "start sign-in";
    case "WriteProfile":
      return `the ${who} process writes its identity`;
    case "PollSuccess":
      return from.managed ? `the ${who} process succeeds` : "sign-in succeeds";
    case "Finish":
      if (from.db === to.db) {
        return to.db === to.disk
          ? "reject the outdated sign-in [profile still matches]"
          : "reject the outdated sign-in [profile was overwritten]";
      }
      return from.managed ? "save the identity and advance the version" : "save the managed account";
    case "PollFailure":
      return "sign-in fails";
    case "Cancel":
      return "cancel sign-in";
    case "Reap":
      return "the cancelled process stops";
    case "TrySimulated":
      return from.managed ? "reject simulated sign-in" : "request simulated sign-in";
    case "FinishSimulated":
      return "finish simulated sign-in";
    case "Done":
      return "stay idle";
    default:
      throw new Error(`Unknown action: ${action}`);
  }
}
