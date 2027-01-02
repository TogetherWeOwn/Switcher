// Reuse presentation helpers only. The phone has its own transport and lifecycle.
import {
  accountPath, button, connection, el, identity, initAppearance, initTabs, localTime,
  meter, providers, resetConfirmation, table, usage
} from "./app.js";

const $ = s => document.querySelector(s);
const tokenKey = "switcher.phone", idKey = "switcher.phone.id";
let token = sessionStorage.getItem(tokenKey), tab = "accounts", requestSeq = 0, timer, controller, lastView, busy = false;

function message(text = "", error = false) {
  const b = $("#banner");
  b.hidden = !text; b.classList.toggle("error", error); b.textContent = text;
}
function invalidate() { requestSeq++; controller?.abort(); clearTimeout(timer); }

function showPairing() {
  invalidate();
  const id = sessionStorage.getItem(idKey);
  $("#views").hidden = $("#refresh").hidden = true;
  $("#pair").hidden = false;
  $("#waiting").hidden = $("#forget").hidden = !token;
  $("#request-access").hidden = !!token;
  $("#device-id").textContent = id || "";
  $("#waiting p").hidden = !id;
  connection(token ? "Pending" : "Unpaired");
  lastView = null;
  for (const d of document.querySelectorAll("dialog[open]")) d.close();
  for (const n of document.querySelectorAll("#views .grid, #programs")) n.replaceChildren();
}

function remember(value, id) {
  token = value;
  value ? sessionStorage.setItem(tokenKey, value) : sessionStorage.removeItem(tokenKey);
  id ? sessionStorage.setItem(idKey, id) : sessionStorage.removeItem(idKey);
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
    } else { remember(null); message(error.message, true); }
    return;
  }
  message(error.status ? error.message : "No reply. Check the connection and refresh before retrying.", true);
}

function edit(account) {
  $("#policy .address").textContent = account.email || account.id;
  $("#reserve").value = account.reserve ?? 0;
  $("#end-date").value = account.end_date || "";
  $("#edit").onsubmit = e => {
    e.preventDefault(); $("#policy").close();
    write(accountPath(account), {reserve: Number($("#reserve").value), end_date: $("#end-date").value}, "PATCH");
  };
  $("#policy").showModal();
}

function confirmReset(account) {
  const reset = resetConfirmation(account);
  $("#confirm .address").textContent = account.email || account.id;
  $("#consequence").textContent = reset.message;
  $("#proceed").onclick = () => { $("#confirm").close(); write(accountPath(account) + "/use-reset", reset.data); };
  $("#confirm").showModal();
}

function accountCard(account) {
  const path = accountPath(account), card = el("article", null, account.active ? "card account active" : "card account");
  const heading = el("div", null, "heading"), name = identity(account);
  name.append(el("small", (providers[account.provider] || account.provider) + " · " + (account.plan || "Plan unknown")));
  const activate = button(account.active ? "Active" : "Activate", () => write(path + "/activate"), account.active ? "selected" : "primary");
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
  const tokens = r => r.tokens?.toLocaleString();
  const usd = r => r.cost?.toLocaleString(undefined, {style: "currency", currency: "USD"});
  const totals = data.totals || {}, cards = [panel("Last 30 days", [["Tokens", tokens(totals)], ["Cost", usd(totals)]])];
  for (const [key, title] of [["provider", "Provider"], ["daily", "Daily"], ["model", "Model"], ["computer", "Computer"]]) {
    const rows = data[key] || [];
    if (rows.length) cards.push(panel(title, rows.map(r => [r[key] ?? r.date, (tokens(r) ?? "Unknown") + " tokens · " + (usd(r) ?? "Unpriced")])));
  }
  $("#ledger").replaceChildren(...cards);
}

function renderLimits(data) {
  const cards = data.forecast.map(p => panel(p.label, [
    ["Remaining (points)", p.remaining], ["Burn per hour", p.burn_per_hour?.toLocaleString()],
    ["Depletion", Number.isFinite(p.value) ? localTime(p.value) : p.value],
    ["Next reset", p.next_reset == null ? null : localTime(p.next_reset)]
  ]));
  $("#forecast").replaceChildren(...(cards.length ? cards : [el("p", "No observed limits yet.")]));
}

function renderLoad(fleet, programs) {
  const machines = [fleet.local, ...fleet.hosts].filter(Boolean).map(h => {
    const c = el("article", null, "card machine");
    c.append(el("h2", h.name), meter("CPU", h.cpu), meter("Memory", h.memory), meter("GPU", h.gpu));
    return c;
  });
  $("#machines").replaceChildren(...machines);
  if (programs) $("#programs").replaceChildren(table(programs.apps?.map(a => [a.name, a.cpu == null ? null : a.cpu + "% CPU"]), "No app readings yet"));
}

async function refresh() {
  invalidate();
  if (busy || !token || document.hidden) return;
  const seq = requestSeq;
  controller = new AbortController();
  const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(10000)]);
  try {
    const paths = {
      accounts: ["state"], usage: ["tokens"], limits: ["insights/limits"],
      load: $("#apps").open ? ["system/fleet", "system/apps"] : ["system/fleet"]
    };
    const data = await Promise.all(paths[tab].map(p => request(p, "GET", undefined, signal)));
    if (seq !== requestSeq) return;
    const view = JSON.stringify([tab, data]);
    if (view !== lastView) {
      if (tab === "accounts") {
        const cards = data[0].accounts.map(accountCard);
        $("#cards").replaceChildren(...(cards.length ? cards : [el("p", "No accounts yet.")]));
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
  invalidate(); busy = true; document.body.setAttribute("aria-busy", "true"); message("Working…");
  try {
    const result = await request(path, method, data, AbortSignal.timeout(12000));
    if (path === "/api/phone/access") { remember(result.token, result.id); message("Access requested"); }
    else message(path.endsWith("/use-reset") ? "Reset requested" : "Saved");
  } catch (error) { failure(error); }
  finally {
    busy = false; document.body.removeAttribute("aria-busy");
    if ($("#pair").hidden) refresh();
  }
}

initAppearance();
initTabs(s => { tab = s; message(); refresh(); });
$("#device").onsubmit = e => {
  e.preventDefault();
  if (busy) return;
  const v = $("#device-token").value.trim(); $("#device-token").value = "";
  if (v) { remember(v); refresh(); }
};
$("#request-access").onclick = () => write("/api/phone/access", {request: true});
$("#forget").onclick = () => { if (!busy) { remember(null); message(); } };
$("#check-access").onclick = $("#refresh").onclick = refresh;
$("#refresh-tokens").onclick = () => write("tokens/refresh");
$("#refresh-all").onclick = () => write("usage/refresh");
$("#apps").ontoggle = () => { if (!$("#apps").open) $("#programs").replaceChildren(); refresh(); };
for (const c of document.querySelectorAll("[data-close]")) c.onclick = () => c.closest("dialog").close();
document.addEventListener("visibilitychange", refresh);
window.addEventListener("online", refresh);
window.addEventListener("pagehide", invalidate);
window.addEventListener("pageshow", e => { if (e.persisted) refresh(); });
showPairing();
if (!sessionStorage.getItem(idKey)) refresh();
