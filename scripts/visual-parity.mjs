#!/usr/bin/env node
import { spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(SCRIPT_DIR, "..");

const UPSTREAM_PALETTES = {
  graphite: {
    light: { page: "#f5f6f8", surface: "#ffffff", accent: "#267653", claude: "#b76b4c", codex: "#3f6f9e" },
    dark: { page: "#101318", surface: "#1a1f26", accent: "#7bd1a6", claude: "#df9e80", codex: "#8fb4dc" },
  },
  tide: {
    light: { page: "#f0f5fb", surface: "#ffffff", accent: "#285d9c", claude: "#b2795d", codex: "#8a6fb8" },
    dark: { page: "#0c1623", surface: "#142336", accent: "#83b9ef", claude: "#e0b093", codex: "#b9a4ec" },
  },
  ember: {
    light: { page: "#f7f3ee", surface: "#fffdf9", accent: "#9c512d", claude: "#b3663f", codex: "#5b7290" },
    dark: { page: "#181411", surface: "#251e19", accent: "#e8ad7d", claude: "#e4a078", codex: "#a9bcd6" },
  },
};

function die(msg, code = 1) {
  process.stderr.write(`visual-parity: ${msg}\n`);
  process.exit(code);
}

function findChrome() {
  if (process.env.SWITCHER_VERIFY_CHROME && fs.existsSync(process.env.SWITCHER_VERIFY_CHROME)) {
    return process.env.SWITCHER_VERIFY_CHROME;
  }
  for (const name of ["chromium", "chromium-browser", "google-chrome", "google-chrome-stable"]) {
    const r = spawnSync("which", [name], { encoding: "utf8" });
    if (r.status === 0 && r.stdout.trim()) return r.stdout.trim();
  }
  const cacheDir = path.join(os.homedir(), ".cache", "ms-playwright");
  if (fs.existsSync(cacheDir)) {
    const dirs = fs.readdirSync(cacheDir).filter(d => d.startsWith("chromium-")).sort().reverse();
    for (const d of dirs) {
      for (const rel of ["chrome-linux64/chrome", "chrome-linux/chrome"]) {
        const candidate = path.join(cacheDir, d, rel);
        if (fs.existsSync(candidate)) return candidate;
      }
    }
  }
  die("Chromium binary not found; set SWITCHER_VERIFY_CHROME");
}

function sleep(ms) {
  return new Promise(resolve => setTimeout(resolve, ms));
}

async function waitForFile(filePath, timeoutMs = 15000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (fs.existsSync(filePath)) {
      const text = fs.readFileSync(filePath, "utf8").trim();
      if (text) return text;
    }
    await sleep(50);
  }
  throw new Error(`Timed out waiting for ${filePath}`);
}

class CDP {
  constructor(wsUrl) {
    this.wsUrl = wsUrl;
    this.nextId = 1;
    this.pending = new Map();
    this.events = [];
  }

  async connect() {
    this.ws = new WebSocket(this.wsUrl);
    await new Promise((resolve, reject) => {
      this.ws.addEventListener("open", resolve, { once: true });
      this.ws.addEventListener("error", reject, { once: true });
    });
    this.ws.addEventListener("message", ev => {
      const msg = JSON.parse(String(ev.data));
      if (msg.id && this.pending.has(msg.id)) {
        const { resolve, reject } = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        if (msg.error) reject(new Error(`${msg.error.code}: ${msg.error.message}`));
        else resolve(msg.result);
      } else if (msg.method) {
        this.events.push(msg);
      }
    });
  }

  send(method, params = {}) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async evalJs(expression) {
    const res = await this.send("Runtime.evaluate", {
      expression,
      awaitPromise: true,
      returnByValue: true,
    });
    if (res.exceptionDetails) {
      throw new Error(`JS exception: ${res.exceptionDetails.text} ${JSON.stringify(res.exceptionDetails.exception || {})}`);
    }
    return res.result?.value;
  }

  clearEvents() {
    this.events = [];
  }

  consoleErrors() {
    const errs = [];
    for (const ev of this.events) {
      if (ev.method === "Runtime.exceptionThrown") {
        errs.push(ev.params?.exceptionDetails?.text || "Runtime exception");
      } else if (ev.method === "Runtime.consoleAPICalled" && ev.params?.type === "error") {
        errs.push((ev.params.args || []).map(a => a.value ?? a.description ?? "").join(" "));
      }
    }
    return errs;
  }

  close() {
    try { this.ws?.close(); } catch {}
  }
}

