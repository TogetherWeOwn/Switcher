const $ = selector => document.querySelector(selector);
const all = selector => [...document.querySelectorAll(selector)];
export const providers = {
  claude: "Claude", codex: "Codex", antigravity: "Antigravity", grok: "Grok",
  opencode: "OpenCode Go", gemini: "Gemini", copilot: "GitHub Copilot"
};

export function el(tag, text, className) {
  const node = document.createElement(tag);
  if (text != null) node.textContent = text;
  if (className) node.className = className;
  return node;
}

export function button(text, action, className) {
  const node = el("button", text, className);
  node.type = "button";
  node.onclick = action;
  return node;
}

function banner(message = "", error = false) {
  const node = $("#banner");
  ($("#confirm[open]") || $("#settings[open] > .heading") || $("dialog[open]") || $("#notifications")).prepend(node);
  node.hidden = !message;
  node.classList.toggle("error", error);
  node.textContent = message;
}

class ApiError extends Error {
  constructor(status, message) {
    super(message);
    this.status = status;
  }
}

async function api(path, method = "GET", data, signal) {
  const headers = data ? { "Content-Type": "application/json" } : {};
  const token = path === "auth/login" ? data.token : sessionStorage.getItem("switcher.session");
  if (token) headers.Authorization = "Bearer " + token;
  const response = await fetch("/api/" + path, {
    method, signal, mode: "same-origin", redirect: "error", cache: "no-store",
    headers,
    body: JSON.stringify(path === "auth/login" && data.token != null ? {} : data)
  });
  const result = await response.json();
  if (!signal?.aborted && response.status === 401 && path !== "auth/login") {
    sessionStorage.removeItem("switcher.session");
    if (location.pathname !== "/login") location.replace("/login" + (location.pathname === "/compact" ? "?compact" : ""));
  }
  if (!response.ok) {
    if (response.status === 404 && path.startsWith("auth/")) {
      throw new ApiError(404, "This version of the local service does not support that security action.");
    }
    throw new ApiError(response.status, result.error || "Request failed");
  }
  return result;
}

// Keep unimplemented collectors distinct from a measured zero or a failed service.
async function optional(path, signal) {
  try {
    return await api(path, "GET", undefined, signal);
  } catch (error) {
    if (error.status === 404) return null;
    throw error;
  }
}

let requestSeq = 0;
let timer, controller, snapshot, compactCard;
let retry = 0;
let busy = false;
let stopped = false;
let tab = "accounts";

function invalidate() {
  requestSeq++;
  clearTimeout(timer);
  controller?.abort();
}

function connection(text, online) {
  $("#connection").textContent = text;
  $("#connection").classList.toggle("online", online);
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
      if (JSON.stringify(state) !== JSON.stringify(snapshot)) {
        snapshot = state;
        renderState();
      }
    }
    const render = await readView(signal);
    if (seq !== requestSeq) return;
    if (retry) banner();
    render?.();
    retry = 0;
    connection("Local", true);
  } catch (error) {
    if (seq !== requestSeq) return;
    retry = Math.min(30000, retry ? retry * 2 : 1000);
    connection("Retrying", false);
    banner(error instanceof ApiError ? error.message :
      `Service disconnected. Retrying in ${retry / 1000}s…`, true);
  } finally {
    if (seq === requestSeq) timer = setTimeout(refresh, retry || (tab === "load" || login ? 3000 : 10000));
  }
}

// Only reads are retried. Invalidate pre-action reads before starting a write.
async function mutate(task, success = "Saved") {
  if (busy || stopped) return;
  invalidate();
  busy = true;
  document.body.setAttribute("aria-busy", "true");
  banner("Working…");
  try {
    await task();
    banner(success);
  } catch (error) {
    renderSettings();
    banner(error instanceof ApiError ? error.message :
      "No confirmation received. Check the current state before retrying.", true);
  } finally {
    busy = false;
    document.body.removeAttribute("aria-busy");
    refresh();
  }
}

function write(path, data = {}, method = "POST") {
  return api(path, method, data, AbortSignal.timeout(12000));
}

function confirmAction(title, message, label, action) {
  if (busy || $("#confirm").open) return;
  $("#question").textContent = title;
  $("#consequence").textContent = message;
  $("#proceed").textContent = label;
  $("#proceed").onclick = () => {
    $("#confirm").close();
    action();
  };
  $("#confirm").showModal();
}

function quit() {
  confirmAction("Quit Switcher?", "This stops the local service and closes pending logins.", "Quit", () =>
    mutate(async () => {
      await write("quit");
      stopped = true;
      $("dialog[open]")?.close();
      connection("Stopped", false);
      $("#groups").replaceChildren();
    }, "Switcher stopped. You can close this window."));
}

export function accountPath(account) {
  return "accounts/" + encodeURIComponent(account.id);
}

export function activate(account) {
  const use = button(account.active ? "Active" : "Activate", () =>
    mutate(async () => {
      use.disabled = true;
      try {
        await write(accountPath(account) + "/activate");
      } catch (error) {
        use.disabled = false;
        throw error;
      }
    }, "Account selected"),
    account.active ? "selected" : "primary");
  use.disabled = account.inactive || account.active;
  return use;
}

