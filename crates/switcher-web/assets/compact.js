import { activate, inactive, start } from "./app.js";
import { el, identity, usage } from "./ui.js";

function quickSwitch(account, settings) {
  const cls = ["card", "account", "compact-row", account.inactive ? "is-inactive" : ""].filter(Boolean).join(" ");
  const card = el("article", null, cls);
  card.setAttribute("data-provider", account.provider);
  const head = el("div", null, "heading account-head");
  const name = identity(account);
  if (account.plan) name.append(el("small", account.plan, "account-sub"));
  head.append(name, activate(account));
  const controls = el("div", null, "actions compact-controls");
  if (!account.reserve) controls.append(el("small", "Reserve off"));
  controls.append(inactive(account));
  card.append(head, usage(account, settings.menu_usage_bars, true), controls);
  return card;
}

start(quickSwitch);
