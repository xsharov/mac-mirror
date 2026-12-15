(() => {
  "use strict";

  const invoke = window.__TAURI__?.core?.invoke;
  const byId = (id) => document.getElementById(id);
  const elements = {
    servicePill: byId("servicePill"),
    servicePillText: byId("servicePillText"),
    releaseCaptureButton: byId("releaseCaptureButton"),
    deviceNameDisplay: byId("deviceNameDisplay"),
    networkState: byId("networkState"),
    localAddresses: byId("localAddresses"),
    connectedCount: byId("connectedCount"),
    configuredCount: byId("configuredCount"),
    listenPortDisplay: byId("listenPortDisplay"),
    approvalPanel: byId("approvalPanel"),
    approvalCount: byId("approvalCount"),
    approvalList: byId("approvalList"),
    peerList: byId("peerList"),
    transferList: byId("transferList"),
    transferSummary: byId("transferSummary"),
    peerEmpty: byId("peerList").firstElementChild,
    transferEmpty: byId("transferList").firstElementChild,
    addPeerForm: byId("addPeerForm"),
    settingsForm: byId("settingsForm"),
    recoveryNotice: byId("recoveryNotice"),
    deviceNameInput: byId("deviceNameInput"),
    listenPortInput: byId("listenPortInput"),
    clipboardInput: byId("clipboardInput"),
    swapCommandControlInput: byId("swapCommandControlInput"),
    copyShortcutInput: byId("copyShortcutInput"),
    pasteShortcutInput: byId("pasteShortcutInput"),
    windowsLayoutSwitchInput: byId("windowsLayoutSwitchInput"),
    linearMouseMovementInput: byId("linearMouseMovementInput"),
    predictMouseMovementInput: byId("predictMouseMovementInput"),
    bluetoothMouseInput: byId("bluetoothMouseInput"),
    bluetoothKeyboardInput: byId("bluetoothKeyboardInput"),
    bluetoothMouseStatus: byId("bluetoothMouseStatus"),
    bluetoothKeyboardStatus: byId("bluetoothKeyboardStatus"),
    mirrorMediaKeysInput: byId("mirrorMediaKeysInput"),
    windowsTextShortcutsInput: byId("windowsTextShortcutsInput"),
    windowsRussianLayoutInput: byId("windowsRussianLayoutInput"),
    monitorBindings: byId("monitorBindings"),
    monitorList: byId("monitorList"),
    refreshMonitorsButton: byId("refreshMonitorsButton"),
    lastUpdated: byId("lastUpdated"),
    toastRegion: byId("toastRegion"),
    confirmDialog: byId("confirmDialog"),
    confirmMessage: byId("confirmMessage")
  };

  const state = {
    snapshot: null,
    monitors: [],
    online: false,
    polling: false,
    settingsDirty: false,
    settingsSignature: "",
    addressSignature: "",
    peerSignature: "",
    approvalSignature: "",
    transferSignature: "",
    pendingRemove: null,
    monitorError: "",
    lastPollError: ""
  };

  const icons = {
    computer: '<svg viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="5" width="18" height="12" rx="2"/><path d="M8 21h8m-4-4v4"/></svg>',
    trash: '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M4 7h16m-10 4v6m4-6v6M9 7l1-3h4l1 3m3 0-1 14H7L6 7"/></svg>',
    monitor: '<svg viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="5" width="18" height="12" rx="2"/><path d="M8 21h8m-4-4v4"/></svg>'
  };

  const value = (object, ...keys) => {
    for (const key of keys) {
      if (object && object[key] !== undefined && object[key] !== null) return object[key];
    }
    return undefined;
  };

  const asArray = (input) => Array.isArray(input) ? input : [];
  const text = (input, fallback = "") => input === undefined || input === null ? fallback : String(input);
  const escapeHtml = (input) => text(input).replace(/[&<>'"]/g, (character) => ({
    "&": "&amp;",
    "<": "&lt;",
    ">": "&gt;",
    "'": "&#39;",
    '"': "&quot;"
  })[character]);
  const numeric = (input) => {
    if (input === "" || input === null || input === undefined) return null;
    const parsed = Number(input);
    return Number.isFinite(parsed) ? parsed : null;
  };
  byId("windowsKeyboardSettings").hidden = !/^win/i.test(navigator.platform);
  const isMac = /mac/i.test(navigator.platform || navigator.userAgent);
  byId("predictMouseMovementSetting").hidden = !isMac;
  elements.linearMouseMovementInput.addEventListener("change", () => {
    elements.predictMouseMovementInput.disabled = !elements.linearMouseMovementInput.checked;
  });
  function renderModifierOptions() {
    const swapped = elements.swapCommandControlInput.checked;
    byId("clipboardShortcutSettings").hidden = swapped;
    byId("windowsTextShortcutsSetting").hidden = !isMac || swapped;
    byId("swapCommandControlHint").textContent = isMac
      ? "Ctrl becomes ⌘ and Win becomes Control, including clicks. Ctrl+Backspace deletes the previous word. Overrides copy, paste and Windows text shortcuts."
      : "Incoming ⌘ becomes Ctrl and Control becomes Win, including clicks. Overrides copy and paste shortcuts.";
  }
  elements.swapCommandControlInput.addEventListener("change", renderModifierOptions);
  renderModifierOptions();
  byId("windowsRussianLayoutSetting").hidden = !isMac;
  const defaultShortcutModifier = isMac ? "meta" : "control";
  const shortcutModifier = (input) => input === "meta" ? "meta" : input === "control" ? "control" : defaultShortcutModifier;
  const slug = (input) => text(input).replace(/([a-z])([A-Z])/g, "$1-$2").replace(/[^a-z0-9]+/gi, "-").toLowerCase();
  const humanize = (input) => text(input, "Disconnected").replace(/([a-z])([A-Z])/g, "$1 $2").replace(/[_-]+/g, " ").replace(/\b\w/g, (letter) => letter.toUpperCase());

  function normalizePeer(peer) {
    const config = value(peer, "config") || peer || {};
    const rawStatus = value(peer, "status", "connectionState", "connection_state");
    const status = typeof rawStatus === "object" ? value(rawStatus, "state", "status") : rawStatus;
    return {
      id: text(value(config, "id", "deviceId", "device_id")),
      name: text(value(config, "name", "deviceName", "device_name")),
      address: text(value(config, "address", "host")),
      edge: text(value(config, "edge"), "right").toLowerCase(),
      enabled: value(config, "enabled") !== false,
      monitorId: value(config, "monitorId", "monitor_id") ?? "",
      localSource: numeric(value(config, "localSource", "local_source")),
      remoteSource: numeric(value(config, "remoteSource", "remote_source")),
      status: text(status, value(config, "enabled") === false ? "disabled" : "disconnected"),
      error: text(value(peer, "error", "lastError", "last_error")),
      latencyMs: numeric(value(peer, "latencyMs", "latency_ms"))
    };
  }

  function normalizeApproval(approval) {
    return {
      requestId: text(approval.requestId),
      deviceName: text(value(approval, "deviceName", "device_name", "name"), "Unknown device"),
      address: text(value(approval, "address", "host"), "Unknown address"),
      requestedAtMs: numeric(value(approval, "requestedAtMs", "requested_at_ms", "requestedAt"))
    };
  }

  function normalizeMonitor(monitor) {
    return {
      id: text(value(monitor, "id", "monitorId", "monitor_id")),
      name: text(value(monitor, "name", "displayName", "display_name"), "Display"),
      currentInput: numeric(value(monitor, "currentInput", "current_input", "source")),
      supported: value(monitor, "supported", "isSupported", "is_supported") !== false
    };
  }

  function normalizeTransfer(transfer) {
    return {
      id: text(value(transfer, "id", "transferId", "transfer_id")),
      direction: slug(value(transfer, "direction") || "receive"),
      trigger: slug(value(transfer, "trigger", "intent") || "clipboard"),
      status: slug(value(transfer, "status", "state") || "preparing"),
      peerName: text(value(transfer, "peerName", "peer_name"), "Other device"),
      displayName: text(value(transfer, "displayName", "display_name", "name"), "Files"),
      itemCount: numeric(value(transfer, "itemCount", "item_count")) || 1,
      bytesDone: numeric(value(transfer, "bytesDone", "bytes_done", "transferredBytes", "transferred_bytes")) || 0,
      totalBytes: numeric(value(transfer, "totalBytes", "total_bytes")) || 0,
      currentPath: text(value(transfer, "currentPath", "current_path")),
      destination: text(value(transfer, "destination")),
      error: text(value(transfer, "error"))
    };
  }

  function normalizeSnapshot(raw) {
    const snapshot = raw || {};
    const settings = value(snapshot, "settings", "config") || snapshot;
    const clipboardShortcuts = value(settings, "clipboardShortcuts", "clipboard_shortcuts") || {};
    const rawAddresses = value(snapshot, "localAddresses", "local_addresses", "addresses");
    const addresses = (window.MacMirrorShell?.preferredAddresses || ((items) => items.slice(0, 3)))(asArray(rawAddresses).map((address) => typeof address === "string" ? address : text(value(address, "address", "ip"))).filter(Boolean));
    return {
      settings: {
        deviceName: text(value(settings, "deviceName", "device_name", "name"), "This computer"),
        listenPort: numeric(value(settings, "listenPort", "listen_port", "port")) || 4242,
        clipboardEnabled: value(settings, "clipboardEnabled", "clipboard_enabled") !== false,
        swapCommandControl: value(settings, "swapCommandControl", "swap_command_control") === true,
        clipboardShortcuts: {
          copy: shortcutModifier(value(clipboardShortcuts, "copy")),
          paste: shortcutModifier(value(clipboardShortcuts, "paste"))
        },
        windowsLayoutSwitch: value(settings, "windowsLayoutSwitch", "windows_layout_switch") !== false,
        linearMouseMovement: value(settings, "linearMouseMovement", "linear_mouse_movement") !== false,
        predictMouseMovement: value(settings, "predictMouseMovement", "predict_mouse_movement") !== false,
        bluetoothMouse: value(settings, "bluetoothMouse", "bluetooth_mouse") === true,
        bluetoothKeyboard: value(settings, "bluetoothKeyboard", "bluetooth_keyboard") === true,
        mirrorMediaKeys: value(settings, "mirrorMediaKeys", "mirror_media_keys") === true,
        windowsTextShortcuts: value(settings, "windowsTextShortcuts", "windows_text_shortcuts") === true,
        windowsRussianLayout: value(settings, "windowsRussianLayout", "windows_russian_layout") === true
      },
      peers: asArray(value(snapshot, "peers") || value(settings, "peers")).map(normalizePeer),
      approvals: asArray(value(snapshot, "pendingApprovals", "pending_approvals", "approvals")).map(normalizeApproval),
      transfers: asArray(value(snapshot, "transfers", "fileTransfers", "file_transfers")).map(normalizeTransfer),
      localAddresses: addresses,
      bluetoothMouseStatus: text(value(snapshot, "bluetoothMouseStatus", "bluetooth_mouse_status"), "off"),
      bluetoothKeyboardStatus: text(value(snapshot, "bluetoothKeyboardStatus", "bluetooth_keyboard_status"), "off"),
      captureReady: value(snapshot, "captureReady", "capture_ready") !== false,
      emulationReady: value(snapshot, "emulationReady", "emulation_ready") !== false,
      activePeer: text(value(snapshot, "activePeer", "active_peer")),
      controlledBy: text(value(snapshot, "controlledBy", "controlled_by")),
      recoveryNotice: text(snapshot.recoveryNotice),
      lastError: text(value(snapshot, "lastError", "last_error"))
    };
  }

  async function call(command, args = {}) {
    if (!invoke) throw new Error("Tauri runtime is unavailable");
    return invoke(command, args);
  }

  function errorMessage(error) {
    if (typeof error === "string") return error;
    return text(error?.message || error?.error || error, "Something went wrong");
  }

  function toast(message, isError = false) {
    const node = document.createElement("div");
    node.className = `toast${isError ? " is-error" : ""}`;
    node.textContent = message;
    elements.toastRegion.append(node);
    window.setTimeout(() => {
      node.classList.add("is-leaving");
      window.setTimeout(() => node.remove(), 190);
    }, isError ? 5200 : 3200);
  }

  async function action(button, operation, successMessage) {
    if (button) {
      button.disabled = true;
      button.classList.add("is-busy");
    }
    try {
      const result = await operation();
      if (successMessage) toast(successMessage);
      return result;
    } catch (error) {
      toast(errorMessage(error), true);
      throw error;
    } finally {
      if (button) {
        button.disabled = false;
        button.classList.remove("is-busy");
      }
    }
  }

  function setServiceOnline(online) {
    state.online = online;
    elements.servicePill.className = `status-pill ${online ? "is-online" : "is-offline"}`;
    elements.servicePillText.textContent = online ? "Service online" : "Service unavailable";
  }

  function endpoint(address, port) {
    if (!address) return "";
    if (address.includes(":")) return `[${address}]:${port}`;
    return `${address}:${port}`;
  }

  function renderOverview(snapshot) {
    const connected = snapshot.peers.filter((peer) => ["connected", "secureLogin", "sendingInput", "receivingInput", "sending_input", "receiving_input"].includes(peer.status)).length;
    elements.deviceNameDisplay.textContent = snapshot.settings.deviceName;
    elements.connectedCount.textContent = connected;
    elements.configuredCount.textContent = snapshot.peers.length;
    elements.listenPortDisplay.textContent = snapshot.settings.listenPort;
    const ready = snapshot.captureReady && snapshot.emulationReady && !snapshot.lastError;
    elements.networkState.textContent = snapshot.lastError ? "Attention" : ready ? "Ready" : "Waiting for access";
    elements.networkState.classList.toggle("is-offline", !ready);
    const addresses = snapshot.localAddresses.map((address) => endpoint(address, snapshot.settings.listenPort));
    const signature = JSON.stringify(addresses);
    if (signature !== state.addressSignature) {
      state.addressSignature = signature;
      elements.localAddresses.innerHTML = addresses.length
        ? addresses.map((address) => `<button class="address-chip" type="button" title="Copy ${escapeHtml(address)}" aria-label="Copy ${escapeHtml(address)}"><span>${escapeHtml(address)}</span><svg viewBox="0 0 24 24" aria-hidden="true"><rect x="8" y="8" width="12" height="13" rx="3"/><path d="M15 5a2 2 0 0 0-2-2H6a3 3 0 0 0-3 3v8a2 2 0 0 0 2 2"/></svg></button>`).join("")
        : '<span class="address-placeholder">No local network address found.</span>';
    }
    elements.lastUpdated.textContent = `Updated ${new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit", second: "2-digit" }).format(new Date())}`;
  }

  function renderApprovals(approvals) {
    const signature = JSON.stringify(approvals);
    if (signature === state.approvalSignature) return;
    state.approvalSignature = signature;
    elements.approvalPanel.hidden = approvals.length === 0;
    elements.approvalCount.textContent = approvals.length;
    elements.approvalList.innerHTML = approvals.map((approval) => `
      <article class="approval-item">
        <div class="approval-identity">
          <span class="device-icon">${icons.computer}</span>
          <div>
            <strong>${escapeHtml(approval.deviceName)}</strong>
            <small>${escapeHtml(approval.address)}</small>
          </div>
        </div>
        <div class="approval-actions">
          <button class="button button-secondary button-compact" type="button" data-approval-action="reject" data-id="${escapeHtml(approval.requestId)}">Reject</button>
          <button class="button button-primary button-compact" type="button" data-approval-action="approve" data-id="${escapeHtml(approval.requestId)}">Approve</button>
        </div>
      </article>`).join("");
  }

  function edgeOptions(selected) {
    return ["left", "right", "top", "bottom"].map((edge) => `<option value="${edge}"${selected === edge ? " selected" : ""}>${humanize(edge)}</option>`).join("");
  }

  function renderPeers(peers, snapshot) {
    const signature = JSON.stringify([peers, snapshot.activePeer, snapshot.controlledBy]);
    if (signature === state.peerSignature) return;
    if (elements.peerList.contains(document.activeElement)) return;
    state.peerSignature = signature;
    if (!peers.length) {
      elements.peerList.replaceChildren(elements.peerEmpty);
      return;
    }
    elements.peerList.innerHTML = peers.map((peer) => {
      const active = peer.id === snapshot.activePeer || peer.id === snapshot.controlledBy || ["sendingInput", "receivingInput", "sending_input", "receiving_input"].includes(peer.status);
      const stateClass = `state-${slug(peer.status)}`;
      const latency = peer.latencyMs === null ? "" : ` · ${peer.latencyMs} ms`;
      return `
        <article class="peer-card${active ? " is-active" : ""}${peer.enabled ? "" : " is-disabled"}" data-peer-id="${escapeHtml(peer.id)}">
          <div class="peer-identity">
            <span class="device-icon">${icons.computer}</span>
            <div>
              <div class="peer-title-row"><h3>${escapeHtml(peer.name || peer.address || "Unnamed device")}</h3></div>
              <span class="peer-address">${escapeHtml(peer.address)}${escapeHtml(latency)}</span>
            </div>
          </div>
          <span class="connection-state ${stateClass}">${escapeHtml(humanize(peer.status))}</span>
          <label class="inline-field peer-edge-field"><span>Edge</span><select data-peer-field="edge">${edgeOptions(peer.edge)}</select></label>
          <label class="switch is-compact" title="Enable device"><input type="checkbox" data-peer-field="enabled"${peer.enabled ? " checked" : ""} aria-label="Enable ${escapeHtml(peer.name || peer.address)}"><span></span></label>
          <button class="icon-button is-danger" type="button" data-peer-action="remove" aria-label="Remove ${escapeHtml(peer.name || peer.address)}" title="Remove device">${icons.trash}</button>
          ${peer.error ? `<div class="peer-error">${escapeHtml(peer.error)}</div>` : ""}
        </article>`;
    }).join("");
  }

  function renderSettings(settings) {
    const signature = JSON.stringify(settings);
    if (state.settingsDirty || signature === state.settingsSignature) return;
    state.settingsSignature = signature;
    elements.deviceNameInput.value = settings.deviceName;
    elements.listenPortInput.value = settings.listenPort;
    elements.clipboardInput.checked = settings.clipboardEnabled;
    elements.swapCommandControlInput.checked = settings.swapCommandControl;
    renderModifierOptions();
    elements.copyShortcutInput.value = settings.clipboardShortcuts.copy;
    elements.pasteShortcutInput.value = settings.clipboardShortcuts.paste;
    elements.windowsLayoutSwitchInput.checked = settings.windowsLayoutSwitch;
    elements.linearMouseMovementInput.checked = settings.linearMouseMovement;
    elements.predictMouseMovementInput.checked = settings.predictMouseMovement;
    elements.predictMouseMovementInput.disabled = !settings.linearMouseMovement;
    elements.bluetoothMouseInput.checked = settings.bluetoothMouse;
    elements.bluetoothKeyboardInput.checked = settings.bluetoothKeyboard;
    elements.mirrorMediaKeysInput.checked = settings.mirrorMediaKeys;
    elements.windowsTextShortcutsInput.checked = settings.windowsTextShortcuts;
    elements.windowsRussianLayoutInput.checked = settings.windowsRussianLayout;
  }

  function renderMonitors() {
    if (state.monitorError) {
      elements.monitorList.innerHTML = `<div class="subtle-empty">${escapeHtml(state.monitorError)}</div>`;
      return;
    }
    if (!state.monitors.length) {
      elements.monitorList.innerHTML = '<div class="subtle-empty">No compatible monitors detected.</div>';
      return;
    }
    elements.monitorList.innerHTML = state.monitors.map((monitor) => `
      <div class="monitor-item${monitor.supported ? "" : " is-unsupported"}" data-monitor-id="${escapeHtml(monitor.id)}">
        <div class="monitor-identity">
          <span class="monitor-icon">${icons.monitor}</span>
          <div><strong>${escapeHtml(monitor.name)}</strong><small>${monitor.supported ? `Current source: ${monitor.currentInput ?? "unknown"}` : "Input switching unavailable"}</small></div>
        </div>
        ${monitor.supported ? `<form class="monitor-form"><input type="number" name="source" min="0" max="65535" value="${monitor.currentInput ?? ""}" placeholder="Source" aria-label="Input source for ${escapeHtml(monitor.name)}" required><button class="button button-secondary button-compact" type="submit">Set</button></form>` : ""}
      </div>`).join("");
  }

  const bluetoothStatus = {
    off: "Bluetooth off in Mac Mirror",
    waitingForPeer: "Waiting for a local connection",
    multiplePeers: "Connect only one computer to use Bluetooth",
    starting: "Starting Bluetooth…",
    verifying: "Checking the Bluetooth connection…",
    waitingForFeature: "Waiting for this option on the other computer",
    waiting: isMac ? "Looking for the connected PC…" : "Waiting for the Mac to subscribe…",
    connected: "Bluetooth connected",
    permission: "Allow Mac Mirror in Privacy & Security → Bluetooth",
    poweredOff: "Turn on Bluetooth to use both channels",
    packetSize: "Bluetooth packet size too small. Using the local network.",
    unavailable: "Bluetooth unavailable. Using the local network."
  };

  function renderSnapshot(snapshot) {
    if (snapshot.recoveryNotice !== elements.recoveryNotice.textContent) {
      elements.recoveryNotice.hidden = !snapshot.recoveryNotice;
      elements.recoveryNotice.textContent = snapshot.recoveryNotice;
      if (snapshot.recoveryNotice) window.MacMirrorShell.selectView("settings");
    }
    renderOverview(snapshot);
    renderApprovals(snapshot.approvals);
    renderPeers(snapshot.peers, snapshot);
    window.MacMirrorStartup.devices(snapshot.peers);
    window.MacMirrorMonitorSettings.render(snapshot.peers, state.monitors, elements.monitorBindings, updatePeer, escapeHtml);
    window.MacMirrorTransfers.render(snapshot.transfers, {
      state,
      elements,
      escapeHtml,
      humanize
    });
    renderSettings(snapshot.settings);
    for (const field of ["bluetoothMouseStatus", "bluetoothKeyboardStatus"]) {
      const status = bluetoothStatus[snapshot[field]] || bluetoothStatus.unavailable;
      if (elements[field].textContent !== status) elements[field].textContent = status;
    }
    if (snapshot.lastError && snapshot.lastError !== state.lastPollError) {
      state.lastPollError = snapshot.lastError;
      toast(snapshot.lastError, true);
    }
    if (!snapshot.lastError) state.lastPollError = "";
  }

  async function pollSnapshot() {
    if (state.polling) return;
    state.polling = true;
    try {
      const snapshot = normalizeSnapshot(await call("get_snapshot"));
      state.snapshot = snapshot;
      setServiceOnline(true);
      renderSnapshot(snapshot);
    } catch (error) {
      if (state.online || !state.lastPollError) toast(errorMessage(error), true);
      state.lastPollError = errorMessage(error);
      setServiceOnline(false);
      elements.networkState.textContent = "Offline";
      elements.networkState.classList.add("is-offline");
      elements.lastUpdated.textContent = "Service unavailable";
    } finally {
      state.polling = false;
    }
  }

  async function refreshMonitors(button = null) {
    await action(button, async () => {
      state.monitors = asArray(await call("list_monitors")).map(normalizeMonitor);
      state.monitorError = "";
      renderMonitors();
      if (state.snapshot) window.MacMirrorMonitorSettings.render(state.snapshot.peers, state.monitors, elements.monitorBindings, updatePeer, escapeHtml);
    });
  }

  async function updatePeer(id, patch, button = null) {
    await action(button, async () => {
      await call("update_peer", { request: { id, ...patch } });
      state.peerSignature = "";
      await pollSnapshot();
    });
  }

  elements.addPeerForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    const submit = event.submitter;
    const form = new FormData(elements.addPeerForm);
    const request = {
      address: text(form.get("address")).trim(),
      name: text(form.get("name")).trim(),
      edge: text(form.get("edge"), "right")
    };
    try {
      await action(submit, () => call("add_peer", { request }), "Device added");
      elements.addPeerForm.reset();
      await pollSnapshot();
    } catch (_) {}
  });

  elements.settingsForm.addEventListener("input", () => {
    state.settingsDirty = true;
  });

  elements.settingsForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    const request = {
      deviceName: elements.deviceNameInput.value.trim(),
      listenPort: Number(elements.listenPortInput.value),
      clipboardEnabled: elements.clipboardInput.checked,
      swapCommandControl: elements.swapCommandControlInput.checked,
      clipboardShortcuts: {
        copy: elements.copyShortcutInput.value,
        paste: elements.pasteShortcutInput.value
      },
      windowsLayoutSwitch: elements.windowsLayoutSwitchInput.checked,
      linearMouseMovement: elements.linearMouseMovementInput.checked,
      predictMouseMovement: elements.predictMouseMovementInput.checked,
      bluetoothMouse: elements.bluetoothMouseInput.checked,
      bluetoothKeyboard: elements.bluetoothKeyboardInput.checked,
      mirrorMediaKeys: elements.mirrorMediaKeysInput.checked,
      windowsTextShortcuts: elements.windowsTextShortcutsInput.checked,
      windowsRussianLayout: elements.windowsRussianLayoutInput.checked
    };
    try {
      await action(event.submitter, () => call("update_settings", { request }), "Settings saved; service restarted");
      state.settingsDirty = false;
      state.settingsSignature = "";
      await pollSnapshot();
    } catch (_) {}
  });

  elements.approvalList.addEventListener("click", async (event) => {
    const button = event.target.closest("[data-approval-action]");
    if (!button) return;
    const approving = button.dataset.approvalAction === "approve";
    try {
      await action(button, () => call(approving ? "approve_connection" : "reject_connection", { requestId: button.dataset.id }), approving ? "Connection approved" : "Connection rejected");
      await pollSnapshot();
    } catch (_) {}
  });

  elements.peerList.addEventListener("click", (event) => {
    const removeButton = event.target.closest('[data-peer-action="remove"]');
    if (!removeButton) return;
    const card = removeButton.closest("[data-peer-id]");
    const peer = state.snapshot?.peers.find((item) => item.id === card?.dataset.peerId);
    state.pendingRemove = card?.dataset.peerId || null;
    elements.confirmMessage.textContent = `${peer?.name || peer?.address || "This device"} will be removed from your screen layout.`;
    elements.confirmDialog.returnValue = "";
    elements.confirmDialog.showModal();
  });

  elements.peerList.addEventListener("change", async (event) => {
    const field = event.target.closest("[data-peer-field]");
    if (!field) return;
    const card = field.closest("[data-peer-id]");
    const id = card?.dataset.peerId;
    if (!id) return;
    let patch;
    if (field.dataset.peerField === "edge") patch = { edge: field.value };
    if (field.dataset.peerField === "enabled") patch = { enabled: field.checked };
    if (!patch) return;
    field.disabled = true;
    try {
      await updatePeer(id, patch);
    } catch (_) {
      state.peerSignature = "";
      await pollSnapshot();
    } finally {
      field.disabled = false;
    }
  });

  elements.transferList.addEventListener("click", async (event) => {
    const button = event.target.closest("[data-transfer-action]");
    if (!button) return;
    const transferAction = button.dataset.transferAction;
    if (transferAction !== "cancel" && transferAction !== "open-shelf") return;
    try {
      const command = transferAction === "cancel" ? "cancel_file_transfer" : "open_file_shelf";
      const message = transferAction === "cancel" ? "Transfer cancelled" : "Received files opened";
      await action(button, () => call(command, { transferId: button.dataset.id }), message);
      state.transferSignature = "";
      await pollSnapshot();
    } catch (_) {}
  });

  elements.confirmDialog.addEventListener("close", async () => {
    if (elements.confirmDialog.returnValue !== "confirm" || !state.pendingRemove) {
      state.pendingRemove = null;
      return;
    }
    const id = state.pendingRemove;
    state.pendingRemove = null;
    try {
      await action(null, () => call("remove_peer", { id }), "Device removed");
      state.peerSignature = "";
      await pollSnapshot();
    } catch (_) {}
  });

  elements.monitorList.addEventListener("submit", async (event) => {
    if (!event.target.matches(".monitor-form")) return;
    event.preventDefault();
    const monitor = event.target.closest("[data-monitor-id]");
    const source = numeric(new FormData(event.target).get("source"));
    if (source === null) return;
    try {
      await action(event.submitter, () => call("set_monitor_input", { monitorId: monitor.dataset.monitorId, source }), "Monitor input changed");
      await refreshMonitors();
    } catch (_) {}
  });

  elements.refreshMonitorsButton.addEventListener("click", async () => {
    try {
      await refreshMonitors(elements.refreshMonitorsButton);
    } catch (error) {
      state.monitorError = errorMessage(error);
      renderMonitors();
    }
  });

  elements.releaseCaptureButton.addEventListener("click", async () => {
    try {
      await action(elements.releaseCaptureButton, () => call("release_capture"), "Input returned to this device");
      await pollSnapshot();
    } catch (_) {}
  });

  byId("donationButton").addEventListener("click", async (event) => {
    if (!invoke) return;
    event.preventDefault();
    const link = event.currentTarget;
    if (link.classList.contains("is-busy")) return;
    try {
      await action(link, () => call("open_donation"));
    } catch (_) {}
  });

  elements.localAddresses.addEventListener("click", async (event) => {
    const button = event.target.closest(".address-chip");
    if (!button) return;
    try {
      await navigator.clipboard.writeText(button.textContent);
      toast("Address copied");
    } catch {
      const selection = window.getSelection();
      selection.selectAllChildren(button.querySelector("span"));
      toast("Address selected. Use your copy shortcut to copy it.");
    }
  });

  async function initialize() {
    if (!invoke) {
      setServiceOnline(false);
      elements.networkState.textContent = "Open in the desktop app";
      elements.lastUpdated.textContent = "Tauri runtime unavailable";
      return;
    }
    window.setInterval(pollSnapshot, 500);
    await Promise.allSettled([
      pollSnapshot(),
      refreshMonitors().catch((error) => {
        state.monitorError = errorMessage(error);
        renderMonitors();
      })
    ]);
  }

  initialize();
})();
