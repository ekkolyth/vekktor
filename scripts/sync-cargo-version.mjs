// Copies the version changesets wrote into package.json onto the Cargo
// workspace: [workspace.package] in Cargo.toml, and every workspace member's
// entry in Cargo.lock (the [[package]] blocks with no `source`, since only
// path packages lack one). Rewriting the lock here keeps the version job free
// of a Rust toolchain.
import { readFileSync, writeFileSync } from "node:fs";

const { version } = JSON.parse(readFileSync("package.json", "utf8"));
if (!/^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/.test(version)) {
    throw new Error(`package.json version ${JSON.stringify(version)} is not semver`);
}

const eol = (text) => (text.includes("\r\n") ? "\r\n" : "\n");

const toml = readFileSync("Cargo.toml", "utf8");
const nl = eol(toml);
let inWorkspacePackage = false;
let tomlHits = 0;
const tomlOut = toml
    .split(nl)
    .map((line) => {
        if (/^\[.*\]\s*$/.test(line)) inWorkspacePackage = line.trim() === "[workspace.package]";
        if (inWorkspacePackage && /^version\s*=/.test(line)) {
            tomlHits++;
            return `version = "${version}"`;
        }
        return line;
    })
    .join(nl);
if (tomlHits !== 1) throw new Error(`expected one version in [workspace.package], found ${tomlHits}`);
writeFileSync("Cargo.toml", tomlOut);

const lock = readFileSync("Cargo.lock", "utf8");
const lnl = eol(lock);
let lockHits = 0;
const lockOut = lock
    .split(`${lnl}${lnl}`)
    .map((block) => {
        if (!block.startsWith("[[package]]") || /^source = /m.test(block)) return block;
        lockHits++;
        return block.replace(/^version = ".*"$/m, `version = "${version}"`);
    })
    .join(`${lnl}${lnl}`);
if (lockHits === 0) throw new Error("found no workspace members in Cargo.lock");
writeFileSync("Cargo.lock", lockOut);

console.log(`Cargo.toml and ${lockHits} Cargo.lock members set to ${version}`);
