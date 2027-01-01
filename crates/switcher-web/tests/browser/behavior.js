const done = arguments[0];
const $ = selector => document.querySelector(selector);
const click = selector => $(selector).click();
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
function check(success, reason) {
  if (!success) throw new Error(reason);
}
async function until(test) {
  for (let tries = 0; tries < 150; tries++) {
    if (test()) return;
    await delay(20);
  }
  throw new Error("Timed out waiting for " + test + " / " + $("#banner").textContent);
}

async function exercise() {
  await until(() => $("#connection").textContent === "Local");
  if (location.pathname === "/compact") {
    check($(".account.active .address").textContent === "sample@example.invalid", "missing selection");
    check($(".account").textContent.includes("37% reserve"), "missing policy");
    click("#quit");
    click("#confirm [data-close]");
    return;
  }
  if (location.pathname === "/login") {
    click("#begin");
    await until(() => !$("#pending").hidden);
    click("#cancel-login");
    await until(() => $("#pending").hidden);
    click("#begin");
    await until(() => !$("#pending").hidden);
    click("#finish");
    await until(() => $("#banner").textContent === "Login completed");
    return;
  }

  const original = window.fetch;
  const calls = [];
  let release;
  let delayNext = false;
  let disconnect = false;
  let measurements = false;
  window.fetch = async (path, options) => {
    calls.push(path);
    if (disconnect) throw new TypeError("disconnected");
    if (measurements && path === "/api/system") {
      return Response.json({cpu: 0, memory: 25, gpu: null});
    }
    if (measurements && path === "/api/state") {
      const state = await (await original(path, options)).json();
      state.accounts[0].usage = {windows: [
        {kind: "weekly", used_percent: 100, resets_at: 1893456000}
      ]};
      return Response.json(state);
    }
    if (path === "/api/state" && delayNext) {
      delayNext = false;
      // Hold a real response. Deliver it even if the caller aborts the request.
      const reply = await original(path, {...options, signal: undefined});
      await new Promise(resolve => { release = resolve; });
      return reply;
    }
    return original(path, options);
  };

  click("#add-account");
  $("#provider").value = "opencode";
  $("#method").value = "key";
  $("#method").dispatchEvent(new Event("change"));
  $("#email").value = "sample@example.invalid";
  $("#key").value = "synthetic-only";
  click("#begin");
  click("#begin");
  await until(() => $(".account"));
  check(calls.filter(path => path === "/api/accounts").length === 1, "duplicate enrollment");
  delayNext = true;
  click("#refresh");
  await until(() => release);
  click(".account .primary");
  click(".account .primary");
  await until(() => $(".account.active"));
  release();
  await delay(100);
  check($(".account.active"), "delayed poll reverted selection");
  check(calls.filter(path => path.endsWith("/activate")).length === 1, "duplicate activation");

  click(".account .actions button");
  $("#reserve").value = "custom";
  $("#reserve").dispatchEvent(new Event("change"));
  $("#custom-reserve").value = "37";
  click("#edit .primary");
  await until(() => $(".account").textContent.includes("37% reserve"));

  click("#open-settings");
  $("#mode").value = "dark";
  $("#mode").dispatchEvent(new Event("input", {bubbles:true}));
  check(document.documentElement.dataset.mode === "dark", "missing preview");
  click("#cancel-theme");
  check(document.documentElement.dataset.mode === "system", "preview did not cancel");
  const peer = window.open("/compact", "preview", "popup,width=360,height=640");
  await until(() => peer.document.querySelector(".account"));
  $("#theme").value = "custom8";
  $("#theme").dispatchEvent(new Event("input", {bubbles:true}));
  await until(() => peer.document.documentElement.dataset.theme === "custom8");
  click("#cancel-theme");
  await until(() => peer.document.documentElement.dataset.theme === "graphite");
  $("#theme").value = "ember";
  $("#theme").dispatchEvent(new Event("input", {bubbles:true}));
  click("#save-theme");
  await until(() => peer.document.documentElement.dataset.theme === "ember");
  peer.close();
  await until(() => !document.hidden);
  click("#settings [data-close]");

  $("#tab-accounts").dispatchEvent(new KeyboardEvent("keydown", {key:"ArrowRight"}));
  await until(() => !$("#usage").hidden && $("#ledger").textContent.includes("No usage"));
  click("#tab-insights");
  await until(() => $("#history").textContent.includes("Forecast"));
  click("#tab-load");
  await until(() => $("#machines").textContent.includes("Unknown"));
  measurements = true;
  click("#refresh");
  await until(() => $(".machine strong").textContent === "0%");
  check($(".machine").textContent.includes("GPUUnknown"), "unknown GPU became zero");
  check($(".windows strong").textContent === "0%", "zero quota became unknown");
  check($(".windows small").textContent.includes("Resets"), "missing reset time");
  measurements = false;
  const appCalls = () => calls.filter(path => path.endsWith("/apps")).length;
  check(!appCalls(), "app polling without opt-in");
  click("#apps summary");
  await until(() => appCalls() === 2);
  Object.defineProperty(document, "hidden", {value:true, configurable:true});
  document.dispatchEvent(new Event("visibilitychange"));
  const count = calls.length;
  click("#refresh");
  await delay(3200);
  check(calls.length === count, "hidden poll");
  delete document.hidden;
  document.dispatchEvent(new Event("visibilitychange"));
  await until(() => appCalls() === 4);
  click("#apps summary");
  await delay(200);
  check(appCalls() === 4, "app polling after closing details");
  click("#tab-accounts");
  click("#refresh");
  await until(() => $(".windows strong").textContent === "Unknown");
  check(appCalls() === 4, "app polling outside Load");
  $(".account details").open = true;
  click(".account details button:nth-child(2)");
  click("#proceed");
  await until(() => $("#banner.error"));
  check($(".account.active"), "failed reset changed selection");
  disconnect = true;
  click("#refresh");
  await until(() => $("#connection").textContent === "Retrying");
  disconnect = false;
  await until(() => $("#connection").textContent === "Local");
  check($(".account.active"), "reconnect lost selection");
}
exercise().then(() => done("ok"), error => done(String(error)));
