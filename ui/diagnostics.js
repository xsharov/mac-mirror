(() => {
  "use strict";
  const invoke = window.__TAURI__?.core?.invoke;
  const metrics = document.getElementById("diagnosticsMetrics");
  const version = document.getElementById("diagnosticsVersion");
  const path = document.getElementById("diagnosticsPath");
  const save = document.getElementById("saveDiagnosticsButton");
  const open = document.getElementById("openDiagnosticsButton");
  let polling = false;
  let saved = false;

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
    save.disabled = true;
    try {
      const file = await invoke("save_input_diagnostics");
      saved = true;
      path.textContent = `Report saved: ${file}`;
    } catch (error) {
      path.textContent = `Could not save report: ${String(error)}`;
    } finally {
      save.disabled = false;
    }
  });
  open.addEventListener("click", async () => {
    try { await invoke("open_input_diagnostics_folder"); }
    catch (error) { path.textContent = `Could not open folder: ${String(error)}`; }
  });
  poll();
  window.setInterval(poll, 1000);
})();
