const $ = s => document.querySelector(s), all = s => [...document.querySelectorAll(s)];
export const providers = {
  claude: "Claude", codex: "Codex", antigravity: "Antigravity", grok: "Grok",
  opencode: "OpenCode Go", gemini: "Gemini", copilot: "GitHub Copilot"
};

export function el(tag, text, className) {
  const n = document.createElement(tag);
  if (text != null) n.textContent = text;
  if (className) n.className = className;
  return n;
}
export function button(text, action, className) {
  const n = el("button", text, className);
  n.type = "button"; n.onclick = action;
  return n;
}
function banner(message = "", error = false) {
  const n = $("#banner");
  ($("#confirm[open]") || $("#settings[open] > .heading") || $("dialog[open]") || $("#notifications")).prepend(n);
  n.hidden = !message; n.classList.toggle("error", error); n.textContent = message;
}
class ApiError extends Error {
  constructor(status, message) { super(message); this.status = status; }
}

async function api(path, method = "GET", data, signal) {
  const headers = data ? { "Content-Type": "application/json" } : {};
  const token = path === "auth/login" ? data.token : sessionStorage.getItem("switcher.session");
  if (token) headers.Authorization = "Bearer " + token;
  const response = await fetch("/api/" + path, {
    method, signal, mode: "same-origin", redirect: "error", cache: "no-store", headers,
    body: JSON.stringify(path === "auth/login" && data.token != null ? {} : data)
  });
  const result = await response.json();
  if (!signal?.aborted && response.status === 401 && path !== "auth/login") {
    sessionStorage.removeItem("switcher.session");
    if (location.pathname !== "/login") location.replace("/login" + (location.pathname === "/compact" ? "?compact" : ""));
  }
  if (!response.ok) {
    if (response.status === 404 && path.startsWith("auth/")) throw new ApiError(404, "This version of the local service does not support that security action.");
    throw new ApiError(response.status, result.error || "Request failed");
  }
  return result;
}
async function optional(path, signal) {
  try { return await api(path, "GET", undefined, signal); }
  catch (e) { if (e.status === 404) return null; throw e; }
}

let requestSeq = 0, timer, controller, snapshot, compactCard, retry = 0, busy = false, stopped = false, tab = "accounts", login;
function invalidate() { requestSeq++; clearTimeout(timer); controller?.abort(); }
export function connection(text, online = false) {
  $("#connection").textContent = text; $("#connection").classList.toggle("online", online);
}

async function refresh() {
  invalidate();
  if (document.hidden || busy || stopped) return;
  const seq = requestSeq;
  controller = new AbortController();
  const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(10000)]);
  try {
    if ($("#groups")) {
      const state = await api("state", "GET", undefined, signal);
      if (seq !== requestSeq) return;
      if (JSON.stringify(state) !== JSON.stringify(snapshot)) { snapshot = state; renderState(); }
    }
    const render = await readView(signal);
    if (seq !== requestSeq) return;
    if (retry) banner();
    render?.();
    retry = 0; connection("Local", true);
  } catch (error) {
    if (seq !== requestSeq) return;
    retry = Math.min(30000, retry ? retry * 2 : 1000);
    connection("Retrying", false);
    banner(error instanceof ApiError ? error.message : `Service disconnected. Retrying in ${retry / 1000}s…`, true);
  } finally {
    if (seq === requestSeq) timer = setTimeout(refresh, retry || (tab === "load" || login ? 3000 : 10000));
  }
}

async function mutate(task, success = "Saved") {
  if (busy || stopped) return;
  invalidate(); busy = true; document.body.setAttribute("aria-busy", "true"); banner("Working…");
  try { await task(); banner(success); }
  catch (error) {
    renderSettings();
    banner(error instanceof ApiError ? error.message : "No confirmation received. Check the current state before retrying.", true);
  } finally { busy = false; document.body.removeAttribute("aria-busy"); refresh(); }
}
const write = (path, data = {}, method = "POST") => api(path, method, data, AbortSignal.timeout(12000));

function confirmAction(title, message, label, action) {
  if (busy || $("#confirm").open) return;
  $("#question").textContent = title; $("#consequence").textContent = message; $("#proceed").textContent = label;
  $("#proceed").onclick = () => { $("#confirm").close(); action(); };
  $("#confirm").showModal();
}
function quit() {
  confirmAction("Quit Switcher?", "This stops the local service and closes pending logins.", "Quit", () =>
    mutate(async () => {
      await write("quit"); stopped = true; $("dialog[open]")?.close();
      connection("Stopped", false); $("#groups").replaceChildren();
    }, "Switcher stopped. You can close this window."));
}

export const accountPath = a => "accounts/" + encodeURIComponent(a.id);
export function activate(a) {
  const use = button(a.active ? "Active" : "Activate", () => mutate(async () => {
    use.disabled = true;
    try { await write(accountPath(a) + "/activate"); }
    catch (e) { use.disabled = false; throw e; }
  }, "Account selected"), a.active ? "selected" : "primary");
  use.disabled = a.inactive || a.active;
  return use;
}
export const inactive = a => button(a.inactive ? "Reactivate" : "Make inactive", () =>
  mutate(() => write(accountPath(a) + "/inactive", { inactive: !a.inactive })));