export function inactive(account) {
  return button(account.inactive ? "Reactivate" : "Make inactive", () =>
    mutate(() => write(accountPath(account) + "/inactive", { inactive: !account.inactive })));
}

export function localTime(seconds) {
  return new Date(seconds * 1000).toLocaleString(undefined, {
    month: "short", day: "numeric", hour: "numeric", minute: "2-digit"
  });
}

export function meter(label, percent, bars = true) {
  const row = el("div", null, "meter");
  const known = Number.isFinite(percent);
  row.append(el("span", label), el("strong", known ? percent + "%" : "Unknown"));
  if (known && bars) {
    const bar = el("progress");
    bar.max = 100;
    bar.value = percent;
    bar.setAttribute("aria-label", label);
    row.append(bar);
  }
  return row;
}

export function usage(account, bars = true) {
  const box = el("div", null, "windows");
  const windows = account.usage?.windows || [];
  if (!windows.length) box.append(meter("Usage remaining", null));
  if (account.usage?.stale) box.append(el("small", "Stale · " + localTime(account.usage.observed_at)));
  for (const w of windows) {
    const remaining = Number.isFinite(w.used_percent) ? 100 - w.used_percent : null;
    box.append(meter((w.model || w.kind) + " remaining", remaining, bars));
    if (w.resets_at != null) box.append(el("small", "Resets " + localTime(w.resets_at)));
  }
  return box;
}

export function identity(account) {
  const head = el("div", null, "identity");
  head.append(el("strong", account.email || account.id, "address"));
  for (const [show, label] of [
    [account.profile_ready === false, "Unverified local placeholder"],
    [account.hand_picked, "Hand-picked"], [account.inactive, "Inactive"],
    [account.needs_relogin, "Login needed"], [account.reserve, `${account.reserve}% reserve`],
    [account.end_date, "Ends " + account.end_date]
  ]) {
    if (show) head.append(el("span", label, "badge"));
  }
  return head;
}

export function resetConfirmation(account) {
  const credit = account.credit_id ? " Credit ID · " + account.credit_id : "";
  const message = account.banked_reset_available || account.credit_id
    ? "Spend one observed reset credit on this account?"
    : "No available credit has been confirmed. Refresh usage first.";
  return {
    message: message + credit,
    data: {
      confirmed: true, quota_revision: account.quota_revision,
      account_revision: account.account_revision,
      ...(account.credit_id ? {credit_id: account.credit_id} : {})
    }
  };
}

function accountCard(account) {
  const reset = resetConfirmation(account);
  const card = el("article", null, "card account");
  const head = el("div", null, "heading");
  const name = identity(account);
  name.append(el("small", `${providers[account.provider]} · ${account.plan || "Plan unknown"}`));
  head.append(name, activate(account));
  const controls = el("div", null, "actions");
  controls.append(button("Reserve & end date", () => editPolicy(account)), inactive(account));
  const more = el("details");
  more.append(el("summary", "More actions"));
  const actions = el("div", null, "actions");
  const path = accountPath(account);
  actions.append(
    button("Reauthenticate", () => startLogin({
      provider: account.provider,
      account_id: account.id,
      ...(account.profile_ready ? {harness: true} : {})
    })),
    button("Use banked reset", () => confirmAction("Use a banked reset?",
      reset.message, "Use reset", () =>
        mutate(async () => {
          try {
            await write(path + "/use-reset", reset.data);
          } catch (error) {
            if (error.status === 404) throw new ApiError(404, "Banked resets are unavailable for this account.");
            throw error;
          }
        }, "Reset requested"))),
    button("Refresh usage", () => mutate(() => write(path + "/refresh"), "Harness check complete")),
    button("Remove", () => confirmAction("Remove account?",
      `Remove this ${providers[account.provider]} account and its local settings? This cannot be undone.`,
      "Remove", () => mutate(() => write(path, {}, "DELETE"), "Account removed")), "danger")
  );
  more.append(actions);
  card.append(head, usage(account), controls, more);
  return card;
}

function renderState() {
  const {accounts, settings} = snapshot;
  const ordered = snapshot.providers.toSorted((a, b) => a.sort_order - b.sort_order);
  const visible = ordered.filter(p => !p.hidden);
  const groups = $("#groups");
  if (!groups) return;
  renderSettings();
  if ($("#order")) renderProviders(ordered);
  const merged = settings.merge_accounts && !compactCard;
  const items = visible.flatMap(p => accounts.filter(a => a.provider === p.id));
  if ($("#summary")) {
    const count = (n, name) => n + " " + name + (n === 1 ? "" : "s");
    $("#summary").textContent = [
      count(items.length, "account"), items.filter(a => a.active).length + " active", count(visible.length, "provider")
    ].join(" · ");
  }
  groups.classList.toggle("dense", settings.compact_accounts);
  const content = document.createDocumentFragment();
  for (const p of merged && items.length ? [{id: "all"}] : visible) {
    const list = p.id === "all" ? items : items.filter(a => a.provider === p.id);
    if (compactCard && !list.length) continue;
    const group = el("section", null, list.length ? "group populated" : "group");
    const header = el("div", null, "heading");
    const title = el("h2", providers[p.id] || "All providers");
    title.prepend(el("span", title.textContent.slice(0, 1), "mark " + p.id));
    header.append(title);
    if (!compactCard) header.append(button("+ Add", () => openEnrollment(p.id)));
    group.append(header);
    if (!list.length && !items.length) group.append(el("p", "No accounts yet"));
    const grid = el("div", null, "grid");
    for (const account of list) {
      const card = compactCard ? compactCard(account, settings) : accountCard(account);
      card.classList.toggle("active", account.active);
      card.dataset.account = account.id;
      grid.append(card);
    }
    if (list.length) group.append(grid);
    content.append(group);
  }
  if (!content.childElementCount) content.append(el("p",
    compactCard ? "No visible accounts. Open the dashboard to add or show accounts." : "All providers are hidden. Open Providers to show them."));
  groups.replaceChildren(content);
}

