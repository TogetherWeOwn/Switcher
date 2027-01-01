import { activate, el, identity, inactive, start, usage } from "./app.js";

function quickSwitch(account, settings) {
  const card = el("article", null, "card account");
  const head = el("div", null, "heading");
  head.append(identity(account), activate(account));
  const controls = el("div", null, "actions");
  if (!account.reserve) controls.append(el("small", "Reserve off"));
  controls.append(inactive(account));
  card.append(head, usage(account, settings.menu_usage_bars), controls);
  return card;
}

start(quickSwitch);
