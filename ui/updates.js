(() => {
  "use strict";
  const invoke = window.__TAURI__?.core?.invoke;
  const version = document.getElementById("updateVersion");
  const status = document.getElementById("updateStatus");
  const badge = document.getElementById("updateBadge");
  const check = document.getElementById("checkUpdateButton");
  const install = document.getElementById("installUpdateButton");
  let available = null;
  let busy = false;

  function show(message, error = false) {
    status.textContent = message;
    status.classList.toggle("is-error", error);
    check.disabled = install.disabled = busy;
    badge.hidden = install.hidden = !available;
    check.hidden = Boolean(available);
  }

  async function checkForUpdates() {
    if (busy) return;
    busy = true;
    show("Checking for updates…");
    try {
      const result = await invoke("check_app_update");
      version.textContent = "Mac Mirror " + result.current;
      available = result.available;
      busy = false;
      show(available ? "Version " + available + " is ready to install." : "You’re up to date.");
    } catch (error) {
      busy = false;
      show(String(error), true);
    }
  }

  install.addEventListener("click", async () => {
    if (!available || busy) return;
    busy = true;
    show("Downloading and verifying " + available + "…");
    try {
      await invoke("install_app_update", { version: available });
      show("Restarting Mac Mirror…");
    } catch (error) {
      available = null;
      busy = false;
      show(String(error), true);
    }
  });
  check.addEventListener("click", checkForUpdates);
  if (invoke) {
    checkForUpdates();
    window.setInterval(checkForUpdates, 4 * 60 * 60 * 1000);
  } else {
    show("Open the desktop app to update.", true);
    check.disabled = true;
  }
})();
