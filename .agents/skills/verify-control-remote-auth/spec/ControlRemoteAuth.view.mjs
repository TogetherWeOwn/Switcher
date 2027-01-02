export const title = "Control auth, deferred jobs, remote pairing, and failover";

export const colors = {
  Healthy: "blue",
  Waiting: "yellow",
  Broken: "orange",
};

export const state = (v) => {
  if (v.deferredJob === "committed_after_revoke") {
    return "Revoked deferred job committed";
  }
  if (v.tailnetBypassed) {
    return "Tailnet peer authorized on local route";
  }
  if (v.selfPair === "orphaned") {
    return "Orphaned peer device persisted";
  }
  if (v.sessionAuth === "approved" && v.phoneToken === "wiped") {
    return "Approved phone token wiped";
  }
  if (v.clientMode === "fallback1") {
    return "Stuck in fallback after one probe";
  }
  if (v.deferredJob === "in_flight") {
    if (v.sessionAuth === "revoked" || v.quitting) {
      return "Revoked or stopping with job in flight";
    }
    return "Deferred job in flight";
  }
  if (v.deferredJob === "committed") {
    return "Deferred job completed";
  }
  if (v.sessionAuth === "revoked" || v.quitting) {
    if (v.syncOutcome === "rejected") {
      return "Revoked sync request rejected";
    }
    return "Session revoked or server stopping";
  }
  if (v.tailnetPeer === "paired") {
    return v.tailnetEnabled ? "Tailnet peer paired" : "Tailnet disabled";
  }
  if (v.selfPair === "mutex_deadlock") {
    return "Self-pair blocked on service lock";
  }
  if (v.selfPair === "timed_out") {
    return "Self-pair timed out";
  }
  if (v.clientMode === "local") {
    return "Remote client in local mode";
  }
  if (!v.accountPresent) {
    return "Account removed while phone cached";
  }
  return "Server ready";
};

export const group = (v) => {
  if (
    v.deferredJob === "committed_after_revoke" ||
    v.tailnetBypassed ||
    v.selfPair === "orphaned" ||
    (v.sessionAuth === "approved" && v.phoneToken === "wiped") ||
    v.clientMode === "fallback1"
  ) {
    return "Broken";
  }
  if (
    v.deferredJob === "in_flight" ||
    ((v.sessionAuth === "revoked" || v.quitting) && v.syncOutcome !== "rejected") ||
    (v.tailnetPeer === "paired" && !v.tailnetEnabled) ||
    v.selfPair === "mutex_deadlock" ||
    v.selfPair === "timed_out" ||
    v.clientMode === "local" ||
    !v.accountPresent
  ) {
    return "Waiting";
  }
  return "Healthy";
};

export const step = (action, _from, _to) => {
  if (action === "Done") return "stay idle";
  if (action === "DispatchDeferredJob") return "authorized request queues deferred job";
  if (action === "CommitDeferredAuthorized") return "deferred job commits while authorized";
  if (action === "RevokeSession" || action === "AdminQuit") {
    return "admin revokes session or stops server";
  }
  if (action === "SyncRequestAfterRevoke") {
    return "sync request rejected after revocation";
  }
  if (action === "CommitDeferredAfterRevoke") {
    return "in-flight job commits without rechecking auth";
  }
  if (action === "PairTailnetPeer") return "peer pairs over tailnet";
  if (action === "DisableTailnet") return "admin disables tailnet";
  if (action === "TailnetPeerUsesTailnetPrefix") {
    return "tailnet route rejects disabled peer";
  }
  if (action === "TailnetPeerUsesLocalPrefix") {
    return "tailnet peer calls local peer route";
  }
  if (action === "BeginSelfPair") return "worker connects to own loopback address";
  if (action === "SelfPairClientTimeout") return "outbound pair times out and releases lock";
  if (action === "OrphanedPeerPersists") return "blocked pair handler persists orphaned device";
  if (action === "UseHostOff") return "operator switches remote client to local";
  if (action === "UseHostOn") return "operator re-enables host (one probe succeeds)";
  if (action === "SchedulerTick") return "scheduler ticks without probing remote host";
  if (action === "ManualHealthCheck") return "manual health check restores host mode";
  if (action === "RemoveAccount") return "account removed concurrently";
  if (action === "PhoneActsOnStaleAccount") {
    return "phone acts on removed account and wipes token";
  }
  return action;
};
