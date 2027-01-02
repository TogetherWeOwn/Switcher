import {
  accountPath, button, el, formatBytes, formatCompact, formatUsd, identity,
  initAppearance, initTabs, localTime, meter, providerLogo, providers,
  refreshRelativeTimes, resetConfirmation, svgEl, table, usage
} from "./ui.js";

const $ = selector => document.querySelector(selector);
const tokenKey = "switcher.phone";
const idKey = "switcher.phone.id";
let token = sessionStorage.getItem(tokenKey);
let tab = "accounts";
let requestSeq = 0;
let timer, controller, lastView;
let busy = false;

function message(text = "", error = false) {
  $("#banner").hidden = !text;
  $("#banner").classList.toggle("error", error);
  $("#banner").textContent = text;
}

function connection(text, online = false) {
  $("#connection").textContent = text;
  $("#connection").classList.toggle("online", online);
}

function invalidate() {
  requestSeq++;
  controller?.abort();
  clearTimeout(timer);
}

function showPairing() {
  invalidate();
  const id = sessionStorage.getItem(idKey);
  $("#views").hidden = $("#refresh").hidden = true;
  $("#pair").hidden = false;
  $("#waiting").hidden = !token;
  $("#request-access").hidden = !!token;
  $("#forget").hidden = !token;
  $("#device-id").textContent = id || "";
  $("#waiting p").hidden = !id;
  connection(token ? "Pending" : "Unpaired");
  lastView = null;
  for (const dialog of document.querySelectorAll("dialog[open]")) dialog.close();
  for (const node of document.querySelectorAll("#views .grid, #cards, #programs")) node.replaceChildren();
}

function remember(value, id) {
  token = value;
  if (value) sessionStorage.setItem(tokenKey, value);
  else sessionStorage.removeItem(tokenKey);
  if (id) sessionStorage.setItem(idKey, id);
  else sessionStorage.removeItem(idKey);
  showPairing();
}

async function request(path, method, data, signal) {
  const pairing = path === "/api/phone/access";
  const bearer = pairing ? sessionStorage.getItem("switcher.session") : token;
  const headers = {};
  if (bearer) headers.Authorization = "Bearer " + bearer;
  if (data) headers["Content-Type"] = "application/json";
  const response = await fetch(pairing ? path : "/phone/api/" + path, {
    method, headers, signal, body: JSON.stringify(data), mode: "same-origin",
    cache: "no-store", credentials: "omit", redirect: "error"
  });
  const result = await response.json();
  if (!response.ok) {
    const error = new Error(pairing && response.status === 401
      ? "An unlocked local session is required to request access. You can also enter an approved device token."
      : result.error || "Request failed");
    error.status = response.status;
    throw error;
  }
  return result;
}

function failure(error) {
  if (error.status === 401 || error.status === 403) {
    if (/pending/i.test(error.message)) {
      showPairing();
      message("Waiting for approval. Check again after the host approves this device.");
    } else {
      remember(null);
      message(error.message, true);
    }
    return;
  }
  message(error.status ? error.message : "No reply. Check the connection and refresh before retrying.", true);
}

function edit(account) {
  $("#policy .address").textContent = account.email || account.id;
  $("#reserve").value = account.reserve ?? 0;
  $("#end-date").value = account.end_date || "";
  $("#edit").onsubmit = event => {
    event.preventDefault();
    $("#policy").close();
    write(accountPath(account), { reserve: Number($("#reserve").value), end_date: $("#end-date").value }, "PATCH");
  };
  $("#policy").showModal();
}

function confirmReset(account) {
  const reset = resetConfirmation(account);
  $("#confirm .address").textContent = account.email || account.id;
  $("#consequence").textContent = reset.message;
  $("#proceed").onclick = () => {
    $("#confirm").close();
    write(accountPath(account) + "/use-reset", reset.data);
  };
  $("#confirm").showModal();
}

