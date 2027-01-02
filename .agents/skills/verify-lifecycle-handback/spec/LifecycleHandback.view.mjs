export const title = "Switcher installation, hand-back and crash recovery";

export const colors = {
  Ready: "teal",
  Working: "blue",
  Stopped: "yellow",
  Broken: "orange",
};

const disagreement = "Service and files disagree on hand-back";
const incomplete = "Incomplete login kept";
const modified = "Autostart blocked by an unrecorded link";
const legacy = "Legacy settings block reactivation";
const changing = "Installing or removing Switcher";
const transferring = "Changing who manages Codex";
const starting = "Changing autostart";
const conflict = "User file protected";

export const state = ({ pc, s }) => {
  if (s.preserved && s.auth !== "complete") return incomplete;
  const stopped = pc.startsWith("retry") || ["done", "blocked", "conflict"].includes(pc);
  if (s.marker !== s.sql && s.manifest.length && stopped) return disagreement;
  if (pc === "conflict") return conflict;
  if (pc === "handed" || (pc === "done" && s.sql)) return "Codex has control";
  if (["ready", "enabled", "done"].includes(pc)) return "Switcher installed";
  if (["modified", "stillModified"].includes(pc) ||
      (pc === "retryEnable" && !s.manifest.includes("link"))) return modified;
  if (["retryEnable", "saveEnable", "saveDisable", "retryDisable"].includes(pc)) return starting;
  if (["retryResume", "installConfig", "configConflict"].includes(pc) && s.config === "legacy")
    return legacy;
  if ([
    "install", "binary", "shimBin", "shim", "unit", "saveInstall", "clear", "retryInstall",
    "recovering", "uninstall", "deleteManifest", "retryUninstall",
  ].includes(pc)) return changing;
  return transferring;
};

export const group = (v) => {
  const name = state(v);
  if ([incomplete, disagreement, modified, legacy].includes(name)) return "Broken";
  if (name === conflict) return "Stopped";
  if ([changing, transferring, starting].includes(name)) return "Working";
  return "Ready";
};

const labels = {
  UserEdit: "user changes an installation file",
  RecoverFile: "remove one matching unfinished file",
  ClearJournal: "clear the interrupted installation record",
  PlanInstall: "record the installation plan",
  PublishFile: "install one file or link",
  SaveInstall: "save installed file details",
  FinishInstall: "finish installation",
  Enable: "create the autostart link",
  SaveEnable: "record the autostart link",
  Disable: "remove the autostart link",
  DisableUnrecorded: "turn off autostart but leave the link in place",
  SaveDisable: "record autostart as off",
  BeginHandBack: "start hand-back",
  CopyLegacy: "save a copy of the old settings",
  CleanConfig: "remove Switcher routing",
  PreserveExisting: "keep the existing login file",
  CreateLogin: "create an empty login file",
  ShortWrite: "write part of the login",
  FinishWrite: "finish writing the login",
  SyncLogin: "flush the login file to disk",
  RemoveLink: "remove one managed link",
  WriteMarker: "record hand-back on disk",
  SaveHand: "record the remaining installed files",
  CommitHand: "record hand-back in the database",
  BeginReenable: "start reactivation",
  RestoreConfig: "restore the saved settings",
  InstallConfig: "check the restored settings",
  RestoreLink: "restore one managed link",
  SaveResume: "record the restored links",
  DeleteMarker: "clear hand-back on disk",
  CommitResume: "record reactivation in the database",
  BeginUninstall: "start removal",
  UnlinkOwned: "remove one matching file",
  RemoveMarker: "remove the hand-back record",
  RemoveManifest: "remove the installation record",
  CheckService: "the service rejects changes",
  Crash: "Switcher crashes",
  Retry: "try again",
  Done: "stay idle",
};

export const step = (action, from, to) => {
  if (to.pc === "conflict") return "stop at a user file";
  if (to.pc === "modified") return "reject the unrecorded autostart link";
  if (to.pc === "configConflict") return "reject the restored legacy settings";
  if (action === "Crash") {
    if (state(to) === disagreement) return "crash before the records agree";
    if (state(to) === legacy) return "crash after restoring legacy settings";
    if (state(to) === modified) return "crash before recording the link";
  }
  if (action === "FinishInstall" && to.s.sql) return "reinstall leaves the service disabled";
  if (action === "BeginHandBack" && from.s.marker) return "retry finds hand-back on disk";
  if (action === "BeginHandBack" && from.s.retry) return "retry hand-back";
  if (action === "BeginReenable" && !from.s.marker) return "retry finds hand-back cleared";
  return labels[action];
};
