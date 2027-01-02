export const title = "Account lifecycle, revision fencing, and switching policy";

export const colors = {
  Healthy: "blue",
  Waiting: "yellow",
  Failover: "teal",
  Broken: "orange",
};

export const state = (v) => {
  const broken = [];
  if (v.a1State === "resurrected") broken.push("resurrected");
  if (v.a2ObsSnap === "stale_committed") broken.push("stale-obs");
  if (v.active === "a1" && v.a1Relogin) broken.push("relogin");
  if (broken.length > 0) {
    if (broken.length === 1) {
      if (broken[0] === "resurrected") return "Deleted primary resurrected";
      if (broken[0] === "stale-obs") return "Stale refresh committed on standby";
      return "Active primary needs relogin";
    }
    return `Multiple violations (${broken.join(", ")})`;
  }
  if (v.active === "a2") return "Switched to standby account";
  if (v.retryState === "discarded" && !v.a2Cooldown) return "Stuck at reserve after cooldown";
  if (v.retryState === "discarded") return "At reserve, retry discarded";
  if (v.a1Usage === "reserve" && v.hold) return "At reserve, manual hold active";
  if (v.hold) return "Manual hold on primary";
  return "Primary account active";
};

export const group = (v) => {
  if (
    v.a1State === "resurrected" ||
    v.a2ObsSnap === "stale_committed" ||
    (v.active === "a1" && v.a1Relogin) ||
    (v.retryState === "discarded" && !v.a2Cooldown)
  ) {
    return "Broken";
  }
  if (v.active === "a2") return "Failover";
  if (v.retryState === "discarded" || (v.a1Usage === "reserve" && v.hold)) return "Waiting";
  return "Healthy";
};

export const step = (action, _from, to) => {
  if (action === "Done") return "stay idle";
  if (action === "CaptureEditSnapshot") return "worker snapshots primary for edit";
  if (action === "BeginStandbyRefresh") return "worker starts standby refresh";
  if (action === "ManualPickWithHold") return "user pins primary with hold";
  if (action === "RemoveA1Failover") return "remove primary and fail over";
  if (action === "StaleUpsertResurrectsA1") return "stale save recreates deleted primary";
  if (action === "CommitPreFailoverObservation") return "old standby refresh commits after failover";
  if (action === "MarkActiveNeedsRelogin") return "primary marked needs relogin";
  if (action === "ObserveA1Reserve") {
    if (to.active === "a2") return "primary hits reserve, auto-switch";
    if (to.retryState === "discarded") return "primary hits reserve during cooldown";
    return "primary hits reserve [hold blocks switch]";
  }
  if (action === "CooldownExpires") return "standby cooldown expires";
  return action;
};