function accountCard(account) {
  const path = accountPath(account);
  const cls = ["card", "account", account.active ? "active" : "", account.inactive ? "is-inactive" : ""]
    .filter(Boolean).join(" ");
  const card = el("article", null, cls);
  card.setAttribute("data-provider", account.provider);
  const heading = el("div", null, "heading account-head");
  const name = identity(account);
  name.append(el("small", account.plan || "Plan unknown", "account-sub"));
  const activate = button(account.active ? "Active" : "Activate", () => write(path + "/activate"),
    account.active ? "selected" : "primary");
  activate.disabled = account.active || account.inactive;
  heading.append(name, activate);
  const actions = el("div", null, "actions phone-actions");
  actions.append(
    button("Reserve & end date", () => edit(account)),
    button(account.inactive ? "Reactivate" : "Make inactive", () => write(path + "/inactive", { inactive: !account.inactive })),
    button("Refresh usage", () => write(path + "/refresh")),
    button("Use banked reset", () => confirmReset(account))
  );
  card.append(heading, usage(account, true, true), actions);
  return card;
}

function renderAccounts(state) {
  const accounts = state.accounts || [];
  if (!accounts.length) {
    $("#cards").replaceChildren(el("p", "No accounts yet.", "empty-note"));
    return;
  }
  const order = (state.providers || []).toSorted((a, b) => a.sort_order - b.sort_order).map(p => p.id);
  const seen = new Set(order);
  for (const a of accounts) if (!seen.has(a.provider)) order.push(a.provider);
  const frag = document.createDocumentFragment();
  for (const pid of order) {
    const list = accounts.filter(a => a.provider === pid);
    if (!list.length) continue;
    const section = el("section", null, "group populated");
    section.setAttribute("data-provider", pid);
    const title = el("h2", null, "phone-group-head");
    title.append(providerLogo(pid), el("span", providers[pid] || pid), el("span", String(list.length), "count-pill"));
    const frame = el("div", null, "account-frame");
    for (const account of list) frame.append(accountCard(account));
    section.append(title, frame);
    frag.append(section);
  }
  $("#cards").replaceChildren(frag);
}

function panel(title, rows) {
  const card = el("article", null, "card");
  card.append(el("h2", title), table(rows, "No readings yet"));
  return card;
}

function renderUsage(data) {
  const totals = data.totals || {};
  const hero = el("article", null, "card phone-usage-hero");
  hero.append(
    el("small", "Last 30 days"),
    el("p", Number.isFinite(totals.cost) ? formatUsd(totals.cost) : formatCompact(totals.tokens), "phone-hero-val"),
    el("small", `${formatCompact(totals.tokens)} tokens processed`)
  );
  const cards = [hero];
  for (const [key, title] of [["provider", "Provider"], ["computer", "Computer"], ["model", "Model"], ["daily", "Daily"]]) {
    const rows = data[key] || [];
    if (rows.length) {
      cards.push(panel(title, rows.map(row => [
        key === "provider" ? (providers[row.provider] || row.provider) : (row[key] ?? row.date),
        `${formatCompact(row.tokens)} · ${formatUsd(row.cost)}`
      ])));
    }
  }
  $("#ledger").replaceChildren(...cards);
}

function renderLimits(data) {
  const cards = (data.forecast || []).map(pool => panel(pool.label, [
    ["Remaining (points)", pool.remaining],
    ["Burn per hour", typeof pool.burn_per_hour === "number" && Number.isFinite(pool.burn_per_hour) ? pool.burn_per_hour.toFixed(1) : "Unknown"],
    ["Depletion", typeof pool.value === "number" && Number.isFinite(pool.value) ? localTime(pool.value) : (pool.value ?? "Unknown")],
    ["Next reset", pool.next_reset == null ? null : localTime(pool.next_reset)]
  ]));
  if (!cards.length) cards.push(el("p", "No observed limits yet.", "empty-note"));
  $("#forecast").replaceChildren(...cards);
}

function ringSvg(percent) {
  const known = Number.isFinite(percent);
  const clamped = known ? Math.max(0, Math.min(100, Math.round(percent))) : 0;
  const tone = !known ? "is-unknown" : clamped >= 85 ? "is-strained" : clamped >= 65 ? "is-busy" : "is-calm";
  return svgEl("svg", { viewBox: "0 0 48 48", class: `ring-svg ${tone}`, "aria-hidden": "true" }, [
    svgEl("circle", { cx: 24, cy: 24, r: 19, pathLength: 100, class: "ring-track" }),
    svgEl("circle", { cx: 24, cy: 24, r: 19, pathLength: 100, "stroke-dasharray": `${clamped} 100`, class: "ring-arc" })
  ]);
}

