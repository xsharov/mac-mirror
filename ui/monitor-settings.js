(() => {
  "use strict";

  let signature = "";

  function numeric(value) {
    if (value === "") return null;
    const number = Number(value);
    return Number.isFinite(number) ? number : null;
  }

  function options(monitors, selected, escapeHtml) {
    const values = ['<option value="">Do not switch</option>'];
    for (const monitor of monitors) {
      values.push(`<option value="${escapeHtml(monitor.id)}"${monitor.id === selected ? " selected" : ""}${monitor.supported ? "" : " disabled"}>${escapeHtml(monitor.name)}${monitor.supported ? "" : " · unavailable"}</option>`);
    }
    return values.join("");
  }

  function render(peers, monitors, container, updatePeer, escapeHtml) {
    const nextSignature = JSON.stringify([peers, monitors]);
    if (signature === nextSignature || container.contains(document.activeElement)) return;
    signature = nextSignature;

    if (!peers.length) {
      container.innerHTML = '<div class="subtle-empty">Add a device to configure monitor switching.</div>';
      return;
    }
    if (!monitors.length) {
      container.innerHTML = '<div class="subtle-empty">No DDC/CI-capable display detected. Refresh after checking the monitor and cable.</div>';
      return;
    }

    container.innerHTML = peers.map((peer) => `
      <article class="monitor-binding-row" data-monitor-peer-id="${escapeHtml(peer.id)}">
        <div class="monitor-binding-peer"><strong>${escapeHtml(peer.name || peer.address || "Unnamed device")}</strong><small>${escapeHtml(peer.address)}</small></div>
        <label class="inline-field monitor-binding-display"><span>Display</span><select data-monitor-field="monitorId">${options(monitors, String(peer.monitorId || ""), escapeHtml)}</select></label>
        <label class="inline-field monitor-source-field"><span>Here</span><input type="number" min="0" max="65535" placeholder="15" value="${peer.localSource ?? ""}" data-monitor-field="localSource"></label>
        <label class="inline-field monitor-source-field"><span>Remote</span><input type="number" min="0" max="65535" placeholder="17" value="${peer.remoteSource ?? ""}" data-monitor-field="remoteSource"></label>
      </article>`).join("");

    container.onchange = async (event) => {
      const field = event.target.closest("[data-monitor-field]");
      const row = field?.closest("[data-monitor-peer-id]");
      if (!field || !row) return;
      const patch = {
        monitorId: row.querySelector('[data-monitor-field="monitorId"]')?.value || "",
        localSource: numeric(row.querySelector('[data-monitor-field="localSource"]')?.value),
        remoteSource: numeric(row.querySelector('[data-monitor-field="remoteSource"]')?.value)
      };
      field.disabled = true;
      try {
        await updatePeer(row.dataset.monitorPeerId, patch);
      } catch (_) {
        signature = "";
      } finally {
        field.disabled = false;
      }
    };
  }

  window.MacMirrorMonitorSettings = { render };
})();
