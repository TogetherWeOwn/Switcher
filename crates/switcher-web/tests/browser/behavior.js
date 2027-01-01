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

async function exercisePhone() {
  check(document.documentElement.dataset.theme === "ember", "saved phone theme");
  check(!$("#settings, #quit, #enrollment, #unlock"), "management controls on phone");
  check(document.documentElement.scrollWidth <= innerWidth, "pairing overflows");
  const token = sessionStorage.getItem("switcher.phone");
  if (!token) {
    click("#request-access");
    await until(() => !$("#waiting").hidden && $("#device-id").textContent);
    return;
  }
  sessionStorage.removeItem("switcher.session");
  const original = window.fetch;
  let hold = false, release, reset;
  const calls = [];
  window.fetch = async (path, options) => {
    calls.push([path, options.headers.Authorization === "Bearer " + token]);
    if (path.endsWith("/use-reset")) {
      reset = JSON.parse(options.body);
      return Response.json({});
    }
    const response = await original(path, {...options, signal: undefined});
    if (path === "/phone/api/state") {
      const state = await response.json();
      Object.assign(state.accounts[0], {credit_id:"phone-credit", quota_revision:5, account_revision:9});
      if (hold) {
        hold = false;
        state.accounts = [];
        await new Promise(resolve => { release = resolve; });
      }
      return Response.json(state);
    }
    return response;
  };
  click("#check-access");
  await until(() => $(".account.active"));
  check(document.documentElement.scrollWidth <= innerWidth, "accounts overflow");
  hold = true;
  click("#refresh");
  await until(() => release);
  click(".account.active .actions button");
  $("#reserve").value = "24";
  click("#edit .primary");
  await until(() => $(".account.active")?.textContent.includes("24% reserve"));
  release();
  await delay(80);
  check($(".account.active"), "stale phone poll");
  click(".account .actions button:last-child");
  check($("#consequence").textContent.includes("phone-credit"), "phone reset credit");
  click("#confirm [data-close]");
  check(!reset, "reset before confirmation");
  click(".account .actions button:last-child");
  click("#proceed");
  await until(() => reset && !document.body.hasAttribute("aria-busy"));
  check(reset.confirmed && reset.quota_revision === 5 && reset.account_revision === 9 &&
    reset.credit_id === "phone-credit", "phone reset payload");
  $("#tab-accounts").dispatchEvent(new KeyboardEvent("keydown", {key:"ArrowRight"}));
  await until(() => !$("#usage").hidden && $("#ledger .card"));
  click("#tab-limits");
  await until(() => $("#forecast").textContent);
  click("#tab-load");
  await until(() => $(".machine"));
  check(!calls.some(([path]) => path.endsWith("/apps")), "unrequested program names");
  click("#apps summary");
  await until(() => $("#programs").textContent);
  check(calls.every(([path, authorized]) => path.startsWith("/phone/api/") && authorized), "phone authorization");
  click("#forget");
  check(!sessionStorage.getItem("switcher.phone") && !$(".account"), "phone token not cleared");
  $("#device-token").value = token;
  click("#device .primary");
  await until(() => !$("#views").hidden && $(".machine"));
  check(!$("[style], [onclick], [onchange]"), "inline phone attributes");
}

