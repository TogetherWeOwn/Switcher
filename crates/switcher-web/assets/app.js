import {
  accountPath, button, el, formatBytes, formatCompact, formatRelativeAge, formatUsd,
  identity, initAppearance, initTabs, localTime, meter, providerLogo,
  providers, refreshRelativeTimes, resetConfirmation, svgEl, table, toggleField, usage
} from "./ui.js";

const $ = selector => document.querySelector(selector);
const all = selector => [...document.querySelectorAll(selector)];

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
      } else {
        refreshRelativeTimes();
      }
    }
    const render = await fetchViewRenderer(signal);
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

function accountCard(account, merged = false) {
  const reset = resetConfirmation(account);
  const cls = ["card", "account", account.inactive ? "is-inactive" : ""].filter(Boolean).join(" ");
  const card = el("article", null, cls);
  card.setAttribute("data-provider", account.provider);
  const head = el("div", null, "heading account-head");
  const name = identity(account);
  if (merged) name.querySelector(".identity-line")?.prepend(providerLogo(account.provider));
  const prefix = [merged ? (providers[account.provider] || account.provider) : null, account.plan || "Plan unknown"]
    .filter(Boolean).join(" · ");
  const age = formatRelativeAge(account.usage?.observed_at);
  const sub = el("small", [prefix, age].filter(Boolean).join(" · "), "account-sub");
  if (Number.isFinite(account.usage?.observed_at)) {
    sub.dataset.observedAt = String(account.usage.observed_at);
    sub.dataset.subPrefix = prefix;
  }
  name.append(sub);
  head.append(name, activate(account));

  const foot = el("div", null, "account-foot");
  const controls = el("div", null, "actions");
  controls.append(button("Reserve & end date", () => editPolicy(account)), inactive(account));
  const more = el("details", null, "more-menu");
  more.append(el("summary", "More actions"));
  const actions = el("div", null, "actions");
  const path = accountPath(account);
  actions.append(
    button("Reauthenticate", () => startLogin({
      provider: account.provider,
      account_id: account.id,
      ...(account.profile_ready ? { harness: true } : {})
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
  foot.append(controls, more);
  card.append(head, usage(account), foot);
  return card;
}

function renderState() {
  const { accounts, settings } = snapshot;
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
  document.body.classList.toggle("is-compact-cards", !!settings.compact_accounts && !compactCard);
  const content = document.createDocumentFragment();
  for (const p of merged && items.length ? [{ id: "all" }] : visible) {
    const list = p.id === "all" ? items : items.filter(a => a.provider === p.id);
    if (compactCard && !list.length) continue;
    const group = el("section", null, list.length ? "group populated" : "group");
    group.setAttribute("data-provider", p.id);
    const header = el("div", null, "heading group-head");
    const title = el("h2");
    title.append(providerLogo(p.id), el("span", providers[p.id] || "All providers"));
    if (list.length) title.append(el("span", String(list.length), "count-pill"));
    header.append(title);
    if (!compactCard) header.append(button("+ Add", () => openEnrollment(p.id), "add-provider"));
    group.append(header);
    if (!list.length && !items.length) group.append(el("p", "No accounts yet"));
    const grid = el("div", null, settings.compact_accounts && !compactCard ? "grid" : "account-frame");
    for (const account of list) {
      const card = compactCard ? compactCard(account, settings) : accountCard(account, merged);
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
    row.append(providerLogo(p.id), el("span", providers[p.id]));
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
    $("#begin").textContent = { login: "Start login", import: "Import account", key: "Add key" }[method.value];
  };
  form.onsubmit = event => {
    event.preventDefault();
    const data = { provider: $("#provider").value };
    if ($("#email").value) data.email = $("#email").value;
    if (method.value === "login") return startLogin(data);
    mutate(async () => {
      if (method.value === "key") {
        const request = write("accounts", { ...data, key: key.value });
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
          ? { token: value.trim() } : { password: value });
        $("#password").value = "";
        sessionStorage.setItem("switcher.session", (await request).session);
        location.assign(location.search === "?compact" ? "/compact" : "/");
      }, "Unlocked");
    };
  }
}

function renderSettings() {
  for (const input of all("#preferences input")) {
    input.disabled = !snapshot;
    input.checked = !!snapshot?.settings[input.name];
  }
  const ladderReset = $(".ladder .is-dashed");
  if (ladderReset && snapshot) {
    ladderReset.classList.toggle("is-on", !!snapshot.settings.auto_use_reset);
  }
}

let powerEdited = false;
let deadline;

function initPower() {
  $("#power").oninput = () => { powerEdited = true; };
  $("#power").onsubmit = event => {
    event.preventDefault();
    const duration = $("#awake-duration").value;
    const seconds = { "30m": 1800, "1h": 3600, "2h": 7200, "4h": 14400 }[duration];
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
    mutate(() => write("autostart", { enabled: event.target.checked }), "Startup preference saved");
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

async function readPins(get) {
  const status = await get("desktop-relay");
  const pins = (status?.scopes || []).flatMap(({ scope, conversations }) =>
    Object.entries(conversations).map(([conversation_id, account_id]) => ({ scope, conversation_id, account_id })));
  return { status, pins };
}

async function changePin(scope, conversation_id, account_id) {
  if (![scope, conversation_id].every(id => /^[\w.~-]+$/.test(id) && id !== "." && id !== "..")) {
    throw new ApiError(400, "Use letters, numbers, dots, underscores, hyphens or tildes for scope and conversation.");
  }
  if (account_id) await write("desktop-relay/scopes", { scope });
  return write(`desktop-relay/scopes/${scope}/conversations/${conversation_id}/account`,
    { account_id }, account_id ? "POST" : "DELETE");
}

function renderPins({ status, pins }) {
  $("#relay-status").textContent = status
    ? "Relay " + (status.running ? "running" : "stopped") + (status.configured ? " · Configured" : "")
    : "Relay status unavailable";
  $(".relay-hero")?.classList.toggle("is-running", !!status?.running);
  $("#pin-accounts").replaceChildren(...snapshot.accounts.map(a =>
    new Option((providers[a.provider] || a.provider) + " · " + a.id, a.id)));
  $("#pins").replaceChildren(...pins.map(({ scope, conversation_id, account_id }) => {
    const row = el("div", null, "actions pin-row");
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
        const data = { confirmed: true };
        if (id) data.sessions = { [id]: reference };
        const result = await write("claude/sync", data);
        $("#sync-status").textContent = result.sessions == null ? "Sync complete" : "Indexed sessions · " + result.sessions;
      }, "Sync complete"));
  };
}

function renderDevices(list, devices, phone) {
  list.replaceChildren();
  if (!devices.length) list.append(el("p", phone ? "No phone sessions" : "No paired devices"));
  for (const device of devices) {
    const row = el("div", null, "actions device-row");
    const state = device.state || (device.revoked ? "revoked" : "paired");
    row.append(el("small", (device.name ? device.name + " · " : "") + device.id + " · " + state));
    if (phone && state === "pending") {
      const decisions = $("#phone-decision").content.cloneNode(true);
      for (const choice of decisions.querySelectorAll("button")) {
        choice.onclick = () => mutate(() => write("phone/" + choice.dataset.action, { id: device.id }));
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
  for (const [id, path] of [["host-access", "remote/host"], ["phone-access", "phone/access"], ["tailnet", "remote/host/tailnet"]]) {
    $("#" + id).onchange = event => mutate(() => write(path, { enabled: event.target.checked }));
  }
  $("#pairing").onclick = () => mutate(async () => {
    clearPairing();
    const { code, expires_in } = await write("remote/host/pairing");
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
      const data = {
        address: $("#host-address").value.trim(), code: $("#host-code").value.trim(),
        name: $("#host-name").value.trim(), confirmed: !!hostMode
      };
      $("#host-code").value = "";
      await write("remote/connect", data);
      clearPairing();
    }, "Host connected");
    if (hostMode) confirmAction("Replace host?", "Disconnect the current host and pair again.", "Connect", connect);
    else connect();
  };
  $("#disconnect").onclick = () => mutate(() => write("remote/disconnect", { confirmed: true }), "Disconnected");
  $("#use-host").onclick = () => mutate(() =>
    write("remote/use-host", { enabled: hostMode?.toLowerCase() === "local" }));
  $("#health-check").onclick = () => mutate(async () => {
    const output = $("#health-status");
    output.textContent = "";
    const result = await write("remote/health-check");
    output.textContent = result.status ?? result.mode ?? (result.healthy == null
      ? "No connected host" : result.healthy ? "Healthy" : "Unreachable");
  }, "Health check complete");

  const passwordData = change => {
    const current = $("#current-password").value;
    const data = current ? { current_password: current } : {};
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
    () => mutate(() => write("auth/rotate-device-token", { confirmed: true }), "Management token rotated"));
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
    "Install", () => mutate(() => write("update", { confirmed: true }), "Installation checked"));
  $("#test-codex").onclick = () => mutate(() => write("cli-setup/codex/test"), "Codex identity and rate limits verified");
  $("#enable-codex").onclick = () => mutate(() => write("cli-setup/codex/install"));
  $("#restore-codex").onclick = () => confirmAction("Restore Codex?", "Undo managed config edits and stop overriding CODEX_HOME on new launches.", "Restore",
    () => mutate(() => write("cli-setup/codex/restore")));
  $("#agy-local").onclick = () => mutate(() => write("antigravity/local/mode", { mode: "local" }));
  $("#agy-multi").onclick = () => confirmAction("Use multiple profiles?", "Allow the selected profile to control new Antigravity launches.",
    "Enable", () => mutate(() => write("antigravity/local/mode", { mode: "multi", confirmed: true })));
  $("#agy-sync").onclick = () => mutate(() => write("antigravity/local/sync"));
  $("#agy-off").onclick = () => mutate(() => write("antigravity/local/disable"));
  initPower();
  initPins();
  initAccess();
  const lock = allSessions => mutate(async () => {
    await write(allSessions ? "auth/sessions" : "auth/logout", {}, allSessions ? "DELETE" : "POST");
    sessionStorage.removeItem("switcher.session");
    location.replace("/login");
  }, "Locked");
  $("#logout").onclick = () => lock(false);
  $("#revoke-all").onclick = () => lock(true);
  $("#preferences").onchange = event => {
    const { name, checked } = event.target;
    if (busy) return renderSettings();
    mutate(() => write("settings", { [name]: checked }, "PATCH"));
  };
  $("#skill").onsubmit = event => {
    event.preventDefault();
    const action = event.submitter.value;
    const dir = $("#directory").value.trim();
    mutate(async () => {
      const result = action === "inspect"
        ? await api("agent-skill" + (dir ? "?dir=" + encodeURIComponent(dir) : ""), "GET", undefined, AbortSignal.timeout(10000))
        : await write("agent-skill", dir ? { action, dir } : { action });
      const status = result.modified ? "User edited" : result.installed ? "Installed" : "Not installed";
      $("#skill-status").textContent = status + " · " + result.dir;
    }, "Skill status updated");
  };
}

let chartSeq = 0;

function smoothPath(points, minY, maxY) {
  if (!points.length) return "";
  if (points.length === 1) return `M${points[0][0].toFixed(1)} ${points[0][1].toFixed(1)}`;
  let d = `M${points[0][0].toFixed(1)} ${points[0][1].toFixed(1)}`;
  for (let i = 0; i < points.length - 1; i++) {
    const p0 = points[Math.max(0, i - 1)];
    const p1 = points[i];
    const p2 = points[i + 1];
    const p3 = points[Math.min(points.length - 1, i + 2)];
    const cp1x = p1[0] + (p2[0] - p0[0]) / 6;
    const cp1y = Math.min(maxY, Math.max(minY, p1[1] + (p2[1] - p0[1]) / 6));
    const cp2x = p2[0] - (p3[0] - p1[0]) / 6;
    const cp2y = Math.min(maxY, Math.max(minY, p2[1] - (p3[1] - p1[1]) / 6));
    d += ` C${cp1x.toFixed(1)} ${cp1y.toFixed(1)} ${cp2x.toFixed(1)} ${cp2y.toFixed(1)} ${p2[0].toFixed(1)} ${p2[1].toFixed(1)}`;
  }
  return d;
}

function finiteNumber(value) {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function buildUsageChart(daily, measure) {
  const wrap = el("div", null, "usage-chart-box");
  if (!daily?.length) {
    wrap.append(el("p", "No daily readings for this range yet.", "empty-note"));
    return wrap;
  }
  const vals = daily.map(d => finiteNumber(d[measure]));
  const knownVals = vals.filter(v => v != null);
  if (!knownVals.length) {
    wrap.append(el("p", measure === "cost" ? "Pricing unavailable for this range." : "No daily readings for this range yet.", "empty-note"));
    return wrap;
  }
  const maxVal = Math.max(1, ...knownVals);
  const padL = 62, padR = 14, padT = 14, padB = 26;
  const W = 560, H = 240;
  const plotW = W - padL - padR;
  const plotH = H - padT - padB;
  const gradId = `ug-${++chartSeq}`;
  const kids = [
    svgEl("defs", {}, [
      svgEl("linearGradient", { id: gradId, x1: 0, y1: 0, x2: 0, y2: 1 }, [
        svgEl("stop", { offset: "0", class: "chart-stop-top" }),
        svgEl("stop", { offset: "1", class: "chart-stop-bot" })
      ])
    ])
  ];
  for (let t = 0; t <= 4; t++) {
    const frac = t / 4;
    const y = padT + plotH * (1 - frac);
    const v = maxVal * frac;
    const lbl = measure === "cost" ? (v === 0 ? "$0" : formatUsd(v, v >= 1000)) : formatCompact(v);
    kids.push(svgEl("line", { x1: padL, y1: y.toFixed(1), x2: W - padR, y2: y.toFixed(1), class: "chart-grid" }));
    const txt = svgEl("text", { x: padL - 8, y: (y + 4).toFixed(1), "text-anchor": "end", class: "chart-axis-text" });
    txt.textContent = lbl;
    kids.push(txt);
  }
  const runs = [];
  let run = [];
  daily.forEach((d, i) => {
    const v = vals[i];
    if (v == null) {
      if (run.length) { runs.push(run); run = []; }
      return;
    }
    const x = padL + (daily.length === 1 ? plotW / 2 : (i / (daily.length - 1)) * plotW);
    const y = padT + plotH * (1 - (v / maxVal));
    run.push([x, y]);
  });
  if (run.length) runs.push(run);
  for (const pts of runs) {
    if (pts.length === 1) {
      kids.push(svgEl("circle", { cx: pts[0][0].toFixed(1), cy: pts[0][1].toFixed(1), r: 3.5, class: "chart-stroke" }));
      continue;
    }
    const lineD = smoothPath(pts, padT, padT + plotH);
    const areaD = `${lineD} L${pts[pts.length - 1][0].toFixed(1)} ${(padT + plotH).toFixed(1)} L${pts[0][0].toFixed(1)} ${(padT + plotH).toFixed(1)} Z`;
    kids.push(svgEl("path", { d: areaD, fill: `url(#${gradId})`, class: "chart-area" }));
    kids.push(svgEl("path", { d: lineD, fill: "none", class: "chart-stroke", "stroke-width": "2.2" }));
  }

  const ticks = daily.length <= 3 ? daily.map((_, i) => i) : [0, Math.floor(daily.length / 2), daily.length - 1];
  for (const idx of ticks) {
    const label = String(daily[idx].date || "").slice(5);
    const x = padL + (daily.length === 1 ? plotW / 2 : (idx / (daily.length - 1)) * plotW);
    const anchor = idx === 0 ? "start" : idx === daily.length - 1 ? "end" : "middle";
    const txt = svgEl("text", { x: x.toFixed(1), y: H - 6, "text-anchor": anchor, class: "chart-axis-text" });
    txt.textContent = label;
    kids.push(txt);
  }
  wrap.append(svgEl("svg", { viewBox: `0 0 ${W} ${H}`, class: "usage-svg", role: "img", "aria-label": "Daily usage chart" }, kids));
  return wrap;
}

function renderUsage(data) {
  const measure = $("#measure").value;
  const by = $("#breakdown").value;
  const ledger = $("#ledger");
  const rows = data?.[by] || [];
  const totals = data?.totals || {};
  const hasAny = rows.length || (finiteNumber(totals.tokens) > 0) || (finiteNumber(totals.cost) > 0);
  if (!hasAny) {
    const card = el("div", null, "card");
    const title = $("#breakdown").selectedOptions[0].text + " · " + $("#measure").selectedOptions[0].text;
    card.append(el("h2", title), el("p", "No usage collected for this range yet.", "empty-note"));
    ledger.replaceChildren(card);
    return;
  }

  const fmtVal = v => finiteNumber(v) == null ? (measure === "cost" ? "Unpriced" : "Unknown")
    : measure === "cost" ? formatUsd(v) : formatCompact(v);

  const heroCard = el("div", null, "card usage-hero-card");
  const grid = el("div", null, "usage-grid");

  const left = el("div", null, "usage-summary");
  const heroVal = measure === "cost" ? totals.cost : totals.tokens;
  left.append(el("p", fmtVal(heroVal), "usage-headline"));
  const provRows = data?.provider || [];
  const compRows = data?.computer || [];
  const dailyRows = data?.daily || [];
  left.append(el("p", `${provRows.length} provider${provRows.length === 1 ? "" : "s"} · ${compRows.length || 1} computer${compRows.length === 1 ? "" : "s"}`, "usage-sub"));

  const shareText = (items, item) => {
    const allKnown = items.every(r => finiteNumber(r[measure]) != null);
    const total = allKnown ? items.reduce((acc, r) => acc + r[measure], 0) : 0;
    const pct = allKnown && total > 0 ? `${((item[measure] / total) * 100).toFixed(1)}% of ${measure} · ` : "";
    return `${pct}${formatCompact(item.tokens)} tokens`;
  };

  if (provRows.length) {
    const pList = el("div", null, "usage-list");
    for (const item of provRows) {
      const row = el("div", null, "usage-item");
      const main = el("div", null, "usage-item-main");
      main.append(el("span", null, "prov-dot " + item.provider), providerLogo(item.provider),
        el("strong", providers[item.provider] || item.provider));
      row.append(main, el("strong", fmtVal(item[measure]), "usage-item-val"));
      row.append(el("small", shareText(provRows, item), "usage-item-meta"));
      pList.append(row);
    }
    left.append(pList);
  }

  if (compRows.length) {
    const cWrap = el("div", null, "usage-devices");
    cWrap.append(el("p", "BY COMPUTER", "usage-kicker"));
    for (const item of compRows) {
      const row = el("div", null, "usage-item");
      row.append(el("strong", item.computer), el("strong", fmtVal(item[measure]), "usage-item-val"));
      row.append(el("small", shareText(compRows, item), "usage-item-meta"));
      cWrap.append(row);
    }
    left.append(cWrap);
  }

  const right = el("div", null, "usage-chart-col");
  right.append(el("h2", measure === "cost" ? "Daily cost" : "Daily tokens", "chart-heading"),
    buildUsageChart(dailyRows, measure));

  grid.append(left, right);
  heroCard.append(grid);

  const knownDays = dailyRows.filter(r => finiteNumber(r[measure]) != null);
  const avgDaily = knownDays.length === dailyRows.length && knownDays.length > 0
    ? knownDays.reduce((a, r) => a + r[measure], 0) / knownDays.length : null;
  const peakRow = knownDays.reduce((best, r) => (!best || r[measure] > best[measure] ? r : best), null);
  const strip = el("div", null, "usage-totals");
  for (const [label, value, sub] of [
    ["Processed tokens", formatCompact(totals.tokens), ""],
    ["Total cost", finiteNumber(totals.cost) != null ? formatUsd(totals.cost) : "Unpriced", ""],
    ["Daily average", avgDaily != null ? fmtVal(avgDaily) : (measure === "cost" ? "Unpriced" : "Unknown"), ""],
    ["Peak day", peakRow ? fmtVal(peakRow[measure]) : (measure === "cost" ? "Unpriced" : "—"), peakRow ? peakRow.date.slice(5) : ""],
    ["Active days", String(dailyRows.length), ""]
  ]) {
    const cell = el("div", null, "usage-kpi");
    cell.append(el("small", label), el("strong", value));
    if (sub) cell.append(el("small", sub));
    strip.append(cell);
  }
  heroCard.append(strip);

  const detailCard = el("div", null, "card usage-breakdown-card");
  const title = $("#breakdown").selectedOptions[0].text + " · " + $("#measure").selectedOptions[0].text;
  const tableRows = rows.map(item => [
    item[by] ?? item.date ?? item.name,
    measure === "cost"
      ? (finiteNumber(item.cost) != null ? formatUsd(item.cost) : "Unpriced")
      : (finiteNumber(item.tokens) != null ? item.tokens.toLocaleString() : "Unknown")
  ]);
  detailCard.append(el("h2", title), table(tableRows, "No usage collected for this range yet."));
  ledger.replaceChildren(heroCard, detailCard);
}

function buildHeatmap(cells) {
  const wrap = el("div", null, "ins-heat-wrap");
  if (!cells?.length) {
    wrap.append(el("p", "No activity recorded yet.", "empty-note"));
    return wrap;
  }
  const byDate = new Map();
  let minMs = Infinity;
  let maxMs = -Infinity;
  for (const c of cells) {
    const dt = new Date(c.date + "T00:00:00Z");
    if (Number.isNaN(dt.getTime())) continue;
    const ms = dt.getTime();
    byDate.set(c.date, Number(c.count) || 0);
    if (ms < minMs) minMs = ms;
    if (ms > maxMs) maxMs = ms;
  }
  if (!Number.isFinite(minMs)) {
    wrap.append(el("p", "No activity recorded yet.", "empty-note"));
    return wrap;
  }
  const dayMs = 86400000;
  const startDow = (new Date(minMs).getUTCDay() + 6) % 7;
  const endDow = (new Date(maxMs).getUTCDay() + 6) % 7;
  const gridStart = minMs - startDow * dayMs;
  const gridEnd = maxMs + (6 - endDow) * dayMs;
  const max = Math.max(1, ...byDate.values());

  const body = el("div", null, "ins-heat");
  body.setAttribute("role", "img");
  body.setAttribute("aria-label", `Activity heatmap covering ${byDate.size} recorded days, peak ${max} records`);
  const dayLabels = el("div", null, "ins-heat-days");
  for (const d of ["Mon", "", "Wed", "", "Fri", "", "Sun"]) dayLabels.append(el("span", d));
  const cols = el("div", null, "ins-heat-cols");
  for (let wStart = gridStart; wStart <= gridEnd; wStart += 7 * dayMs) {
    const col = el("div", null, "ins-heat-col");
    for (let d = 0; d < 7; d++) {
      const cur = new Date(wStart + d * dayMs);
      const iso = cur.toISOString().slice(0, 10);
      const n = byDate.get(iso) || 0;
      const lvl = n <= 0 ? 0 : n <= max * 0.25 ? 1 : n <= max * 0.5 ? 2 : n <= max * 0.75 ? 3 : 4;
      const sq = el("span", null, `heat-sq l${lvl}`);
      sq.title = `${iso}: ${n} record${n === 1 ? "" : "s"}`;
      col.append(sq);
    }
    cols.append(col);
  }
  body.append(dayLabels, cols);
  const legend = el("div", null, "ins-heat-legend");
  legend.append(el("span", "Less"));
  for (let i = 0; i <= 4; i++) legend.append(el("span", null, `heat-sq l${i}`));
  legend.append(el("span", "More"));
  wrap.append(body, legend);
  return wrap;
}

function buildBarChart(items, labelFn, ariaLabel) {
  const vals = items.map(it => Number(it.value) || 0);
  const max = Math.max(1, ...vals);
  const peakIdx = vals.indexOf(Math.max(...vals));
  const W = 420, H = 148, padB = 22, padT = 8;
  const plotH = H - padB - padT;
  const step = W / Math.max(1, items.length);
  const barW = Math.max(4, step * 0.72);
  const kids = [];
  items.forEach((it, i) => {
    const v = vals[i];
    const h = v > 0 ? Math.max(4, (v / max) * plotH) : 2;
    const x = i * step + (step - barW) / 2;
    const y = padT + plotH - h;
    const bar = svgEl("rect", {
      x: x.toFixed(1), y: y.toFixed(1), width: barW.toFixed(1), height: h.toFixed(1),
      rx: 3, class: i === peakIdx && v > 0 ? "bar-col is-hi" : "bar-col"
    });
    const tip = svgEl("title");
    tip.textContent = `${it.label}: ${formatCompact(v)} tokens`;
    bar.append(tip);
    kids.push(bar);
    const lbl = labelFn(it, i);
    if (lbl) {
      const txt = svgEl("text", { x: (x + barW / 2).toFixed(1), y: H - 5, "text-anchor": "middle", class: "chart-axis-text" });
      txt.textContent = lbl;
      kids.push(txt);
    }
  });
  return svgEl("svg", { viewBox: `0 0 ${W} ${H}`, class: "ins-bar-svg", role: "img", "aria-label": ariaLabel }, kids);
}

function chartDataDetails(key, summary, rows, openKeys) {
  const det = el("details", null, "chart-data");
  det.dataset.chartKey = key;
  det.open = openKeys.has(key);
  det.append(el("summary", summary), table(rows, "No data collected"));
  return det;
}

let lastInsightsKey = null;

function renderInsights(data, limits) {
  const host = $("#history");
  const rangeVal = $("#insight-range")?.value || "30d";
  const nextKey = JSON.stringify([rangeVal, data, limits]);
  if (nextKey === lastInsightsKey && host.childElementCount) return;
  const openKeys = new Set(
    [...host.querySelectorAll("details.chart-data[open]")].map(node => node.dataset.chartKey)
  );
  lastInsightsKey = nextKey;
  const totals = data?.totals || {};
  const act = data?.activity || {};
  const streaks = data?.streaks || {};
  const tokenLabel = rangeVal === "all" ? "Lifetime tokens" : `Tokens (${rangeVal})`;

  const shortIso = iso => {
    if (!iso) return "—";
    const dt = new Date(iso + "T12:00:00Z");
    return Number.isNaN(dt.getTime()) ? iso
      : dt.toLocaleDateString(undefined, { month: "short", day: "numeric", timeZone: "UTC" });
  };
  const peakHourParts = act.busiest_hour != null
    ? [
      new Date(act.busiest_hour * 1000).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" }),
      new Date(act.busiest_hour * 1000).toLocaleDateString(undefined, { month: "short", day: "numeric" })
    ]
    : ["—", "Highest throughput"];

  const statsCard = el("article", null, "card ins-stats-card");
  statsCard.append(el("h2", "Archive totals", "sr-title"));
  const stats = el("div", null, "ins-stats");
  for (const [val, label, sub] of [
    [formatCompact(totals.tokens), tokenLabel, finiteNumber(totals.cost) != null ? formatUsd(totals.cost, true) + " at API prices" : "Unpriced"],
    [shortIso(act.busiest_day), "Peak day", act.busiest_day || "Most active day"],
    [String(act.days ?? 0), "Active days", `${act.sessions ?? 0} sessions`],
    [`${streaks.current ?? 0} days`, "Current streak", "Consecutive active days"],
    [`${streaks.longest ?? 0} days`, "Longest streak", "Best run"],
    [peakHourParts[0], "Peak hour", peakHourParts[1]]
  ]) {
    const stat = el("div", null, "ins-stat");
    stat.append(el("strong", val), el("span", label, "ins-stat-label"));
    if (sub) stat.append(el("small", sub, "ins-stat-sub"));
    stats.append(stat);
  }
  statsCard.append(stats);

  const heatCard = el("article", null, "card ins-full");
  heatCard.append(el("h2", "Activity"), buildHeatmap(data?.heatmap));

  const dowTotals = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"].map(label => ({ label, value: 0 }));
  for (const d of data?.daily || []) {
    const dt = new Date(d.date + "T12:00:00Z");
    if (!Number.isNaN(dt.getTime())) {
      const idx = (dt.getUTCDay() + 6) % 7;
      dowTotals[idx].value += Number(d.tokens) || 0;
    }
  }
  const dowPeak = dowTotals.reduce((a, b) => (b.value > a.value ? b : a), dowTotals[0]);
  const dowSummary = dowPeak.value > 0
    ? `Busiest on ${dowPeak.label} (${formatCompact(dowPeak.value)} tokens)` : "No weekday pattern yet.";
  const dowCard = el("article", null, "card");
  dowCard.append(
    el("h2", "By day of the week"),
    el("p", dowSummary, "ins-note"),
    buildBarChart(dowTotals, d => d.label, `Usage by day of the week. ${dowSummary}`),
    chartDataDetails("weekday", "Weekday values", dowTotals.map(d => [d.label, formatCompact(d.value)]), openKeys)
  );

  const hours = data?.hours?.length ? data.hours : Array.from({ length: 24 }, (_, h) => ({ label: h, value: 0 }));
  const hourPeak = hours.reduce((a, b) => ((Number(b.value) || 0) > (Number(a.value) || 0) ? b : a), hours[0]);
  const hourSummary = (Number(hourPeak?.value) || 0) > 0
    ? `Most active at ${String(hourPeak.label).padStart(2, "0")}:00 (${formatCompact(hourPeak.value)} tokens)`
    : "No hourly pattern yet.";
  const hourCard = el("article", null, "card");
  hourCard.append(
    el("h2", "By hour of the day"),
    el("p", hourSummary, "ins-note"),
    buildBarChart(hours, (d, i) => (i % 3 === 0 ? String(d.label).padStart(2, "0") : ""), `Usage by hour of the day. ${hourSummary}`),
    chartDataDetails("hourly", "Hourly values", hours.map(h => [`${String(h.label).padStart(2, "0")}:00`, formatCompact(h.value)]), openKeys)
  );

  const two = el("div", null, "ins-two");
  two.append(dowCard, hourCard);

  const bottom = el("div", null, "grid ins-bottom");
  const modelsCard = el("article", null, "card");
  modelsCard.append(el("h2", "Model use"),
    table((data?.models || []).map(m => [m.label, formatCompact(m.value)]), "No model usage recorded"));

  const forecastCard = el("article", null, "card");
  forecastCard.append(el("h2", "Forecast"), table((limits?.forecast || []).map(p => [
    p.label,
    finiteNumber(p.value) != null ? localTime(p.value) : (p.value ?? "Unknown")
  ]), "No forecast available"));

  const burnCard = el("article", null, "card");
  burnCard.append(el("h2", "Burn rate & drain"), table((limits?.forecast || []).map(p => [
    p.label,
    `${finiteNumber(p.burn_per_hour) != null ? p.burn_per_hour.toFixed(1) + "/hr" : "Unknown"} · ${finiteNumber(p.remaining) != null ? p.remaining + " pts left" : "Unknown"}`
  ]), "No burn readings"));

  const eventsCard = el("article", null, "card");
  const events = [...(data?.resets || []), ...(data?.switches || [])];
  eventsCard.append(el("h2", "Reset & switch history"),
    table(events.map(e => [e.label || e.date, e.value || e.kind]), "No events recorded"));

  bottom.append(modelsCard, forecastCard, burnCard, eventsCard);
  host.replaceChildren(statsCard, heatCard, two, bottom);
}

const loadHistory = new Map();

function recordLoadSample(key, readings) {
  let hist = loadHistory.get(key);
  if (!hist) {
    hist = { cpu: [], memory: [], gpu: [] };
    loadHistory.set(key, hist);
  }
  for (const metric of ["cpu", "memory", "gpu"]) {
    const val = finiteNumber(readings?.[metric]);
    hist[metric].push(val);
    if (hist[metric].length > 60) hist[metric].shift();
  }
  return hist;
}

function ringSvg(percent) {
  const known = finiteNumber(percent) != null;
  const clamped = known ? Math.max(0, Math.min(100, Math.round(percent))) : 0;
  const tone = !known ? "is-unknown" : clamped >= 85 ? "is-strained" : clamped >= 65 ? "is-busy" : "is-calm";
  return svgEl("svg", { viewBox: "0 0 48 48", class: `ring-svg ${tone}`, "aria-hidden": "true" }, [
    svgEl("circle", { cx: 24, cy: 24, r: 19, pathLength: 100, class: "ring-track" }),
    svgEl("circle", {
      cx: 24, cy: 24, r: 19, pathLength: 100,
      "stroke-dasharray": `${clamped} 100`, class: "ring-arc"
    })
  ]);
}

function sparkSvg(points, current) {
  const known = finiteNumber(current) != null;
  const tone = !known ? "is-unknown" : current >= 85 ? "is-strained" : current >= 65 ? "is-busy" : "is-calm";
  const runs = [];
  let run = [];
  const totalSlots = Math.max(2, points.length);
  points.forEach((p, i) => {
    if (p != null) {
      const x = (120 * i) / (totalSlots - 1);
      const y = 37 - (Math.max(0, Math.min(100, p)) / 100) * 31;
      run.push([x, y]);
    } else if (run.length) {
      runs.push(run);
      run = [];
    }
  });
  if (run.length) runs.push(run);
  const paths = [svgEl("path", { d: "M0 39.5H120", class: "spark-base" })];
  for (const seg of runs) {
    if (seg.length < 2) continue;
    const line = seg.map(([x, y], i) => `${i ? "L" : "M"}${x.toFixed(1)} ${y.toFixed(1)}`).join(" ");
    const area = `${line} L${seg[seg.length - 1][0].toFixed(1)} 40 L${seg[0][0].toFixed(1)} 40 Z`;
    paths.push(svgEl("path", { d: area, class: "spark-area" }));
    paths.push(svgEl("path", { d: line, class: "spark-line" }));
  }
  return svgEl("svg", {
    viewBox: "0 0 120 40", preserveAspectRatio: "none",
    class: `spark-svg ${tone}`, "aria-hidden": "true"
  }, paths);
}

function machine(title, readings, history) {
  const card = el("article", null, "card machine");
  const head = el("div", null, "machine-head");
  head.append(el("h2", title));
  if (readings?.cores) head.append(el("span", `${readings.cores} cores`, "machine-sub"));
  card.append(head);
  const metrics = [
    ["cpu", "CPU", readings?.cpu, readings?.cores ? `${readings.cores} cores` : "Processor"],
    ["memory", "Memory", readings?.memory, "System RAM"],
    ["gpu", "GPU", readings?.gpu, finiteNumber(readings?.gpu) != null ? "Graphics engine" : "No reading"]
  ];
  if ($("#layout").value === "peak") metrics.sort((a, b) => (finiteNumber(b[2]) ?? -1) - (finiteNumber(a[2]) ?? -1));
  const tiles = el("div", null, "metric-tiles");
  for (const [id, label, value, sub] of metrics) {
    const known = finiteNumber(value) != null;
    const tile = el("div", null, "meter metric-tile");
    if (known) tile.dataset.percent = Math.round(value);
    const top = el("div", null, "metric-top");
    const pair = el("div", null, "metric-pair");
    pair.append(el("span", label, "metric-name"), el("strong", known ? Math.round(value) + "%" : "Unknown", "metric-val"));
    top.append(pair, ringSvg(value));
    tile.append(top, el("small", sub, "metric-detail"), sparkSvg(history?.[id] || [], value));
    tiles.append(tile);
  }
  card.append(tiles);
  return card;
}

function renderAppList(container, apps) {
  if (!apps?.length) {
    container.replaceChildren(el("p", "Per-app readings unavailable", "empty-note"));
    return;
  }
  const sorted = apps.toSorted((a, b) => (finiteNumber(b.cpu) ?? -1) - (finiteNumber(a.cpu) ?? -1));
  const top = Math.max(1, ...sorted.map(a => finiteNumber(a.cpu) ?? 0));
  const list = el("ol", null, "app-list");
  for (const app of sorted) {
    const li = el("li", null, "app-row");
    const letter = (String(app.name || "?").replace(/^[^a-zA-Z0-9]+/, "")[0] || "?").toUpperCase();
    const metaParts = [];
    if (app.processes) metaParts.push(`${app.processes} process${app.processes === 1 ? "" : "es"}`);
    if (app.resident_bytes) metaParts.push(formatBytes(app.resident_bytes));
    const main = el("span", null, "app-main");
    main.append(el("strong", app.name), el("small", metaParts.join(" · ") || "Active process"));
    const cpu = finiteNumber(app.cpu);
    const barPct = cpu != null ? Math.max(cpu > 0 ? 4 : 0, (cpu / top) * 100) : 0;
    const bar = svgEl("svg", { viewBox: "0 0 100 6", preserveAspectRatio: "none", class: "app-bar-svg", "aria-hidden": "true" }, [
      svgEl("rect", { x: 0, y: 0, width: 100, height: 6, rx: 3, class: "app-bar-track" }),
      ...(barPct > 0 ? [svgEl("rect", { x: 0, y: 0, width: barPct.toFixed(1), height: 6, rx: 3, class: "app-bar-fill" })] : [])
    ]);
    const val = cpu != null ? (cpu < 10 ? cpu.toFixed(1) : Math.round(cpu)) + "% CPU" : "Unknown";
    li.append(el("span", letter, "app-mark"), main, bar, el("strong", val, "app-val"));
    list.append(li);
  }
  container.replaceChildren(list);
}

function renderLoad(host, fleet, apps, peers) {
  const machines = $("#machines");
  const localHist = recordLoadSample("self", host);
  const cards = (fleet?.hosts || []).map(peer => {
    const peerHist = recordLoadSample(peer.id || peer.name, peer);
    return machine(peer.name, peer, peerHist);
  });
  const layout = $("#layout").value;
  const automatic = machines.clientWidth >= 640 && cards.length < 3 ? "rings" : "rows";
  machines.dataset.layout = layout === "auto" ? automatic : layout;
  machines.replaceChildren(machine("This computer", host, localHist), ...cards);
  if (!cards.length) machines.append(machine("Fleet · awaiting reports", null, null));
  if ($("#apps").open) {
    const rows = [...(apps?.apps || []), ...(peers?.apps || [])];
    renderAppList($("#programs"), rows);
  }
}

async function fetchViewRenderer(signal) {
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
        "Continue", () => mutate(() => write("handback", { enabled: !handback.handed_back, confirmed: true })));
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
  initAppearance(banner);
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
