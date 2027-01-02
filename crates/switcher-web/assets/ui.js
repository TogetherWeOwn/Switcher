const $ = selector => document.querySelector(selector);
const all = selector => [...document.querySelectorAll(selector)];
const SVG_NS = ["http", "://www.w3.org/2000/svg"].join("");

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

export function svgEl(tag, attrs = {}, children = []) {
  const node = document.createElementNS
    ? document.createElementNS(SVG_NS, tag)
    : document.createElement(tag);
  for (const [key, value] of Object.entries(attrs)) {
    if (value != null) node.setAttribute(key, String(value));
  }
  if (children.length && node.append) node.append(...children);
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

export function formatDuration(seconds) {
  if (!Number.isFinite(seconds) || seconds <= 0) return "";
  const mins = Math.floor(seconds / 60);
  if (mins < 60) return `${Math.max(mins, 1)}m`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours}h ${mins % 60}m`;
  return `${Math.floor(hours / 24)}d ${hours % 24}h`;
}

export function formatRelativeAge(observedAt) {
  if (!Number.isFinite(observedAt)) return "";
  const diff = Math.max(0, Math.floor(Date.now() / 1000 - observedAt));
  if (diff < 60) return "Updated just now";
  const mins = Math.floor(diff / 60);
  if (mins < 60) return `Updated ${mins}m ago`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `Updated ${hours}h ago`;
  return `Updated ${Math.floor(hours / 24)}d ago`;
}

export function formatCompact(value) {
  if (!Number.isFinite(value)) return "Unknown";
  const abs = Math.abs(value);
  if (abs >= 1e12) return (value / 1e12).toFixed(1).replace(/\.0$/, "") + "T";
  if (abs >= 1e9) return (value / 1e9).toFixed(1).replace(/\.0$/, "") + "B";
  if (abs >= 1e6) return (value / 1e6).toFixed(1).replace(/\.0$/, "") + "M";
  if (abs >= 1e3) return (value / 1e3).toFixed(1).replace(/\.0$/, "") + "K";
  return Math.round(value).toLocaleString();
}

export function formatUsd(value, compact = false) {
  if (!Number.isFinite(value)) return "Unpriced";
  if (compact && Math.abs(value) >= 1000) {
    return "$" + formatCompact(value);
  }
  return value.toLocaleString(undefined, {
    style: "currency", currency: "USD",
    minimumFractionDigits: 2, maximumFractionDigits: 2
  });
}

export function formatBytes(bytes) {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 MB";
  if (bytes >= 1073741824) return (bytes / 1073741824).toFixed(1) + " GB";
  return Math.max(1, Math.round(bytes / 1048576)) + " MB";
}

let markSeq = 0;

export function brandMark() {
  const id = `swm-${++markSeq}`;
  return svgEl("svg", { viewBox: "0 0 48 48", class: "brand-svg", "aria-hidden": "true" }, [
    svgEl("defs", {}, [
      svgEl("linearGradient", { id: id + "-bg", x1: 0, y1: 0, x2: 0, y2: 1 }, [
        svgEl("stop", { offset: "0", "stop-color": "#22332b" }),
        svgEl("stop", { offset: "1", "stop-color": "#0a120e" })
      ]),
      svgEl("linearGradient", {
        id: id + "-tr", gradientUnits: "userSpaceOnUse", x1: 30, y1: 22, x2: 62, y2: 80
      }, [
        svgEl("stop", { offset: "0", "stop-color": "#d4f76e" }),
        svgEl("stop", { offset: ".5", "stop-color": "#43dc8d" }),
        svgEl("stop", { offset: "1", "stop-color": "#10a89a" })
      ]),
      svgEl("mask", {
        id: id + "-cut", maskUnits: "userSpaceOnUse", x: 0, y: 0, width: 100, height: 100
      }, [
        svgEl("rect", { width: 100, height: 100, fill: "#fff" }),
        svgEl("circle", { cx: 68, cy: 28, r: 13.4, fill: "#000" })
      ])
    ]),
    svgEl("rect", { width: 48, height: 48, rx: 11, fill: `url(#${id}-bg)` }),
    svgEl("rect", {
      x: ".5", y: ".5", width: 47, height: 47, rx: 10.5,
      fill: "none", stroke: "#fff", "stroke-opacity": ".12"
    }),
    svgEl("g", { transform: "translate(24 24) scale(.5) translate(-52.9 -47.1)" }, [
      svgEl("path", {
        d: "M68 28H44A11 11 0 0 0 44 50H56A11 11 0 0 1 56 72H32",
        fill: "none", stroke: `url(#${id}-tr)`, "stroke-width": 10.5,
        "stroke-linecap": "round", "stroke-linejoin": "round",
        mask: `url(#${id}-cut)`
      }),
      svgEl("circle", { cx: 68, cy: 28, r: 11, fill: "#f4fff8" })
    ])
  ]);
}