export const localTime = s => new Date(s * 1000).toLocaleString(undefined, {
  month: "short", day: "numeric", hour: "numeric", minute: "2-digit"
});
export function meter(label, percent, bars = true) {
  const row = el("div", null, "meter"), known = Number.isFinite(percent);
  row.append(el("span", label), el("strong", known ? percent + "%" : "Unknown"));
  if (known && bars) {
    const bar = el("progress");
    bar.max = 100; bar.value = percent; bar.setAttribute("aria-label", label); row.append(bar);
  }
  return row;
}
export function usage(account, bars = true) {
  const box = el("div", null, "windows"), windows = account.usage?.windows || [];
  if (!windows.length) box.append(meter("Usage remaining", null));
  if (account.usage?.stale) box.append(el("small", "Stale · " + localTime(account.usage.observed_at)));
  for (const w of windows) {
    box.append(meter((w.model || w.kind) + " remaining", Number.isFinite(w.used_percent) ? 100 - w.used_percent : null, bars));
    if (w.resets_at != null) box.append(el("small", "Resets " + localTime(w.resets_at)));
  }
  return box;
}
export function identity(a) {
  const head = el("div", null, "identity");
  head.append(el("strong", a.email || a.id, "address"));
  for (const [show, label] of [
    [a.profile_ready === false, "Unverified local placeholder"], [a.hand_picked, "Hand-picked"],
    [a.inactive, "Inactive"], [a.needs_relogin, "Login needed"],
    [a.reserve, `${a.reserve}% reserve`], [a.end_date, "Ends " + a.end_date]
  ]) if (show) head.append(el("span", label, "badge"));
  return head;
}
export function resetConfirmation(a) {
  const msg = (a.banked_reset_available || a.credit_id
    ? "Spend one observed reset credit on this account?"
    : "No available credit has been confirmed. Refresh usage first.")
    + (a.credit_id ? " Credit ID · " + a.credit_id : "");
  return {
    message: msg,
    data: {
      confirmed: true, quota_revision: a.quota_revision, account_revision: a.account_revision,
      ...(a.credit_id ? { credit_id: a.credit_id } : {})
    }
  };
}

function accountCard(a) {
  const reset = resetConfirmation(a), path = accountPath(a);
  const card = el("article", null, "card account"), head = el("div", null, "heading"), name = identity(a);
  name.append(el("small", `${providers[a.provider]} · ${a.plan || "Plan unknown"}`));
  head.append(name, activate(a));
  const controls = el("div", null, "actions");
  controls.append(button("Reserve & end date", () => editPolicy(a)), inactive(a));
  const more = el("details"), actions = el("div", null, "actions");
  more.append(el("summary", "More actions"), actions);
  actions.append(
    button("Reauthenticate", () => startLogin({ provider: a.provider, account_id: a.id })),
    button("Use banked reset", () => confirmAction("Use a banked reset?", reset.message, "Use reset", () =>
      mutate(async () => {
        try { await write(path + "/use-reset", reset.data); }
        catch (e) { if (e.status === 404) throw new ApiError(404, "Banked resets are unavailable for this account."); throw e; }
      }, "Reset requested"))),
    button("Refresh usage", () => mutate(() => write(path + "/refresh"), "Harness check complete")),
    button("Remove", () => confirmAction("Remove account?",
      `Remove this ${providers[a.provider]} account and its local settings? This cannot be undone.`,
      "Remove", () => mutate(() => write(path, {}, "DELETE"), "Account removed")), "danger")
  );
  card.append(head, usage(a), controls, more);
  return card;
}

function renderState() {
  const { accounts, settings } = snapshot, groups = $("#groups");
  if (!groups) return;
  const ordered = snapshot.providers.toSorted((a, b) => a.sort_order - b.sort_order);
  const visible = ordered.filter(p => !p.hidden);
  renderSettings();
  if ($("#order")) renderProviders(ordered);
  const merged = settings.merge_accounts && !compactCard;
  const items = visible.flatMap(p => accounts.filter(a => a.provider === p.id));
  if ($("#summary")) {
    const count = (n, name) => n + " " + name + (n === 1 ? "" : "s");
    $("#summary").textContent = [count(items.length, "account"), items.filter(a => a.active).length + " active", count(visible.length, "provider")].join(" · ");
  }
  groups.classList.toggle("dense", settings.compact_accounts);
  const content = document.createDocumentFragment();
  for (const p of merged && items.length ? [{ id: "all" }] : visible) {
    const list = p.id === "all" ? items : items.filter(a => a.provider === p.id);
    if (compactCard && !list.length) continue;
    const group = el("section", null, list.length ? "group populated" : "group");
    const header = el("div", null, "heading"), title = el("h2", providers[p.id] || "All providers");
    title.prepend(el("span", title.textContent.slice(0, 1), "mark " + p.id));
    header.append(title);
    if (!compactCard) header.append(button("+ Add", () => openEnrollment(p.id)));
    group.append(header);
    if (!list.length && !items.length) group.append(el("p", "No accounts yet"));
    if (list.length) {
      const grid = el("div", null, "grid");
      for (const a of list) {
        const c = compactCard ? compactCard(a, settings) : accountCard(a);
        c.classList.toggle("active", a.active); c.dataset.account = a.id; grid.append(c);
      }
      group.append(grid);
    }
    content.append(group);
  }
  if (!content.childElementCount) content.append(el("p", compactCard
    ? "No visible accounts. Open the dashboard to add or show accounts."
    : "All providers are hidden. Open Providers to show them."));
  groups.replaceChildren(content);
}

