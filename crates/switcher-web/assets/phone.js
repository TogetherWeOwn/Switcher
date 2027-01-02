// Reuse presentation helpers only. The phone has its own transport and lifecycle.
import {
  accountPath, button, el, identity, initAppearance, initTabs, localTime,
  meter, providers, resetConfirmation, table, usage
} from "./app.js";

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
  for (const node of document.querySelectorAll("#views .grid, #programs")) node.replaceChildren();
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
    write(accountPath(account), {reserve: Number($("#reserve").value), end_date: $("#end-date").value}, "PATCH");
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
  const card = el("article", null, account.active ? "card account active" : "card account");
  const heading = el("div", null, "heading");
  const name = identity(account);
  name.append(el("small", (providers[account.provider] || account.provider) + " · " + (account.plan || "Plan unknown")));
  const activate = button(account.active ? "Active" : "Activate", () => write(path + "/activate"),
    account.active ? "selected" : "primary");
  activate.disabled = account.active || account.inactive;
  heading.append(name, activate);
  const actions = el("div", null, "actions");
  actions.append(
    button("Reserve & end date", () => edit(account)),
    button(account.inactive ? "Reactivate" : "Make inactive", () => write(path + "/inactive", {inactive: !account.inactive})),
    button("Refresh usage", () => write(path + "/refresh")),
    button("Use banked reset", () => confirmReset(account))
  );
  card.append(heading, usage(account), actions);
  return card;
}

function panel(title, rows) {
  const card = el("article", null, "card");
  card.append(el("h2", title), table(rows, "No readings yet"));
  return card;
}

function renderUsage(data) {
  const tokens = row => row.tokens?.toLocaleString();
  const usd = row => row.cost?.toLocaleString(undefined, {style:"currency", currency:"USD"});
  const totals = data.totals || {};
  const cards = [panel("Last 30 days", [["Tokens", tokens(totals)], ["Cost", usd(totals)]])];
  for (const [key, title] of [["provider","Provider"], ["daily","Daily"], ["model","Model"], ["computer","Computer"]]) {
    const rows = data[key] || [];
    if (rows.length) cards.push(panel(title, rows.map(row =>
      [row[key] ?? row.date, (tokens(row) ?? "Unknown") + " tokens · " + (usd(row) ?? "Unpriced")])));
  }
  $("#ledger").replaceChildren(...cards);
}

function renderLimits(data) {
  const cards = data.forecast.map(pool => panel(pool.label, [
    ["Remaining (points)", pool.remaining], ["Burn per hour", pool.burn_per_hour?.toLocaleString()],
    ["Depletion", Number.isFinite(pool.value) ? localTime(pool.value) : pool.value],
    ["Next reset", pool.next_reset == null ? null : localTime(pool.next_reset)]
  ]));
  if (!cards.length) cards.push(el("p", "No observed limits yet."));
  $("#forecast").replaceChildren(...cards);
}

function renderLoad(fleet, programs) {
  const machines = [fleet.local, ...fleet.hosts].filter(Boolean).map(host => {
    const card = el("article", null, "card machine");
    card.append(el("h2", host.name), meter("CPU", host.cpu), meter("Memory", host.memory), meter("GPU", host.gpu));
    return card;
  });
  $("#machines").replaceChildren(...machines);
  if (programs) $("#programs").replaceChildren(table(programs.apps?.map(app =>
    [app.name, app.cpu == null ? null : app.cpu + "% CPU"]), "No app readings yet"));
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
      if (tab === "accounts") {
        const cards = data[0].accounts.map(accountCard);
        if (!cards.length) cards.push(el("p", "No accounts yet."));
        $("#cards").replaceChildren(...cards);
      } else if (tab === "usage") renderUsage(data[0]);
      else if (tab === "limits") renderLimits(data[0]);
      else renderLoad(...data);
      lastView = view;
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
$("#request-access").onclick = () => write("/api/phone/access", {request:true});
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