function buildFixtureScript(overrides = {}) {
  const fixedNow = 1798881600; // 2027-01-02T09:20:00Z
  const days = [];
  for (let i = 29; i >= 0; i--) {
    const ts = fixedNow - i * 86400;
    const d = new Date(ts * 1000).toISOString().slice(0, 10);
    const wave = Math.sin(i * 0.65) * 0.45 + 0.55;
    const spike = (i % 5 === 1) ? 1.55 : 0.72;
    const cost = Math.round((85 + wave * 185) * spike * 100) / 100;
    const tokens = Math.round(cost * 1_850_000);
    days.push({ date: d, tokens, cost, count: Math.max(1, Math.round(cost / 24)) });
  }
  const hours = Array.from({ length: 24 }, (_, h) => {
    const v = h < 8 ? 0 : Math.round(Math.exp(-((h - 15) ** 2) / 18) * 420_000_000);
    return { label: h, value: v };
  });
  const heatmap = [];
  for (let i = 139; i >= 0; i--) {
    const ts = fixedNow - i * 86400;
    const d = new Date(ts * 1000).toISOString().slice(0, 10);
    const dow = new Date(ts * 1000).getUTCDay();
    const count = dow === 0 && i % 3 === 0 ? 0 : ((i * 7 + dow * 3) % 14);
    heatmap.push({ date: d, count });
  }
  const fixture = {
    fixedNow,
    compact_accounts: !!overrides.compact_accounts,
    merge_accounts: !!overrides.merge_accounts,
    menu_usage_bars: overrides.menu_usage_bars !== false,
    state: {
      revision: 42,
      providers: [
        { id: "claude", sort_order: 0, hidden: false },
        { id: "codex", sort_order: 1, hidden: false },
        { id: "antigravity", sort_order: 2, hidden: false },
        { id: "grok", sort_order: 3, hidden: true },
        { id: "opencode", sort_order: 4, hidden: true },
        { id: "gemini", sort_order: 5, hidden: true },
        { id: "copilot", sort_order: 6, hidden: true },
      ],
      settings: {
        merge_accounts: !!overrides.merge_accounts,
        compact_accounts: !!overrides.compact_accounts,
        menu_usage_bars: overrides.menu_usage_bars !== false,
        antigravity_other_models: true,
        reset_notifications: true,
        auto_use_reset: false,
        auto_switch_claude: true,
      },
      accounts: [
        {
          id: "claude-ultra",
          email: "you@example.invalid",
          provider: "claude",
          active: true,
          hand_picked: false,
          inactive: false,
          profile_ready: true,
          reserve: 0,
          reserve_limit: 0,
          end_date: "",
          auto_use_override: null,
          auto_use_fable: false,
          banked_reset_available: false,
          credit_id: null,
          plan: "Ultra",
          needs_relogin: false,
          account_revision: 3,
          quota_revision: 5,
          provider_revision: 4,
          usage: {
            observed_at: fixedNow - 180,
            stale: false,
            windows: [
              { kind: "weekly", model: null, used_percent: 42, resets_at: fixedNow + 266400 },
              { kind: "fable", model: null, used_percent: 29, resets_at: fixedNow + 266400 },
            ],
          },
        },
        {
          id: "claude-max",
          email: "work@example.invalid",
          provider: "claude",
          active: false,
          hand_picked: false,
          inactive: false,
          profile_ready: true,
          reserve: 10,
          reserve_limit: 10,
          end_date: "2027-02-15",
          auto_use_override: null,
          auto_use_fable: false,
          banked_reset_available: false,
          credit_id: null,
          plan: "Max",
          needs_relogin: false,
          account_revision: 2,
          quota_revision: 4,
          provider_revision: 4,
          usage: {
            observed_at: fixedNow - 180,
            stale: false,
            windows: [
              { kind: "session", model: null, used_percent: 19, resets_at: fixedNow + 2580 },
              { kind: "weekly", model: null, used_percent: 77, resets_at: fixedNow + 104400 },
              { kind: "fable", model: null, used_percent: 36, resets_at: fixedNow + 104400 },
            ],
          },
        },
        {
          id: "codex-pro",
          email: "you@example.invalid",
          provider: "codex",
          active: true,
          hand_picked: true,
          inactive: false,
          profile_ready: true,
          reserve: 0,
          reserve_limit: 0,
          end_date: "",
          auto_use_override: true,
          auto_use_fable: false,
          banked_reset_available: true,
          credit_id: "cr-banked-2",
          plan: "Pro 5x",
          needs_relogin: false,
          account_revision: 5,
          quota_revision: 8,
          provider_revision: 6,
          usage: {
            observed_at: fixedNow - 180,
            stale: false,
            windows: [
              { kind: "session", model: null, used_percent: 22, resets_at: fixedNow + 10860 },
              { kind: "weekly", model: null, used_percent: 47, resets_at: fixedNow + 424800 },
            ],
          },
        },
        {
          id: "codex-plus",
          email: "side@example.invalid",
          provider: "codex",
          active: false,
          hand_picked: false,
          inactive: false,
          profile_ready: true,
          reserve: 10,
          reserve_limit: 10,
          end_date: "",
          auto_use_override: null,
          auto_use_fable: false,
          banked_reset_available: false,
          credit_id: null,
          plan: "Plus",
          needs_relogin: false,
          account_revision: 4,
          quota_revision: 7,
          provider_revision: 6,
          usage: {
            observed_at: fixedNow - 180,
            stale: false,
            windows: [
              { kind: "session", model: null, used_percent: 8, resets_at: fixedNow + 17760 },
              { kind: "weekly", model: null, used_percent: 91, resets_at: fixedNow + 187200 },
            ],
          },
        },
        {
          id: "agy-ultra",
          email: "you@example.invalid",
          provider: "antigravity",
          active: true,
          hand_picked: false,
          inactive: false,
          profile_ready: true,
          reserve: 0,
          reserve_limit: 0,
          end_date: "",
          auto_use_override: null,
          auto_use_fable: false,
          banked_reset_available: false,
          credit_id: null,
          plan: "Google AI Ultra",
          needs_relogin: false,
          account_revision: 2,
          quota_revision: 3,
          provider_revision: 2,
          usage: {
            observed_at: fixedNow - 120,
            stale: false,
            windows: [
              { kind: "session", model: null, used_percent: 0, resets_at: fixedNow + 7140 },
              { kind: "weekly", model: null, used_percent: 39, resets_at: fixedNow + 428400 },
            ],
          },
        },
        {
          id: "claude-parked",
          email: "archived@example.invalid",
          provider: "claude",
          active: false,
          hand_picked: false,
          inactive: true,
          profile_ready: true,
          reserve: 0,
          reserve_limit: 0,
          end_date: "",
          auto_use_override: null,
          auto_use_fable: false,
          banked_reset_available: false,
          credit_id: null,
          plan: "Pro",
          needs_relogin: false,
          account_revision: 1,
          quota_revision: 1,
          provider_revision: 4,
          usage: null,
        },
      ],
    },
    tokens: {
      totals: { tokens: 11_380_000_000, cost: 6328.11 },
      daily: days.map(({ date, tokens, cost }) => ({ date, tokens, cost })),
      provider: [
        { provider: "claude", tokens: 7_910_000_000, cost: 4904.56 },
        { provider: "codex", tokens: 3_470_000_000, cost: 1423.55 },
      ],
      computer: [
        { computer: "Studio", tokens: 7_060_000_000, cost: 4049.99 },
        { computer: "MacBook Air", tokens: 3_300_000_000, cost: 1708.59 },
        { computer: "Mac mini", tokens: 1_020_000_000, cost: 569.53 },
      ],
      model: [
        { model: "claude/claude-opus-4-6", tokens: 5_210_000_000, cost: 3420.10 },
        { model: "claude/claude-sonnet-4-6", tokens: 2_700_000_000, cost: 1484.46 },
        { model: "codex/gpt-5.4", tokens: 3_470_000_000, cost: 1423.55 },
      ],
      pricing_source: null,
    },
    insights: {
      totals: { tokens: 59_600_000_000, cost: 33200.0 },
      daily: days.map(({ date, tokens, cost }) => ({ date, tokens, cost })),
      computers: [
        { computer: "Studio", tokens: 38_000_000_000, cost: 21100.0 },
        { computer: "MacBook Air", tokens: 21_600_000_000, cost: 12100.0 },
      ],
      activity: { days: 162, sessions: 194, busiest_day: "2026-11-24", busiest_hour: fixedNow - 3600 },
      streaks: { current: 2, longest: 27 },
      heatmap,
      hours,
      models: [
        { label: "claude/claude-opus-4-6", value: 32_400_000_000 },
        { label: "codex/gpt-5.4", value: 18_100_000_000 },
        { label: "claude/claude-sonnet-4-6", value: 9_100_000_000 },
      ],
      resets: [
        { kind: "reset", date: "2026-12-28", label: "codex-pro weekly reset", value: "banked" },
      ],
      switches: [
        { kind: "switch", date: "2027-01-01", label: "claude-max -> claude-ultra", value: "reserve" },
      ],
    },
    limits: {
      forecast: [
        { label: "claude Weekly", provider: "claude", accounts: 2, remaining: 81, burn_per_hour: 2.4, value: fixedNow + 121500, next_reset: fixedNow + 104400 },
        { label: "codex Weekly", provider: "codex", accounts: 2, remaining: 62, burn_per_hour: 1.8, value: fixedNow + 124000, next_reset: fixedNow + 187200 },
      ],
      burn_rate: [
        { label: "claude Weekly", value: 2.4 },
        { label: "codex Weekly", value: 1.8 },
      ],
      drain: [
        { label: "claude Weekly", value: 81 },
        { label: "codex Weekly", value: 62 },
      ],
      events: [],
    },
    system: { name: "Studio", id: "self", cpu: 10, cores: 12, memory: 59, gpu: 8, at: fixedNow },
    fleet: {
      local: { name: "Studio", id: "self", cpu: 10, cores: 12, memory: 59, gpu: 8, at: fixedNow },
      hosts: [
        { name: "MacBook Air", id: "peer-1", cpu: 24, cores: 8, memory: 48, gpu: 12, at: fixedNow },
      ],
      automatic: true,
      peaks: { cpu: 24, memory: 59, gpu: 12 },
    },
    apps: {
      apps: [
        { name: "Claude", cpu: 6.3, gpu: 1.2, processes: 6, resident_bytes: 2_040_109_465 },
        { name: "Codex", cpu: 5.0, gpu: 0.4, processes: 3, resident_bytes: 859_832_320 },
        { name: "Google Chrome", cpu: 4.5, gpu: 3.8, processes: 24, resident_bytes: 3_435_973_836 },
        { name: "rust-analyzer", cpu: 2.9, gpu: 0.0, processes: 5, resident_bytes: 2_576_980_377 },
        { name: "node", cpu: 2.0, gpu: 0.0, processes: 8, resident_bytes: 1_181_116_006 },
      ],
    },
    settingsExtras: {
      awake: { enabled: true, state: "holding", until: fixedNow + 7200, display_sleep: false, lid: true, battery_cutoff: 20, battery: 92 },
      autostart: { enabled: true, status: "User service enabled" },
      update: { status: "v0.1.0 up to date" },
      "cli-setup": { codex: "active", managed_profiles: true },
      handback: { handed_back: false },
      "antigravity/local": { mode: "local", usage: { status_line: "Synced 2m ago" } },
      remote: {
        enabled: true, tailnet: true, mode: "Host", scope: "100.101.12.7",
        devices: [
          { id: "dev-air", name: "MacBook Air", revoked: false, state: "paired" },
          { id: "dev-mini", name: "Mac mini", revoked: false, state: "paired" },
        ],
      },
      phone: {
        enabled: true,
        devices: [{ id: "phone-1", name: "Pixel 9", state: "approved" }],
      },
      "desktop-relay": {
        running: true, configured: true,
        scopes: [{
          scope: "garden",
          conversations: {
            "add-dark-mode": "claude-ultra",
            "write-release-notes": "claude-max",
          },
        }],
      },
    },
  };

  return `(() => {
    const F = ${JSON.stringify(fixture)};
    const origNow = Date.now;
    Date.now = () => F.fixedNow * 1000;
    const origFetch = window.fetch.bind(window);
    window.fetch = async (input, init = {}) => {
      const url = typeof input === "string" ? input : input.url;
      const method = (init.method || "GET").toUpperCase();
      if (method === "GET") {
        const [clean, query = ""] = url.split("?");
        const params = new URLSearchParams(query);
        if (clean === "/api/state" || clean === "/phone/api/state") return Response.json(F.state);
        if (clean === "/api/tokens" || clean === "/phone/api/tokens") {
          const range = params.get("range") || "30d";
          const limit = range === "today" ? 1 : range === "7d" ? 7 : range === "90d" ? 90 : 30;
          const slicedDaily = F.tokens.daily.slice(-limit);
          const unpriced = ${JSON.stringify(!!overrides.unpriced)};
          const daily = unpriced ? slicedDaily.map(d => ({ ...d, cost: null })) : slicedDaily;
          const sumTokens = slicedDaily.reduce((a, d) => a + d.tokens, 0);
          const sumCost = Math.round(slicedDaily.reduce((a, d) => a + d.cost, 0) * 100) / 100;
          const ratio = F.tokens.totals.tokens > 0 ? sumTokens / F.tokens.totals.tokens : 1;
          const scale = rows => rows.map(r => ({
            ...r,
            tokens: Math.round(r.tokens * ratio),
            cost: unpriced ? null : Math.round(r.cost * ratio * 100) / 100,
          }));
          const totals = { tokens: sumTokens, cost: unpriced ? null : sumCost };
          return Response.json({
            ...F.tokens, daily, totals,
            provider: scale(F.tokens.provider),
            computer: scale(F.tokens.computer),
            model: scale(F.tokens.model),
          });
        }
        if (clean === "/api/insights") {
          const range = params.get("range") || "30d";
          const limit = range === "7d" ? 7 : range === "30d" ? 30 : range === "90d" ? 90 : F.insights.heatmap.length;
          const slicedHeat = F.insights.heatmap.slice(-limit).filter((_, i) => i % 2 === 0 || i < 5);
          const slicedDaily = F.insights.daily.slice(-limit);
          return Response.json({
            ...F.insights,
            daily: slicedDaily,
            heatmap: slicedHeat,
            activity: { ...F.insights.activity, days: slicedHeat.length },
          });
        }
        if (clean === "/api/insights/limits" || clean === "/phone/api/insights/limits") return Response.json(F.limits);
        if (clean === "/api/system") return Response.json(F.system);
        if (clean === "/api/system/fleet" || clean === "/phone/api/system/fleet") return Response.json(F.fleet);
        if (clean === "/api/system/apps" || clean === "/phone/api/system/apps") return Response.json(F.apps);
        if (clean === "/api/system/fleet/apps") return Response.json({ local: { name: "Studio", apps: F.apps.apps }, apps: [], reporting_peers: 1 });
        for (const [k, v] of Object.entries(F.settingsExtras)) {
          if (clean === "/api/" + k) return Response.json(v);
        }
      }
      return origFetch(input, init);
    };
  })();`;
}