function renderProviders(ordered) {
  const ids = ordered.map(p => p.id);
  function move(from, to) {
    if (from === to || from < 0 || to < 0 || to >= ids.length) return;
    const result = ids.slice();
    result.splice(to, 0, ...result.splice(from, 1));
    mutate(() => write("providers/order", { order: result }, "PATCH"));
  }
  $("#order").replaceChildren(...ordered.map((p, index) => {
    const row = el("li");
    row.draggable = true;
    row.ondragstart = e => e.dataTransfer.setData("text/plain", p.id);
    row.ondragover = e => e.preventDefault();
    row.ondrop = e => { e.preventDefault(); move(ids.indexOf(e.dataTransfer.getData("text/plain")), index); };
    row.append(el("span", providers[p.id]));
    for (const [step, arrow, dir] of [[-1, "↑", "up"], [1, "↓", "down"]]) {
      const c = button(arrow, () => move(index, index + step));
      c.setAttribute("aria-label", `Move ${providers[p.id]} ${dir}`);
      c.disabled = !ordered[index + step]; row.append(c);
    }
    row.append(button(p.hidden ? "Show" : "Hide", () => mutate(() => write(`providers/${p.id}/${p.hidden ? "show" : "hide"}`))));
    return row;
  }));
}

function toggleField(input, visible) { input.closest("label").hidden = !visible; input.disabled = !visible; }

function editPolicy(a) {
  const select = $("#reserve"), custom = $("#custom-reserve"), end = $("#end-date");
  $("#policy .address").textContent = a.email;
  select.value = [0, 10, 20, 30, 50].includes(a.reserve) ? a.reserve : "custom";
  custom.value = a.reserve || "";
  (select.onchange = () => toggleField(custom, select.value === "custom"))();
  end.value = a.end_date;
  $("#clear-date").onclick = () => { end.value = ""; };
  $("#override").value = String(a.auto_use_override);
  $("#fable").checked = a.auto_use_fable;
  $("#edit").onsubmit = e => {
    e.preventDefault();
    mutate(async () => {
      await write(accountPath(a), {
        reserve: Number(select.value === "custom" ? custom.value : select.value),
        end_date: end.value, auto_use_override: JSON.parse($("#override").value), auto_use_fable: $("#fable").checked
      }, "PATCH");
      $("#policy").close();
    });
  };
  $("#policy").showModal();
}

function showPending(value) {
  login = value;
  $("#enrollment").hidden = !!login; $("#pending").hidden = !login;
  if (login) { $("#login-provider").textContent = providers[login.provider] + " · Finish or cancel this simulated sign-in."; $("#finish").focus(); }
}
function openEnrollment(p) {
  if (busy) return;
  $("#enrollment").reset(); $("#method").onchange();
  if (providers[p]) $("#provider").value = p;
  $("#enroll").showModal();
}
function startLogin(data) {
  mutate(async () => {
    const v = await write("login", data);
    if ($("#enroll") && !$("#enroll").open) $("#enroll").showModal();
    showPending(v);
  }, "Waiting for login");
}
function closeLogin() { showPending(null); $("#enrollment").reset(); $("#method").onchange(); $("#enroll")?.close(); }
const endLogin = action => mutate(async () => { await write("login", { state: login.state, action }); closeLogin(); },
  action === "finish" ? "Login completed" : "Login cancelled");

