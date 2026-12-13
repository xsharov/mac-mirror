(() => {
  "use strict";

  const invoke = window.__TAURI__?.core?.invoke;
  if (!invoke) return;

  const byId = (id) => document.getElementById(id);
  const card = byId("permissionCard");
  const openButton = byId("requestPermissionsButton");
  const guide = byId("permissionGuide");
  const request = byId("guideRequest");
  const check = byId("guideCheck");
  const settings = byId("guideSettings");
  const skip = byId("guideSkip");
  const done = byId("guideDone");
  const feedback = byId("guideFeedback");
  const error = byId("guideError");
  const unavailable = document.createElement("div");
  unavailable.className = "toast is-error";
  unavailable.textContent = "Could not check input permissions. Retrying…";
  const storageKey = "macMirror.inputGuide.seen";
  const steps = [
    { id: "accessibility", label: "Accessibility", granted: (p) => p.accessibility && (p.inputControl ?? p.input_control) },
    { id: "inputMonitoring", label: "Input Monitoring", granted: (p) => p.inputMonitoring ?? p.input_monitoring }
  ];

  let initial = true;
  let actionPending = false;
  let revision = 0;
  let timer;

  function seen() {
    try {
      return localStorage.getItem(storageKey) === "1";
    } catch {
      return false;
    }
  }

  function remember() {
    try {
      localStorage.setItem(storageKey, "1");
    } catch {}
  }

  function close() {
    remember();
    guide.close();
  }

  function render(permissions) {
    unavailable.remove();
    card.hidden = !permissions.macos;
    if (card.hidden) {
      initial = false;
      return;
    }
    const pending = steps.find((step) => !step.granted(permissions));
    const current = pending?.id ?? "done";
    const changed = current !== guide.dataset.step;
    guide.dataset.step = current;
    byId("permissionSummary").textContent = pending ? "Input sharing needs permission." : "Ready to send and receive input.";
    openButton.textContent = pending ? "Set up access" : "Review access";
    byId("permissionList").replaceChildren(...steps.map((step) => {
      const granted = step.granted(permissions);
      const item = byId(step.id + "Step");
      item.classList.toggle("is-granted", granted);
      item.setAttribute("aria-current", step === pending ? "step" : "false");
      item.querySelector(".step-status").textContent = granted ? "Granted" : step === pending ? "Required" : "Next";
      const row = document.createElement("div");
      row.className = "permission-item";
      row.innerHTML = `<span>${step.label}</span><span class="permission-value${granted ? " is-granted" : ""}">${granted ? "Granted" : "Required"}</span>`;
      return row;
    }));

    if (changed) {
      error.hidden = true;
      feedback.textContent = "";
      byId("guideTitle").textContent = pending ? "Set up input sharing" : "Input sharing is ready";
      byId("guideIntro").textContent = pending
        ? "Allow Mac Mirror to share your mouse and keyboard between computers."
        : "Both permissions are enabled. Add your other computer in Devices.";
      byId("guideInstruction").textContent = pending
        ? `In System Settings, go to Privacy & Security → ${pending.label} and turn on Mac Mirror.`
        : "Allow local network access if asked. To share sound, allow system audio recording when you start a stream.";
      for (const button of [request, check, skip, settings]) button.hidden = !pending;
      done.hidden = Boolean(pending);
    }

    if (initial) {
      initial = false;
      if (!pending) remember();
      else if (!seen()) guide.showModal();
    }
    if (changed && guide.open) (pending ? request : done).focus();
  }

  async function refresh(button) {
    if (actionPending) return;
    const current = ++revision;
    clearTimeout(timer);
    const permission = guide.dataset.step;
    if (button) {
      actionPending = true;
      error.hidden = true;
      feedback.textContent = "";
      button.classList.add("is-busy");
      for (const control of [request, check, settings]) control.disabled = true;
    }
    try {
      if (button === settings) {
        await invoke("open_permission_settings", { permission });
      } else {
        const state = button === request
          ? await invoke("request_permissions", { permission })
          : await invoke("get_permissions");
        if (current !== revision) return;
        render(state);
        if (button && permission === guide.dataset.step) {
          feedback.textContent = "Still waiting for access. If the switch is already on, choose Quit from the Mac Mirror menu and reopen the app.";
        }
      }
      if (!error.hasAttribute("data-action")) error.hidden = true;
    } catch (reason) {
      if (current !== revision) return;
      const message = reason?.message || String(reason);
      if (guide.open) {
        error.textContent = message;
        error.toggleAttribute("data-action", Boolean(button));
        error.hidden = false;
      } else if (initial) {
        if (!unavailable.isConnected) byId("toastRegion").append(unavailable);
      } else if (!card.hidden) {
        byId("permissionSummary").textContent = "Could not check permissions. Try again.";
      }
    } finally {
      if (button) {
        actionPending = false;
        button.classList.remove("is-busy");
        for (const control of [request, check, settings]) control.disabled = false;
        if (guide.open && !button.hidden) button.focus();
      }
      if (current === revision && (initial || !card.hidden)) {
        timer = setTimeout(() => refresh(), guide.open || initial ? 2500 : 15000);
      }
    }
  }

  for (const button of [request, check, settings]) {
    button.addEventListener("click", () => refresh(button));
  }
  openButton.addEventListener("click", () => {
    feedback.textContent = "";
    error.hidden = true;
    guide.showModal();
    if (!done.hidden) done.focus();
    refresh();
  });
  skip.addEventListener("click", close);
  done.addEventListener("click", close);
  guide.addEventListener("cancel", remember);
  window.addEventListener("focus", () => {
    if (initial || !card.hidden) refresh();
  });
  refresh();
})();
