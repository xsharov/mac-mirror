import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { cpSync, existsSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join } from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";

const browser = [
  process.env.CHROME_PATH,
  "C:/Program Files/Google/Chrome/Application/chrome.exe",
  "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  "/usr/bin/chromium",
  "/usr/bin/google-chrome"
].find((path) => path && existsSync(path));

function fixture(role, phase) {
  const issues = [];
  const calls = [];
  let copied;
  Object.defineProperty(navigator, "clipboard", { value: { writeText: async (value) => { copied = value; } } });
  const permissions = {
    macos: role === "sender", accessibility: true,
    inputControl: phase !== "setup", inputMonitoring: role === "sender" && !phase
  };
  let failRequest = true;
  let failInitial = phase === "escape";
  let delayedRead;
  const snapshot = {
    recoveryNotice: !phase && role === "sender" && innerWidth === 840 ? "Check config.json and restart" : null,
    settings: { deviceName: "Studio", listenPort: 4242, clipboardEnabled: true },
    localAddresses: ["192.168.100.215", "10.105.122.255"],
    pendingApprovals: Array.from({ length: 16 }, (_, index) => ({
      requestId: "request-" + index, deviceId: "device-" + index,
      deviceName: "<Remote>" + "x".repeat(120), address: "192.0.2." + (index + 1) + ":44000"
    })),
    peers: Array.from({ length: 4 }, (_, index) => ({
      config: { id: String(index), name: "Device " + index, address: "192.0.2." + index, enabled: true },
      status: "connected"
    })),
    transfers: [{
      id: "drag", direction: "incoming", trigger: "dragDrop", destination: "/cache/" + "z".repeat(180),
      status: "completed", displayName: "Example", bytesDone: 10, totalBytes: 10
    }, {
      id: "copy", direction: "outgoing", trigger: "clipboard", status: "preparing", displayName: "Preparing"
    }]
  };
  window.addEventListener("error", (e) => issues.push(e.message));
  window.addEventListener("unhandledrejection", (e) => issues.push(String(e.reason)));
  window.__TAURI__ = { core: { invoke: async (name, args) => {
    calls.push({ name, args });
    switch (name) {
      case "get_snapshot": return snapshot;
      case "get_permissions":
        if (failInitial) throw new Error("Permission check failed");
        if (delayedRead) return delayedRead;
        return { ...permissions };
      case "open_permission_settings": return;
      case "request_permissions":
        if (failRequest) throw new Error("Permission request failed");
        return { ...permissions };
      case "get_startup_state": return { supported: role === "receiver", enabled: false };
      case "get_input_diagnostics": return { directory: "/logs", version: "test", platform: role };
      case "check_app_update": return { current: "0.2.1", available: role === "sender" ? "0.2.2" : null };
      case "install_app_update": return;
      case "list_monitors": return [{ id: "screen", name: "Studio monitor", currentInput: 15 }];
      case "get_audio_role": return role;
      case "get_receiver_snapshot": return { status: "listening", port: 49151, bufferMilliseconds: 120 };
      case "get_sender_snapshot": return { status: "stopped" };
      case "add_peer":
        snapshot.pendingApprovals = [];
        return;
      case "configure_sender": case "approve_connection": case "release_capture": return;
      default: issues.push("Unexpected command " + name);
    }
  }}};
  window.addEventListener("load", () => setTimeout(async () => {
    function check(ok, message) {
      if (!ok) issues.push(message);
    }
    const find = (selector) => document.querySelector(selector);
    function reachable(selector) {
      const element = find(selector);
      if (!element) return check(false, "Missing " + selector);
      element.scrollIntoView({ block: "nearest", behavior: "instant" });
      const box = element.getBoundingClientRect();
      const hit = document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2);
      check(box.width > 0 && box.height > 0 && element.contains(hit), "Unreachable " + selector);
    }
    function fits(selector) {
      const element = find(selector);
      check(element.scrollWidth <= element.clientWidth + 1, "Horizontal overflow in " + selector);
    }
    const settle = () => new Promise((resolve) => setTimeout(resolve, 10));
    async function click(selector) {
      reachable(selector);
      find(selector).click();
      await settle();
    }
    async function checkGuide() {
      const guide = find("#permissionGuide");
      const count = (command, permission) => calls.filter(({ name, args }) =>
        name === command && (!permission || args?.permission === permission)).length;
      check(count("get_permissions") > 0, "Permissions were never checked");
      check(!count("request_permissions") && !count("open_permission_settings"), "Requested permissions on launch");
      if (phase === "escape") {
        check(find("#toastRegion .is-error")?.getClientRects().length, "Initial check error was not visible");
        failInitial = false;
        window.dispatchEvent(new Event("focus"));
        await settle();
        check(guide.open && !find("#toastRegion .is-error"), "Initial access check did not recover");
        guide.requestClose();
        check(!guide.open, "Keyboard dismissal failed");
        return;
      }
      if (phase === "resume" || phase === "completed") {
        check(!guide.open, "Guide returned after dismissal");
        await click("#settingsTab");
        await click("#requestPermissionsButton");
        check(!count("request_permissions"), "Opening the guide requested permissions");
      }
      check(guide.open, "Permission guide did not open");
      fits("#permissionGuide");
      if (phase !== "setup") {
        check(guide.dataset.step === "inputMonitoring", "Did not skip granted Accessibility");
        await click("#guideSkip");
        check(!guide.open, "Skip did not close the guide");
        return;
      }
      check(guide.dataset.step === "accessibility", "Missing input control must require Accessibility");
      let finishRead;
      delayedRead = new Promise((resolve) => { finishRead = resolve; });
      window.dispatchEvent(new Event("focus"));
      await click("#guideRequest");
      check(count("request_permissions", "accessibility") === 1, "Missing Accessibility request");
      finishRead({ ...permissions, inputControl: true });
      delayedRead = null;
      await settle();
      check(guide.dataset.step === "accessibility", "Stale access check overwrote a newer request");
      window.dispatchEvent(new Event("focus"));
      await settle();
      reachable("#guideError");
      check(find("#guideError").textContent.trim(), "Missing request error message");
      failRequest = false;
      await click("#guideRequest");
      check(count("request_permissions", "accessibility") === 2, "Could not retry request");
      check(guide.dataset.step === "accessibility", "Request alone advanced the guide");
      await click("#guideSettings");
      check(count("open_permission_settings", "accessibility") === 1, "Wrong Accessibility settings");
      permissions.inputControl = true;
      window.dispatchEvent(new Event("focus"));
      await settle();
      check(guide.dataset.step === "inputMonitoring", "Focus did not advance to Input Monitoring");
      check(!find("#guideError").getClientRects().length, "Request error persisted after recovery");
      await click("#guideRequest");
      check(count("request_permissions", "inputMonitoring") === 1, "Missing Input Monitoring request");
      await click("#guideSettings");
      check(count("open_permission_settings", "inputMonitoring") === 1, "Wrong Input Monitoring settings");
      permissions.inputMonitoring = true;
      const checks = count("get_permissions");
      await click("#guideCheck");
      check(count("get_permissions") > checks && guide.dataset.step === "done", "Manual check did not confirm both grants");
      check(document.activeElement === find("#guideDone"), "Keyboard focus did not follow completion");
      await click("#guideDone");
      check(!guide.open, "Done did not close the guide");
    }
    try {
      const dark = matchMedia("(prefers-color-scheme: dark)").matches;
      const background = getComputedStyle(document.body);
      check(background.backgroundImage === "none", "Window background must be plain");
      check(background.backgroundColor === (dark ? "rgb(0, 0, 0)" : "rgb(255, 255, 255)"),
        `Unexpected ${dark ? "dark" : "light"} background ${background.backgroundColor}`);
      if (phase) return await checkGuide();
      check(!find("#permissionGuide").open, "Unexpected permission guide");
      check(!calls.some(({ name }) => name === "request_permissions"), "Unexpected permission request");
      if (snapshot.recoveryNotice) {
        check(!find("#settingsView").hidden, "Recovery did not open settings");
        check(find("#recoveryNotice").textContent === snapshot.recoveryNotice, "Missing recovery details");
        reachable("#recoveryNotice");
        find("#devicesTab").click();
      }
      check(find("#approvalCount").textContent === "16", "Missing pending approvals");
      fits(".topbar");
      fits("#overview");
      check(find("#senderQuickPanel").hidden === (role !== "sender"), "Wrong audio stream shortcut");
      check(find("#audioQuickPanel").hidden === (role !== "receiver"), "Wrong receiver shortcut");
      for (const address of document.querySelectorAll(".address-chip span")) {
        check(address.scrollWidth <= address.clientWidth, "Truncated IPv4 address");
      }
      await click(".address-chip");
      check(copied === "192.168.100.215:4242", "Copy did not include the preferred address and port");
      check(!find("#approvalList remote"), "Device names must be plain text");
      fits("#approvalList");
      check(find("#transferList").clientHeight > 30, "Transfers collapsed");
      fits("#transferList");
      reachable('[data-transfer-action="open-shelf"]');
      reachable('[data-transfer-action="cancel"]');
      reachable('#addPeerForm button[type="submit"]');
      if (role === "receiver") reachable("#audioReceiverStop");
      check(find(".is-indeterminate span").getBoundingClientRect().width > 0, "Empty progress indicator");
      reachable('[data-approval-action="approve"]');
      find('[data-approval-action="approve"]').click();
      check(calls.some(({ name, args }) => name === "approve_connection" && args.requestId === "request-0"), "Wrong approval request");
      find("#releaseCaptureButton").click();
      check(calls.some(({name}) => name === "release_capture"), "Release command missing");
      await click('.edge-options input[value="top"] + span');
      find("#peerAddress").value = "192.0.2.22:4242";
      await click('#addPeerForm button[type="submit"]');
      const peer = calls.find(({name}) => name === "add_peer")?.args.request;
      check(peer?.edge === "top" && peer.address === "192.0.2.22:4242", "Incorrect device or edge");
      check(find('.edge-options input:checked').value === "right", "Default edge was not restored");
      check(find(".devices-rail").scrollHeight <= find(".devices-rail").clientHeight + 1, "Quick controls need scrolling without pending approvals");
      find("#audioTab").click();
      reachable(role === "receiver" ? "#audioReceiverPort" : "#audioSenderStart");
      find("#settingsTab").click();
      fits(".setup-grid");
      for (const item of document.querySelectorAll(".setup-card:not([hidden])")) {
        check(item.scrollWidth <= item.clientWidth, "Settings card needs horizontal scrolling");
      }
      fits("#settingsView .view-heading");
      check(find("#updateVersion").textContent === "Mac Mirror 0.2.1", "Current version missing");
      check(!calls.some(({name}) => name === "install_app_update"), "Update installed without a click");
      check(find("#updateBadge").hidden === (role !== "sender"), "Incorrect update notification");
      if (role === "sender") {
        reachable("#installUpdateButton");
        find("#installUpdateButton").click();
        find("#installUpdateButton").click();
        check(calls.filter(({name, args}) => name === "install_app_update" && args.version === "0.2.2").length === 1,
          "Update must install the displayed version exactly once");
      } else {
        reachable("#checkUpdateButton");
        find("#checkUpdateButton").click();
        check(calls.filter(({name}) => name === "check_app_update").length === 2, "Update check missing");
      }
      reachable("#settingsForm button");
      reachable("#saveDiagnosticsButton");
      reachable("#openDiagnosticsButton");
      if (role === "sender") {
        await click("#requestPermissionsButton");
        reachable("#guideDone");
      } else {
        check(find("#permissionCard").hidden, "macOS access settings shown to Windows");
        reachable('label[for="startupInput"]');
      }
    } catch (error) {
      issues.push(error.message);
    } finally {
      document.title = "result-" + btoa(JSON.stringify({ width: innerWidth, height: innerHeight, issues }));
    }
  }, 50));
}