function initEnrollment() {
  const form = $("#enrollment"), method = $("#method"), key = $("#key");
  for (const [value, label] of Object.entries(providers)) $("#provider").add(new Option(label, value));
  method.onchange = () => {
    key.value = "";
    toggleField(key, method.value === "key");
    toggleField($("#profile"), method.value === "import");
    toggleField($("#native-id"), method.value === "import");
    $("#begin").textContent = { login: "Start login", import: "Import account", key: "Add key" }[method.value];
  };
  form.onsubmit = e => {
    e.preventDefault();
    const data = { provider: $("#provider").value };
    if ($("#email").value) data.email = $("#email").value;
    if (method.value === "login") return startLogin(data);
    mutate(async () => {
      if (method.value === "key") { const req = write("accounts", { ...data, key: key.value }); key.value = ""; await req; }
      else {
        data.profile = $("#profile").value;
        if ($("#native-id").value) data.native_id = $("#native-id").value;
        await write("login/import", data);
      }
      form.reset(); method.onchange(); $("#enroll")?.close();
    }, "Account added");
  };
  $("#cancel-login").onclick = () => endLogin("cancel");
  $("#finish").onclick = () => endLogin("finish");
  if ($("#enroll")) {
    $("#enroll").onclose = () => { key.value = ""; };
    $("#enroll").oncancel = e => { if (busy || login) e.preventDefault(); if (login) endLogin("cancel"); };
  }
  if ($("#unlock")) {
    $("#unlock-method").onchange = e => {
      $("#password").value = ""; $("#password").autocomplete = e.target.value === "token" ? "off" : "current-password";
      $("#unlock-label").textContent = e.target.selectedOptions[0].text;
    };
    $("#unlock").onsubmit = e => {
      e.preventDefault();
      mutate(async () => {
        const v = $("#password").value;
        const req = write("auth/login", $("#unlock-method").value === "token" ? { token: v.trim() } : { password: v });
        $("#password").value = "";
        sessionStorage.setItem("switcher.session", (await req).session);
        location.assign(location.search === "?compact" ? "/compact" : "/");
      }, "Unlocked");
    };
  }
}

const storageKey = "switcher.appearance";
const defaults = { mode: "system", theme: "graphite", blur: false, colors: ["#7264df", "#238d92", "#ce6947", "#629644", "#d8578b", "#4884c5", "#b6872b", "#87728f"] };
const previews = "BroadcastChannel" in window ? new BroadcastChannel(storageKey) : null;
const customTheme = new CSSStyleSheet();
document.adoptedStyleSheets.push(customTheme);
let draft;