async function exerciseSettings(calls) {
  await until(() => $("#relay-status").textContent && $("#startup-status").textContent);
  for (const id of ["awake","awake-duration","awake-display","awake-lid","awake-battery","autostart",
    "pin-account","pairing","tailnet","phone-access","health-check","disable-password","rotate-device-token"]) {
    check(!$("#" + id).disabled, id + " disabled");
  }
  const original = window.fetch;
  const writes = new Map();
  let power, startup;
  window.fetch = async (path, options) => {
    if (options.method === "GET") {
      if (path === "/api/awake" && power) return Response.json(power);
      if (path === "/api/autostart" && startup) return Response.json(startup);
    } else {
      const data = JSON.parse(options.body);
      writes.set(path, data);
      // Avoid changing workstation power, startup or credentials.
      if (path === "/api/awake") return Response.json(power = {...data, battery_cutoff:data.battery});
      if (path === "/api/autostart") return Response.json(startup = data);
      if (path.startsWith("/api/auth/")) return Response.json({});
    }
    return original(path, options);
  };

  click("#awake");
  $("#awake-duration").value = "30m";
  $("#awake-battery").value = "0";
  $("#awake-display").checked = $("#awake-lid").checked = true;
  click("#apply-awake");
  await until(() => $("#desktop-status").classList.contains("running"));
  check(power.enabled && power.seconds === 1800 && power.battery === 0 &&
    !power.display_sleep && power.lid, "power payload");
  click("#autostart");
  await until(() => startup && !document.body.hasAttribute("aria-busy"));
  check(startup.enabled === $("#autostart").checked, "autostart payload");

  $("#pin-scope").value = "test";
  $("#pin-conversation").value = "chat";
  $("#pin-account").value = $(".account").dataset.account;
  click("#pin button");
  await until(() => $("#pins button"));
  click("#pins button");
  await until(() => !$("#pins button"));
  $("#claude-sync").closest("details").open = true;
  $("#sync-session").value = "one";
  $("#sync-reference").value = "test-reference";
  click("#claude-sync button");
  click("#proceed");
  await until(() => $("#sync-status").textContent);
  check(writes.get("/api/claude/sync").confirmed, "Claude sync");

  click("#host-access");
  await until(() => $("#host-access").checked && !document.body.hasAttribute("aria-busy"));
  click("#tailnet");
  await until(() => $("#tailnet").checked && !document.body.hasAttribute("aria-busy"));
  click("#pairing");
  await until(() => $("#pairing-code strong"));
  check($("#pairing-code").textContent.includes("Expires"), "pairing expiry");
  $("#host-address").value = "local";
  $("#host-code").value = $("#pairing-code strong").textContent;
  $("#host-name").value = "test device";
  click("#connect button");
  await until(() => $("#devices button"));
  click("#use-host");
  await until(() => $("#use-host").textContent === "Use host");
  click("#health-check");
  await until(() => $("#health-status").textContent);
  click("#disconnect");
  await until(() => $("#host-status").textContent.includes("Disconnected"));
  click("#devices button");
  click("#proceed");
  await until(() => $("#devices").textContent.includes("revoked"));
  click("#phone-access");
  await until(() => $("#phone-access").checked && !document.body.hasAttribute("aria-busy"));
  check(calls.includes("/api/phone/access"), "phone toggle");
  for (const [action, state] of [["deny","denied"], ["approve","approved"]]) {
    const response = await original("/api/phone/access", {
      method:"POST", headers:{"Content-Type":"application/json",
        Authorization:"Bearer " + sessionStorage.getItem("switcher.session")},
      body:JSON.stringify({request:true})
    });
    check(response.ok, "create pending device");
    window.dispatchEvent(new Event("focus"));
    const selector = '#phone-devices [data-action="' + action + '"]';
    await until(() => $(selector));
    click(selector);
    await until(() => $("#phone-devices").textContent.includes(state));
  }
  click("#phone-devices button");
  click("#proceed");
  await until(() => $("#phone-devices").textContent.includes("revoked"));

  $("#security").open = true;
  $("#new-password").value = "synthetic-only";
  click("#set-password button:last-child");
  await until(() => writes.has("/api/auth/password") && !document.body.hasAttribute("aria-busy"));
  check(writes.get("/api/auth/password").password === "synthetic-only" && !$("#new-password").value,
    "password form");
  for (const [id, endpoint] of [["disable-password","disable"],["rotate-device-token","rotate-device-token"]]) {
    click("#" + id);
    check($("#confirm").open && !writes.has("/api/auth/" + endpoint), "missing confirmation");
    click("#proceed");
    await until(() => writes.get("/api/auth/" + endpoint)?.confirmed && !document.body.hasAttribute("aria-busy"));
  }
  window.fetch = original;
}