export function providerLogo(provider) {
  const wrap = el("span", null, "prov-logo " + (provider || "all"));
  wrap.setAttribute("aria-hidden", "true");
  let svg;
  if (provider === "claude") {
    const rays = [];
    for (let i = 0; i < 12; i++) {
      rays.push(svgEl("rect", {
        x: "10.9", y: "1.5", width: "2.2", height: "8.2", rx: "1.1",
        fill: "#d97757", transform: `rotate(${i * 30} 12 12)`
      }));
    }
    svg = svgEl("svg", { viewBox: "0 0 24 24" }, rays);
  } else if (provider === "codex") {
    const petals = [];
    for (let i = 0; i < 6; i++) {
      petals.push(svgEl("path", {
        d: "M12 4.3a2.9 2.9 0 0 1 2.9 2.9v4.1l-2.9-1.7-2.9 1.7V7.2A2.9 2.9 0 0 1 12 4.3Z",
        fill: "none", stroke: "currentColor", "stroke-width": "1.6",
        "stroke-linejoin": "round", transform: `rotate(${i * 60} 12 12)`
      }));
    }
    svg = svgEl("svg", { viewBox: "0 0 24 24" }, [
      svgEl("circle", { cx: 12, cy: 12, r: 10.5, fill: "none", stroke: "currentColor", "stroke-width": "1.2", opacity: ".32" }),
      ...petals
    ]);
  } else if (provider === "antigravity") {
    const id = `ag-${++markSeq}`;
    svg = svgEl("svg", { viewBox: "0 0 24 24" }, [
      svgEl("defs", {}, [
        svgEl("linearGradient", { id, x1: 12, y1: 2, x2: 12, y2: 22, gradientUnits: "userSpaceOnUse" }, [
          svgEl("stop", { offset: "0", "stop-color": "#fc413d" }),
          svgEl("stop", { offset: ".35", "stop-color": "#ffb000" }),
          svgEl("stop", { offset: ".65", "stop-color": "#00b95c" }),
          svgEl("stop", { offset: "1", "stop-color": "#3186ff" })
        ])
      ]),
      svgEl("path", {
        d: "M21.2 21.6c1.2.9 2.8.3 1.3-1.3C17.4 15.2 18.4 2 12 2S6.6 15.2 1.5 20.3c-1.5 1.6.1 2.2 1.3 1.3 4.8-3.2 4.5-8.9 9.2-8.9s4.4 5.7 9.2 8.9Z",
        fill: `url(#${id})`
      })
    ]);
  } else if (provider === "grok") {
    svg = svgEl("svg", { viewBox: "0 0 24 24" }, [
      svgEl("circle", { cx: 12, cy: 12, r: 8.5, fill: "none", stroke: "currentColor", "stroke-width": "2.2" }),
      svgEl("path", { d: "M5 19L19 5", stroke: "currentColor", "stroke-width": "2.4", "stroke-linecap": "round" })
    ]);
  } else if (provider === "opencode") {
    svg = svgEl("svg", { viewBox: "0 0 24 24" }, [
      svgEl("rect", { x: 4, y: 2, width: 16, height: 20, rx: 2, fill: "none", stroke: "currentColor", "stroke-width": "2.6" }),
      svgEl("rect", { x: 8, y: 11, width: 8, height: 7, fill: "currentColor", opacity: ".45" })
    ]);
  } else if (provider === "gemini") {
    svg = svgEl("svg", { viewBox: "0 0 24 24" }, [
      svgEl("path", {
        d: "M12 2c1.2 5.2 4.8 8.8 10 10-5.2 1.2-8.8 4.8-10 10-1.2-5.2-4.8-8.8-10-10 5.2-1.2 8.8-4.8 10-10Z",
        fill: "#4b8bf5"
      })
    ]);
  } else if (provider === "copilot") {
    svg = svgEl("svg", { viewBox: "0 0 24 24" }, [
      svgEl("rect", { x: 3, y: 7, width: 18, height: 11, rx: 5, fill: "none", stroke: "currentColor", "stroke-width": "2" }),
      svgEl("circle", { cx: 9, cy: 12.5, r: 1.6, fill: "currentColor" }),
      svgEl("circle", { cx: 15, cy: 12.5, r: 1.6, fill: "currentColor" })
    ]);
  } else {
    svg = brandMark();
  }
  wrap.append(svg);
  return wrap;
}

