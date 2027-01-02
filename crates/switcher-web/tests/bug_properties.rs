//! Property tests for fixed `switcher-web` bugs (BUG-33, BUG-34).
use proptest::prelude::*;
use serde_json::json;
use std::fs;
use std::path::Path;
use std::process::Command;

fn cfg(cases: u32) -> ProptestConfig {
    ProptestConfig {
        cases,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

// BUG-33: Reauthenticate on profile-ready accounts sends harness: true, focuses visible
// #cancel-login (not #cancel), hides #finish, and renders login.output on start and poll.
proptest! {
    #![proptest_config(cfg(12))]

    #[test]
    fn prop_bug33_app_js_managed_reauth_focus_and_pending_output(
        provider in prop::sample::select(vec![
            "claude", "codex", "antigravity", "grok", "opencode", "gemini", "copilot",
        ]),
        account_id in "[a-z][a-z0-9_-]{2,12}",
        profile_ready in any::<bool>(),
        initial_output in prop_oneof![
            Just(String::new()),
            Just("   \n\t  ".to_owned()),
            "[A-Za-z0-9: _-]{1,40}".prop_map(|s| format!("  {s}  \n")),
        ],
        polled_output in prop_oneof![
            Just(String::new()),
            "[A-Za-z0-9: _-]{1,40}".prop_map(|s| format!("\n {s} \t")),
        ],
    ) {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let app_js = manifest_dir.join("assets/app.js");
        let enrollment_html = manifest_dir.join("assets/enrollment.html");
        let payload = json!({
            "app_js": app_js,
            "enrollment_html": enrollment_html,
            "provider": provider,
            "account_id": account_id,
            "profile_ready": profile_ready,
            "initial_output": initial_output,
            "polled_output": polled_output,
        });

        let runner_js = r##"
const fs = require("fs");
const vm = require("vm");
const cfg = JSON.parse(process.argv[1]);
const html = fs.readFileSync(cfg.enrollment_html, "utf8");
const rawJs = fs.readFileSync(cfg.app_js, "utf8")
  .replace(/^export\s+/gm, "");

const htmlIds = new Set([...html.matchAll(/\bid="([^"]+)"/g)].map(m => m[1]));

let focusedId = null;
let focusedWasVisible = false;
function makeNode(tag, id = "") {
  const attrs = new Map();
  const classes = new Set();
  return {
    tagName: tag.toUpperCase(),
    id,
    hidden: false,
    open: false,
    disabled: false,
    value: "",
    textContent: "",
    children: [],
    style: {},
    classList: {
      toggle(c, force) { if (force === undefined) { classes.has(c) ? classes.delete(c) : classes.add(c); } else if (force) classes.add(c); else classes.delete(c); },
      add(c) { classes.add(c); },
      remove(c) { classes.delete(c); },
      contains(c) { return classes.has(c); }
    },
    setAttribute(k, v) { attrs.set(k, String(v)); },
    removeAttribute(k) { attrs.delete(k); },
    getAttribute(k) { return attrs.get(k) ?? null; },
    append(...xs) { this.children.push(...xs); },
    prepend(...xs) { this.children.unshift(...xs); },
    replaceChildren(...xs) { this.children = [...xs]; },
    add(opt) { this.children.push(opt); },
    reset() {},
    showModal() { this.open = true; },
    close() { this.open = false; },
    focus() { focusedId = this.id; focusedWasVisible = !this.hidden; },
    matches() { return false; },
    querySelectorAll() { return []; },
    querySelector() { return null; },
  };
}

const byId = new Map();
for (const id of htmlIds) {
  byId.set(id, makeNode("div", id));
}
for (const extra of ["banner", "notifications", "connection", "groups", "confirm", "question", "consequence", "proceed", "enroll", "settings", "policy", "override", "fable"]) {
  if (!byId.has(extra)) byId.set(extra, makeNode("div", extra));
}

const fetchCalls = [];
let pollCount = 0;
const sandbox = {
  console,
  setTimeout: () => 0,
  clearTimeout: () => {},
  AbortController,
  AbortSignal,
  CSSStyleSheet: class { replaceSync() {} },
  Option: function(text, value) { return { text, value }; },
  location: { pathname: "/", search: "", replace() {} },
  sessionStorage: { getItem: () => "tok", setItem() {}, removeItem() {} },
  localStorage: { getItem: () => null, setItem() {} },
  document: {
    hidden: false,
    adoptedStyleSheets: [],
    body: makeNode("body", "body"),
    documentElement: makeNode("html", "html"),
    createElement: (tag) => makeNode(tag),
    querySelector: (sel) => {
      if (sel.startsWith("#") && !sel.includes("[") && !sel.includes(" ")) {
        return byId.get(sel.slice(1)) ?? null;
      }
      return null;
    },
    querySelectorAll: () => [],
    addEventListener: () => {},
  },
  window: { addEventListener: () => {} },
  fetch: async (url, init) => {
    const body = init && init.body ? JSON.parse(init.body) : null;
    fetchCalls.push({ url, method: init?.method || "GET", body });
    if (url === "/api/login" && init?.method === "POST") {
      return {
        ok: true,
        status: 200,
        json: async () => ({
          state: "st-1",
          provider: cfg.provider,
          status: "pending",
          harness: !!body.harness,
          output: cfg.initial_output,
        }),
      };
    }
    if (url === "/api/login/st-1") {
      pollCount++;
      return {
        ok: true,
        status: 200,
        json: async () => ({
          state: "st-1",
          provider: cfg.provider,
          status: "pending",
          harness: cfg.profile_ready,
          output: cfg.polled_output,
        }),
      };
    }
    return {
      ok: true,
      status: 200,
      json: async () => ({ revision: 1, providers: [], accounts: [], settings: {} }),
    };
  },
};

vm.createContext(sandbox);
const harnessScript = rawJs + "\n;globalThis.__test = { initEnrollment, accountCard, readView };\n";
vm.runInContext(harnessScript, sandbox);

(async () => {
  sandbox.__test.initEnrollment();
  const account = {
    id: cfg.account_id,
    provider: cfg.provider,
    email: "u@example.invalid",
    plan: "pro",
    profile_ready: cfg.profile_ready,
    active: false,
    inactive: false,
    usage: null,
    reserve: 0,
    end_date: "",
    quota_revision: 1,
    account_revision: 1,
  };
  const card = sandbox.__test.accountCard(account);
  function findButton(node, text) {
    if (!node || typeof node !== "object") return null;
    if (node.tagName === "BUTTON" && node.textContent === text) return node;
    for (const child of node.children || []) {
      const found = findButton(child, text);
      if (found) return found;
    }
    return null;
  }
  const reauthBtn = findButton(card, "Reauthenticate");
  if (!reauthBtn) throw new Error("missing Reauthenticate button");
  reauthBtn.onclick();
  await new Promise(r => setImmediate(r));
  await new Promise(r => setImmediate(r));

  const loginCall = fetchCalls.find(c => c.url === "/api/login" && c.method === "POST");
  const outBox = byId.get("login-output");
  const afterStart = {
    loginBody: loginCall?.body ?? null,
    focusedId,
    focusedWasVisible,
    finishHidden: byId.get("finish").hidden,
    cancelWired: typeof byId.get("cancel-login").onclick === "function",
    hasOutputBox: !!outBox,
    outputText: outBox ? outBox.textContent : null,
    outputHidden: outBox ? outBox.hidden : null,
  };

  const render = await sandbox.__test.readView(new AbortController().signal);
  if (render) render();
  const afterPoll = {
    outputText: outBox ? outBox.textContent : null,
    outputHidden: outBox ? outBox.hidden : null,
    pollCount,
  };

  process.stdout.write(JSON.stringify({ afterStart, afterPoll }));
})().catch(err => {
  console.error(err);
  process.exit(1);
});
"##;

        let out = Command::new("node")
            .args(["-e", runner_js, &payload.to_string()])
            .output()
            .unwrap();
        prop_assert!(
            out.status.success(),
            "node harness failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let start = &result["afterStart"];
        let poll = &result["afterPoll"];

        prop_assert_eq!(start["loginBody"]["provider"].as_str(), Some(provider));
        prop_assert_eq!(start["loginBody"]["account_id"].as_str(), Some(account_id.as_str()));
        prop_assert_eq!(&start["cancelWired"], &json!(true));
        prop_assert_eq!(&start["focusedWasVisible"], &json!(true));
        if profile_ready {
            prop_assert_eq!(&start["loginBody"]["harness"], &json!(true));
            prop_assert_eq!(&start["finishHidden"], &json!(true));
            prop_assert_eq!(&start["focusedId"], &json!("cancel-login"));
        } else {
            prop_assert!(start["loginBody"].get("harness").is_none());
            prop_assert_eq!(&start["finishHidden"], &json!(false));
            prop_assert_eq!(&start["focusedId"], &json!("finish"));
        }
        prop_assert_eq!(&start["hasOutputBox"], &json!(true));
        let expected_start = initial_output.trim();
        prop_assert_eq!(start["outputText"].as_str(), Some(expected_start));
        prop_assert_eq!(&start["outputHidden"], &json!(expected_start.is_empty()));

        let expected_poll = polled_output.trim();
        prop_assert_eq!(&poll["pollCount"], &json!(1));
        prop_assert_eq!(poll["outputText"].as_str(), Some(expected_poll));
        prop_assert_eq!(&poll["outputHidden"], &json!(expected_poll.is_empty()));
    }
}

// BUG-34: Every embedded web asset must be registered, served with matching bytes/MIME,
// readable (unminified), and free of inline <style>, inline <script>, and on*= handlers.
proptest! {
    #![proptest_config(cfg(8))]

    #[test]
    fn prop_bug34_embedded_assets_readable_registered_and_csp_clean(
        seed in any::<u64>(),
    ) {
        let assets_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
        let mut files: Vec<_> = fs::read_dir(&assets_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_file())
            .collect();
        files.sort();
        prop_assert!(!files.is_empty());

        // Visit every asset file in a seeded rotation so no file can ever be skipped by sampling.
        let shift = (seed as usize) % files.len();
        files.rotate_left(shift);

        for asset in &files {
            let name = asset.file_name().unwrap().to_str().unwrap();
            let text = fs::read_to_string(asset).unwrap();
            let lines: Vec<&str> = text.lines().collect();
            prop_assert!(!lines.is_empty(), "empty asset {}", name);

            let in_assets = switcher_web::ASSETS
                .iter()
                .find(|s| s.asset_file == Some(name));
            let in_frags = switcher_web::EMBEDDED_FRAGMENTS.contains(&name);
            prop_assert!(in_assets.is_some() || in_frags, "unregistered asset {}", name);
            if let Some(spec) = in_assets {
                let (mime, body) = switcher_web::get(spec.route).unwrap();
                prop_assert_eq!(mime, spec.mime);
                if !text.contains("<!-- enrollment -->") {
                    prop_assert_eq!(body, text.as_str());
                } else {
                    prop_assert!(body.contains("id=\"enrollment\""));
                }
            }

            let max_len = lines.iter().map(|l| l.len()).max().unwrap_or(0);
            let avg_len = lines.iter().map(|l| l.len()).sum::<usize>() as f64 / lines.len() as f64;
            prop_assert!(
                max_len <= 300 && avg_len <= 140.0,
                "asset {} appears minified (max={}, avg={:.1})",
                name,
                max_len,
                avg_len
            );

            if asset.extension().and_then(|e| e.to_str()) == Some("html") {
                let lower = text.to_ascii_lowercase();
                prop_assert!(!lower.contains("<style"), "inline <style> in {}", name);
                for element in lower.split('<').skip(1) {
                    if let Some((tag, content)) = element.split_once('>') {
                        if tag.starts_with("script") {
                            prop_assert!(
                                tag.contains(" src=\"/assets/") && content.trim().is_empty(),
                                "inline <script> in {}",
                                name
                            );
                        }
                        for (idx, _) in tag.match_indices('=') {
                            let key = tag[..idx].split_whitespace().next_back().unwrap_or("");
                            prop_assert!(
                                key != "style" && !key.starts_with("on"),
                                "CSP violation attribute {} in {}",
                                key,
                                name
                            );
                        }
                    }
                }
            }
        }
    }
}