function auditScript(expectedTheme, expectedMode) {
  const palette = UPSTREAM_PALETTES[expectedTheme]?.[expectedMode] || null;
  return `(() => {
    const parseRgb = str => {
      const s = String(str || "");
      const m = s.match(/rgba?\\((\\d+(?:\\.\\d+)?)[,\\s]+(\\d+(?:\\.\\d+)?)[,\\s]+(\\d+(?:\\.\\d+)?)/);
      if (m) return [Number(m[1]), Number(m[2]), Number(m[3])];
      const srgb = s.match(/color\\(srgb\\s+([\\d.]+)\\s+([\\d.]+)\\s+([\\d.]+)/);
      if (srgb) return [Math.round(Number(srgb[1]) * 255), Math.round(Number(srgb[2]) * 255), Math.round(Number(srgb[3]) * 255)];
      return null;
    };
    const hexToRgb = hex => [1, 3, 5].map(i => parseInt(hex.slice(i, i + 2), 16));
    const lum = rgb => {
      const [r, g, b] = rgb.map(v => { v /= 255; return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4; });
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    };
    const contrast = (a, b) => {
      if (!a || !b) return null;
      const x = lum(a), y = lum(b);
      return Math.round(((Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05)) * 100) / 100;
    };
    const dist = (a, b) => {
      if (!a || !b) return null;
      return Math.round(Math.sqrt((a[0] - b[0]) ** 2 + (a[1] - b[1]) ** 2 + (a[2] - b[2]) ** 2) * 10) / 10;
    };
    const resolveColor = (expr) => {
      const probe = document.createElement("span");
      probe.className = "audit-probe";
      probe.style.setProperty("color", expr);
      document.body.appendChild(probe);
      const val = getComputedStyle(probe).color;
      probe.remove();
      return parseRgb(val);
    };
    const inlineAttrs = [...document.querySelectorAll("[style], [onclick], [onchange]")].length;
    const bodyStyle = getComputedStyle(document.body);
    const bodyBg = parseRgb(bodyStyle.backgroundColor);
    const bodyFg = parseRgb(bodyStyle.color);
    const surfaceRgb = resolveColor("var(--surface)");
    const cardEl = document.querySelector(".account-frame, .card:not(.active), .group:not(.populated), .card");
    const cardBg = surfaceRgb || (cardEl ? parseRgb(getComputedStyle(cardEl).backgroundColor) : null);
    const mutedEl = document.querySelector("small, p, #connection, .meta");
    const mutedFg = mutedEl ? parseRgb(getComputedStyle(mutedEl).color) : null;
    const isVisible = el => {
      if (!el) return false;
      const r = el.getBoundingClientRect();
      return r.width > 0 && r.height > 0 && getComputedStyle(el).visibility !== "hidden";
    };
    const primaryBtn = [...document.querySelectorAll("button.primary")].find(isVisible) || null;
    const primaryBg = primaryBtn ? parseRgb(getComputedStyle(primaryBtn).backgroundColor) : null;
    const primaryFg = primaryBtn ? parseRgb(getComputedStyle(primaryBtn).color) : null;
    const accentRgb = resolveColor("var(--accent)");
    const target = ${JSON.stringify(palette)};
    const deltas = target ? {
      pageDelta: dist(bodyBg, hexToRgb(target.page)),
      surfaceDelta: dist(surfaceRgb, hexToRgb(target.surface)),
      accentDelta: dist(accentRgb, hexToRgb(target.accent)),
    } : null;

    const overflow = document.documentElement.scrollWidth > window.innerWidth;
    const scrollDiff = document.documentElement.scrollWidth - window.innerWidth;

    const visibleButtons = [...document.querySelectorAll("button, a.button, [role='tab']")]
      .filter(el => {
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0 && getComputedStyle(el).visibility !== "hidden";
      });
    let clippedControls = 0;
    for (const el of visibleButtons) {
      const r = el.getBoundingClientRect();
      if (r.right > window.innerWidth + 1 || r.left < -1) clippedControls++;
    }

    const header = document.querySelector("header");
    const headerRect = header ? header.getBoundingClientRect() : null;
    return {
      url: location.pathname,
      width: window.innerWidth,
      height: window.innerHeight,
      scrollWidth: document.documentElement.scrollWidth,
      scrollHeight: document.documentElement.scrollHeight,
      overflow,
      scrollDiff,
      inlineAttrs,
      clippedControls,
      headerHeight: headerRect ? Math.round(headerRect.height) : 0,
      themeAttr: document.documentElement.dataset.theme || null,
      modeAttr: document.documentElement.dataset.mode || null,
      bodyBg,
      cardBg,
      accentRgb,
      deltas,
      contrast: {
        bodyOnPage: contrast(bodyFg, bodyBg),
        bodyOnCard: contrast(bodyFg, cardBg || bodyBg),
        mutedOnCard: contrast(mutedFg, cardBg || bodyBg),
        primaryBtn: contrast(primaryFg, primaryBg),
      },
    };
  })();`;
}

