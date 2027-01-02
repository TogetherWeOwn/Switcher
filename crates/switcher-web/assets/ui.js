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

export function toggleField(input, visible) {
  input.closest("label").hidden = !visible;
  input.disabled = !visible;
}

export function accountPath(account) {
  return "accounts/" + encodeURIComponent(account.id);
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

export function table(rows, empty) {
  if (!rows?.length) return el("p", empty);
  const list = el("dl");
  for (const [key, value] of rows) {
    list.append(el("dt", key), el("dd", value ?? "Unknown"));
  }
  return list;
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
  } catch {}
  return defaults;
}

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

export function initAppearance(onBanner = () => {}) {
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
      onBanner("Appearance saved");
    } catch {
      onBanner("Browser storage unavailable. Appearance could not be saved.", true);
    }
  };
}
