(() => {
  "use strict";

  const invoke = window.__TAURI__?.core?.invoke;
  const row = document.getElementById("startupSetting");
  const input = document.getElementById("startupInput");
  const error = document.getElementById("startupError");
  let enabled = false;

  function showError(cause) {
    error.textContent = String(cause?.message || cause || "Could not change startup setting");
    error.hidden = false;
  }

  input.addEventListener("change", async () => {
    input.disabled = true;
    error.hidden = true;
    try {
      const result = await invoke("set_startup_enabled", { enabled: input.checked });
      enabled = result.enabled;
    } catch (cause) {
      showError(cause);
    } finally {
      input.checked = enabled;
      input.disabled = false;
    }
  });

  async function initialize() {
    if (!invoke) return;
    try {
      const result = await invoke("get_startup_state");
      row.hidden = !result.supported;
      enabled = result.enabled;
      input.checked = enabled;
      input.disabled = !result.supported;
    } catch (cause) {
      row.hidden = false;
      showError(cause);
    }
  }

  initialize();
})();
