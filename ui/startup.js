(() => {
  "use strict";

  const invoke = window.__TAURI__?.core?.invoke;
  const byId = (id) => document.getElementById(id);
  const view = byId("settingsView");
  const row = byId("startupSetting");
  const input = byId("startupInput");
  const error = byId("startupError");
  const status = byId("startupStatus");
  const repair = byId("repairStartup");
  const open = byId("openStartup");
  const copy = byId("copyLoginCode");
  const copyError = byId("copyCodeError");
  const loginCode = byId("loginCode");
  const mac = /mac/i.test(navigator.platform);
  let busy = false;
  let hideTimer;
  let copyTimer;

  function showError(element, cause) {
    element.textContent = String(cause?.message || cause || "Could not change startup setting");
    element.hidden = false;
  }

  function dismissCode() {
    clearTimeout(hideTimer);
    clearTimeout(copyTimer);
    copy.textContent = "Copy code";
    copy.disabled = true;
    copyError.hidden = true;
    loginCode.textContent = "";
    byId("loginCodePanel").hidden = true;
  }

  copy.addEventListener("click", async () => {
    const displayed = loginCode.textContent;
    if (!displayed || copy.disabled) return;
    clearTimeout(copyTimer);
    copy.disabled = true;
    copyError.hidden = true;
    copy.textContent = "Copy code";
    try {
      await invoke("copy_login_code", { code: displayed.replaceAll(" ", "") });
      if (loginCode.textContent !== displayed) return;
      copy.textContent = "Copied";
      copyTimer = setTimeout(() => { copy.textContent = "Copy code"; }, 2000);
    } catch {
      if (loginCode.textContent === displayed) showError(copyError, "Could not copy the code. Try again.");
    } finally {
      if (loginCode.textContent === displayed) copy.disabled = false;
    }
  });

  function render(result) {
    row.hidden = !result.supported;
    input.disabled = !result.supported;
    input.checked = result.enabled;
    if (!result.login) return;
    const { atLogin, approvalRequired, updateRequired, code } = result.login;
    repair.hidden = !result.enabled || (!updateRequired && (atLogin || approvalRequired));
    repair.textContent = updateRequired ? "Update login helper" : "Restore login item";
    open.hidden = !approvalRequired && !result.enabled && !atLogin;
    status.textContent = approvalRequired ? "Allow Mac Mirror in Login Items & Extensions."
      : updateRequired ? "Update the helper to use the current app version and port. Your code stays the same."
      : result.enabled ? (atLogin ? "Login helper installed. The app opens in the menu bar after login." : "The login item is off. Restore it to start the app after login.")
      : atLogin ? "Only the app opens at login. Enable startup for control before login." : "";
    if (!result.enabled) dismissCode();
    if (code) {
      dismissCode();
      loginCode.textContent = code.match(/.{1,4}/g).join(" ");
      copy.disabled = false;
      byId("loginCodePanel").hidden = false;
      hideTimer = setTimeout(dismissCode, 300000);
      byId("loginCodePanel").scrollIntoView({ block: "nearest" });
    }
  }

  async function sync(enabled) {
    if (!invoke || busy) return;
    busy = true;
    input.disabled = repair.disabled = true;
    error.hidden = true;
    const writing = typeof enabled === "boolean";
    if (mac && writing) status.textContent = "Waiting for administrator approval…";
    try {
      render(await (writing ? invoke("set_startup_enabled", { enabled }) : invoke("get_startup_state")));
    } catch (cause) {
      row.hidden = false;
      if (mac) status.textContent = "";
      const current = writing ? await invoke("get_startup_state").catch(() => null) : null;
      if (current) render(current);
      else input.checked = false;
      showError(error, cause);
    } finally {
      busy = false;
      repair.disabled = false;
    }
  }

  if (mac) {
    byId("startupTitle").textContent = "Start with macOS";
    byId("startupHint").textContent = "Allow a paired PC to use the mouse and keyboard at the login screen for this Mac. Requires admin approval. FileVault unlock is separate.";
    byId("macStartup").hidden = false;
  }
  input.addEventListener("change", () => sync(input.checked));
  byId("dismissCode").addEventListener("click", dismissCode);
  repair.addEventListener("click", () => sync(true));
  open.addEventListener("click", () => invoke("open_startup_settings").catch((cause) => showError(error, cause)));

  const peer = byId("loginPeer");
  const code = byId("loginPairCode");
  const save = byId("savePairing");
  const forget = byId("forgetPairing");
  const message = byId("pairingStatus");
  const issue = byId("pairingError");
  let signature;
  let pending = false;
  let generation = 0;

  function availability() {
    peer.disabled = pending || !peer.value;
    code.disabled = peer.disabled;
    save.disabled = peer.disabled || !code.value.trim();
    forget.disabled = peer.disabled;
  }

  async function pairing(value) {
    const id = peer.value;
    const request = ++generation;
    pending = true;
    availability();
    issue.hidden = forget.hidden = true;
    message.textContent = "";
    try {
      if (!id) {
        message.textContent = "Add a Mac in Devices first.";
        return;
      }
      if (value !== undefined) {
        await invoke("set_login_pairing", { id, code: value });
        if (request !== generation) return;
        code.value = "";
      }
      const saved = await invoke("has_login_pairing", { id });
      if (request !== generation) return;
      forget.hidden = !saved;
      message.textContent = saved ? "Code saved in Windows Credential Manager." : "";
    } catch (cause) {
      if (request === generation) showError(issue, cause);
    } finally {
      if (request === generation) {
        pending = false;
        availability();
      }
    }
  }

  window.MacMirrorStartup = { devices(peers) {
    if (!invoke || !/^win/i.test(navigator.platform)) return;
    const devices = peers.map(({ id, name, address }) => [id, name ? name + " · " + address : address]);
    const next = JSON.stringify(devices);
    if (next === signature) return;
    signature = next;
    const selected = peer.value;
    peer.replaceChildren(...devices.map(([id, name]) => new Option(name, id)));
    if (devices.some(([id]) => id === selected)) peer.value = selected;
    if (peer.value !== selected) code.value = "";
    byId("loginPairing").hidden = false;
    if (!view.hidden) pairing();
    else availability();
  }};
  peer.addEventListener("change", () => {
    code.value = "";
    pairing();
  });
  code.addEventListener("input", availability);
  save.addEventListener("click", () => pairing(code.value));
  forget.addEventListener("click", () => pairing(null));

  function refresh() {
    if (view.hidden || document.hidden) {
      dismissCode();
      code.value = "";
      availability();
      return;
    }
    sync();
    if (!byId("loginPairing").hidden && !pending) pairing();
  }
  window.addEventListener("focus", refresh);
  document.addEventListener("visibilitychange", refresh);
  new MutationObserver(refresh).observe(view, { attributes: true, attributeFilter: ["hidden"] });
  sync();
})();