function renderProviders(ordered) {
  const order = $("#order");
  const ids = ordered.map(p => p.id);
  function move(from, to) {
    if (from === to || from < 0 || to < 0 || to >= ids.length) return;
    const result = ids.slice();
    result.splice(to, 0, ...result.splice(from, 1));
    mutate(() => write("providers/order", { order: result }, "PATCH"));
  }
  order.replaceChildren(...ordered.map((p, index) => {
    const row = el("li");
    row.draggable = true;
    row.ondragstart = event => event.dataTransfer.setData("text/plain", p.id);
    row.ondragover = event => event.preventDefault();
    row.ondrop = event => {
      event.preventDefault();
      move(ids.indexOf(event.dataTransfer.getData("text/plain")), index);
    };
    row.append(el("span", providers[p.id]));
    for (const [step, arrow, direction] of [[-1, "↑", "up"], [1, "↓", "down"]]) {
      const control = button(arrow, () => move(index, index + step));
      control.setAttribute("aria-label", `Move ${providers[p.id]} ${direction}`);
      control.disabled = !ordered[index + step];
      row.append(control);
    }
    row.append(button(p.hidden ? "Show" : "Hide", () =>
      mutate(() => write(`providers/${p.id}/${p.hidden ? "show" : "hide"}`))));
    return row;
  }));
}

function toggleField(input, visible) {
  input.closest("label").hidden = !visible;
  input.disabled = !visible;
}

function editPolicy(account) {
  const select = $("#reserve");
  const custom = $("#custom-reserve");
  const end = $("#end-date");
  $("#policy .address").textContent = account.email;
  select.value = [0, 10, 20, 30, 50].includes(account.reserve) ? account.reserve : "custom";
  custom.value = account.reserve || "";
  select.onchange = () => toggleField(custom, select.value === "custom");
  select.onchange();
  end.value = account.end_date;
  $("#clear-date").onclick = () => { end.value = ""; };
  $("#override").value = String(account.auto_use_override);
  $("#fable").checked = account.auto_use_fable;
  $("#edit").onsubmit = event => {
    event.preventDefault();
    mutate(async () => {
      await write(accountPath(account), {
        reserve: Number(select.value === "custom" ? custom.value : select.value),
        end_date: end.value, auto_use_override: JSON.parse($("#override").value),
        auto_use_fable: $("#fable").checked
      }, "PATCH");
      $("#policy").close();
    });
  };
  $("#policy").showModal();
}

let login;

function renderPendingOutput(output) {
  const box = $("#login-output");
  if (!box) return;
  const text = typeof output === "string" ? output.trim() : "";
  box.textContent = text;
  box.hidden = !text;
}

function showPending(value) {
  login = value;
  $("#enrollment").hidden = !!login;
  $("#pending").hidden = !login;
  if (login) {
    const harness = !!login.harness;
    $("#login-provider").textContent = providers[login.provider] + (harness
      ? " · Complete sign-in in the official harness or cancel below."
      : " · Finish or cancel this simulated sign-in.");
    renderPendingOutput(login.output);
    $("#finish").hidden = harness;
    (harness ? $("#cancel-login") : $("#finish"))?.focus();
  } else {
    renderPendingOutput("");
  }
}

function openEnrollment(provider) {
  if (busy) return;
  $("#enrollment").reset();
  $("#method").onchange();
  if (providers[provider]) $("#provider").value = provider;
  $("#enroll").showModal();
}

function startLogin(data) {
  mutate(async () => {
    const value = await write("login", data);
    if ($("#enroll") && !$("#enroll").open) $("#enroll").showModal();
    showPending(value);
  }, "Waiting for login");
}

function endLogin(action) {
  mutate(async () => {
    await write("login", { state: login.state, action });
    closeLogin();
  }, action === "finish" ? "Login completed" : "Login cancelled");
}

function closeLogin() {
  showPending(null);
  $("#enrollment").reset();
  $("#method").onchange();
  $("#enroll")?.close();
}

