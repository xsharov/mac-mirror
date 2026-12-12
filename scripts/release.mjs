import { execFileSync } from "node:child_process";
import { createHash, createPublicKey, verify } from "node:crypto";
import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));
const config = JSON.parse(readFileSync(join(root, "src-tauri/tauri.conf.json"), "utf8"));
const releases = "https://github.com/xsharov/mac-mirror/releases/download/";
const lines = encoded => Buffer.from(encoded.trim(), "base64").toString("utf8").trim().split(/\r?\n/);
const decode = value => Buffer.from(value, "base64");
const keyBytes = decode(lines(config.plugins.updater.pubkey)[1]);
const publicKey = createPublicKey({
  key: Buffer.concat([Buffer.from("302a300506032b6570032100", "hex"), keyBytes.subarray(10)]),
  format: "der", type: "spki"
});

export function verifyUpdate(payload, version, encoded) {
  const [, data, comment, global] = lines(encoded);
  const bytes = decode(data);
  const signature = bytes.subarray(10);
  const trusted = comment.slice("trusted comment: ".length);
  if (!comment.startsWith("trusted comment: ") || !trusted.split("\t").includes("version:" + version)
    || bytes.toString("ascii", 0, 2) !== "ED" || !bytes.subarray(2, 10).equals(keyBytes.subarray(2, 10))
    || !verify(null, createHash("blake2b512").update(payload).digest(), publicKey, signature)
    || !verify(null, Buffer.concat([signature, Buffer.from(trusted)]), publicKey, decode(global))) {
    throw new Error("Invalid updater signature or application version");
  }
}

export function prepare(directory, windows, mac, sign) {
  if (![windows, mac].every(value => /^\d+\.\d+\.\d+$/.test(value))) throw new Error("Invalid version");
  const tag = "v" + mac;
  const targets = [
    ["windows-x86_64", windows, "Mac-Mirror-windows-x64-setup.exe"],
    ["darwin-aarch64", mac, "Mac-Mirror-macos-arm64.app.tar.gz"]
  ];
  for (const [platform, version, filename] of targets) {
    const path = join(directory, filename);
    if (sign) {
      execFileSync(process.execPath, [join(root, "node_modules/@tauri-apps/cli/tauri.js"),
        "signer", "sign", "--app-version", version, path], { stdio: ["ignore", "ignore", "inherit"] });
    }
    const signature = readFileSync(path + ".sig", "utf8").trim();
    verifyUpdate(readFileSync(path), version, signature);
    const url = releases + tag + "/" + filename;
    const manifest = join(directory, "latest-" + platform + ".json");
    if (sign) {
      const feed = { version, pub_date: new Date().toISOString(), platforms: { [platform]: { url, signature } } };
      writeFileSync(manifest, JSON.stringify(feed, null, 2) + "\n");
    }
    const feed = JSON.parse(readFileSync(manifest, "utf8"));
    const asset = feed.platforms[platform];
    if (feed.version !== version || asset.signature !== signature || asset.url !== url) {
      throw new Error("Mismatched feed for " + platform);
    }
    console.log("Verified " + platform + " " + version);
  }

  const files = readdirSync(directory).filter(name => name !== "SHA256SUMS.txt").sort();
  const expected = ["Mac-Mirror-macos-arm64.zip", ...targets.flatMap(([platform, , file]) =>
    [file, file + ".sig", "latest-" + platform + ".json"])].sort();
  if (files.join("\n") !== expected.join("\n")) throw new Error("Unexpected release assets");
  const checksums = files.map(name => createHash("sha256").update(readFileSync(join(directory, name))).digest("hex")
    + "  " + name + "\n").join("");
  const manifest = join(directory, "SHA256SUMS.txt");
  if (sign) writeFileSync(manifest, checksums);
  else if (readFileSync(manifest, "utf8") !== checksums) throw new Error("Release checksum mismatch");
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [mode, directory, windows, mac] = process.argv.slice(2);
  if (!["sign", "verify"].includes(mode)) throw new Error("Choose sign or verify");
  prepare(directory, windows, mac, mode === "sign");
}