for (const [width, height, role, phases = [""]] of [
  [840, 600, "receiver"], [840, 600, "sender"],
  [1000, 680, "receiver"], [1000, 680, "sender"],
  [840, 600, "sender", ["skip", "resume"]],
  [840, 600, "sender", ["escape", "resume"]],
  [840, 600, "sender", ["setup", "completed"]]
]) {
  const title = phases[0]
    ? `Permission guide at ${width}x${height}: ${phases.join(" then ")}`
    : `Desktop controls at ${width}x${height} for ${role}`;
  test(title, {
    skip: !browser && "Set CHROME_PATH to run the browser checks"
  }, () => {
    const root = realpathSync(tmpdir());
    const directory = mkdtempSync(join(root, "mac-mirror-ui-"));
    try {
      const ui = join(directory, "ui");
      cpSync(new URL("../ui/", import.meta.url), ui, { recursive: true });
      const page = join(ui, "index.html");
      const html = readFileSync(page, "utf8");
      function run(w, h) {
        const result = spawnSync(browser, [
          "--headless", "--no-first-run", "--disable-background-networking",
          ...(width === 840 ? ["--force-dark-mode"] : []),
          "--user-data-dir=" + join(directory, `profile-${w}-${h}`), "--force-device-scale-factor=1",
          `--window-size=${w},${h}`, "--virtual-time-budget=350", "--dump-dom", pathToFileURL(page).href
        ], { windowsHide: true, encoding: "utf8", timeout: 30000 });
        assert.equal(result.status, 0, result.error?.message || result.stderr);
        const data = result.stdout.match(/<title>result-([a-zA-Z0-9+/=]+)<\/title>/);
        assert.ok(data, "The UI fixture did not finish");
        return JSON.parse(Buffer.from(data[1], "base64").toString());
      }
      for (const phase of phases) {
        writeFileSync(page, html.replace("<head>", `<head><script>(${fixture})("${role}", "${phase}")</script>`));
        let actual = run(width, height);
        if (actual.width !== width || actual.height !== height) {
          actual = run(2 * width - actual.width, 2 * height - actual.height);
        }
        assert.deepEqual(actual, { width, height, issues: [] }, phase || title);
      }
    } finally {
      assert.equal(dirname(realpathSync(directory)), root);
      assert.match(basename(directory), /^mac-mirror-ui-[a-zA-Z0-9]{6}$/);
      rmSync(directory, { recursive: true, force: true, maxRetries: 5 });
    }
  });
}