function initEnrollment() {
  const form = $("#enrollment");
  const method = $("#method");
  const key = $("#key");
  for (const [value, label] of Object.entries(providers)) {
    $("#provider").add(new Option(label, value));
  }
  method.onchange = () => {
    key.value = "";
    toggleField(key, method.value === "key");
    toggleField($("#profile"), method.value === "import");
    toggleField($("#native-id"), method.value === "import");
    $("#begin").textContent = {login: "Start login", import: "Import account", key: "Add key"}[method.value];
  };
  form.onsubmit = event => {
    event.preventDefault();
    const data = { provider: $("#provider").value };
    if ($("#email").value) data.email = $("#email").value;
    if (method.value === "login") return startLogin(data);
    mutate(async () => {
      if (method.value === "key") {
        const request = write("accounts", {...data, key: key.value});
        key.value = "";
        await request;
      } else {
        data.profile = $("#profile").value;
        if ($("#native-id").value) data.native_id = $("#native-id").value;
        await write("login/import", data);
      }
      form.reset();
      method.onchange();
      $("#enroll")?.close();
    }, "Account added");
  };
  $("#cancel-login").onclick = () => endLogin("cancel");
  $("#finish").onclick = () => endLogin("finish");
  if ($("#enroll")) {
    $("#enroll").onclose = () => { key.value = ""; };
    $("#enroll").oncancel = event => {
      if (busy || login) event.preventDefault();
      if (login) endLogin("cancel");
    };
  }
  if ($("#unlock")) {
    $("#unlock-method").onchange = event => {
      $("#password").value = "";
      $("#password").autocomplete = event.target.value === "token" ? "off" : "current-password";
      $("#unlock-label").textContent = event.target.selectedOptions[0].text;
    };
    $("#unlock").onsubmit = event => {
      event.preventDefault();
      mutate(async () => {
        const value = $("#password").value;
        const request = write("auth/login", $("#unlock-method").value === "token"
          ? {token: value.trim()} : {password: value});
        $("#password").value = "";
        sessionStorage.setItem("switcher.session", (await request).session);
        location.assign(location.search === "?compact" ? "/compact" : "/");
      }, "Unlocked");
    };
  }
}

const storageKey = "switcher.appearance";
const defaults = {
  mode: "system", theme: "graphite", blur: false,
  colors: ["#7264df", "#238d92", "#ce6947", "#629644", "#d8578b", "#4884c5", "#b6872b", "#87728f"]
};
const previews = "BroadcastChannel" in window ? new BroadcastChannel(storageKey) : null;

