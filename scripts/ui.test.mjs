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

function fixture(role) {
  const issues = [];
  const calls = [];
  const snapshot = {
    recoveryNotice: role === "sender" && innerWidth === 840 ? "Check config.json and restart" : null,
    settings: { deviceName: "Studio", listenPort: 4242, clipboardEnabled: true },
    localAddresses: ["192.0.2.15"],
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
      case "get_permissions": return { accessibility: true, inputMonitoring: true, inputControl: false, macos: role === "sender" };
      case "get_startup_state": return { supported: role === "receiver", enabled: false };
      case "get_input_diagnostics": return { directory: "/logs", version: "test", platform: role };
      case "check_app_update": return { current: "0.2.1", available: role === "sender" ? "0.2.2" : null };
      case "install_app_update": return;
      case "list_monitors": return [{ id: "screen", name: "Studio monitor", currentInput: 15 }];
      case "get_audio_role": return role;
      case "get_receiver_snapshot": return { status: "listening", port: 49151, bufferMilliseconds: 120 };
      case "get_sender_snapshot": return { status: "stopped" };
      case "configure_sender": case "approve_connection": case "release_capture": return;
      default: issues.push("Unexpected command " + name);
    }
  }}};
  window.addEventListener("load", () => setTimeout(() => {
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
    try {
      if (snapshot.recoveryNotice) {
        check(!find("#settingsView").hidden, "Recovery did not open settings");
        check(find("#recoveryNotice").textContent === snapshot.recoveryNotice, "Missing recovery details");
        reachable("#recoveryNotice");
        find("#devicesTab").click();
      }
      check(find("#approvalCount").textContent === "16", "Missing pending approvals");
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
      find("#audioTab").click();
      reachable(role === "receiver" ? "#audioReceiverPort" : "#audioSenderStart");
      find("#settingsTab").click();
      fits(".setup-grid");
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
        reachable("#requestPermissionsButton");
      } else {
        check(find("#permissionCard").hidden, "macOS access settings shown to Windows");
        reachable('label[for="startupInput"]');
      }
    } catch (error) {
      issues.push(error.message);
    }
    document.title = "result-" + btoa(JSON.stringify({ width: innerWidth, height: innerHeight, issues }));
  }, 50));
}

for (const [width, height, role] of [
  [840, 600, "receiver"], [840, 600, "sender"],
  [1000, 680, "receiver"], [1000, 680, "sender"]
]) {
  test(`Desktop controls at ${width}x${height} for ${role}`, {
    skip: !browser && "Set CHROME_PATH to run the browser checks"
  }, () => {
    const root = realpathSync(tmpdir());
    const directory = mkdtempSync(join(root, "mac-mirror-ui-"));
    try {
      const ui = join(directory, "ui");
      cpSync(new URL("../ui/", import.meta.url), ui, { recursive: true });
      const page = join(ui, "index.html");
      const html = readFileSync(page, "utf8");
      writeFileSync(page, html.replace("<head>", `<head><script>(${fixture})("${role}")</script>`));
      function run(w, h) {
        const result = spawnSync(browser, [
          "--headless", "--no-first-run", "--disable-background-networking",
          "--user-data-dir=" + join(directory, "profile"), "--force-device-scale-factor=1",
          `--window-size=${w},${h}`, "--virtual-time-budget=350", "--dump-dom", pathToFileURL(page).href
        ], { windowsHide: true, encoding: "utf8", timeout: 30000 });
        assert.equal(result.status, 0, result.error?.message || result.stderr);
        const data = result.stdout.match(/<title>result-([a-zA-Z0-9+/=]+)<\/title>/);
        assert.ok(data, "The UI fixture did not finish");
        return JSON.parse(Buffer.from(data[1], "base64").toString());
      }
      let actual = run(width, height);
      if (actual.width !== width || actual.height !== height) {
        actual = run(2 * width - actual.width, 2 * height - actual.height);
      }
      assert.deepEqual(actual, { width, height, issues: [] });
    } finally {
      assert.equal(dirname(realpathSync(directory)), root);
      assert.match(basename(directory), /^mac-mirror-ui-[a-zA-Z0-9]{6}$/);
      rmSync(directory, { recursive: true, force: true, maxRetries: 5 });
    }
  });
}