export function meter(label, percent, bars = true) {
  const row = el("div", null, "meter");
  const known = Number.isFinite(percent);
  const rounded = known ? Math.round(percent) : null;
  row.append(el("span", label), el("strong", known ? rounded + "%" : "Unknown"));
  if (known && bars) {
    const bar = el("progress");
    bar.max = 100;
    bar.value = Math.max(0, Math.min(100, rounded));
    bar.setAttribute("aria-label", label);
    row.append(bar);
  }
  return row;
}

function windowLabel(w) {
  if (w.model) return w.model;
  const map = { session: "Session", weekly: "Weekly", monthly: "Monthly", fable: "Fable" };
  return map[w.kind] || w.kind || "Usage";
}

function quotaBarSvg(percent, reserve, compact) {
  const pct = Math.max(0, Math.min(100, Number(percent) || 0));
  const w = 200;
  const h = compact ? 5 : 22;
  const r = compact ? 2.5 : 7;
  const fillW = Math.round((pct / 100) * w * 10) / 10;
  const kids = [];
  if (fillW > 0) {
    kids.push(svgEl("rect", {
      x: 0, y: 0, width: Math.max(compact ? 3 : 6, fillW), height: h, rx: r, class: "qbar-fill"
    }));
  }
  if (reserve > 0 && reserve <= 95) {
    const rx = Math.round((reserve / 100) * w * 10) / 10;
    kids.push(svgEl("line", {
      x1: rx, y1: 0, x2: rx, y2: h, class: "qbar-limit", "stroke-width": compact ? 3 : 2.2
    }));
  }
  return svgEl("svg", {
    viewBox: `0 0 ${w} ${h}`, preserveAspectRatio: "none",
    class: compact ? "qbar-svg is-thin" : "qbar-svg",
    role: "img", "aria-label": `${Math.round(pct)}% left`
  }, kids);
}

