(() => {
  "use strict";

  const tabs = [...document.querySelectorAll("[data-view]")];
  const panels = [...document.querySelectorAll("[data-view-panel]")];
  const home = document.querySelector("[data-view-home]");

  function selectView(name, focus = false) {
    if (!panels.some((panel) => panel.dataset.viewPanel === name)) return;
    for (const tab of tabs) {
      const active = tab.dataset.view === name;
      tab.classList.toggle("is-active", active);
      tab.setAttribute("aria-selected", String(active));
      tab.tabIndex = active ? 0 : -1;
      if (active && focus) tab.focus();
    }
    for (const panel of panels) {
      const active = panel.dataset.viewPanel === name;
      panel.hidden = !active;
      panel.classList.toggle("is-active", active);
    }
    try {
      window.sessionStorage.setItem("macMirror.view", name);
    } catch (_) {}
  }

  function addressRank(address) {
    if (/^192\.168\./.test(address)) return 0;
    if (/^10\./.test(address)) return 1;
    if (/^172\.(1[6-9]|2\d|3[01])\./.test(address)) return 2;
    if (/^\d{1,3}(\.\d{1,3}){3}$/.test(address)) return 3;
    if (address.includes(":")) return 4;
    return 5;
  }

  function preferredAddresses(addresses) {
    const limit = 2;
    const unique = [...new Set(addresses.map(String))];
    const usable = unique.filter((address) => !/^(127\.|169\.254\.|::1$|fe80:)/i.test(address));
    const pool = usable.length ? usable : unique;
    const sorted = pool.sort((left, right) => addressRank(left) - addressRank(right) || left.localeCompare(right, undefined, { numeric: true }));
    const selected = [];
    const ranks = new Set();
    for (const address of sorted) {
      const rank = addressRank(address);
      if (ranks.has(rank)) continue;
      selected.push(address);
      ranks.add(rank);
      if (selected.length === limit) return selected;
    }
    for (const address of sorted) {
      if (!selected.includes(address)) selected.push(address);
      if (selected.length === limit) break;
    }
    return selected;
  }

  for (const tab of tabs) {
    tab.addEventListener("click", () => selectView(tab.dataset.view));
    tab.addEventListener("keydown", (event) => {
      const index = tabs.indexOf(tab);
      const next = event.key === "ArrowRight" ? index + 1 : event.key === "ArrowLeft" ? index - 1 : event.key === "Home" ? 0 : event.key === "End" ? tabs.length - 1 : index;
      if (next === index && !["Home", "End"].includes(event.key)) return;
      event.preventDefault();
      selectView(tabs[(next + tabs.length) % tabs.length].dataset.view, true);
    });
  }

  for (const opener of document.querySelectorAll("[data-view-open]")) {
    opener.addEventListener("click", () => selectView(opener.dataset.viewOpen));
  }

  home?.addEventListener("click", () => selectView(home.dataset.viewHome));
  let initial = "devices";
  try {
    initial = window.sessionStorage.getItem("macMirror.view") || initial;
  } catch (_) {}
  selectView(initial);

  window.MacMirrorShell = { preferredAddresses, selectView };
})();
