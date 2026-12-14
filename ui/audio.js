(() => {
  "use strict";

  const invoke = window.__TAURI__?.core?.invoke;
  const byId = (id) => document.getElementById(id);
  const elements = {
    loading: byId("audioLoading"),
    roleBadge: byId("audioRoleBadge"),
    senderPanel: byId("audioSenderPanel"),
    senderForm: byId("audioSenderForm"),
    senderHost: byId("audioSenderHost"),
    senderPort: byId("audioSenderPort"),
    senderStart: byId("audioSenderStart"),
    senderStop: byId("audioSenderStop"),
    senderStatus: byId("audioSenderStatus"),
    senderDestination: byId("audioSenderDestination"),
    senderPackets: byId("audioSenderPackets"),
    senderError: byId("audioSenderError"),
    receiverPanel: byId("audioReceiverPanel"),
    receiverForm: byId("audioReceiverForm"),
    receiverPort: byId("audioReceiverPort"),
    receiverBuffer: byId("audioReceiverBuffer"),
    receiverStart: byId("audioReceiverStart"),
    receiverStop: byId("audioReceiverStop"),
    receiverStatus: byId("audioReceiverStatus"),
    activePeer: byId("audioActivePeer"),
    pendingPeer: byId("audioPendingPeer"),
    pendingPeerIp: byId("audioPendingPeerIp"),
    approvePeer: byId("audioApprovePeer"),
    denyPeer: byId("audioDenyPeer"),
    volume: byId("audioVolume"),
    volumeValue: byId("audioVolumeValue"),
    previous: byId("audioPrevious"),
    playPause: byId("audioPlayPause"),
    next: byId("audioNext"),
    trustedPeers: byId("audioTrustedPeers"),
    receiverError: byId("audioReceiverError"),
    statReceived: byId("audioStatReceived"),
    statBuffered: byId("audioStatBuffered"),
    statLost: byId("audioStatLost"),
    statUnderruns: byId("audioStatUnderruns"),
    statLate: byId("audioStatLate"),
    statInvalid: byId("audioStatInvalid"),
    statIgnored: byId("audioStatIgnored"),
    statDuplicates: byId("audioStatDuplicates"),
    statDropped: byId("audioStatDropped"),
    statResets: byId("audioStatResets")
  };

  const storageKeys = {
    senderHost: "macMirror.audio.senderHost",
    senderPort: "macMirror.audio.senderPort",
    receiverPort: "macMirror.audio.receiverPort",
    receiverBuffer: "macMirror.audio.receiverBuffer"
  };
  const formatter = new Intl.NumberFormat();
  const state = {
    role: "",
    snapshot: null,
    polling: false,
    actionError: "",
    pollError: "",
    trustedSignature: ""
  };

  function stored(key, fallback) {
    try {
      return window.localStorage.getItem(key) ?? fallback;
    } catch (_) {
      return fallback;
    }
  }

  function store(key, value) {
    try {
      window.localStorage.setItem(key, String(value));
    } catch (_) {}
  }

  function errorMessage(error) {
    if (typeof error === "string") return error;
    return String(error?.message || error?.error || error || "Audio service is unavailable");
  }

  function integer(value, minimum, maximum) {
    const number = Number(value);
    if (!Number.isInteger(number) || number < minimum || number > maximum) return null;
    return number;
  }

  function count(value) {
    const number = Number(value);
    return formatter.format(Number.isFinite(number) ? number : 0);
  }

  function statusLabel(status) {
    return ({
      stopped: "Stopped",
      capturing: "Streaming",
      listening: "Listening",
      receiving: "Receiving",
      error: "Error"
    })[status] || "Unavailable";
  }

  function setStatus(element, status) {
    element.textContent = statusLabel(status);
    element.className = "mini-status audio-state";
    if (["capturing", "listening", "receiving"].includes(status)) element.classList.add("is-live");
    if (status === "error") element.classList.add("is-error");
  }

  function showError(element, message) {
    element.textContent = message;
    element.hidden = !message;
  }

  function notify(message, isError = false) {
    const region = byId("toastRegion");
    if (!region) return;
    const toast = document.createElement("div");
    toast.className = `toast${isError ? " is-error" : ""}`;
    toast.textContent = message;
    region.append(toast);
    window.setTimeout(() => {
      toast.classList.add("is-leaving");
      window.setTimeout(() => toast.remove(), 190);
    }, isError ? 5200 : 3200);
  }

  async function call(command, args = {}) {
    if (!invoke) throw new Error("Tauri runtime is unavailable");
    return invoke(command, args);
  }

  function setBusy(button, busy) {
    if (!button) return;
    button.classList.toggle("is-busy", busy);
    button.disabled = busy;
  }

  async function perform(button, operation, successMessage) {
    setBusy(button, true);
    try {
      await operation();
      state.actionError = "";
      await fetchSnapshot();
      if (successMessage) notify(successMessage);
    } catch (error) {
      state.actionError = errorMessage(error);
      notify(state.actionError, true);
    } finally {
      setBusy(button, false);
      render();
    }
  }

  function saveSenderSettings() {
    store(storageKeys.senderHost, elements.senderHost.value.trim());
    store(storageKeys.senderPort, elements.senderPort.value);
  }

  function saveReceiverSettings() {
    store(storageKeys.receiverPort, elements.receiverPort.value);
    store(storageKeys.receiverBuffer, elements.receiverBuffer.value);
  }

  function macMicrophoneHint(snapshot, available, enabled) {
    if (!snapshot.inspected && !enabled) return "Checking BlackHole 2ch…";
    if (snapshot.microphoneIssue) return snapshot.microphoneIssue.message;
    if (!available) return "BlackHole 2ch is ready. Click Start stream above to enable this switch.";
    if (!snapshot.microphoneIsolated) return "Mac Mirror cannot isolate its own audio. Stop and restart the stream to enable this switch.";
    if (!enabled) return "BlackHole 2ch is ready at 48,000 Hz. Turn this on, then approve sharing in Audio on Windows.";
    return snapshot.microphoneLive
      ? "Receiving from Windows. Choose BlackHole 2ch in apps with their own input setting."
      : "Waiting for Windows. In Audio on the PC, allow this Mac and turn on Share Windows microphone.";
  }

  function windowsMicrophoneHint(snapshot) {
    if (snapshot.microphoneEnabled) return `Sharing the default microphone with ${snapshot.activePeer}. Turn off to stop.`;
    if (snapshot.microphoneSession) return `Send the default microphone to ${snapshot.activePeer} for this stream only. Audio is unencrypted.`;
    if (snapshot.pendingPeer && !snapshot.activePeer) return "Check the Mac address above and click Allow if you trust it. Then request the microphone on the Mac.";
    if (snapshot.status === "receiving") return "Mac audio is connected. On the Mac, open Audio and turn on Use Windows microphone. This switch unlocks when the request arrives.";
    if (snapshot.status === "listening") return `Waiting for a Mac. In Audio on the Mac, use this PC’s IPv4 address and UDP port ${snapshot.port}, then click Start stream.`;
    return "Click Start above to run the receiver. Then start a stream on the Mac.";
  }

  function renderMicrophone(snapshot) {
    const mac = state.role === "sender";
    const input = byId(mac ? "audioUseMic" : "audioShareMic");
    const enabled = !!snapshot.microphoneEnabled;
    const available = !!snapshot.microphoneSession;
    const blocked = mac && (!snapshot.inspected || snapshot.microphoneIssue || !snapshot.microphoneIsolated);
    input.disabled = input.classList.contains("is-busy") || (!enabled && (!available || !!blocked));
    input.checked = enabled;
    const label = byId(input.id + "Hint");
    if (mac) {
      byId("audioMicDriver").hidden = !snapshot.microphoneIssue?.install;
      label.classList.toggle("needs-setup", !!snapshot.microphoneIssue);
    }
    const hint = mac ? macMicrophoneHint(snapshot, available, enabled) : windowsMicrophoneHint(snapshot);
    if (label.textContent !== hint) label.textContent = hint;
  }

  function renderSender() {
    const snapshot = state.snapshot || {};
    const status = String(snapshot.status || "stopped").toLowerCase();
    const running = status === "capturing";
    setStatus(elements.senderStatus, status);
    elements.senderDestination.textContent = snapshot.destination || "Not connected";
    elements.senderPackets.textContent = count(snapshot.sentPackets);
    elements.senderHost.disabled = running;
    elements.senderPort.disabled = running;
    elements.senderStart.disabled = running;
    elements.senderStop.disabled = !running;
    showError(elements.senderError, state.actionError || snapshot.microphoneError || snapshot.lastError || state.pollError);
  }

  function renderTrustedPeers(peers) {
    const normalized = Array.isArray(peers) ? peers.map(String) : [];
    const signature = JSON.stringify(normalized);
    if (signature === state.trustedSignature) return;
    state.trustedSignature = signature;
    elements.trustedPeers.replaceChildren();
    if (!normalized.length) {
      const empty = document.createElement("span");
      empty.className = "audio-empty";
      empty.textContent = "No trusted Macs yet";
      elements.trustedPeers.append(empty);
      return;
    }
    for (const ip of normalized) {
      const peer = document.createElement("span");
      peer.className = "audio-trusted-peer";
      const address = document.createElement("span");
      address.textContent = ip;
      const forget = document.createElement("button");
      forget.className = "audio-forget-button";
      forget.type = "button";
      forget.textContent = "×";
      forget.setAttribute("aria-label", `Forget ${ip}`);
      forget.addEventListener("click", () => perform(forget, () => call("forget_audio_peer", { ip }), "Mac removed from trusted devices"));
      peer.append(address, forget);
      elements.trustedPeers.append(peer);
    }
  }

  function renderReceiver() {
    const snapshot = state.snapshot || {};
    const status = String(snapshot.status || "stopped").toLowerCase();
    const running = status === "listening" || status === "receiving";
    const pendingIp = snapshot.pendingPeer ? String(snapshot.pendingPeer) : "";
    const volume = integer(snapshot.volumePercent, 0, 100) ?? 100;
    const port = integer(snapshot.port, 1, 65535);
    const bufferMilliseconds = integer(snapshot.bufferMilliseconds, 20, 500);
    if (running && port !== null && document.activeElement !== elements.receiverPort) {
      elements.receiverPort.value = String(port);
      store(storageKeys.receiverPort, port);
    }
    if (running && bufferMilliseconds !== null && document.activeElement !== elements.receiverBuffer) {
      elements.receiverBuffer.value = String(bufferMilliseconds);
      store(storageKeys.receiverBuffer, bufferMilliseconds);
    }
    setStatus(elements.receiverStatus, status);
    elements.activePeer.textContent = snapshot.activePeer || (running ? "Waiting for stream" : "No active stream");
    elements.receiverPort.disabled = running;
    elements.receiverBuffer.disabled = running;
    elements.receiverStart.disabled = running;
    elements.receiverStop.disabled = !running;
    elements.pendingPeer.hidden = !pendingIp;
    elements.pendingPeerIp.textContent = pendingIp;
    if (document.activeElement !== elements.volume) elements.volume.value = String(volume);
    renderVolume();
    const mediaDisabled = !snapshot.mediaControlsAvailable;
    elements.previous.disabled = mediaDisabled;
    elements.playPause.disabled = mediaDisabled;
    elements.next.disabled = mediaDisabled;
    renderTrustedPeers(snapshot.allowedPeers);
    elements.statReceived.textContent = count(snapshot.receivedPackets);
    elements.statBuffered.textContent = `${count(snapshot.bufferedMilliseconds)} ms`;
    elements.statLost.textContent = count(snapshot.lostPackets);
    elements.statUnderruns.textContent = count(snapshot.underrunPackets);
    elements.statLate.textContent = count(snapshot.latePackets);
    elements.statInvalid.textContent = count(snapshot.invalidPackets);
    elements.statIgnored.textContent = count(snapshot.ignoredPackets);
    elements.statDuplicates.textContent = count(snapshot.duplicatePackets);
    elements.statDropped.textContent = count(snapshot.droppedPackets);
    elements.statResets.textContent = count(snapshot.streamResets);
    showError(elements.receiverError, state.actionError || snapshot.microphoneError || snapshot.lastError || state.pollError);
  }

  function render() {
    if (state.role) renderMicrophone(state.snapshot || {});
    if (state.role === "sender") renderSender();
    if (state.role === "receiver") renderReceiver();
  }

  async function fetchSnapshot() {
    if (state.role === "sender") {
      const inspectMicrophone = !byId("audioView").hidden;
      state.snapshot = { ...await call("get_sender_snapshot", { inspectMicrophone }), inspected: inspectMicrophone };
    } else {
      state.snapshot = await call("get_receiver_snapshot");
    }
    state.pollError = "";
    render();
  }

  async function poll() {
    if (!state.role || state.polling) return;
    state.polling = true;
    try {
      await fetchSnapshot();
    } catch (error) {
      state.pollError = errorMessage(error);
      render();
    } finally {
      state.polling = false;
    }
  }

  elements.senderHost.value = stored(storageKeys.senderHost, "");
  elements.senderPort.value = stored(storageKeys.senderPort, "49151");
  elements.receiverPort.value = stored(storageKeys.receiverPort, "49151");
  elements.receiverBuffer.value = stored(storageKeys.receiverBuffer, "120");

  let configureTimer = 0;
  function senderConfigurationChanged() {
    saveSenderSettings();
    window.clearTimeout(configureTimer);
    configureTimer = window.setTimeout(() => {
      if (state.role !== "sender") return;
      call("configure_sender", {
        host: elements.senderHost.value.trim(),
        port: String(elements.senderPort.value)
      }).catch((error) => {
        state.actionError = errorMessage(error);
        render();
      });
    }, 250);
  }

  elements.senderHost.addEventListener("input", senderConfigurationChanged);
  elements.senderPort.addEventListener("input", senderConfigurationChanged);
  elements.receiverPort.addEventListener("input", saveReceiverSettings);
  elements.receiverBuffer.addEventListener("input", saveReceiverSettings);

  for (const [id, target] of [["audioMicDriver", "blackHole"], ["audioMicMidi", "audioMidi"]]) {
    const button = byId(id);
    button.addEventListener("click", () => perform(button, () => call("open_microphone_setup", { target })));
  }

  byId("audioMicCheck").addEventListener("click", async (event) => {
    const button = event.currentTarget;
    setBusy(button, true);
    try {
      await fetchSnapshot();
      state.actionError = "";
      const issue = state.snapshot.microphoneIssue;
      notify(issue?.message || "BlackHole 2ch is ready at 48,000 Hz.", !!issue);
    } catch (error) {
      state.actionError = errorMessage(error);
    } finally {
      setBusy(button, false);
      render();
    }
  });

  for (const id of ["audioUseMic", "audioShareMic"]) {
    const input = byId(id);
    input.addEventListener("change", () => {
      const enabled = input.checked;
      const session = state.snapshot?.microphoneSession;
      perform(input, () => call("set_microphone", { enabled, session }));
    });
  }

  elements.senderForm.addEventListener("submit", (event) => {
    event.preventDefault();
    const port = integer(elements.senderPort.value, 1, 65535);
    if (port === null || !elements.senderForm.reportValidity()) return;
    const host = elements.senderHost.value.trim();
    saveSenderSettings();
    perform(elements.senderStart, async () => {
      await call("configure_sender", { host, port: String(port) });
      await call("start_sender", { host, port });
    }, "Audio streaming started");
  });

  elements.senderStop.addEventListener("click", () => {
    perform(elements.senderStop, () => call("stop_sender"), "Audio streaming stopped");
  });

  elements.receiverForm.addEventListener("submit", (event) => {
    event.preventDefault();
    const port = integer(elements.receiverPort.value, 1, 65535);
    const bufferMilliseconds = integer(elements.receiverBuffer.value, 20, 500);
    if (port === null || bufferMilliseconds === null || !elements.receiverForm.reportValidity()) return;
    saveReceiverSettings();
    perform(elements.receiverStart, () => call("start_receiver", { port, bufferMilliseconds }), "Audio receiver started");
  });

  elements.receiverStop.addEventListener("click", () => {
    perform(elements.receiverStop, () => call("stop_receiver"), "Audio receiver stopped");
  });

  elements.approvePeer.addEventListener("click", () => {
    const ip = state.snapshot?.pendingPeer;
    if (ip) perform(elements.approvePeer, () => call("approve_audio_peer", { ip: String(ip) }), "Mac trusted");
  });

  elements.denyPeer.addEventListener("click", () => {
    const ip = state.snapshot?.pendingPeer;
    if (ip) perform(elements.denyPeer, () => call("deny_audio_peer", { ip: String(ip) }));
  });

  function renderVolume() {
    const level = `${elements.volume.value}%`;
    elements.volumeValue.textContent = level;
    elements.volume.style.setProperty("--volume", level);
  }

  elements.volume.addEventListener("input", renderVolume);

  elements.volume.addEventListener("change", () => {
    const volumePercent = integer(elements.volume.value, 0, 100);
    if (volumePercent !== null) perform(null, () => call("set_receiver_volume", { volumePercent }));
  });

  function mediaCommand(button, command) {
    button.addEventListener("click", () => perform(button, () => call("send_media_command", { command })));
  }

  mediaCommand(elements.previous, "previous");
  mediaCommand(elements.playPause, "playPause");
  mediaCommand(elements.next, "next");

  async function initialize() {
    if (!invoke) {
      elements.loading.textContent = "Open Mac Mirror as a desktop app to use audio streaming.";
      elements.roleBadge.textContent = "Unavailable";
      return;
    }
    try {
      const role = await call("get_audio_role");
      if (role !== "sender" && role !== "receiver") throw new Error(`Unsupported audio role: ${role}`);
      state.role = role;
      elements.loading.hidden = true;
      elements.senderPanel.hidden = role !== "sender";
      elements.receiverPanel.hidden = role !== "receiver";
      elements.roleBadge.textContent = role === "sender" ? "macOS · Sender" : "Windows · Receiver";
      if (role === "sender") {
        const view = byId("audioView");
        new MutationObserver(() => {
          if (!view.hidden) poll();
        }).observe(view, { attributes: true, attributeFilter: ["hidden"] });
        await call("configure_sender", {
          host: elements.senderHost.value.trim(),
          port: String(elements.senderPort.value)
        });
      }
      await poll();
      window.setInterval(poll, 500);
    } catch (error) {
      elements.loading.textContent = errorMessage(error);
      elements.roleBadge.textContent = "Unavailable";
    }
  }

  initialize();
})();
