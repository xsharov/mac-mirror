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
    addCard: byId("addCard"),
    mobileAddButton: byId("mobileAddButton"),
    addPeerForm: byId("addPeerForm"),
    settingsForm: byId("settingsForm"),
    deviceNameInput: byId("deviceNameInput"),
    listenPortInput: byId("listenPortInput"),
    clipboardInput: byId("clipboardInput"),
    copyShortcutInput: byId("copyShortcutInput"),
    pasteShortcutInput: byId("pasteShortcutInput"),
    windowsLayoutSwitchInput: byId("windowsLayoutSwitchInput"),
    monitorList: byId("monitorList"),
    refreshMonitorsButton: byId("refreshMonitorsButton"),
    permissionCard: byId("permissionCard"),
    permissionSummary: byId("permissionSummary"),
    permissionList: byId("permissionList"),
    requestPermissionsButton: byId("requestPermissionsButton"),
    lastUpdated: byId("lastUpdated"),
    toastRegion: byId("toastRegion"),
    confirmDialog: byId("confirmDialog"),
    confirmMessage: byId("confirmMessage")
  };

  const state = {
    snapshot: null,
    monitors: [],
    permissions: null,
    online: false,
    polling: false,
    settingsDirty: false,
    settingsSignature: "",
    peerSignature: "",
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
  const defaultShortcutModifier = /mac/i.test(navigator.platform || navigator.userAgent) ? "meta" : "control";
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
      deviceId: text(value(approval, "deviceId", "device_id", "id")),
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
        clipboardShortcuts: {
          copy: shortcutModifier(value(clipboardShortcuts, "copy")),
          paste: shortcutModifier(value(clipboardShortcuts, "paste"))
        },
        windowsLayoutSwitch: value(settings, "windowsLayoutSwitch", "windows_layout_switch") !== false
      },
      peers: asArray(value(snapshot, "peers") || value(settings, "peers")).map(normalizePeer),
      approvals: asArray(value(snapshot, "pendingApprovals", "pending_approvals", "approvals")).map(normalizeApproval),
      transfers: asArray(value(snapshot, "transfers", "fileTransfers", "file_transfers")).map(normalizeTransfer),
      localAddresses: addresses,
      captureReady: value(snapshot, "captureReady", "capture_ready") !== false,
      emulationReady: value(snapshot, "emulationReady", "emulation_ready") !== false,
      activePeer: text(value(snapshot, "activePeer", "active_peer")),
      controlledBy: text(value(snapshot, "controlledBy", "controlled_by")),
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
    const connected = snapshot.peers.filter((peer) => ["connected", "sendingInput", "receivingInput", "sending_input", "receiving_input"].includes(peer.status)).length;
    elements.deviceNameDisplay.textContent = snapshot.settings.deviceName;
    elements.connectedCount.textContent = connected;
    elements.configuredCount.textContent = snapshot.peers.length;
    elements.listenPortDisplay.textContent = snapshot.settings.listenPort;
    const ready = snapshot.captureReady && snapshot.emulationReady && !snapshot.lastError;
    elements.networkState.textContent = snapshot.lastError ? "Attention" : ready ? "Ready" : "Waiting for access";
    elements.networkState.classList.toggle("is-offline", !ready);
    elements.localAddresses.innerHTML = snapshot.localAddresses.length
      ? snapshot.localAddresses.map((address) => `<span class="address-chip">${escapeHtml(endpoint(address, snapshot.settings.listenPort))}</span>`).join("")
      : '<span class="address-placeholder">No local network address found.</span>';
    elements.lastUpdated.textContent = `Updated ${new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit", second: "2-digit" }).format(new Date())}`;
  }

  function renderApprovals(approvals) {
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
          <button class="button button-secondary button-compact" type="button" data-approval-action="reject" data-id="${escapeHtml(approval.deviceId)}">Reject</button>
          <button class="button button-primary button-compact" type="button" data-approval-action="approve" data-id="${escapeHtml(approval.deviceId)}">Approve</button>
        </div>
      </article>`).join("");
  }

  function edgeOptions(selected) {
    return ["left", "right", "top", "bottom"].map((edge) => `<option value="${edge}"${selected === edge ? " selected" : ""}>${humanize(edge)}</option>`).join("");
  }

  function monitorOptions(selected) {
    const options = ['<option value="">Do not switch a monitor</option>'];
    for (const monitor of state.monitors) {
      options.push(`<option value="${escapeHtml(monitor.id)}"${monitor.id === selected ? " selected" : ""}${monitor.supported ? "" : " disabled"}>${escapeHtml(monitor.name)}${monitor.supported ? "" : " · unavailable"}</option>`);
    }
    return options.join("");
  }

  function renderPeers(peers, snapshot) {
    const signature = JSON.stringify([peers, state.monitors, snapshot.activePeer, snapshot.controlledBy]);
    if (signature === state.peerSignature) return;
    if (elements.peerList.contains(document.activeElement)) return;
    state.peerSignature = signature;
    if (!peers.length) {
      elements.peerList.innerHTML = `<div class="empty-state peer-empty-state"><div class="empty-icon">${icons.computer}</div><h3>No devices yet</h3><p>Add another computer using its local IP address.</p></div>`;
      return;
    }
    elements.peerList.innerHTML = peers.map((peer) => {
      const active = peer.id === snapshot.activePeer || peer.id === snapshot.controlledBy || ["sendingInput", "receivingInput", "sending_input", "receiving_input"].includes(peer.status);
      const stateClass = `state-${slug(peer.status)}`;
      const latency = peer.latencyMs === null ? "" : ` · ${peer.latencyMs} ms`;
      const bindings = state.monitors.length ? `
        <div class="peer-binding" data-binding-id="${escapeHtml(peer.id)}">
          <label class="inline-field monitor-binding-field"><span>Switch monitor</span><select data-peer-field="monitorId">${monitorOptions(text(peer.monitorId))}</select></label>
          <label class="inline-field"><span>Local input source</span><input type="number" min="0" max="65535" placeholder="e.g. 15" value="${peer.localSource ?? ""}" data-peer-field="localSource"></label>
          <label class="inline-field"><span>Remote input source</span><input type="number" min="0" max="65535" placeholder="e.g. 17" value="${peer.remoteSource ?? ""}" data-peer-field="remoteSource"></label>
        </div>` : "";
      return `
        <article class="peer-card${active ? " is-active" : ""}${peer.enabled ? "" : " is-disabled"}" data-peer-id="${escapeHtml(peer.id)}">
          <div class="peer-card-header">
            <div class="peer-identity">
              <span class="device-icon">${icons.computer}</span>
              <div>
                <div class="peer-title-row"><h3>${escapeHtml(peer.name || peer.address || "Unnamed device")}</h3></div>
                <span class="peer-address">${escapeHtml(peer.address)}${escapeHtml(latency)}</span>
              </div>
            </div>
            <span class="connection-state ${stateClass}">${escapeHtml(humanize(peer.status))}</span>
          </div>
          ${peer.error ? `<div class="peer-error">${escapeHtml(peer.error)}</div>` : ""}
          <div class="peer-controls">
            <label class="inline-field"><span>Screen edge</span><select data-peer-field="edge">${edgeOptions(peer.edge)}</select></label>
            <div class="peer-actions">
              <label class="switch is-compact" title="Enable device"><input type="checkbox" data-peer-field="enabled"${peer.enabled ? " checked" : ""} aria-label="Enable ${escapeHtml(peer.name || peer.address)}"><span></span></label>
              <button class="icon-button is-danger" type="button" data-peer-action="remove" aria-label="Remove ${escapeHtml(peer.name || peer.address)}" title="Remove device">${icons.trash}</button>
            </div>
            ${bindings}
          </div>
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
    elements.copyShortcutInput.value = settings.clipboardShortcuts.copy;
    elements.pasteShortcutInput.value = settings.clipboardShortcuts.paste;
    elements.windowsLayoutSwitchInput.checked = settings.windowsLayoutSwitch;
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

  function renderPermissions() {
    const permissions = state.permissions;
    if (!permissions) return;
    const entries = [
      ["Accessibility", value(permissions, "accessibility") === true],
      ["Input monitoring", value(permissions, "inputMonitoring", "input_monitoring") === true],
      ["Input control", value(permissions, "inputControl", "input_control") === true]
    ];
    const allGranted = entries.every(([, granted]) => granted);
    elements.permissionSummary.textContent = allGranted ? "Ready to send and capture input." : "Permission is required to share input.";
    elements.permissionList.innerHTML = entries.map(([name, granted]) => `<div class="permission-item"><span>${name}</span><span class="permission-value${granted ? " is-granted" : ""}">${granted ? "Granted" : "Required"}</span></div>`).join("");
    elements.requestPermissionsButton.hidden = allGranted;
  }

  function renderSnapshot(snapshot) {
    renderOverview(snapshot);
    renderApprovals(snapshot.approvals);
    renderPeers(snapshot.peers, snapshot);
    window.MacMirrorTransfers.render(snapshot.transfers, {
      state,
      elements,
      icon: icons.computer,
      escapeHtml,
      humanize
    });
    renderSettings(snapshot.settings);
    if (snapshot.lastError && snapshot.lastError !== state.lastPollError) {
      state.lastPollError = snapshot.lastError;
      toast(snapshot.lastError, true);
    }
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
      state.peerSignature = "";
      renderMonitors();
      if (state.snapshot) renderPeers(state.snapshot.peers, state.snapshot);
    });
  }

  async function refreshPermissions(prompt = false, button = null) {
    await action(button, async () => {
      state.permissions = await call(prompt ? "request_permissions" : "get_permissions");
      renderPermissions();
    }, prompt ? "Permission request sent" : "");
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
      clipboardShortcuts: {
        copy: elements.copyShortcutInput.value,
        paste: elements.pasteShortcutInput.value
      },
      windowsLayoutSwitch: elements.windowsLayoutSwitchInput.checked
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
      await action(button, () => call(approving ? "approve_connection" : "reject_connection", { deviceId: button.dataset.id }), approving ? "Connection approved" : "Connection rejected");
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
    if (["monitorId", "localSource", "remoteSource"].includes(field.dataset.peerField)) {
      const monitorId = card.querySelector('[data-peer-field="monitorId"]')?.value || "";
      const localSource = numeric(card.querySelector('[data-peer-field="localSource"]')?.value);
      const remoteSource = numeric(card.querySelector('[data-peer-field="remoteSource"]')?.value);
      patch = { monitorId, localSource, remoteSource };
    }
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
    const button = event.target.closest('[data-transfer-action="cancel"]');
    if (!button) return;
    try {
      await action(button, () => call("cancel_file_transfer", { transferId: button.dataset.id }), "Transfer cancelled");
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

  elements.requestPermissionsButton.addEventListener("click", async () => {
    try {
      await refreshPermissions(true, elements.requestPermissionsButton);
      window.setTimeout(() => refreshPermissions().catch(() => {}), 1500);
    } catch (_) {}
  });

  elements.mobileAddButton.addEventListener("click", () => {
    elements.addCard.scrollIntoView({ behavior: "smooth", block: "center" });
    window.setTimeout(() => byId("peerAddress").focus(), 350);
  });

  async function initialize() {
    if (!invoke) {
      setServiceOnline(false);
      elements.networkState.textContent = "Open in the desktop app";
      elements.lastUpdated.textContent = "Tauri runtime unavailable";
      return;
    }
    await Promise.allSettled([
      pollSnapshot(),
      refreshPermissions(),
      refreshMonitors().catch((error) => {
        state.monitorError = errorMessage(error);
        renderMonitors();
      })
    ]);
    window.setInterval(pollSnapshot, 500);
    window.setInterval(() => refreshPermissions().catch(() => {}), 15000);
  }

  initialize();
})();
