(() => {
  "use strict";

  const invoke = window.__TAURI__?.core?.invoke;
  if (!invoke || !/mac/i.test(navigator.platform || navigator.userAgent)) return;

  const view = document.getElementById("settingsView");
  const setting = document.getElementById("universalControlSetting");
  const input = document.getElementById("universalControlInput");
  const status = document.getElementById("universalControlStatus");
  const error = document.getElementById("universalControlError");
  let busy = false;
  let state;

  async function sync(enabled) {
    if (busy) return;
    busy = true;
    input.disabled = true;
    error.hidden = true;
    const writing = typeof enabled === "boolean";
    if (writing) status.textContent = "Applying in macOS…";
    try {
      state = writing
        ? await invoke("set_universal_control_enabled", { enabled })
        : await invoke("get_universal_control_state");
    } catch (cause) {
      error.textContent = String(cause?.message || cause || "Could not access Universal Control.");
      error.hidden = false;
      state = writing ? await invoke("get_universal_control_state").catch(() => null) : null;
    } finally {
      busy = false;
      input.checked = state?.enabled === true;
      input.disabled = !state || state.managed;
      input.parentElement.hidden = !state;
      status.textContent = !state ? "Check System Settings → Displays → Advanced."
        : state.managed ? "Managed by your organization."
        : (state.enabled ? "On" : "Off") + " · Applies immediately";
    }
  }

  function refresh() {
    if (!view.hidden && !document.hidden) sync();
  }

  setting.hidden = false;
  input.addEventListener("change", () => sync(input.checked));
  window.addEventListener("focus", refresh);
  document.addEventListener("visibilitychange", refresh);
  new MutationObserver(refresh).observe(view, { attributes: true, attributeFilter: ["hidden"] });
  refresh();
})();