async function runCapture(outDir, opts) {
  fs.mkdirSync(outDir, { recursive: true });
  const binPath = path.join(REPO_ROOT, "target", "debug", "switcher");
  if (!opts.noBuild) {
    const build = spawnSync("cargo", ["build", "--locked", "-p", "switcher-cli"], {
      cwd: REPO_ROOT,
      stdio: "inherit",
    });
    if (build.status !== 0) die("cargo build failed");
  }
  if (!fs.existsSync(binPath)) die(`binary missing at ${binPath}`);

  const chromeBin = findChrome();
  const runDir = fs.mkdtempSync(path.join(os.tmpdir(), "switcher-visual-"));
  fs.chmodSync(runDir, 0o700);
  const dbPath = path.join(runDir, "state.db");
  const chromeProfile = path.join(runDir, "chrome-profile");
  fs.mkdirSync(chromeProfile, { mode: 0o700 });

  let serviceProc = null;
  let chromeProc = null;
  let cdp = null;

  const cleanup = () => {
    try { cdp?.close(); } catch {}
    for (const proc of [chromeProc, serviceProc]) {
      if (proc && !proc.killed) {
        try { proc.kill("SIGTERM"); } catch {}
      }
    }
    try { fs.rmSync(runDir, { recursive: true, force: true }); } catch {}
  };

  try {
    serviceProc = spawn(binPath, ["serve", "--addr", "127.0.0.1:0", "--json"], {
      cwd: REPO_ROOT,
      env: {
        ...process.env,
        HOME: runDir,
        XDG_CONFIG_HOME: path.join(runDir, "config"),
        XDG_DATA_HOME: path.join(runDir, "data"),
        XDG_STATE_HOME: path.join(runDir, "state"),
        SWITCHER_STATE_DB: dbPath,
        SWITCHER_PROFILE_ROOT: path.join(runDir, "profiles"),
      },
      stdio: ["ignore", "pipe", "pipe"],
    });

    let addr = null;
    const addrPromise = new Promise((resolve, reject) => {
      let buf = "";
      serviceProc.stdout.on("data", chunk => {
        buf += String(chunk);
        for (const line of buf.split("\n")) {
          if (!line.trim()) continue;
          try {
            const ev = JSON.parse(line);
            if (ev.event === "listening" && ev.addr) resolve(ev.addr);
          } catch {}
        }
      });
      serviceProc.on("exit", code => reject(new Error(`switcher exited early with ${code}`)));
    });
    addr = await Promise.race([addrPromise, sleep(15000).then(() => { throw new Error("switcher listen timeout"); })]);
    const token = await waitForFile(`${dbPath}.token`);
    const baseUrl = `http://${addr}`;

    // Obtain a real browser session token via /api/auth/login.
    const loginResp = await fetch(`${baseUrl}/api/auth/login`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "Authorization": `Bearer ${token}`,
        "Origin": baseUrl,
        "Sec-Fetch-Site": "same-origin",
      },
      body: "{}",
    });
    if (!loginResp.ok) throw new Error(`auth/login failed: ${loginResp.status}`);
    const { session } = await loginResp.json();

    chromeProc = spawn(chromeBin, [
      "--headless=new",
      "--no-sandbox",
      "--disable-gpu",
      "--disable-dev-shm-usage",
      "--disable-background-networking",
      "--disable-sync",
      "--disable-component-update",
      "--force-device-scale-factor=1",
      "--remote-debugging-port=0",
      `--user-data-dir=${chromeProfile}`,
      "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1, EXCLUDE localhost",
      "--proxy-server=http://127.0.0.1:1",
      "--proxy-bypass-list=127.0.0.1;localhost;[::1]",
      "about:blank",
    ], { stdio: ["ignore", "pipe", "pipe"] });

    const devPort = await new Promise((resolve, reject) => {
      let errBuf = "";
      chromeProc.stderr.on("data", chunk => {
        errBuf += String(chunk);
        const m = errBuf.match(/DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)\//);
        if (m) resolve(Number(m[1]));
      });
      chromeProc.on("exit", code => reject(new Error(`chrome exited with ${code}: ${errBuf}`)));
    });

    const targets = await (await fetch(`http://127.0.0.1:${devPort}/json/list`)).json();
    const pageTarget = targets.find(t => t.type === "page");
    if (!pageTarget) throw new Error("No page target");

    cdp = new CDP(pageTarget.webSocketDebuggerUrl);
    await cdp.connect();
    await cdp.send("Page.enable");
    await cdp.send("Runtime.enable");
    await cdp.send("Emulation.setFocusEmulationEnabled", { enabled: true });

    const scenarios = [
      { name: "dashboard-accounts-dark-1280", route: "/", w: 1280, h: 900, theme: "graphite", mode: "dark" },
      { name: "dashboard-accounts-light-1280", route: "/", w: 1280, h: 900, theme: "graphite", mode: "light" },
      { name: "dashboard-accounts-compact-cards-dark-1280", route: "/", w: 1280, h: 900, theme: "graphite", mode: "dark", compact_accounts: true },
      { name: "dashboard-accounts-merged-dark-1280", route: "/", w: 1280, h: 900, theme: "graphite", mode: "dark", merge_accounts: true },
      { name: "dashboard-accounts-tide-dark-1280", route: "/", w: 1280, h: 900, theme: "tide", mode: "dark" },
      { name: "dashboard-accounts-tide-light-1280", route: "/", w: 1280, h: 900, theme: "tide", mode: "light" },
      { name: "dashboard-accounts-ember-dark-1280", route: "/", w: 1280, h: 900, theme: "ember", mode: "dark" },
      { name: "dashboard-accounts-ember-light-1280", route: "/", w: 1280, h: 900, theme: "ember", mode: "light" },
      { name: "dashboard-accounts-custom-dark-1280", route: "/", w: 1280, h: 900, theme: "custom1", mode: "dark" },
      { name: "dashboard-accounts-custom4-dark-1280", route: "/", w: 1280, h: 900, theme: "custom4", mode: "dark" },
      { name: "dashboard-accounts-blur-dark-1280", route: "/", w: 1280, h: 900, theme: "graphite", mode: "dark", blur: true },
      { name: "dashboard-accounts-dark-768", route: "/", w: 768, h: 900, theme: "graphite", mode: "dark" },
      { name: "dashboard-accounts-dark-390", route: "/", w: 390, h: 844, theme: "graphite", mode: "dark" },
      { name: "dashboard-usage-dark-1280", route: "/", w: 1280, h: 900, theme: "graphite", mode: "dark", tab: "tab-usage" },
      { name: "dashboard-usage-unpriced-dark-1280", route: "/", w: 1280, h: 900, theme: "graphite", mode: "dark", tab: "tab-usage", unpriced: true },
      { name: "dashboard-usage-light-1280", route: "/", w: 1280, h: 900, theme: "graphite", mode: "light", tab: "tab-usage" },
      { name: "dashboard-usage-dark-390", route: "/", w: 390, h: 844, theme: "graphite", mode: "dark", tab: "tab-usage" },
      { name: "dashboard-insights-dark-1280", route: "/", w: 1280, h: 900, theme: "graphite", mode: "dark", tab: "tab-insights" },
      { name: "dashboard-insights-dark-390", route: "/", w: 390, h: 844, theme: "graphite", mode: "dark", tab: "tab-insights" },
      { name: "dashboard-load-dark-1280", route: "/", w: 1280, h: 900, theme: "graphite", mode: "dark", tab: "tab-load", openApps: true },
      { name: "dashboard-load-dark-390", route: "/", w: 390, h: 844, theme: "graphite", mode: "dark", tab: "tab-load", openApps: true },
      { name: "dashboard-settings-dark-1280", route: "/", w: 1280, h: 900, theme: "graphite", mode: "dark", openDialog: "open-settings" },
      { name: "dashboard-settings-light-1280", route: "/", w: 1280, h: 900, theme: "graphite", mode: "light", openDialog: "open-settings" },
      { name: "dashboard-policy-dark-1280", route: "/", w: 1280, h: 900, theme: "graphite", mode: "dark", openPolicy: true },
      { name: "login-locked-dark-1280", route: "/login", w: 1280, h: 800, theme: "graphite", mode: "dark", locked: true },
      { name: "login-locked-light-1280", route: "/login", w: 1280, h: 800, theme: "graphite", mode: "light", locked: true },
      { name: "compact-dark-420", route: "/compact", w: 420, h: 740, theme: "graphite", mode: "dark" },
      { name: "compact-light-420", route: "/compact", w: 420, h: 740, theme: "graphite", mode: "light" },
      { name: "phone-pair-dark-390", route: "/phone", w: 390, h: 844, theme: "graphite", mode: "dark", phoneUnpaired: true },
      { name: "phone-accounts-dark-390", route: "/phone", w: 390, h: 844, theme: "graphite", mode: "dark", phonePaired: true },
      { name: "phone-accounts-light-390", route: "/phone", w: 390, h: 844, theme: "graphite", mode: "light", phonePaired: true },
      { name: "phone-usage-dark-390", route: "/phone", w: 390, h: 844, theme: "graphite", mode: "dark", phonePaired: true, tab: "tab-usage" },
      { name: "phone-limits-dark-390", route: "/phone", w: 390, h: 844, theme: "graphite", mode: "dark", phonePaired: true, tab: "tab-limits" },
      { name: "phone-load-dark-390", route: "/phone", w: 390, h: 844, theme: "graphite", mode: "dark", phonePaired: true, tab: "tab-load", openApps: true },
    ];

    const report = { capturedAt: new Date().toISOString(), scenarios: {} };

    for (const sc of scenarios) {
      await cdp.send("Emulation.setDeviceMetricsOverride", {
        width: sc.w, height: sc.h, deviceScaleFactor: 1, mobile: sc.w <= 430,
      });
      await cdp.send("Emulation.setEmulatedMedia", {
        features: [
          { name: "prefers-color-scheme", value: sc.mode },
          { name: "prefers-reduced-motion", value: "reduce" },
        ],
      });

      const appearance = {
        mode: sc.mode,
        theme: sc.theme,
        blur: !!sc.blur,
        colors: ["#267653", "#285d9c", "#9c512d", "#629644", "#d8578b", "#4884c5", "#b6872b", "#87728f"],
      };
      const storageInit = `(() => {
        localStorage.setItem("switcher.appearance", ${JSON.stringify(JSON.stringify(appearance))});
        ${sc.locked ? `sessionStorage.removeItem("switcher.session");` : `sessionStorage.setItem("switcher.session", ${JSON.stringify(session)});`}
        ${sc.phonePaired ? `sessionStorage.setItem("switcher.phone", "synthetic-phone-token"); sessionStorage.removeItem("switcher.phone.id");` : `sessionStorage.removeItem("switcher.phone"); sessionStorage.removeItem("switcher.phone.id");`}
      })();`;

      const { identifier: id1 } = await cdp.send("Page.addScriptToEvaluateOnNewDocument", { source: storageInit });
      let id2 = null;
      if (!sc.locked && !sc.phoneUnpaired) {
        const res = await cdp.send("Page.addScriptToEvaluateOnNewDocument", {
          source: buildFixtureScript({
            compact_accounts: sc.compact_accounts,
            merge_accounts: sc.merge_accounts,
            unpriced: sc.unpriced,
          }),
        });
        id2 = res.identifier;
      }

      cdp.clearEvents();
      await cdp.send("Page.navigate", { url: `${baseUrl}${sc.route}` });
      await sleep(350);

      const readyOk = await cdp.evalJs(`(async () => {
        const deadline = performance.now() + 5000;
        while (performance.now() < deadline) {
          const ready = document.readyState === "complete";
          const conn = document.querySelector("#connection")?.textContent || "";
          const settled = ${sc.locked ? `document.querySelector("#unlock") && !document.querySelector("#unlock").hidden` : sc.phoneUnpaired ? `document.querySelector("#pair") && !document.querySelector("#pair").hidden` : sc.phonePaired ? `conn === "Connected" && document.querySelector(".account")` : `conn === "Local" && (document.querySelector(".account") || document.querySelector("#groups"))`};
          if (ready && settled) return true;
          await new Promise(r => setTimeout(r, 40));
        }
        return false;
      })()`);
      if (!readyOk) throw new Error(`Scenario ${sc.name} timed out waiting for page ready`);

      if (sc.tab) {
        await cdp.evalJs(`document.getElementById(${JSON.stringify(sc.tab)})?.click()`);
        await sleep(250);
      }
      if (sc.openApps) {
        await cdp.evalJs(`(() => { const d = document.getElementById("apps"); if (d && !d.open) d.querySelector("summary")?.click(); })()`);
        await sleep(250);
      }
      if (sc.openDialog) {
        await cdp.evalJs(`document.getElementById(${JSON.stringify(sc.openDialog)})?.click()`);
        await sleep(250);
      }
      if (sc.openPolicy) {
        await cdp.evalJs(`document.querySelector(".account[data-account='claude-max'] .actions button, .account .actions button")?.click()`);
        await sleep(200);
      }

      const metrics = await cdp.evalJs(auditScript(sc.theme, sc.mode));
      const errors = cdp.consoleErrors();
      metrics.consoleErrors = errors;

      const shot = await cdp.send("Page.captureScreenshot", {
        format: "png",
        captureBeyondViewport: !sc.openDialog && !sc.openPolicy,
      });
      const pngPath = path.join(outDir, `${sc.name}.png`);
      fs.writeFileSync(pngPath, Buffer.from(shot.data, "base64"));
      report.scenarios[sc.name] = metrics;

      await cdp.send("Page.removeScriptToEvaluateOnNewDocument", { identifier: id1 });
      if (id2) await cdp.send("Page.removeScriptToEvaluateOnNewDocument", { identifier: id2 });
    }

    fs.writeFileSync(path.join(outDir, "report.json"), JSON.stringify(report, null, 2));
    const names = Object.keys(report.scenarios);
    const overflows = names.filter(n => report.scenarios[n].overflow);
    const inlineIssues = names.filter(n => report.scenarios[n].inlineAttrs > 0);
    const jsErrors = names.filter(n => report.scenarios[n].consoleErrors.length > 0);
    const clipped = names.filter(n => report.scenarios[n].clippedControls > 0);
    const badContrast = names.filter(n => {
      const c = report.scenarios[n].contrast || {};
      return Object.values(c).some(v => v != null && v < 4.5);
    });
    const nonzeroDeltas = names.filter(n => {
      const d = report.scenarios[n].deltas;
      return d && Object.values(d).some(v => v != null && v !== 0);
    });
    console.log(JSON.stringify({
      outDir,
      count: names.length,
      overflows,
      inlineIssues,
      jsErrors,
      clipped,
      badContrast,
      nonzeroDeltas,
    }, null, 2));
    if (opts.strict && (overflows.length || inlineIssues.length || jsErrors.length || clipped.length || badContrast.length || nonzeroDeltas.length)) {
      process.exitCode = 1;
    }
  } finally {
    cleanup();
  }
}

