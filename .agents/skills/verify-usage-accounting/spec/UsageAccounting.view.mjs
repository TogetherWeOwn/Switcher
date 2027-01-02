export const title = "Usage ingestion, device deduplication, and quota pool forecasting";

export const colors = {
  Healthy: "blue",
  Waiting: "yellow",
  Broken: "orange",
};

const ingestionState = (v) => {
  if (v.localRows + v.laptopRows > 1) return "Usage double-counted after rename";
  if (v.localCkpt === "final" || v.laptopCkpt === "final") {
    return "Final streaming usage discarded";
  }
  if (v.fileState === "unterminated") {
    if (v.localCkpt === "unterminated") return "Trailing line skipped, never caught up";
    return "Trailing line lacks newline";
  }
  if (v.fileState === "final") return "Final streaming chunk awaiting scan";
  if (v.device === "laptop") return "Device renamed, rescan pending";
  if (v.localRows === 1) return "Partial streaming chunk archived";
  return "Partial streaming chunk on disk";
};

const forecastState = (v) => {
  if (v.forecast === "partial") return "Partial pool forecast published";
  if (v.forecast === "complete") return "Complete pool forecast published";
  if (v.a2Observed) return "All active accounts observed";
  return "Second active account unknown";
};

export const state = (v) => ({
  "Usage archive": ingestionState(v),
  "Pool forecast": forecastState(v),
});

export const group = (v) => {
  if (
    v.localRows + v.laptopRows > 1 ||
    v.localCkpt === "final" ||
    v.laptopCkpt === "final" ||
    v.fileState === "unterminated" ||
    v.forecast === "partial"
  ) {
    return "Broken";
  }
  if (v.fileState === "final" || v.device === "laptop") {
    return "Waiting";
  }
  return "Healthy";
};

export const step = (action, from, to) => {
  if (action === "Done") return "stay idle";
  if (action === "AppendFinalChunk") return "harness appends final streaming chunk";
  if (action === "WriteUnterminatedEof") return "harness writes line without newline";
  if (action === "RenameDevice") return "user renames device identity";
  if (action === "RescanSameDeviceCached") return "refresh hits checkpoint cache";
  if (action === "RefreshTokens") {
    if (to.localRows + to.laptopRows > 1) return "refresh rescans under new device";
    if (to.localCkpt === "final") return "refresh scans final chunk [duplicate key ignored]";
    if (to.fileState === "unterminated") return "refresh scans log [skips unterminated line]";
    return "refresh scans partial log";
  }
  if (action === "ObserveAccount2") return "second active account reports usage";
  if (action === "QueryLimitsForecast") {
    if (to.forecast === "partial") return "query pool forecast [unknown account omitted]";
    return "query pool forecast [all active observed]";
  }
  return action;
};
