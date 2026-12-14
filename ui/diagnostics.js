(() => {
  "use strict";
  const invoke = window.__TAURI__?.core?.invoke;
  const metrics = document.getElementById("diagnosticsMetrics");
  const version = document.getElementById("diagnosticsVersion");
  const path = document.getElementById("diagnosticsPath");
  const save = document.getElementById("saveDiagnosticsButton");
  const open = document.getElementById("openDiagnosticsButton");
  const wifi = document.getElementById("wifiCheck");
  const check = document.getElementById("checkWifiButton");
  const result = document.getElementById("wifiResult");
  let polling = false;
  let saved = false;

  function showWifi(...lines) {
    result.replaceChildren(...lines.filter(Boolean).map((text) => {
      const p = document.createElement("p");
      p.textContent = text;
      return p;
    }));
  }

  function renderWifi(data) {
    const time = (ms) => new Date(ms).toLocaleTimeString([], { hour12: false });
    const range = `${time(data.sinceMs)} – ${time(data.checkedMs)}`;
    if (!data.motionIntervals && !data.delays) {
      showWifi("No recent input", "Move the mouse on this Mac from Windows, then check again.");
      return;
    }
    if (!data.delays) {
      showWifi("No delivery delays over 16 ms", range);
      return;
    }
    const summary = !data.periods.length ? "No AWDL activity found in the log"
      : data.overlaps ? `${data.overlaps} of ${data.delays} delays overlapped AWDL`
      : "No timing overlap with AWDL";
    const origin = data.incomingOverlaps
      ? "Another device requested Universal Control. Try turning it off on the nearby Mac or iPad to compare."
      : data.overlaps ? "The timing matches Apple peer-to-peer activity. This alone does not establish the cause." : "";
    const detail = data.kernelMeasured
      ? `${data.beforeSocket} of ${data.kernelMeasured} timed delays were already present when packets reached macOS.`
      : "Kernel timing was unavailable.";
    showWifi(summary, range, origin,
      `${data.delays} delays over 16 ms, ${data.dragging} while dragging. Peak ${(data.longestUs / 1000).toFixed(1)} ms at ${time(data.longestAtMs)}.`,
      detail, "Save report to include this check.");
  }

  wifi.hidden = !invoke || !/mac/i.test(navigator.platform || navigator.userAgent);
  check.addEventListener("click", async () => {
    if (wifi.hidden || check.disabled || save.disabled) return;
    check.disabled = save.disabled = true;
    result.classList.remove("is-error");
    showWifi("Comparing input and Wi-Fi events…");
    try {
      renderWifi(await invoke("check_input_wifi"));
    } catch (error) {
      result.classList.add("is-error");
      showWifi(String(error?.message || error || "Could not check Wi-Fi activity."));
    } finally {
      check.disabled = save.disabled = false;
    }
  });

  function row(label, value) {
    const item = document.createElement("div");
    const title = document.createElement("dt");
    const number = document.createElement("dd");
    title.textContent = label;
    number.textContent = value;
    item.append(title, number);
    return item;
  }

  async function poll() {
    if (!invoke || polling) return;
    polling = true;
    try {
      const status = await invoke("get_input_diagnostics");
      const sample = status.latest || {};
      const counters = sample.counters || {};
      const max = sample.maxUs || {};
      const active = sample.activeUs || {};
      const queue = sample.queues || {};
      const seconds = Math.max(1, Number(sample.intervalMs) || 1000) / 1000;
      const rate = (key) => `${Math.round((counters[key] || 0) / seconds)}/s`;
      const milliseconds = (...keys) => `${(Math.max(0, ...keys.map((key) => Math.max(max[key] || 0, active[key] || 0))) / 1000).toFixed(1)} ms`;
      version.textContent = `Mac Mirror ${status.version} · ${status.platform}`;
      metrics.replaceChildren(
        row("Captured", rate("captured")), row("UDP sent", rate("udpSent")),
        row("UDP received", rate("udpReceived")), row("Input applied", rate("emulationApplied")),
        row("Runtime delay", milliseconds("runtimeLate")),
        row("Input queue wait", milliseconds("captureQueue", "udpSendQueue", "networkQueue", "emulationQueue")),
        row("Input processing", milliseconds("emulationCall")),
        row("Queued events", Object.values(queue).reduce((sum, value) => sum + value, 0)),
        row("Capture drops", counters.captureBackendDrops || 0),
        row("UDP rejected", counters.udpRejected || 0),
        ...(status.platform === "macos" ? [
          row("Pointer events", rate("motionPosts")),
          row("Pointer gap", milliseconds("motionPostGap")),
          row("Network jitter", milliseconds("motionExcessDelay")),
          row("Smoothing delay", milliseconds("motionPlayout"))
        ] : [])
      );
      if (status.fileError) path.textContent = `Log write failed: ${status.fileError}`;
      else if (!saved) path.textContent = status.directory || "Diagnostics directory is unavailable";
    } catch (error) {
      version.textContent = `Diagnostics unavailable: ${String(error)}`;
    } finally {
      polling = false;
    }
  }

  save.addEventListener("click", async () => {
    check.disabled = save.disabled = true;
    try {
      const file = await invoke("save_input_diagnostics");
      saved = true;
      path.textContent = `Report saved: ${file}`;
    } catch (error) {
      path.textContent = `Could not save report: ${String(error)}`;
    } finally {
      check.disabled = save.disabled = false;
    }
  });
  open.addEventListener("click", async () => {
    try { await invoke("open_input_diagnostics_folder"); }
    catch (error) { path.textContent = `Could not open folder: ${String(error)}`; }
  });
  poll();
  window.setInterval(poll, 1000);
})();