function savedAppearance() {
  try {
    const value = JSON.parse(localStorage.getItem(storageKey));
    if (["system", "dark", "light"].includes(value?.mode) &&
        /^(graphite|tide|ember|custom[1-8])$/.test(value.theme) &&
        Array.isArray(value.colors) && value.colors.length === 8 &&
        value.colors.every(color => /^#[0-9a-f]{6}$/i.test(color))) return value;
  } catch { /* Blocked or invalid browser storage. */ }
  return defaults;
}

// Keep the variable in a stylesheet so custom themes never add style attributes.
const customTheme = new CSSStyleSheet();
document.adoptedStyleSheets.push(customTheme);

function applyAppearance(value) {
  const root = document.documentElement;
  root.dataset.mode = value.mode;
  root.dataset.theme = value.theme;
  root.classList.toggle("private", !!value.blur);
  const slot = Number(value.theme.slice(6)) - 1;
  const accent = value.colors[slot];
  customTheme.replaceSync(value.theme.startsWith("custom") && /^#[0-9a-f]{6}$/i.test(accent)
    ? `:root { --accent: ${accent} }` : "");
}

let draft;
function displayAppearance(value) {
  applyAppearance(value);
  if (!$("#appearance")) return;
  $("#mode").value = value.mode;
  $("#theme").value = value.theme;
  $("#blur").checked = value.blur;
  const slot = Number(value.theme.slice(6)) - 1;
  toggleField($("#accent"), value.theme.startsWith("custom"));
  $("#accent").value = value.colors[slot] || value.colors[0];
}

function cancelPreview() {
  if (draft) previews?.postMessage(null);
  draft = null;
  displayAppearance(savedAppearance());
}

export function initAppearance() {
  displayAppearance(savedAppearance());
  window.addEventListener("storage", event => {
    if (event.key === storageKey && !draft) displayAppearance(savedAppearance());
  });
  previews?.addEventListener("message", event => {
    if (!draft) displayAppearance(event.data || savedAppearance());
  });
  if (!$("#appearance")) return;
  $("#appearance").oninput = event => {
    draft ??= structuredClone(savedAppearance());
    draft.mode = $("#mode").value;
    draft.theme = $("#theme").value;
    draft.blur = $("#blur").checked;
    if (event.target.id === "accent") draft.colors[Number(draft.theme.slice(6)) - 1] = event.target.value;
    displayAppearance(draft);
    previews?.postMessage(draft);
  };
  $("#cancel-theme").onclick = cancelPreview;
  $("#settings").onclose = cancelPreview;
  window.addEventListener("pagehide", cancelPreview);
  $("#save-theme").onclick = () => {
    if (!draft) return;
    try {
      localStorage.setItem(storageKey, JSON.stringify(draft));
      cancelPreview();
      banner("Appearance saved");
    } catch {
      banner("Browser storage unavailable. Appearance could not be saved.", true);
    }
  };
}

function renderSettings() {
  for (const input of all("#preferences input")) {
    input.disabled = !snapshot;
    input.checked = !!snapshot?.settings[input.name];
  }
}

let powerEdited = false;
let deadline;

function initPower() {
  $("#power").oninput = () => { powerEdited = true; };
  $("#power").onsubmit = event => {
    event.preventDefault();
    const duration = $("#awake-duration").value;
    const seconds = {"30m":1800, "1h":3600, "2h":7200, "4h":14400}[duration];
    const battery = $("#awake-battery").value;
    const data = {
      enabled: $("#awake").checked, battery: battery === "" ? null : Number(battery),
      display_sleep: !$("#awake-display").checked, lid: $("#awake-lid").checked
    };
    if (seconds) data.seconds = seconds;
    if (duration === "until") data.until = deadline;
    mutate(async () => {
      await write("awake", data);
      powerEdited = false;
    }, "Power settings applied");
  };
  $("#autostart").onchange = event =>
    mutate(() => write("autostart", {enabled: event.target.checked}), "Startup preference saved");
  $("#settings").addEventListener("close", () => { powerEdited = false; });
}

function renderPower(awake, autostart) {
  const status = $("#desktop-status");
  status.classList.toggle("running", !!awake?.enabled);
  status.textContent = awake?.enabled
    ? "Sleep inhibitor active · " + (awake.until ? "until " + localTime(awake.until) : "indefinite")
    : "Sleep inhibitor inactive · " + (awake?.state || "status unavailable");
  if (awake?.battery != null) status.textContent += " · Battery " + awake.battery + "%";
  if (awake && !powerEdited) {
    deadline = awake.until;
    $("#awake").checked = awake.enabled;
    $('#awake-duration option[value="until"]').hidden = !deadline;
    $("#awake-duration").value = deadline ? "until" : "indefinite";
    $("#awake-display").checked = !awake.display_sleep;
    $("#awake-lid").checked = awake.lid;
    $("#awake-battery").value = awake.battery_cutoff ?? "";
  }
  $("#autostart").checked = !!autostart?.enabled;
  $("#startup-status").textContent = autostart?.status || "";
}

// Older services expose the same conversation pins inside the scope registry.
let scopedPins = false;
async function readPins(get) {
  if (!scopedPins) {
    const [status, result] = await Promise.all([get("desktop-relay/status"), get("desktop-relay/pins")]);
    if (result) return {status, pins: result.pins ?? result};
  }
  const status = await get("desktop-relay");
  const pins = (status?.scopes || []).flatMap(({scope, conversations}) =>
    Object.entries(conversations).map(([conversation_id, account_id]) => ({scope, conversation_id, account_id})));
  return {status, pins, scoped: true};
}

async function changePin(scope, conversation_id, account_id) {
  if (!scopedPins) {
    return write(account_id ? "desktop-relay/pin" : "desktop-relay/unpin", {scope, conversation_id, account_id});
  }
  if (![scope, conversation_id].every(id => /^[\w.~-]+$/.test(id) && id !== "." && id !== "..")) {
    throw new ApiError(400, "Use letters, numbers, dots, underscores, hyphens or tildes for scope and conversation.");
  }
  if (account_id) await write("desktop-relay/scopes", {scope});
  return write(`desktop-relay/scopes/${scope}/conversations/${conversation_id}/account`,
    {account_id}, account_id ? "POST" : "DELETE");
}

function renderPins({status, pins, scoped}) {
  scopedPins = !!scoped;
  $("#relay-status").textContent = status
    ? "Relay " + (status.running ? "running" : "stopped") + (status.configured ? " · Configured" : "")
    : "Relay status unavailable";
  $("#pin-accounts").replaceChildren(...snapshot.accounts.map(a =>
    new Option((providers[a.provider] || a.provider) + " · " + a.id, a.id)));
  $("#pins").replaceChildren(...pins.map(({scope, conversation_id, account_id}) => {
    const row = el("div", null, "actions");
    row.append(el("small", `${scope} / ${conversation_id} → ${account_id}`),
      button("Unpin", () => mutate(() => changePin(scope, conversation_id), "Conversation unpinned")));
    return row;
  }));
}

function initPins() {
  $("#pin").onsubmit = event => {
    event.preventDefault();
    const [scope, conversation, account] = all("#pin input").map(input => input.value.trim());
    if (!scope || !conversation || !account) return banner("Enter a scope, conversation and account.", true);
    mutate(() => changePin(scope, conversation, account), "Conversation pinned");
  };
  $("#claude-sync").onsubmit = event => {
    event.preventDefault();
    const id = $("#sync-session").value.trim();
    const reference = $("#sync-reference").value.trim();
    if (!!id !== !!reference) return banner("Provide both a session ID and its local reference.", true);
    confirmAction("Sync Claude sessions?", "Merge session references into the local index.", "Sync",
      () => mutate(async () => {
        const data = {confirmed: true};
        if (id) data.sessions = {[id]: reference};
        const result = await write("claude/sync", data);
        $("#sync-status").textContent = result.sessions == null ? "Sync complete" : "Indexed sessions · " + result.sessions;
      }, "Sync complete"));
  };
}

function renderDevices(list, devices, phone) {
  list.replaceChildren();
  if (!devices.length) list.append(el("p", phone ? "No phone sessions" : "No paired devices"));
  for (const device of devices) {
    const row = el("div", null, "actions");
    const state = device.state || (device.revoked ? "revoked" : "paired");
    row.append(el("small", (device.name ? device.name + " · " : "") + device.id + " · " + state));
    if (phone && state === "pending") {
      const decisions = $("#phone-decision").content.cloneNode(true);
      for (const choice of decisions.querySelectorAll("button")) {
        choice.onclick = () => mutate(() => write("phone/" + choice.dataset.action, {id:device.id}));
      }
      row.append(decisions);
    } else if (phone ? state === "approved" : !device.revoked) {
      const base = phone ? "phone" : "remote/host";
      row.append(button("Revoke", () => confirmAction("Revoke access?", "Disconnect " + (device.name || device.id) + "?", "Revoke",
        () => mutate(() => write(base + "/devices/" + encodeURIComponent(device.id), {}, "DELETE")))));
    }
    list.append(row);
  }
}

let pairingTimer;
function clearPairing() {
  clearTimeout(pairingTimer);
  $("#pairing-code").hidden = true;
  $("#pairing-code").replaceChildren();
}

let hostMode;
function renderAccess(remote, phone) {
  $("#host-access").checked = remote.enabled;
  $("#tailnet").checked = remote.tailnet;
  $("#phone-access").checked = phone.enabled;
  if (!remote.enabled) clearPairing();
  if (hostMode !== remote.mode) $("#health-status").textContent = "";
  hostMode = remote.mode;
  $("#host-status").textContent = (hostMode ? "Mode · " + hostMode : "Disconnected") +
    (remote.scope ? " · " + remote.scope : "");
  $("#use-host").textContent = hostMode?.toLowerCase() === "local" ? "Use host" : "Work locally";
  renderDevices($("#devices"), remote.devices, false);
  renderDevices($("#phone-devices"), phone.devices, true);
}

function initAccess() {
  for (const [id,path] of [["host-access","remote/host"], ["phone-access","phone/access"], ["tailnet","remote/host/tailnet"]]) {
    $("#" + id).onchange = event => mutate(() => write(path, {enabled:event.target.checked}));
  }
  $("#pairing").onclick = () => mutate(async () => {
    clearPairing();
    const {code, expires_in} = await write("remote/host/pairing");
    if (!$("#settings").open) return;
    const output = $("#pairing-code");
    const expiry = new Date(Date.now() + expires_in * 1000);
    output.replaceChildren(el("strong", code), el("span", "Expires " + expiry.toLocaleTimeString()));
    output.hidden = false;
    pairingTimer = setTimeout(clearPairing, expires_in * 1000);
  }, "Pairing code ready");
  $("#connect").onsubmit = event => {
    event.preventDefault();
    const connect = () => mutate(async () => {
      const data = {address: $("#host-address").value.trim(), code: $("#host-code").value.trim(),
        name: $("#host-name").value.trim(), confirmed: !!hostMode};
      $("#host-code").value = "";
      await write("remote/connect", data);
      clearPairing();
    }, "Host connected");
    if (hostMode) confirmAction("Replace host?", "Disconnect the current host and pair again.", "Connect", connect);
    else connect();
  };
  $("#disconnect").onclick = () => mutate(() => write("remote/disconnect", {confirmed:true}), "Disconnected");
  $("#use-host").onclick = () => mutate(() =>
    write("remote/use-host", {enabled:hostMode?.toLowerCase() === "local"}));
  $("#health-check").onclick = () => mutate(async () => {
    const output = $("#health-status");
    output.textContent = "";
    let result;
    try {
      result = await write("remote/health-check");
    } catch (error) {
      if (error.status !== 404) throw error;
      // The original GET also runs a health check and updates the client mode.
      result = await api("remote", "GET", undefined, AbortSignal.timeout(10000));
    }
    output.textContent = result.status ?? result.mode ?? (result.healthy == null
      ? "No connected host" : result.healthy ? "Healthy" : "Unreachable");
  }, "Health check complete");

  const passwordData = change => {
    const current = $("#current-password").value;
    const data = current ? {current_password: current} : {};
    if (change) data.password = $("#new-password").value;
    else data.confirmed = true;
    $("#set-password").reset();
    return data;
  };
  $("#set-password").onsubmit = event => {
    event.preventDefault();
    mutate(() => write("auth/password", passwordData(true)), "Password saved");
  };
  $("#disable-password").onclick = () => confirmAction("Disable password?",
    "Unlocking will require the management token.", "Disable",
    () => mutate(() => write("auth/disable", passwordData(false)), "Password disabled"));
  $("#rotate-device-token").onclick = () => confirmAction("Rotate management token?",
    "The old token will stop working. Use the new private token file for future unlocks.", "Rotate",
    () => mutate(() => write("auth/rotate-device-token", {confirmed:true}), "Management token rotated"));
  $("#settings").addEventListener("close", () => {
    clearPairing();
    $("#host-code").value = "";
    $("#set-password").reset();
  });
}

function initSettings() {
  renderSettings();
  $("#open-settings").onclick = () => {
    $("#settings").showModal();
    refresh();
  };
  $("#import-logs").onclick = () => mutate(() => write("tokens/refresh"), "Local log import complete");
  $("#check-update").onclick = () => mutate(async () => {
    const result = await write("update/check");
    $("#release").textContent = result.version + (result.available ? " available" : " installed");
  }, "Signature verified");
  $("#install-update").onclick = () => confirmAction("Install signed update?",
    "Replace the installed binary with the verified local bundle. Restart to use the new version.",
    "Install", () => mutate(() => write("update", {confirmed:true}), "Installation checked"));
  $("#test-codex").onclick = () => mutate(() => write("cli-setup/codex/test"), "Codex identity and rate limits verified");
  $("#enable-codex").onclick = () => mutate(() => write("cli-setup/codex/install"));
  $("#restore-codex").onclick = () => confirmAction("Restore Codex?", "Undo managed config edits and stop overriding CODEX_HOME on new launches.", "Restore",
    () => mutate(() => write("cli-setup/codex/restore")));
  $("#agy-local").onclick = () => mutate(() => write("antigravity/local/mode", {mode:"local"}));
  $("#agy-multi").onclick = () => confirmAction("Use multiple profiles?", "Allow the selected profile to control new Antigravity launches.",
    "Enable", () => mutate(() => write("antigravity/local/mode", {mode:"multi", confirmed:true})));
  $("#agy-sync").onclick = () => mutate(() => write("antigravity/local/sync"));
  $("#agy-off").onclick = () => mutate(() => write("antigravity/local/disable"));
  initPower();
  initPins();
  initAccess();
  const lock = all => mutate(async () => {
    await write(all ? "auth/sessions" : "auth/logout", {}, all ? "DELETE" : "POST");
    sessionStorage.removeItem("switcher.session");
    location.replace("/login");
  }, "Locked");
  $("#logout").onclick = () => lock(false);
  $("#revoke-all").onclick = () => lock(true);
  $("#preferences").onchange = event => {
    const {name, checked} = event.target;
    if (busy) return renderSettings();
    mutate(() => write("settings", {[name]: checked}, "PATCH"));
  };
  $("#skill").onsubmit = event => {
    event.preventDefault();
    const action = event.submitter.value;
    const dir = $("#directory").value.trim();
    mutate(async () => {
      const result = action === "inspect"
        ? await api("agent-skill" + (dir ? "?dir=" + encodeURIComponent(dir) : ""), "GET", undefined, AbortSignal.timeout(10000))
        : await write("agent-skill", dir ? {action, dir} : {action});
      const status = result.modified ? "User edited" : result.installed ? "Installed" : "Not installed";
      $("#skill-status").textContent = status + " · " + result.dir;
    }, "Skill status updated");
  };
}

export function table(rows, empty) {
  if (!rows?.length) return el("p", empty);
  const list = el("dl");
  for (const [key, value] of rows) {
    list.append(el("dt", key), el("dd", value ?? "Unknown"));
  }
  return list;
}

function renderUsage(data) {
  const measure = $("#measure").value;
  const by = $("#breakdown").value;
  const rows = data?.[by]?.map(item => {
    let value = item[measure];
    if (Number.isFinite(value)) {
      value = value.toLocaleString(undefined, measure === "cost" ? {style: "currency", currency: "USD"} : {});
    }
    return [item[by] ?? item.date ?? item.name, value];
  });
  const title = $("#breakdown").selectedOptions[0].text + " · " + $("#measure").selectedOptions[0].text;
  $("#ledger").replaceChildren(el("h2", title), table(rows, "No usage collected for this range yet."));
}

function renderInsights(data, limits) {
  const panels = [
    ["Archive totals", data?.totals], ["Activity", data?.activity], ["Streaks", data?.streaks],
    ["Heatmap", data?.heatmap], ["Busiest hours", data?.hours], ["Model use", data?.models],
    ["Burn rate", limits?.burn_rate], ["Forecast", limits?.forecast], ["Drain", limits?.drain],
    ["Reset history", data?.resets], ["Switch history", data?.switches]
  ];
  $("#history").replaceChildren(...panels.map(([title, value]) => {
    const card = el("article", null, "card");
    card.append(el("h2", title));
    if (title === "Heatmap" && value?.length) {
      const map = el("div", null, "heatmap");
      for (const day of value) {
        const cell = el("span", day.count ?? "–");
        cell.title = day.date;
        cell.classList.toggle("filled", day.count > 0);
        map.append(cell);
      }
      card.append(map);
    } else if (Array.isArray(value)) {
      card.append(table(value.map(item => [item.date ?? item.label, item.value]), "No activity recorded"));
    } else if (value && typeof value === "object") {
      card.append(table(Object.entries(value), "No data collected"));
    } else {
      card.append(el("p", value ?? "Unknown · no data collected"));
    }
    return card;
  }));
}

function machine(title, readings) {
  const card = el("article", null, "card machine");
  card.append(el("h2", title));
  const metrics = [["CPU", readings?.cpu], ["Memory", readings?.memory], ["GPU", readings?.gpu]];
  if ($("#layout").value === "peak") metrics.sort((a, b) => (b[1] ?? -1) - (a[1] ?? -1));
  for (const [label, value] of metrics) {
    const row = meter(label, value);
    if (Number.isFinite(value)) row.dataset.percent = value;
    card.append(row);
  }
  return card;
}

function renderLoad(host, fleet, apps, peers) {
  const machines = $("#machines");
  const cards = (fleet?.hosts || []).map(peer => machine(peer.name, peer));
  const layout = $("#layout").value;
  const automatic = machines.clientWidth >= 640 && cards.length < 3 ? "rings" : "rows";
  machines.dataset.layout = layout === "auto" ? automatic : layout;
  machines.replaceChildren(machine("This computer", host), ...cards);
  if (!cards.length) machines.append(machine("Fleet · awaiting reports", null));
  if ($("#apps").open) {
    const rows = [...(apps?.apps || []), ...(peers?.apps || [])].map(app => [
      app.name, Number.isFinite(app.cpu) ? app.cpu + "% CPU" : "Unknown"
    ]);
    $("#programs").replaceChildren(table(rows, "Per-app readings unavailable"));
  }
}

// Return a render function so the same sequence check protects every view.
async function readView(signal) {
  const get = path => optional(path, signal);
  if (login) {
    const result = await get("login/" + encodeURIComponent(login.state));
    return () => {
      if (result?.status === "pending") {
        login = result;
        renderPendingOutput(result.output);
        return;
      }
      closeLogin();
      banner(result ? "Login " + result.status : "Login expired. Start again.", !result);
    };
  }
  if ($("#unlock")) {
    const status = await get("auth/status");
    return () => {
      $("#access").textContent = !status ? "Password protection unavailable on this local service." :
        status.locked ? "Use your private state.db.token file or the local password if configured." : "Unlocked";
      $("#unlock").hidden = !status?.locked;
      $("#add").hidden = !!status?.locked;
    };
  }
  if ($("#settings")?.open) {
    const [awake, autostart, update, setup, handback, agy, remote, phone, relay] = await Promise.all([
      get("awake"), get("autostart"), get("update"), get("cli-setup"), get("handback"),
      get("antigravity/local"), get("remote"), get("phone"), readPins(get)
    ]);
    return () => {
      if (!$("#settings").open) return;
      renderPower(awake, autostart);
      renderPins(relay);
      renderAccess(remote, phone);
      $("#setup-status").textContent = "Codex · " + setup.codex + (setup.managed_profiles ? " · Managed profiles" : " · Native launch");
      $("#handback").textContent = handback.handed_back ? "Re-enable management" : "Hand back";
      $("#handback").onclick = () => confirmAction($("#handback").textContent + "?",
        handback.handed_back ? "Restore managed launchers." : "Suspend launchers and restore native configuration. An eligible selected file login may be transferred if the native login is missing.",
        "Continue", () => mutate(() => write("handback", {enabled: !handback.handed_back, confirmed:true})));
      $("#agy-status").textContent = "Antigravity · " + agy.mode + (agy.usage ? " · " + agy.usage.status_line : "");
      $("#update").textContent = update?.status || "Update status unavailable";
    };
  }
  if (tab === "usage") {
    const result = await get("tokens?range=" + $("#usage-range").value);
    return () => renderUsage(result);
  }
  if (tab === "insights") {
    const range = "?range=" + $("#insight-range").value;
    const options = "&burn=" + $("#burn").value + "&forecast=" + $("#forecast").value;
    const data = await Promise.all([get("insights" + range), get("insights/limits" + range + options)]);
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
        item.setAttribute("aria-selected", selected);
        item.tabIndex = selected ? 0 : -1;
        $("#" + item.getAttribute("aria-controls")).hidden = !selected;
      }
      onSelect(node.getAttribute("aria-controls"));
    };
    node.onkeydown = event => {
      const next = {
        ArrowLeft: index - 1, ArrowRight: index + 1, Home: 0, End: tabs.length - 1
      }[event.key];
      if (next == null) return;
      event.preventDefault();
      const target = tabs[(next + tabs.length) % tabs.length];
      target.focus();
      target.click();
    };
  });
}