export function usage(account, bars = true, compact = false) {
  const box = el("div", null, compact ? "windows is-compact" : "windows");
  const windows = account.usage?.windows || [];
  const reserve = Number(account.reserve) || 0;
  const nowSec = Math.floor(Date.now() / 1000);
  if (!windows.length) {
    const row = el("div", null, "qrow is-unknown");
    row.append(el("span", "Usage", "qrow-label"), el("strong", "Unknown", "qrow-pct"));
    box.append(row);
  }
  if (account.usage?.stale) {
    box.append(el("small", "Stale · " + localTime(account.usage.observed_at), "stale-note"));
  }
  for (const w of windows) {
    const known = Number.isFinite(w.used_percent);
    const remaining = known ? Math.max(0, Math.min(100, Math.round(100 - w.used_percent))) : null;
    const isReserveWindow = w.kind === "weekly" || w.kind === "monthly";
    const rowReserve = isReserveWindow ? reserve : 0;
    const atLimit = known && ((rowReserve > 0 && remaining <= rowReserve) || remaining <= 10);
    const isLow = known && !atLimit && (remaining <= 25 || (rowReserve > 0 && remaining <= rowReserve + 15));
    const secsLeft = w.resets_at != null ? w.resets_at - nowSec : null;
    const soon = secsLeft != null && secsLeft > 0 && secsLeft <= 3600;
    const cls = ["qrow", compact ? "is-compact" : "", atLimit ? "is-empty" : isLow ? "is-low" : "", soon ? "resets-soon" : ""]
      .filter(Boolean).join(" ");
    const row = el("div", null, cls);
    row.append(el("span", windowLabel(w), "qrow-label"));
    const pctWrap = el("span", null, "qrow-pct");
    pctWrap.append(el("strong", known ? remaining + "%" : "Unknown"));
    if (known) pctWrap.append(el("span", "left", "qrow-unit"));
    row.append(pctWrap);
    if (known && bars) {
      const barWrap = el("div", null, "qrow-bar");
      barWrap.append(quotaBarSvg(remaining, rowReserve, compact));
      row.append(barWrap);
    }
    if (w.resets_at != null) {
      const rel = formatDuration(secsLeft);
      const resetText = rel ? `Resets ${rel}` : "Resets " + localTime(w.resets_at);
      const resetEl = el("small", resetText, "qrow-reset");
      resetEl.dataset.resetsAt = String(w.resets_at);
      resetEl.title = "Resets " + localTime(w.resets_at);
      row.append(resetEl);
    }
    box.append(row);
  }
  return box;
}

export function refreshRelativeTimes(root = document) {
  const nowSec = Math.floor(Date.now() / 1000);
  for (const node of root.querySelectorAll("[data-resets-at]")) {
    const ts = Number(node.dataset.resetsAt);
    if (!Number.isFinite(ts)) continue;
    const secsLeft = ts - nowSec;
    const rel = formatDuration(secsLeft);
    node.textContent = rel ? `Resets ${rel}` : "Resets " + localTime(ts);
    node.closest(".qrow")?.classList.toggle("resets-soon", secsLeft > 0 && secsLeft <= 3600);
  }
  for (const node of root.querySelectorAll("[data-observed-at]")) {
    const ts = Number(node.dataset.observedAt);
    const prefix = node.dataset.subPrefix || "";
    const age = formatRelativeAge(ts);
    node.textContent = [prefix, age].filter(Boolean).join(" · ");
  }
}

export function identity(account) {
  const head = el("div", null, "identity");
  const line = el("div", null, "identity-line");
  line.append(el("strong", account.email || account.id, "address"));
  if (account.active) {
    line.append(el("span", "In " + (providers[account.provider] || account.provider), "status-pill is-active"));
  }
  if (account.banked_reset_available || account.credit_id) {
    line.append(el("span", "⚡ Banked", "status-pill is-banked"));
  }
  head.append(line);
  const meta = el("div", null, "meta-line");
  for (const [show, label, cls] of [
    [account.profile_ready === false, "Unverified local placeholder", "badge is-warn"],
    [account.hand_picked, "Hand-picked", "badge"],
    [account.inactive, "Inactive", "badge is-muted"],
    [account.needs_relogin, "Login needed", "badge is-danger"],
    [account.reserve, `${account.reserve}% reserve`, "badge"],
    [account.end_date, "Ends " + account.end_date, "badge"]
  ]) {
    if (show) meta.append(el("span", label, cls));
  }
  if (meta.childElementCount) head.append(meta);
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
      ...(account.credit_id ? { credit_id: account.credit_id } : {})
    }
  };
}