function savedAppearance() {
  try {
    const v = JSON.parse(localStorage.getItem(storageKey));
    if (["system", "dark", "light"].includes(v?.mode) && /^(graphite|tide|ember|custom[1-8])$/.test(v.theme) &&
        Array.isArray(v.colors) && v.colors.length === 8 && v.colors.every(c => /^#[0-9a-f]{6}$/i.test(c))) return v;
  } catch {}
  return defaults;
}
function displayAppearance(v) {
  const root = document.documentElement, slot = Number(v.theme.slice(6)) - 1, accent = v.colors[slot];
  root.dataset.mode = v.mode; root.dataset.theme = v.theme; root.classList.toggle("private", !!v.blur);
  customTheme.replaceSync(v.theme.startsWith("custom") && /^#[0-9a-f]{6}$/i.test(accent) ? `:root { --accent: ${accent} }` : "");
  if (!$("#appearance")) return;
  $("#mode").value = v.mode; $("#theme").value = v.theme; $("#blur").checked = v.blur;
  toggleField($("#accent"), v.theme.startsWith("custom"));
  $("#accent").value = accent || v.colors[0];
}
function cancelPreview() { if (draft) previews?.postMessage(null); draft = null; displayAppearance(savedAppearance()); }

export function initAppearance() {
  displayAppearance(savedAppearance());
  window.addEventListener("storage", e => { if (e.key === storageKey && !draft) displayAppearance(savedAppearance()); });
  previews?.addEventListener("message", e => { if (!draft) displayAppearance(e.data || savedAppearance()); });
  if (!$("#appearance")) return;
  $("#appearance").oninput = e => {
    draft ??= structuredClone(savedAppearance());
    draft.mode = $("#mode").value; draft.theme = $("#theme").value; draft.blur = $("#blur").checked;
    if (e.target.id === "accent") draft.colors[Number(draft.theme.slice(6)) - 1] = e.target.value;
    displayAppearance(draft); previews?.postMessage(draft);
  };
  $("#cancel-theme").onclick = $("#settings").onclose = cancelPreview;
  window.addEventListener("pagehide", cancelPreview);
  $("#save-theme").onclick = () => {
    if (!draft) return;
    try { localStorage.setItem(storageKey, JSON.stringify(draft)); cancelPreview(); banner("Appearance saved"); }
    catch { banner("Browser storage unavailable. Appearance could not be saved.", true); }
  };
}

function renderSettings() {
  for (const i of all("#preferences input")) { i.disabled = !snapshot; i.checked = !!snapshot?.settings[i.name]; }
}

let powerEdited = false, deadline, scopedPins = false, pairingTimer, hostMode;

function initPower() {
  $("#power").oninput = () => { powerEdited = true; };
  $("#power").onsubmit = e => {
    e.preventDefault();
    const duration = $("#awake-duration").value, battery = $("#awake-battery").value;
    const seconds = { "30m": 1800, "1h": 3600, "2h": 7200, "4h": 14400 }[duration];
    const data = { enabled: $("#awake").checked, battery: battery === "" ? null : Number(battery), display_sleep: !$("#awake-display").checked, lid: $("#awake-lid").checked };
    if (seconds) data.seconds = seconds;
    if (duration === "until") data.until = deadline;
    mutate(async () => { await write("awake", data); powerEdited = false; }, "Power settings applied");
  };
  $("#autostart").onchange = e => mutate(() => write("autostart", { enabled: e.target.checked }), "Startup preference saved");
  $("#settings").addEventListener("close", () => { powerEdited = false; });
}

function renderPower(awake, autostart) {
  const status = $("#desktop-status");
  status.classList.toggle("running", !!awake?.enabled);
  status.textContent = (awake?.enabled
    ? "Sleep inhibitor active · " + (awake.until ? "until " + localTime(awake.until) : "indefinite")
    : "Sleep inhibitor inactive · " + (awake?.state || "status unavailable"))
    + (awake?.battery != null ? " · Battery " + awake.battery + "%" : "");
  if (awake && !powerEdited) {
    deadline = awake.until; $("#awake").checked = awake.enabled;
    $('#awake-duration option[value="until"]').hidden = !deadline;
    $("#awake-duration").value = deadline ? "until" : "indefinite";
    $("#awake-display").checked = !awake.display_sleep; $("#awake-lid").checked = awake.lid;
    $("#awake-battery").value = awake.battery_cutoff ?? "";
  }
  $("#autostart").checked = !!autostart?.enabled; $("#startup-status").textContent = autostart?.status || "";
}

async function readPins(get) {
  if (!scopedPins) {
    const [status, result] = await Promise.all([get("desktop-relay/status"), get("desktop-relay/pins")]);
    if (result) return { status, pins: result.pins ?? result };
  }
  const status = await get("desktop-relay");
  const pins = (status?.scopes || []).flatMap(({ scope, conversations }) =>
    Object.entries(conversations).map(([conversation_id, account_id]) => ({ scope, conversation_id, account_id })));
  return { status, pins, scoped: true };
}
async function changePin(scope, conversation_id, account_id) {
  if (!scopedPins) return write(account_id ? "desktop-relay/pin" : "desktop-relay/unpin", { scope, conversation_id, account_id });
  if (![scope, conversation_id].every(id => /^[\w.~-]+$/.test(id) && id !== "." && id !== ".."))
    throw new ApiError(400, "Use letters, numbers, dots, underscores, hyphens or tildes for scope and conversation.");
  if (account_id) await write("desktop-relay/scopes", { scope });
  return write(`desktop-relay/scopes/${scope}/conversations/${conversation_id}/account`, { account_id }, account_id ? "POST" : "DELETE");
}
function renderPins({ status, pins, scoped }) {
  scopedPins = !!scoped;
  $("#relay-status").textContent = status ? "Relay " + (status.running ? "running" : "stopped") + (status.configured ? " · Configured" : "") : "Relay status unavailable";
  $("#pin-accounts").replaceChildren(...snapshot.accounts.map(a => new Option((providers[a.provider] || a.provider) + " · " + a.id, a.id)));
  $("#pins").replaceChildren(...pins.map(({ scope, conversation_id, account_id }) => {
    const row = el("div", null, "actions");
    row.append(el("small", `${scope} / ${conversation_id} → ${account_id}`), button("Unpin", () => mutate(() => changePin(scope, conversation_id), "Conversation unpinned")));
    return row;
  }));
}
function initPins() {
  $("#pin").onsubmit = e => {
    e.preventDefault();
    const [scope, conv, acct] = all("#pin input").map(i => i.value.trim());
    if (!scope || !conv || !acct) return banner("Enter a scope, conversation and account.", true);
    mutate(() => changePin(scope, conv, acct), "Conversation pinned");
  };
  $("#claude-sync").onsubmit = e => {
    e.preventDefault();
    const id = $("#sync-session").value.trim(), ref = $("#sync-reference").value.trim();
    if (!!id !== !!ref) return banner("Provide both a session ID and its local reference.", true);
    confirmAction("Sync Claude sessions?", "Merge session references into the local index.", "Sync", () => mutate(async () => {
      const result = await write("claude/sync", id ? { confirmed: true, sessions: { [id]: ref } } : { confirmed: true });
      $("#sync-status").textContent = result.sessions == null ? "Sync complete" : "Indexed sessions · " + result.sessions;
    }, "Sync complete"));
  };
}

function renderDevices(list, devices, phone) {
  list.replaceChildren();
  if (!devices.length) list.append(el("p", phone ? "No phone sessions" : "No paired devices"));
  for (const d of devices) {
    const row = el("div", null, "actions"), state = d.state || (d.revoked ? "revoked" : "paired");
    row.append(el("small", (d.name ? d.name + " · " : "") + d.id + " · " + state));
    if (phone && state === "pending") {
      const dec = $("#phone-decision").content.cloneNode(true);
      for (const c of dec.querySelectorAll("button")) c.onclick = () => mutate(() => write("phone/" + c.dataset.action, { id: d.id }));
      row.append(dec);
    } else if (phone ? state === "approved" : !d.revoked) {
      row.append(button("Revoke", () => confirmAction("Revoke access?", "Disconnect " + (d.name || d.id) + "?", "Revoke",
        () => mutate(() => write((phone ? "phone" : "remote/host") + "/devices/" + encodeURIComponent(d.id), {}, "DELETE")))));
    }
    list.append(row);
  }
}
function clearPairing() { clearTimeout(pairingTimer); $("#pairing-code").hidden = true; $("#pairing-code").replaceChildren(); }
function renderAccess(remote, phone) {
  $("#host-access").checked = remote.enabled; $("#tailnet").checked = remote.tailnet; $("#phone-access").checked = phone.enabled;
  if (!remote.enabled) clearPairing();
  if (hostMode !== remote.mode) $("#health-status").textContent = "";
  hostMode = remote.mode;
  $("#host-status").textContent = (hostMode ? "Mode · " + hostMode : "Disconnected") + (remote.scope ? " · " + remote.scope : "");
  $("#use-host").textContent = hostMode?.toLowerCase() === "local" ? "Use host" : "Work locally";
  renderDevices($("#devices"), remote.devices, false); renderDevices($("#phone-devices"), phone.devices, true);
}
function initAccess() {
  for (const [id, path] of [["host-access", "remote/host"], ["phone-access", "phone/access"], ["tailnet", "remote/host/tailnet"]])
    $("#" + id).onchange = e => mutate(() => write(path, { enabled: e.target.checked }));
  $("#pairing").onclick = () => mutate(async () => {
    clearPairing();
    const { code, expires_in } = await write("remote/host/pairing");
    if (!$("#settings").open) return;
    const out = $("#pairing-code");
    out.replaceChildren(el("strong", code), el("span", "Expires " + new Date(Date.now() + expires_in * 1000).toLocaleTimeString()));
    out.hidden = false; pairingTimer = setTimeout(clearPairing, expires_in * 1000);
  }, "Pairing code ready");
  $("#connect").onsubmit = e => {
    e.preventDefault();
    const go = () => mutate(async () => {
      const data = { address: $("#host-address").value.trim(), code: $("#host-code").value.trim(), name: $("#host-name").value.trim(), confirmed: !!hostMode };
      $("#host-code").value = ""; await write("remote/connect", data); clearPairing();
    }, "Host connected");
    hostMode ? confirmAction("Replace host?", "Disconnect the current host and pair again.", "Connect", go) : go();
  };
  $("#disconnect").onclick = () => mutate(() => write("remote/disconnect", { confirmed: true }), "Disconnected");
  $("#use-host").onclick = () => mutate(() => write("remote/use-host", { enabled: hostMode?.toLowerCase() === "local" }));
  $("#health-check").onclick = () => mutate(async () => {
    const out = $("#health-status"); out.textContent = "";
    let r;
    try { r = await write("remote/health-check"); }
    catch (e) { if (e.status !== 404) throw e; r = await api("remote", "GET", undefined, AbortSignal.timeout(10000)); }
    out.textContent = r.status ?? r.mode ?? (r.healthy == null ? "No connected host" : r.healthy ? "Healthy" : "Unreachable");
  }, "Health check complete");
  const pwData = change => {
    const cur = $("#current-password").value, d = cur ? { current_password: cur } : {};
    if (change) d.password = $("#new-password").value; else d.confirmed = true;
    $("#set-password").reset(); return d;
  };
  $("#set-password").onsubmit = e => { e.preventDefault(); mutate(() => write("auth/password", pwData(true)), "Password saved"); };
  $("#disable-password").onclick = () => confirmAction("Disable password?", "Unlocking will require the management token.", "Disable",
    () => mutate(() => write("auth/disable", pwData(false)), "Password disabled"));
  $("#rotate-device-token").onclick = () => confirmAction("Rotate management token?",
    "The old token will stop working. Use the new private token file for future unlocks.", "Rotate",
    () => mutate(() => write("auth/rotate-device-token", { confirmed: true }), "Management token rotated"));
  $("#settings").addEventListener("close", () => { clearPairing(); $("#host-code").value = ""; $("#set-password").reset(); });
}

function initSettings() {
  renderSettings();
  $("#open-settings").onclick = () => { $("#settings").showModal(); refresh(); };
  $("#import-logs").onclick = () => mutate(() => write("tokens/refresh"), "Local log import complete");
  $("#check-update").onclick = () => mutate(async () => {
    const r = await write("update/check");
    $("#release").textContent = r.version + (r.available ? " available" : " installed");
  }, "Signature verified");
  $("#install-update").onclick = () => confirmAction("Install signed update?",
    "Replace the installed binary with the verified local bundle. Restart to use the new version.", "Install",
    () => mutate(() => write("update", { confirmed: true }), "Installation checked"));
  $("#test-codex").onclick = () => mutate(() => write("cli-setup/codex/test"), "Codex identity and rate limits verified");
  $("#enable-codex").onclick = () => mutate(() => write("cli-setup/codex/install"));
  $("#restore-codex").onclick = () => confirmAction("Restore Codex?",
    "Undo managed config edits and stop overriding CODEX_HOME on new launches.", "Restore",
    () => mutate(() => write("cli-setup/codex/restore")));
  $("#agy-local").onclick = () => mutate(() => write("antigravity/local/mode", { mode: "local" }));
  $("#agy-multi").onclick = () => confirmAction("Use multiple profiles?",
    "Allow the selected profile to control new Antigravity launches.", "Enable",
    () => mutate(() => write("antigravity/local/mode", { mode: "multi", confirmed: true })));
  $("#agy-sync").onclick = () => mutate(() => write("antigravity/local/sync"));
  $("#agy-off").onclick = () => mutate(() => write("antigravity/local/disable"));
  initPower(); initPins(); initAccess();
  const lock = allSessions => mutate(async () => {
    await write(allSessions ? "auth/sessions" : "auth/logout", {}, allSessions ? "DELETE" : "POST");
    sessionStorage.removeItem("switcher.session"); location.replace("/login");
  }, "Locked");
  $("#logout").onclick = () => lock(false);
  $("#revoke-all").onclick = () => lock(true);
  $("#preferences").onchange = e => {
    if (busy) return renderSettings();
    mutate(() => write("settings", { [e.target.name]: e.target.checked }, "PATCH"));
  };
  $("#skill").onsubmit = e => {
    e.preventDefault();
    const action = e.submitter.value, dir = $("#directory").value.trim();
    mutate(async () => {
      const r = action === "inspect"
        ? await api("agent-skill" + (dir ? "?dir=" + encodeURIComponent(dir) : ""), "GET", undefined, AbortSignal.timeout(10000))
        : await write("agent-skill", dir ? { action, dir } : { action });
      $("#skill-status").textContent = (r.modified ? "User edited" : r.installed ? "Installed" : "Not installed") + " · " + r.dir;
    }, "Skill status updated");
  };
}

export function table(rows, empty) {
  if (!rows?.length) return el("p", empty);
  const list = el("dl");
  for (const [k, v] of rows) list.append(el("dt", k), el("dd", v ?? "Unknown"));
  return list;
}
function renderUsage(data) {
  const measure = $("#measure").value, by = $("#breakdown").value;
  const rows = data?.[by]?.map(i => {
    let v = i[measure];
    if (Number.isFinite(v)) v = v.toLocaleString(undefined, measure === "cost" ? { style: "currency", currency: "USD" } : {});
    return [i[by] ?? i.date ?? i.name, v];
  });
  $("#ledger").replaceChildren(el("h2", $("#breakdown").selectedOptions[0].text + " · " + $("#measure").selectedOptions[0].text),
    table(rows, "No usage collected for this range yet."));
}
function renderInsights(data, limits) {
  const panels = [
    ["Archive totals", data?.totals], ["Activity", data?.activity], ["Streaks", data?.streaks],
    ["Heatmap", data?.heatmap], ["Busiest hours", data?.hours], ["Model use", data?.models],
    ["Burn rate", limits?.burn_rate], ["Forecast", limits?.forecast], ["Drain", limits?.drain],
    ["Reset history", data?.resets], ["Switch history", data?.switches]
  ];
  $("#history").replaceChildren(...panels.map(([title, value]) => {
    const card = el("article", null, "card"); card.append(el("h2", title));
    if (title === "Heatmap" && value?.length) {
      const map = el("div", null, "heatmap");
      for (const d of value) {
        const cell = el("span", d.count ?? "–");
        cell.title = d.date; cell.classList.toggle("filled", d.count > 0); map.append(cell);
      }
      card.append(map);
    } else if (Array.isArray(value)) card.append(table(value.map(i => [i.date ?? i.label, i.value]), "No activity recorded"));
    else if (value && typeof value === "object") card.append(table(Object.entries(value), "No data collected"));
    else card.append(el("p", value ?? "Unknown · no data collected"));
    return card;
  }));
}
function machine(title, r) {
  const card = el("article", null, "card machine"); card.append(el("h2", title));
  const metrics = [["CPU", r?.cpu], ["Memory", r?.memory], ["GPU", r?.gpu]];
  if ($("#layout").value === "peak") metrics.sort((a, b) => (b[1] ?? -1) - (a[1] ?? -1));
  for (const [label, v] of metrics) {
    const row = meter(label, v); if (Number.isFinite(v)) row.dataset.percent = v; card.append(row);
  }
  return card;
}
function renderLoad(host, fleet, apps, peers) {
  const machines = $("#machines"), cards = (fleet?.hosts || []).map(p => machine(p.name, p)), layout = $("#layout").value;
  machines.dataset.layout = layout === "auto" ? (machines.clientWidth >= 640 && cards.length < 3 ? "rings" : "rows") : layout;
  machines.replaceChildren(machine("This computer", host), ...cards);
  if (!cards.length) machines.append(machine("Fleet · awaiting reports", null));
  if ($("#apps").open) {
    const rows = [...(apps?.apps || []), ...(peers?.apps || [])].map(a => [a.name, Number.isFinite(a.cpu) ? a.cpu + "% CPU" : "Unknown"]);
    $("#programs").replaceChildren(table(rows, "Per-app readings unavailable"));
  }
}

async function readView(signal) {
  const get = p => optional(p, signal);
  if (login) {
    const r = await get("login/" + encodeURIComponent(login.state));
    return () => { if (r?.status === "pending") return; closeLogin(); banner(r ? "Login " + r.status : "Login expired. Start again.", !r); };
  }
  if ($("#unlock")) {
    const status = await get("auth/status");
    return () => {
      $("#access").textContent = !status ? "Password protection unavailable on this local service."
        : status.locked ? "Use your private state.db.token file or the local password if configured." : "Unlocked";
      $("#unlock").hidden = !status?.locked; $("#add").hidden = !!status?.locked;
    };
  }
  if ($("#settings")?.open) {
    const [awake, autostart, update, setup, handback, agy, remote, phone, relay] = await Promise.all([
      get("awake"), get("autostart"), get("update"), get("cli-setup"), get("handback"),
      get("antigravity/local"), get("remote"), get("phone"), readPins(get)
    ]);
    return () => {
      if (!$("#settings").open) return;
      renderPower(awake, autostart); renderPins(relay); renderAccess(remote, phone);
      $("#setup-status").textContent = "Codex · " + setup.codex + (setup.managed_profiles ? " · Managed profiles" : " · Native launch");
      $("#handback").textContent = handback.handed_back ? "Re-enable management" : "Hand back";
      $("#handback").onclick = () => confirmAction($("#handback").textContent + "?",
        handback.handed_back ? "Restore managed launchers." : "Suspend launchers and restore native configuration. An eligible selected file login may be transferred if the native login is missing.",
        "Continue", () => mutate(() => write("handback", { enabled: !handback.handed_back, confirmed: true })));
      $("#agy-status").textContent = "Antigravity · " + agy.mode + (agy.usage ? " · " + agy.usage.status_line : "");
      $("#update").textContent = update?.status || "Update status unavailable";
    };
  }
  if (tab === "usage") { const r = await get("tokens?range=" + $("#usage-range").value); return () => renderUsage(r); }
  if (tab === "insights") {
    const range = "?range=" + $("#insight-range").value, opts = "&burn=" + $("#burn").value + "&forecast=" + $("#forecast").value;
    const data = await Promise.all([get("insights" + range), get("insights/limits" + range + opts)]);
    return () => renderInsights(...data);
  }
  if (tab === "load") {
    const paths = ["system", "system/fleet"];
    if ($("#apps").open && !document.hidden) paths.push("system/apps", "system/fleet/apps");
    const data = await Promise.all(paths.map(get));
    return () => renderLoad(...data);
  }
}

export function initTabs(onSelect) {
  const tabs = all('[role="tab"]');
  tabs.forEach((node, index) => {
    node.onclick = () => {
      for (const item of tabs) {
        const selected = item === node;
        item.setAttribute("aria-selected", selected); item.tabIndex = selected ? 0 : -1;
        $("#" + item.getAttribute("aria-controls")).hidden = !selected;
      }
      onSelect(node.getAttribute("aria-controls"));
    };
    node.onkeydown = e => {
      const next = { ArrowLeft: index - 1, ArrowRight: index + 1, Home: 0, End: tabs.length - 1 }[e.key];
      if (next == null) return;
      e.preventDefault(); const t = tabs[(next + tabs.length) % tabs.length]; t.focus(); t.click();
    };
  });
}

function initDashboard() {
  initTabs(s => { tab = s; refresh(); });
  for (const s of all("main select")) s.onchange = refresh;
  $("#apps").ontoggle = () => { if (!$("#apps").open) $("#programs").replaceChildren(); refresh(); };
  $("#add-account").onclick = () => openEnrollment();
  $("#manage-providers").onclick = () => $("#providers").showModal();
  $("#compact-link").onclick = e => { e.preventDefault(); window.open("/compact", "_blank", "popup,noopener,width=430,height=680"); };
  initSettings();
}

export function start(card) {
  compactCard = card; initAppearance();
  if ($("#enrollment")) initEnrollment();
  if ($("#accounts")) initDashboard();
  if ($("#quit")) $("#quit").onclick = quit;
  if ($("#refresh")) $("#refresh").onclick = refresh;
  for (const c of all("[data-close]")) c.onclick = () => {
    if (busy) return;
    if (login && c.closest("#enroll")) return endLogin("cancel");
    c.closest("dialog").close();
  };
  document.addEventListener("click", e => {
    if (e.detail > 1 && e.target.closest(".account button, #proceed, #begin, #finish, #quit")) { e.preventDefault(); e.stopPropagation(); }
  }, true);
  document.addEventListener("visibilitychange", refresh);
  window.addEventListener("focus", refresh); window.addEventListener("online", refresh);
  window.addEventListener("pageshow", e => { if (e.persisted) refresh(); });
  window.addEventListener("pagehide", invalidate);
  refresh();
}
if (document.body.matches(".dashboard, .login")) start();
