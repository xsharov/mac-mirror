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
  Object.defineProperty(navigator, "platform", { value: role === "receiver" ? "Win32" : "MacIntel" });
  Object.defineProperty(navigator, "clipboard", { value: { writeText: async (value) => { copied = value; } } });
  const permissions = {
    macos: role === "sender", accessibility: true,
    inputControl: phase !== "setup", inputMonitoring: role === "sender" && !phase
  };
  let failRequest = true;
  let failInitial = phase === "escape";
  let delayedRead;
  const universalControl = { enabled: innerWidth >= 1000, managed: false };
  const startup = { supported: true, enabled: false,
    login: role === "sender" ? { atLogin: false, approvalRequired: false, updateRequired: false } : null };
  const paired = new Set();
  let denyStartup = false;
  let denyCodeCopy = false;
  const pairingCode = "0123456789abcdef".repeat(2);
  let failControlWrite = false;
  let failControlRead = false;
  let wifiMode = "match";
  const receiver = {
    microphoneSession: "mac-request",
    status: "receiving", activePeer: "192.0.2.77", port: 49151, bufferMilliseconds: 120, volumePercent: 70
  };
  const sender = {
    status: "stopped", microphoneIsolated: true,
    microphoneIssue: { install: true, message: "BlackHole 2ch not detected." }
  };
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
    }, ...Array.from({ length: 5 }, (_, i) => ({
      id: "history-" + i, direction: "incoming", trigger: "clipboard",
      status: "completed", displayName: "Project " + i + ".blend", bytesDone: 42, totalBytes: 42
    })), {
      id: "copy", direction: "outgoing", trigger: "clipboard", status: "preparing", displayName: "Preparing"
    }]
  };
  if (role === "receiver" && innerWidth >= 1000) snapshot.settings.mirrorMediaKeys = true;
  if (role === "sender" && innerWidth >= 1000) snapshot.settings.windowsTextShortcuts = true;
  if (role === "sender" && innerWidth < 1000) snapshot.settings.windowsRussianLayout = true;
  if (innerWidth >= 1000) {
    snapshot.settings.bluetoothMouse = true;
    snapshot.bluetoothMouseStatus = "connected";
  } else {
    snapshot.settings.bluetoothKeyboard = true;
    snapshot.bluetoothKeyboardStatus = "connected";
  }
  window.addEventListener("error", (e) => issues.push(e.message));
  window.addEventListener("unhandledrejection", (e) => issues.push(String(e.reason)));
  window.__TAURI__ = { core: { invoke: async (name, args) => {
    calls.push({ name, args });
    switch (name) {
      case "get_snapshot": return snapshot;
      case "update_settings":
        snapshot.settings = { ...args.request };
        return;
      case "get_permissions":
        if (failInitial) throw new Error("Permission check failed");
        if (delayedRead) return delayedRead;
        return { ...permissions };
      case "open_permission_settings": return;
      case "request_permissions":
        if (failRequest) throw new Error("Permission request failed");
        return { ...permissions };
      case "get_startup_state": return startup;
      case "set_startup_enabled": {
        if (denyStartup) throw new Error("Approval cancelled");
        const install = !startup.enabled && args.enabled;
        startup.enabled = args.enabled;
        if (startup.login) {
          startup.login.atLogin = args.enabled;
          startup.login.approvalRequired = install;
          startup.login.updateRequired = false;
          return { ...startup, login: { ...startup.login, code: install ? pairingCode : null } };
        }
        return startup;
      }
      case "open_startup_settings": return;
      case "copy_login_code":
        if (denyCodeCopy) throw new Error("Cannot copy " + args.code);
        copied = args.code;
        return;
      case "has_login_pairing": return paired.has(args.id);
      case "set_login_pairing":
        if (args.code === null) paired.delete(args.id);
        else if (args.code === pairingCode) paired.add(args.id);
        else throw new Error("Invalid code");
        return;
      case "get_universal_control_state":
        if (failControlRead) throw new Error("Cannot read settings");
        return { ...universalControl };
      case "set_universal_control_enabled":
        if (failControlWrite) throw new Error("Cannot apply settings");
        universalControl.enabled = args.enabled;
        return { ...universalControl };
      case "get_input_diagnostics": return { directory: "/logs", version: "test",
        platform: role === "sender" ? "macos" : "windows",
        latest: { counters: { motionPosts: 256 }, maxUs: { motionExcessDelay: 8123 } } };
      case "check_input_wifi":
        if (wifiMode === "error") throw new Error("System log unavailable");
        return {
          checkedMs: 1797246600000, sinceMs: 1797245700000, longestAtMs: 1797246401800,
          motionIntervals: wifiMode === "empty" ? 0 : 24000,
          delays: ["empty", "clear"].includes(wifiMode) ? 0 : 86, dragging: 2,
          beforeSocket: 85, kernelMeasured: 86, longestUs: 96500,
          periods: wifiMode === "missing" ? [] : [{}],
          overlaps: wifiMode === "match" ? 82 : 0, incomingOverlaps: wifiMode === "match" ? 12 : 0
        };
      case "save_input_diagnostics": return "/logs/diagnostics.json";
      case "check_app_update": return { current: "0.2.1", available: role === "sender" ? "0.2.2" : null };
      case "install_app_update": return;
      case "list_monitors": return [{ id: "screen", name: "Studio monitor", currentInput: 15 }];
      case "get_audio_role": return role;
      case "get_receiver_snapshot": return { ...receiver };
      case "stop_receiver":
        receiver.microphoneSession = null;
        receiver.microphoneEnabled = false;
        receiver.status = "stopped";
        receiver.activePeer = null;
        return;
      case "start_receiver":
        Object.assign(receiver, args, { status: "listening" });
        return;
      case "set_receiver_volume":
        receiver.volumePercent = args.volumePercent;
        return;
      case "open_microphone_setup": return;
      case "get_sender_snapshot": return { ...sender, microphoneIssue: args.inspectMicrophone ? sender.microphoneIssue : null };
      case "start_sender":
        Object.assign(sender, { status: "capturing", microphoneSession: "stream" });
        return;
      case "stop_sender":
        Object.assign(sender, { status: "stopped", microphoneSession: null, microphoneEnabled: false });
        return;
      case "set_microphone": {
        const audio = role === "receiver" ? receiver : sender;
        if (!args.session || audio.microphoneSession !== args.session) throw new Error("Wrong stream");
        audio.microphoneEnabled = args.enabled;
        return;
      }
      case "add_peer":
        snapshot.pendingApprovals = [];
        return;
      case "configure_sender": case "approve_connection": case "release_capture": case "open_donation": return;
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
    function checkTransfers() {
      const peers = find(".device-panel").getBoundingClientRect();
      const add = find("#addCard").getBoundingClientRect();
      const transfers = find("#transfers").getBoundingClientRect();
      check(Math.abs(transfers.left - peers.left) <= 1 && Math.abs(transfers.right - add.right) <= 1,
        "Transfers must span both device columns");
      check(transfers.top >= Math.max(peers.bottom, add.bottom), "Transfers overlap device controls");
      const list = find("#transferList");
      const heading = find(".transfer-heading");
      const bar = heading.getBoundingClientRect();
      const frame = list.getBoundingClientRect();
      check(frame.top < bar.bottom && bar.bottom < frame.bottom, "Transfer list must scroll behind its header");
      check(frame.bottom - bar.bottom > 50, "No room for a transfer below the header");
      fits("#transferList");
      list.scrollTop = 0;
      check(list.firstElementChild.getBoundingClientRect().top > bar.bottom, "Header covers the first transfer");
      list.scrollTop = list.scrollHeight;
      check(list.scrollTop > 0, "Transfer history did not scroll");
      check(heading.getBoundingClientRect().top === bar.top, "Transfer header moved while scrolling");
      const last = list.lastElementChild.getBoundingClientRect();
      check(last.top > bar.bottom && last.bottom <= frame.bottom + 1, "Last transfer is clipped");
      const hit = document.elementFromPoint(bar.left + bar.width / 2, bar.top + bar.height / 2);
      check(heading.contains(hit), "Scrolled content is above the transfer header");
      list.scrollTop = 0;
    }
    async function checkAudio() {
      await click("#audioTab");
      const receiving = role === "receiver";
      check(find("#audioSenderPanel").hidden === receiving, "Wrong sender visibility");
      check(find("#audioReceiverPanel").hidden === !receiving, "Wrong receiver visibility");
      const id = receiving ? "audioShareMic" : "audioUseMic";
      const mic = find("#" + id);
      check(!mic.checked && !calls.some(c => c.name === "set_microphone"), "Microphone enabled without consent");
      const guide = receiving ? "#audioReceiverPanel .mic-guide" : "#audioSenderPanel .mic-guide";
      await click(guide + " summary");
      check(find(guide).open && find(guide).textContent.includes("BlackHole 2ch"), "Missing microphone guide");
      fits(guide);
      await click(guide + " summary");
      if (!receiving) {
        check(mic.disabled, "Mac microphone available before stream");
        const hint = () => find("#audioUseMicHint").textContent;
        check(hint().includes("not detected"), "Missing driver not identified on the Audio tab");
        await click("#audioMicDriver");
        await click("#audioMicMidi");
        const targets = calls.filter(c => c.name === "open_microphone_setup").map(c => c.args.target);
        check(targets.join() === "blackHole,audioMidi", "Incorrect microphone setup actions");
        find("#audioSenderHost").value = "192.0.2.5";
        await click("#audioSenderStart");
        check(mic.disabled && hint().includes("not detected"), "Missing driver did not block the microphone");
        sender.microphoneIssue = { install: false, message: "Change Format to 48,000 Hz." };
        await click("#audioMicCheck");
        check(mic.disabled && hint().includes("48,000") && find("#audioMicDriver").hidden, "Missing format guidance");
        sender.microphoneIssue = null;
        await click("#audioMicCheck");
        check(hint().includes("ready") && !calls.some(c => c.name === "set_microphone"), "Check changed microphone state");
      } else {
        receiver.microphoneSession = null;
        find("#audioVolume").dispatchEvent(new Event("change"));
        await settle();
        check(mic.disabled && find("#audioShareMicHint").textContent.includes("Use Windows microphone"), "Missing request guidance");
        receiver.microphoneSession = "mac-request";
        find("#audioVolume").dispatchEvent(new Event("change"));
        await settle();
      }
      check(!mic.disabled, "No microphone switch for active request");
      const toggle = 'label[for="' + id + '"]';
      await click(toggle);
      check(mic.checked && (receiving ? receiver : sender).microphoneEnabled, "Microphone not enabled");
      await click(toggle);
      check(!mic.checked && !(receiving ? receiver : sender).microphoneEnabled, "Microphone not disabled");
      if (!receiving) {
        await click("#audioSenderStop");
        check(mic.disabled, "Microphone still available after stream stopped");
        return;
      }
      fits("#audioReceiverPanel");
      for (const id of ["audioReceiverStatus", "audioActivePeer", "audioReceiverPort", "audioVolume"]) {
        reachable("#audioReceiverPanel #" + id);
      }
      check(find("#audioActivePeer").textContent.includes(receiver.activePeer), "Missing active audio source");
      const volume = find("#audioVolume");
      check(volume.value === "70", "Wrong initial receiver volume");
      volume.value = "43";
      volume.dispatchEvent(new Event("input"));
      check(find("#audioVolumeValue").textContent === "43%", "Volume readout did not follow slider");
      volume.dispatchEvent(new Event("change"));
      await settle();
      check(receiver.volumePercent === 43, "Receiver volume not applied");
      await click("#audioReceiverPanel #audioReceiverStop");
      check(receiver.status === "stopped", "Receiver did not stop");
      check(mic.disabled, "Microphone available without request");
      const port = find("#audioReceiverPort");
      const buffer = find("#audioReceiverBuffer");
      check(!port.disabled && !buffer.disabled, "Receiver settings still locked after stop");
      port.value = "49152";
      buffer.value = "150";
      await click("#audioReceiverPanel #audioReceiverStart");
      check(receiver.status === "listening" && receiver.port === 49152 && receiver.bufferMilliseconds === 150,
        "Receiver did not start with the selected port and buffer");
      check(mic.disabled && find("#audioShareMicHint").textContent.includes("49152"), "Wrong listening port guidance");
    }
    async function checkStartup() {
      const mac = role === "sender";
      const toggle = 'label[for="startupInput"]';
      const input = find("#startupInput");
      const changed = () => calls.filter(({name}) => name === "set_startup_enabled").length;
      check(changed() === 0 && !input.disabled && !input.checked, "Startup changed automatically");
      check(find("#startupTitle").textContent === (mac ? "Start with macOS" : "Start with Windows"), "Wrong startup label");
      check(find("#loginPairing").hidden === mac && find("#macStartup").hidden !== mac, "Wrong login controls");
      await click(toggle);
      check(input.checked && changed() === 1, "Startup did not apply once");
      check(!calls.some(({name}) => name === "copy_login_code"), "Pairing code copied without a click");
      if (mac) {
        check(find("#startupHint").textContent.includes("FileVault"), "Missing FileVault limit");
        check(find("#startupStatus").textContent.includes("Allow"), "Missing background permission");
        check(find("#loginCode").textContent.split(" ").length === 8, "Missing grouped login code");
        const copy = find("#copyLoginCode");
        const error = find("#copyCodeError");
        denyCodeCopy = true;
        await click("#copyLoginCode");
        check(!error.hidden && !error.textContent.includes(pairingCode) && !copy.disabled, "Failed copy exposed the code or blocked retry");
        denyCodeCopy = false;
        await click("#copyLoginCode");
        check(copied === pairingCode && copy.textContent === "Copied" && error.hidden, "Copy did not preserve the raw pairing code");
        await click("#dismissCode");
        check(!find("#loginCode").textContent && find("#loginCodePanel").hidden, "Secret still visible");
        copy.click();
        check(copy.disabled && copy.textContent === "Copy code" && calls.filter(({name}) => name === "copy_login_code").length === 2, "Dismissed code can still be copied");
        await click("#openStartup");
        check(calls.some(({name}) => name === "open_startup_settings"), "Login Items not opened");
        startup.login.approvalRequired = false;
        startup.login.updateRequired = true;
        window.dispatchEvent(new Event("focus"));
        await settle();
        await click("#repairStartup");
        check(find("#repairStartup").hidden && find("#loginCodePanel").hidden, "Helper update changed the pairing");
        check(!calls.some(({name}) => name === "has_login_pairing"), "Read a PC pairing on Mac");
      } else {
        const code = find("#loginPairCode");
        const device = find("#loginPeer");
        check(code.type === "password" && device.options.length === 4, "Missing paired device choice");
        device.value = "2";
        device.dispatchEvent(new Event("change"));
        await settle();
        code.value = pairingCode;
        code.dispatchEvent(new Event("input"));
        await click("#savePairing");
        check(paired.has("2") && code.value === "" && !find("#forgetPairing").hidden, "Code not saved for selected device");
        await click("#forgetPairing");
        check(!paired.size && find("#forgetPairing").hidden, "Pairing not removed");
      }
      denyStartup = true;
      await click(toggle);
      check(input.checked && !input.disabled && !find("#startupError").hidden, "Cancellation lost startup state");
      denyStartup = false;
      await click(toggle);
      check(!input.checked && find("#startupError").hidden, "Startup toggle did not turn off");
      check(!calls.some(({name}) => name === "update_settings"), "Startup restarted the app");
    }

    async function checkUniversalControl() {
      const setting = find("#universalControlSetting");
      const input = find("#universalControlInput");
      const error = find("#universalControlError");
      const writes = () => calls.filter(({name}) => name === "set_universal_control_enabled");
      check(setting.hidden === (role !== "sender"), "Universal Control shown on wrong platform");
      check(writes().length === 0, "Universal Control changed without a click");
      if (role !== "sender") {
        check(!calls.some(({name}) => name.includes("universal_control")), "Read macOS setting on Windows");
        return;
      }
      const initial = universalControl.enabled;
      check(input.checked === initial && !input.disabled, "Incorrect Universal Control state");
      check(setting.textContent.includes("mouse latency over Wi-Fi"), "Missing latency warning");
      const toggle = 'label[for="universalControlInput"]';
      await click(toggle);
      check(input.checked !== initial && writes().length === 1 && writes()[0].args.enabled === !initial,
        "Universal Control did not apply once");
      check(!calls.some(({name}) => name === "update_settings"), "Universal Control restarted the app");
      failControlWrite = true;
      await click(toggle);
      check(input.checked !== initial && !error.hidden && !input.disabled, "Failed write lost system state");
      failControlWrite = false;
      const refresh = async () => {
        window.dispatchEvent(new Event("focus"));
        await settle();
      };
      universalControl.enabled = initial;
      universalControl.managed = true;
      await refresh();
      check(input.checked === initial && input.disabled && error.hidden, "Managed macOS preference is editable");
      failControlRead = true;
      await refresh();
      check(input.disabled && !error.hidden && input.parentElement.hidden, "Failed read guessed the switch state");
      failControlRead = false;
      universalControl.managed = false;
      await refresh();
      check(!input.disabled && error.hidden && writes().length === 2, "Universal Control refresh changed macOS");
      await click(toggle);
      await click(toggle);
      check(writes().length === 4 && writes()[2].args.enabled !== initial && writes()[3].args.enabled === initial,
        "Universal Control did not round-trip");
      fits("#universalControlSetting");
    }
    async function checkWifi() {
      const box = find("#wifiCheck");
      const button = find("#checkWifiButton");
      const save = find("#saveDiagnosticsButton");
      const result = find("#wifiResult");
      const checks = () => calls.filter(({name}) => name === "check_input_wifi").length;
      check(checks() === 0, "Read system events without an explicit request");
      check(box.hidden === (role !== "sender"), "Wrong Wi-Fi check visibility");
      if (role !== "sender") return;
      reachable("#checkWifiButton");
      button.click();
      button.click();
      check(save.disabled && button.disabled, "Actions must wait for Wi-Fi analysis");
      await settle();
      check(checks() === 1 && !save.disabled && !button.disabled, "Duplicate Wi-Fi check");
      for (const text of ["82 of 86", "Another device", "96.5 ms", "2 while dragging", "85 of 86"]) {
        check(result.textContent.includes(text), "Wi-Fi summary missing " + text);
      }
      fits("#wifiCheck");
      await click("#saveDiagnosticsButton");
      check(find("#diagnosticsPath").textContent.includes("diagnostics.json"), "Report path missing");
      for (const [mode, text] of [
        ["error", "System log unavailable"], ["clear", "No delivery delays"],
        ["empty", "No recent input"], ["missing", "No AWDL activity"], ["other", "No timing overlap"]
      ]) {
        wifiMode = mode;
        await click("#checkWifiButton");
        check(result.textContent.includes(text) && !result.textContent.includes("82 of 86"),
          "Unexpected Wi-Fi check result for " + mode);
        check(!button.disabled && !save.disabled, "Diagnostics stayed locked after " + mode);
      }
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
      const donation = find(".topbar-actions > :last-child");
      check(donation.id === "donationButton" && donation.textContent.trim() === "Donation", "Missing rightmost Donation button");
      check(donation.href === "https://t.me/tribute/app?startapp=dOec", "Wrong Tribute link");
      check(!calls.some(({ name }) => name === "open_donation"), "Donation opened automatically");
      await click("#donationButton");
      check(calls.filter(({ name }) => name === "open_donation").length === 1, "Donation click did not open the system browser");
      check(!find("#devicesView :is([id^=audio], #senderQuickPanel)"), "Audio controls still in Devices");
      for (const address of document.querySelectorAll(".address-chip span")) {
        check(address.scrollWidth <= address.clientWidth, "Truncated IPv4 address");
      }
      await click(".address-chip");
      check(copied === "192.168.100.215:4242", "Copy did not include the preferred address and port");
      check(!find("#approvalList remote"), "Device names must be plain text");
      fits("#approvalList");
      checkTransfers();
      reachable('[data-transfer-action="open-shelf"]');
      reachable('[data-transfer-action="cancel"]');
      reachable('#addPeerForm button[type="submit"]');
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
      checkTransfers();
      check(find("#addCard").scrollHeight <= find("#addCard").clientHeight + 1, "Add device needs scrolling without pending approvals");
      await checkAudio();
      find("#settingsTab").click();
      await settle();
      await checkUniversalControl();
      await checkStartup();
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
      check(find("#windowsKeyboardSettings").hidden === (role !== "receiver"), "Windows shortcuts on the wrong platform");
      check(find("#windowsTextShortcutsSetting").hidden === (role !== "sender"), "Text shortcuts on the wrong platform");
      check(find("#windowsRussianLayoutSetting").hidden === (role !== "sender"), "Russian PC layout on the wrong platform");
      const swap = find("#swapCommandControlInput");
      check(!swap.checked, "Command swap must default off");
      const beforeSwap = [find("#copyShortcutInput").value, find("#pasteShortcutInput").value];
      await click('label[for="swapCommandControlInput"]');
      check(swap.checked && find("#clipboardShortcutSettings").hidden && find("#windowsTextShortcutsSetting").hidden, "Swap left conflicting shortcuts active");
      await click('label[for="swapCommandControlInput"]');
      check(!find("#clipboardShortcutSettings").hidden && find("#windowsTextShortcutsSetting").hidden === (role !== "sender"), "Swap did not restore shortcut controls");
      check(find("#predictMouseMovementSetting").hidden === (role !== "sender"), "Mouse prediction on the wrong platform");
      check(find("#bluetoothMouseInput").checked === (innerWidth >= 1000), "Bluetooth preference changed");
      check(find("#bluetoothMouseStatus").textContent.includes("Bluetooth connected") === (innerWidth >= 1000), "Incorrect Bluetooth status");
      await click('label[for="bluetoothMouseInput"]');
      check(find("#bluetoothKeyboardInput").checked === (innerWidth < 1000), "Bluetooth keyboard must be independent of mouse");
      check(find("#bluetoothKeyboardStatus").textContent.includes("Bluetooth connected") === (innerWidth < 1000), "Incorrect Bluetooth keyboard status");
      await click('label[for="bluetoothKeyboardInput"]');
      if (role === "sender") {
        const prediction = find("#predictMouseMovementInput");
        check(prediction.checked && !prediction.disabled, "Mouse prediction should default on");
        await click('label[for="linearMouseMovementInput"]');
        check(prediction.disabled, "Prediction should require linear movement");
        await click('label[for="linearMouseMovementInput"]');
        await click('label[for="predictMouseMovementInput"]');
        check(!prediction.checked, "Cannot disable mouse prediction");
      }
      const option = role === "receiver" ? "mirrorMediaKeys" : "windowsTextShortcuts";
      const input = find("#" + option + "Input");
      const initiallyEnabled = innerWidth >= 1000;
      check(input.checked === initiallyEnabled, "Incorrect initial " + option);
      await click('label[for="' + option + 'Input"]');
      check(input.checked !== initiallyEnabled, "Switch did not change " + option);
      if (role === "receiver") {
        reachable("#printScreenHint");
        const screenshotHint = find("#printScreenHint").textContent;
        check(screenshotHint.includes("Screenshot toolbar") && screenshotHint.includes("Clipboard") && screenshotHint.includes("Capture"), "Missing Mac Screenshot instructions");
        check(find("#printScreenHint").textContent.includes("Cmd+Backspace"), "Missing Del shortcut");
      } else {
        const hint = find("#windowsTextShortcutsSetting").textContent;
        check(hint.includes("Ctrl+A") && hint.includes("Ctrl+arrows") && hint.includes("Shift"), "Incomplete text shortcut hint");
        check(find("#windowsRussianLayoutInput").checked === !initiallyEnabled, "Incorrect initial Russian PC layout");
        await click('label[for="windowsRussianLayoutInput"]');
        check(find("#windowsRussianLayoutInput").checked === initiallyEnabled, "Russian PC layout did not change");
      }
      await click('label[for="swapCommandControlInput"]');
      await click('#settingsForm button[type="submit"]');
      const saved = calls.find(({name}) => name === "update_settings")?.args.request;
      check(saved?.[option] === !initiallyEnabled, "Setting was not saved " + option);
      check(saved?.swapCommandControl === true && swap.checked, "Command swap was not saved");
      check(saved?.clipboardShortcuts.copy === beforeSwap[0] && saved?.clipboardShortcuts.paste === beforeSwap[1], "Command swap overwrote clipboard shortcuts");
      check(saved?.linearMouseMovement && saved?.clipboardEnabled, "Other input preferences changed");
      check(saved?.predictMouseMovement === (role !== "sender"), "Prediction preference was not saved");
      check(saved?.bluetoothKeyboard === (innerWidth >= 1000), "Bluetooth keyboard preference was not saved");
      check(saved?.bluetoothMouse === (innerWidth < 1000), "Bluetooth preference was not saved");
      check(!("universalControl" in saved), "Stored a macOS system preference in the app config");
      check(input.checked !== initiallyEnabled, "Snapshot reset the saved " + option);
      if (role === "sender") {
        check(saved?.windowsRussianLayout === initiallyEnabled, "Russian PC layout was not saved");
        check(find("#windowsRussianLayoutInput").checked === initiallyEnabled, "Snapshot reset Russian PC layout");
      }
      await checkWifi();
      reachable("#saveDiagnosticsButton");
      const timings = find("#diagnosticsMetrics").textContent;
      check(timings.includes("Network jitter") === (role === "sender"), "Incorrect mouse diagnostics for this platform");
      if (role === "sender") check(timings.includes("8.1 ms") && timings.includes("256/s"), "Mouse timings missing");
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
      parent.postMessage({ width: innerWidth, height: innerHeight, issues }, "*");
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
      const harness = join(ui, "viewport.html");
      writeFileSync(harness, `<!doctype html><meta charset="utf-8"><title>pending</title>
        <script>
          addEventListener("message", event => {
            if (event.source === document.querySelector("iframe").contentWindow && Array.isArray(event.data?.issues)) {
              document.title = "result-" + btoa(JSON.stringify(event.data));
            }
          });
        </script>
        <iframe width="${width}" height="${height}" style="border:0" src="index.html"></iframe>`);
      function run() {
        const result = spawnSync(browser, [
          "--headless", "--no-first-run", "--disable-background-networking",
          ...(width === 840 ? ["--force-dark-mode"] : []),
          "--user-data-dir=" + join(directory, "profile"), "--force-device-scale-factor=1",
          `--window-size=${width + 80},${height + 200}`, "--virtual-time-budget=900", "--dump-dom", pathToFileURL(harness).href
        ], { windowsHide: true, encoding: "utf8", timeout: 30000 });
        assert.equal(result.status, 0, result.error?.message || result.stderr);
        const data = result.stdout.match(/<title>result-([a-zA-Z0-9+/=]+)<\/title>/);
        assert.ok(data, "The UI fixture did not finish");
        return JSON.parse(Buffer.from(data[1], "base64").toString());
      }
      for (const phase of phases) {
        writeFileSync(page, html.replace("<head>", `<head><script>(${fixture})("${role}", "${phase}")</script>`));
        const actual = run();
        assert.deepEqual(actual, { width, height, issues: [] }, phase || title);
      }
    } finally {
      assert.equal(dirname(realpathSync(directory)), root);
      assert.match(basename(directory), /^mac-mirror-ui-[a-zA-Z0-9]{6}$/);
      rmSync(directory, { recursive: true, force: true, maxRetries: 5 });
    }
  });
}