function runDiff(beforeDir, afterDir, diffDir) {
  const py = `
import json, math, os, sys
from PIL import Image, ImageChops, ImageDraw

before_dir, after_dir, diff_dir = sys.argv[1], sys.argv[2], sys.argv[3]
os.makedirs(diff_dir, exist_ok=True)
before_rep = json.load(open(os.path.join(before_dir, "report.json")))
after_rep = json.load(open(os.path.join(after_dir, "report.json")))

summary = []
for name in sorted(after_rep["scenarios"].keys()):
    b_path = os.path.join(before_dir, f"{name}.png")
    a_path = os.path.join(after_dir, f"{name}.png")
    if not os.path.exists(b_path) or not os.path.exists(a_path):
        continue
    b_img = Image.open(b_path).convert("RGB")
    a_img = Image.open(a_path).convert("RGB")
    w = max(b_img.width, a_img.width)
    h = max(b_img.height, a_img.height)
    b_pad = Image.new("RGB", (w, h), (16, 19, 24))
    a_pad = Image.new("RGB", (w, h), (16, 19, 24))
    b_pad.paste(b_img, (0, 0))
    a_pad.paste(a_img, (0, 0))

    diff = ImageChops.difference(b_pad, a_pad)
    raw = diff.tobytes()
    total = w * h
    changed = 0
    sq_sum = 0
    vis = bytearray(len(raw))
    for i in range(0, len(raw), 3):
        dr, dg, db = raw[i], raw[i+1], raw[i+2]
        sq_sum += dr*dr + dg*dg + db*db
        m = max(dr, dg, db)
        if m > 4:
            changed += 1
            vis[i] = 255
            vis[i+1] = max(0, 80 - m)
            vis[i+2] = max(0, 80 - m)
        else:
            vis[i] = raw[i]
            vis[i+1] = raw[i+1]
            vis[i+2] = raw[i+2]
    rms = round(math.sqrt(sq_sum / (total * 3)), 2)
    pct = round(changed * 100.0 / total, 2)
    diff_vis = Image.frombytes("RGB", (w, h), bytes(vis))

    # Side-by-side triptych: BEFORE | DIFF | AFTER
    gap = 12
    trip = Image.new("RGB", (w * 3 + gap * 2, h + 32), (24, 24, 28))
    draw = ImageDraw.Draw(trip)
    draw.text((10, 8), f"BEFORE ({b_img.width}x{b_img.height})", fill=(220, 220, 225))
    draw.text((w + gap + 10, 8), f"DIFF ({pct}% px, rms {rms})", fill=(255, 130, 120))
    draw.text((w * 2 + gap * 2 + 10, 8), f"AFTER ({a_img.width}x{a_img.height})", fill=(130, 230, 170))
    trip.paste(b_pad, (0, 32))
    trip.paste(diff_vis, (w + gap, 32))
    trip.paste(a_pad, (w * 2 + gap * 2, 32))
    trip.save(os.path.join(diff_dir, f"{name}.diff.png"))

    bm = before_rep["scenarios"].get(name, {})
    am = after_rep["scenarios"].get(name, {})
    summary.append({
        "name": name,
        "changedPct": pct,
        "rms": rms,
        "beforeSize": [b_img.width, b_img.height],
        "afterSize": [a_img.width, a_img.height],
        "beforeDeltas": bm.get("deltas"),
        "afterDeltas": am.get("deltas"),
        "beforeOverflow": bm.get("overflow"),
        "afterOverflow": am.get("overflow"),
        "afterInlineAttrs": am.get("inlineAttrs"),
        "afterConsoleErrors": len(am.get("consoleErrors", [])),
        "afterContrast": am.get("contrast"),
    })

out_json = os.path.join(diff_dir, "diff-report.json")
json.dump(summary, open(out_json, "w"), indent=2)
print(json.dumps(summary, indent=2))
`;
  const res = spawnSync("python3", ["-c", py, beforeDir, afterDir, diffDir], {
    encoding: "utf8",
  });
  if (res.status !== 0) {
    process.stderr.write(res.stderr);
    die("diff failed");
  }
  process.stdout.write(res.stdout);
}

const args = process.argv.slice(2);
const cmd = args[0];
if (cmd === "capture") {
  const outIdx = args.indexOf("--out");
  const outDir = outIdx !== -1 ? args[outIdx + 1] : null;
  if (!outDir) die("usage: visual-parity.mjs capture --out <dir> [--no-build]");
  runCapture(path.resolve(outDir), {
    noBuild: args.includes("--no-build"),
    strict: args.includes("--strict"),
  }).catch(err => {
    process.stderr.write(`${err.stack || err}\n`);
    process.exit(1);
  });
} else if (cmd === "diff") {
  if (args.length < 4) die("usage: visual-parity.mjs diff <before-dir> <after-dir> <diff-dir>");
  runDiff(path.resolve(args[1]), path.resolve(args[2]), path.resolve(args[3]));
} else {
  die("usage: visual-parity.mjs <capture|diff> ...", 2);
}