// Also exercise the new pin endpoints independently of the older scoped service.
async function exercisePinRoutes() {
  const original = window.fetch;
  let pins = [];
  window.fetch = async (path, options) => {
    if (path === "/api/desktop-relay/status") return Response.json({running:true});
    if (path === "/api/desktop-relay/pins") return Response.json({pins});
    if (options.method === "POST") {
      if (path === "/api/remote/health-check") return Response.json({healthy:true});
      const {scope, conversation_id, account_id} = JSON.parse(options.body);
      if (scope === "work" && conversation_id === "thread") {
        if (path === "/api/desktop-relay/pin") pins = [{scope, conversation_id, account_id}];
        if (path === "/api/desktop-relay/unpin") pins = [];
      }
      return Response.json({});
    }
    return original(path, options);
  };
  click("#open-settings");
  await until(() => $("#relay-status").textContent.includes("running"));
  $("#pin-scope").value = "work";
  $("#pin-conversation").value = "thread";
  $("#pin-account").value = "profile";
  click("#pin button");
  await until(() => $("#pins").textContent.includes("profile"));
  click("#pins button");
  await until(() => !$("#pins button"));
  click("#health-check");
  await until(() => $("#health-status").textContent === "Healthy");
}

async function exercise() {
  if (location.pathname === "/phone") return exercisePhone();
  await until(() => $("#connection").textContent === "Local");
  if (location.search === "?pins") return exercisePinRoutes();
  if (location.pathname === "/compact") {
    check($(".account.active .address").textContent === "sample@example.invalid", "missing selection");
    check($(".account").textContent.includes("37% reserve"), "missing policy");
    click("#quit");
    click("#confirm [data-close]");
    return;
  }
  if (location.pathname === "/login") {
    if (!$("#unlock").hidden) {
      const original = window.fetch;
      let login;
      window.fetch = async (path, options) => {
        if (path !== "/api/auth/login") return original(path, options);
        login = options;
        return Response.json({error:"Test refusal"}, {status:401});
      };
      $("#unlock-method").value = "password";
      $("#unlock-method").dispatchEvent(new Event("change"));
      $("#password").value = " synthetic only ";
      click("#unlock button");
      await until(() => $("#banner.error"));
      check(login.method === "POST" && !login.headers.Authorization &&
        JSON.parse(login.body).password === " synthetic only " && !$("#password").value,
        "password unlock");
      $("#unlock-method").value = "token";
      $("#unlock-method").dispatchEvent(new Event("change"));
      window.fetch = original;
      return;
    }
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
  let reset;
  window.fetch = async (path, options) => {
    calls.push(path);
    if (disconnect) throw new TypeError("disconnected");
    if (path.endsWith("/use-reset")) reset = JSON.parse(options.body);
    if (measurements && path === "/api/system") {
      return Response.json({cpu: 0, memory: 25, gpu: null});
    }
    if (measurements && path === "/api/state") {
      const state = await (await original(path, options)).json();
      Object.assign(state.accounts[0], {profile_ready:false, credit_id:"test-credit", account_revision:9, quota_revision:5});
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
  await exerciseSettings(calls);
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
  check(getComputedStyle(document.documentElement).getPropertyValue("--accent").trim() === $("#accent").value &&
    !$("[style]"), "custom accent must use stylesheet");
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
  check($(".account").textContent.includes("Unverified local placeholder"), "missing profile status");
  $(".account details").open = true;
  click(".account details button:nth-child(2)");
  check($("#consequence").textContent.includes("test-credit"), "dashboard credit");
  click("#proceed");
  await until(() => $("#banner.error"));
  check(reset.credit_id === "test-credit" && reset.account_revision === 9 &&
    reset.quota_revision === 5 && reset.confirmed, "dashboard reset payload");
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
  check(!("credit_id" in reset), "missing credit must be omitted");
  check($(".account.active"), "failed reset changed selection");
  disconnect = true;
  click("#refresh");
  await until(() => $("#connection").textContent === "Retrying");
  disconnect = false;
  await until(() => $("#connection").textContent === "Local");
  check($(".account.active"), "reconnect lost selection");
}
exercise().then(() => done("ok"), error => done(String(error)));
