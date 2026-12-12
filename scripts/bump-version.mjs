import { readFileSync, writeFileSync } from "node:fs";

const root = new URL("../", import.meta.url);
const read = (path) => readFileSync(new URL(path, root), "utf8");
const packageSource = read("package.json");
const packageData = JSON.parse(packageSource);
const currentVersion = packageData.version;
const match = /^(\d+)\.(\d+)\.(\d+)$/.exec(currentVersion);

if (!match) {
    throw new Error(`Expected a major.minor.patch version, got ${currentVersion}`);
}

const nextVersion = process.argv[2] ?? `${match[1]}.${match[2]}.${BigInt(match[3]) + 1n}`;
const components = nextVersion.split(".");
const difference = components.findIndex((part, index) => part !== match[index + 1]);
if (components.length !== 3 || components.some(part => !/^(0|[1-9]\d*)$/.test(part))
  || difference < 0 || BigInt(components[difference]) <= BigInt(match[difference + 1])) {
    throw new Error(`Build version must increase from ${currentVersion} to a valid version`);
}
const updates = new Map();

function updateJson(path, source, versionPaths) {
    const data = JSON.parse(source);
    for (const keys of versionPaths) {
        const parent = keys.slice(0, -1).reduce((value, key) => value[key], data);
        const key = keys[keys.length - 1];
        if (parent[key] !== currentVersion) {
            throw new Error(`Version mismatch in ${path}: ${parent[key]} != ${currentVersion}`);
        }
        parent[key] = nextVersion;
    }
    const newline = source.includes("\r\n") ? "\r\n" : "\n";
    updates.set(path, `${JSON.stringify(data, null, 2)}\n`.replaceAll("\n", newline));
}

function updateToml(path, pattern) {
    const source = read(path);
    const found = pattern.exec(source);
    if (!found || found[2] !== currentVersion) {
        throw new Error(`Missing or mismatched application version in ${path}`);
    }
    updates.set(path, source.replace(pattern, (_, prefix) => `${prefix}${nextVersion}`));
}

updateJson("package.json", packageSource, [["version"]]);
updateJson("package-lock.json", read("package-lock.json"), [["version"], ["packages", "", "version"]]);
updateJson("src-tauri/tauri.conf.json", read("src-tauri/tauri.conf.json"), [["version"]]);
updateToml("src-tauri/Cargo.toml", /(\[package\][\s\S]*?\bversion\s*=\s*")([^"]+)/);
updateToml("Cargo.lock", /(\[\[package\]\]\s+name = "mac-mirror"\s+version = ")([^"]+)/);

for (const [path, source] of updates) {
    writeFileSync(new URL(path, root), source);
}

console.log(`Build version: ${currentVersion} -> ${nextVersion}`);
