(() => {
  "use strict";

  function formatBytes(bytes) {
    if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
    const units = ["B", "KB", "MB", "GB", "TB"];
    const index = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
    const value = bytes / (1024 ** index);
    return `${value.toLocaleString(undefined, { maximumFractionDigits: index === 0 ? 0 : 1 })} ${units[index]}`;
  }

  function render(transfers, context) {
    const { state, elements, escapeHtml, humanize } = context;
    const signature = JSON.stringify(transfers);
    if (signature === state.transferSignature) return;
    state.transferSignature = signature;
    const activeStates = new Set(["preparing", "connecting", "transferring"]);
    const activeCount = transfers.filter((transfer) => activeStates.has(transfer.status)).length;
    elements.transferSummary.textContent = activeCount
      ? `${activeCount} active`
      : transfers.length
        ? "All transfers finished"
        : "No active transfers";
    if (!transfers.length) {
      elements.transferList.replaceChildren(elements.transferEmpty);
      return;
    }
    elements.transferList.innerHTML = transfers.map((transfer) => {
      const status = transfer.status;
      const active = activeStates.has(status);
      const failed = status === "failed";
      const completed = status === "completed";
      const indeterminate = active && !transfer.totalBytes;
      const percentage = completed
        ? 100
        : transfer.totalBytes > 0
          ? Math.min(100, Math.max(0, transfer.bytesDone / transfer.totalBytes * 100))
          : 0;
      const outgoing = transfer.direction === "send" || transfer.direction === "outgoing";
      const canOpenShelf = !outgoing && transfer.trigger === "drag-drop" && transfer.destination;
      const direction = outgoing ? "Sending to" : "Receiving from";
      const detail = failed
        ? transfer.error || "Transfer failed"
        : completed
          ? transfer.destination || `${formatBytes(transfer.bytesDone)} transferred`
          : transfer.totalBytes > 0
            ? `${formatBytes(transfer.bytesDone)} of ${formatBytes(transfer.totalBytes)}`
            : humanize(status);
      const summary = transfer.currentPath ? detail : completed && transfer.destination ? formatBytes(transfer.bytesDone) : "";
      return `
        <article class="transfer-card is-${status}" data-transfer-id="${escapeHtml(transfer.id)}">
          <div class="transfer-card-head">
            <span class="transfer-direction" aria-hidden="true">${outgoing ? "↗" : "↙"}</span>
            <div class="transfer-identity">
              <h3>${escapeHtml(transfer.displayName)}</h3>
              <span>${escapeHtml(direction)} ${escapeHtml(transfer.peerName)} · ${transfer.itemCount} ${transfer.itemCount === 1 ? "item" : "items"} · ${escapeHtml(humanize(transfer.trigger))}</span>
            </div>
          </div>
          <div class="transfer-progress-block">
            <div class="transfer-meta">
              <span title="${escapeHtml(transfer.currentPath || detail)}">${escapeHtml(transfer.currentPath || detail)}</span>
              <strong title="${escapeHtml(detail)}">${escapeHtml(summary)}</strong>
            </div>
            <div class="transfer-progress${indeterminate ? " is-indeterminate" : ""}" role="progressbar" aria-label="${escapeHtml(transfer.displayName)}" aria-valuemin="0" aria-valuemax="100" ${indeterminate ? "" : `aria-valuenow="${Math.round(percentage)}"`}>
              <span${indeterminate ? "" : ` style="width:${percentage}%"`}></span>
            </div>
          </div>
          <div class="transfer-actions">
            <span class="connection-state state-${status}">${escapeHtml(humanize(status))}</span>
            ${canOpenShelf ? `<button class="button button-secondary button-compact" type="button" data-transfer-action="open-shelf" data-id="${escapeHtml(transfer.id)}">Open files</button>` : ""}
            ${active ? `<button class="button button-secondary button-compact" type="button" data-transfer-action="cancel" data-id="${escapeHtml(transfer.id)}">Cancel</button>` : ""}
          </div>
        </article>`;
    }).join("");
  }

  window.MacMirrorTransfers = { render };
})();