function initDashboard() {
  initTabs(selected => {
    tab = selected;
    refresh();
  });
  for (const select of all("main select")) select.onchange = refresh;
  $("#apps").ontoggle = () => {
    if (!$("#apps").open) $("#programs").replaceChildren();
    refresh();
  };
  $("#add-account").onclick = () => openEnrollment();
  $("#manage-providers").onclick = () => $("#providers").showModal();
  $("#compact-link").onclick = event => {
    event.preventDefault();
    window.open("/compact", "_blank", "popup,noopener,width=430,height=680");
  };
  initSettings();
}

export function start(card) {
  compactCard = card;
  initAppearance();
  if ($("#enrollment")) initEnrollment();
  if ($("#accounts")) initDashboard();
  if ($("#quit")) $("#quit").onclick = quit;
  if ($("#refresh")) $("#refresh").onclick = refresh;
  for (const close of all("[data-close]")) close.onclick = () => {
    if (busy) return;
    if (login && close.closest("#enroll")) return endLogin("cancel");
    close.closest("dialog").close();
  };
  document.addEventListener("click", event => {
    if (event.detail > 1 && event.target.closest(".account button, #proceed, #begin, #finish, #quit")) {
      event.preventDefault();
      event.stopPropagation();
    }
  }, true);
  document.addEventListener("visibilitychange", refresh);
  window.addEventListener("focus", refresh);
  window.addEventListener("online", refresh);
  window.addEventListener("pageshow", event => { if (event.persisted) refresh(); });
  window.addEventListener("pagehide", invalidate);
  refresh();
}

if (document.body.matches(".dashboard, .login")) start();