export function table(rows, empty) {
  if (!rows?.length) return el("p", empty, "empty-note");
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
  colors: ["#267653", "#285d9c", "#9c512d", "#2d6a3e", "#a83365", "#2b6cb0", "#8c5c16", "#6b4f7a"]
};
const previews = "BroadcastChannel" in window ? new BroadcastChannel(storageKey) : null;
const darkQuery = window.matchMedia?.("(prefers-color-scheme: dark)") || null;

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
  const effective = value.mode === "system" ? (darkQuery?.matches ? "dark" : "light") : value.mode;
  root.dataset.effectiveTheme = effective;
  root.classList.toggle("private", !!value.blur);
  const meta = $('meta[name="color-scheme"]');
  if (meta) meta.content = value.mode === "system" ? "light dark" : value.mode;
  const slot = Number(value.theme.slice(6)) - 1;
  const accent = value.colors[slot];
  if (value.theme.startsWith("custom") && /^#[0-9a-f]{6}$/i.test(accent)) {
    const rgb = [1, 3, 5].map(i => parseInt(accent.slice(i, i + 2), 16));
    const relLum = vals => {
      const [r, g, b] = vals.map(v => {
        const c = v / 255;
        return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
      });
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    };
    const cr = (l1, l2) => (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
    const darkInk = [11, 22, 16];
    const lightInk = [255, 255, 255];
    const baseLum = relLum(rgb);
    const useDark = cr(baseLum, relLum(darkInk)) >= cr(baseLum, relLum(lightInk));
    const onAccent = useDark ? "#0b1610" : "#ffffff";
    const targetLum = useDark ? relLum(darkInk) : relLum(lightInk);
    let fillRgb = rgb;
    for (let step = 0; step <= 24 && cr(relLum(fillRgb), targetLum) < 5.0; step++) {
      const t = step / 24;
      const goal = useDark ? 255 : 0;
      fillRgb = rgb.map(c => Math.round(c + (goal - c) * t));
    }
    const fillHex = "#" + fillRgb.map(v => v.toString(16).padStart(2, "0")).join("");
    customTheme.replaceSync(
      `:root { --accent: ${accent}; --on-accent: ${onAccent}; --good: ${accent}; --fill: ${fillHex}; }`
    );
  } else {
    customTheme.replaceSync("");
  }
  for (const btn of all("[data-mode-choice]")) {
    const active = btn.dataset.modeChoice === value.mode;
    btn.classList.toggle("selected", active);
    btn.setAttribute("aria-pressed", String(active));
  }
  for (const tile of all("[data-theme-tile]")) {
    tile.setAttribute("aria-pressed", String(tile.dataset.themeTile === value.theme));
  }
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
  for (const slot of all(".brand-mark")) {
    if (!slot.childElementCount) slot.append(brandMark());
  }
  displayAppearance(savedAppearance());
  darkQuery?.addEventListener?.("change", () => displayAppearance(draft || savedAppearance()));
  window.addEventListener("storage", event => {
    if (event.key === storageKey && !draft) displayAppearance(savedAppearance());
  });
  previews?.addEventListener("message", event => {
    if (!draft) displayAppearance(event.data || savedAppearance());
  });
  for (const btn of all("[data-mode-choice]")) {
    btn.onclick = () => {
      const next = structuredClone(draft || savedAppearance());
      next.mode = btn.dataset.modeChoice;
      try {
        localStorage.setItem(storageKey, JSON.stringify(next));
        draft = null;
        displayAppearance(next);
        previews?.postMessage(null);
      } catch {
        displayAppearance(next);
      }
    };
  }
  if (!$("#appearance")) return;
  for (const tile of all("[data-theme-tile]")) {
    tile.onclick = () => {
      $("#theme").value = tile.dataset.themeTile;
      $("#theme").dispatchEvent(new Event("input", { bubbles: true }));
    };
  }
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