function renderLoad(fleet, programs) {
  const machines = [fleet.local, ...(fleet.hosts || [])].filter(Boolean).map(host => {
    const card = el("article", null, "card machine");
    card.append(el("h2", host.name));
    const gauges = el("div", null, "phone-gauges");
    for (const [label, value] of [["CPU", host.cpu], ["Memory", host.memory], ["GPU", host.gpu]]) {
      const known = Number.isFinite(value);
      const cell = el("div", null, "phone-gauge");
      cell.append(ringSvg(value), el("strong", known ? Math.round(value) + "%" : "Unknown"), el("span", label));
      gauges.append(cell);
    }
    card.append(gauges);
    return card;
  });
  $("#machines").replaceChildren(...machines);
  if (programs) {
    const rows = (programs.apps || []).toSorted((a, b) => (Number(b.cpu) || 0) - (Number(a.cpu) || 0)).map(app => [
      app.name + (app.resident_bytes ? ` · ${formatBytes(app.resident_bytes)}` : ""),
      app.cpu == null ? null : (app.cpu < 10 ? app.cpu.toFixed(1) : Math.round(app.cpu)) + "% CPU"
    ]);
    $("#programs").replaceChildren(table(rows, "No app readings yet"));
  }
}

async function refresh() {
  invalidate();
  if (busy || !token || document.hidden) return;
  const seq = requestSeq;
  controller = new AbortController();
  const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(10000)]);
  const get = path => request(path, "GET", undefined, signal);
  try {
    const paths = {
      accounts: ["state"], usage: ["tokens"], limits: ["insights/limits"],
      load: $("#apps").open ? ["system/fleet", "system/apps"] : ["system/fleet"]
    };
    const data = await Promise.all(paths[tab].map(get));
    if (seq !== requestSeq) return;
    const view = JSON.stringify([tab, data]);
    if (view !== lastView) {
      if (tab === "accounts") renderAccounts(data[0]);
      else if (tab === "usage") renderUsage(data[0]);
      else if (tab === "limits") renderLimits(data[0]);
      else renderLoad(...data);
      lastView = view;
    } else if (tab === "accounts") {
      refreshRelativeTimes();
    }
    if (!$("#pair").hidden || $("#connection").textContent === "Retrying") message();
    $("#pair").hidden = true;
    $("#views").hidden = $("#refresh").hidden = $("#forget").hidden = false;
    sessionStorage.removeItem(idKey);
    connection("Connected", true);
  } catch (error) {
    if (seq !== requestSeq) return;
    connection("Retrying");
    failure(error);
  } finally {
    if (seq === requestSeq) timer = setTimeout(refresh, tab === "load" ? 3000 : 10000);
  }
}

async function write(path, data = {}, method = "POST") {
  if (busy) return;
  invalidate();
  busy = true;
  document.body.setAttribute("aria-busy", "true");
  message("Working…");
  try {
    const result = await request(path, method, data, AbortSignal.timeout(12000));
    if (path === "/api/phone/access") {
      remember(result.token, result.id);
      message("Access requested");
    } else {
      message(path.endsWith("/use-reset") ? "Reset requested" : "Saved");
    }
  } catch (error) {
    failure(error);
  } finally {
    busy = false;
    document.body.removeAttribute("aria-busy");
    if ($("#pair").hidden) refresh();
  }
}

initAppearance();
initTabs(selected => {
  tab = selected;
  message();
  refresh();
});
$("#device").onsubmit = event => {
  event.preventDefault();
  if (busy) return;
  const value = $("#device-token").value.trim();
  $("#device-token").value = "";
  if (!value) return;
  remember(value);
  refresh();
};
$("#request-access").onclick = () => write("/api/phone/access", { request: true });
$("#forget").onclick = () => {
  if (busy) return;
  remember(null);
  message();
};
$("#check-access").onclick = $("#refresh").onclick = refresh;
$("#refresh-tokens").onclick = () => write("tokens/refresh");
$("#refresh-all").onclick = () => write("usage/refresh");
$("#apps").ontoggle = () => {
  if (!$("#apps").open) $("#programs").replaceChildren();
  refresh();
};
for (const close of document.querySelectorAll("[data-close]")) close.onclick = () => close.closest("dialog").close();
document.addEventListener("visibilitychange", refresh);
window.addEventListener("online", refresh);
window.addEventListener("pagehide", invalidate);
window.addEventListener("pageshow", event => { if (event.persisted) refresh(); });
showPairing();
if (!sessionStorage.getItem(idKey)) refresh();
