import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";

const catalogue = new URL("../crates/warm-typescript/src/releases.json", import.meta.url);
const releases = JSON.parse(readFileSync(catalogue, "utf8"));
const [compiler, ...platforms] = process.argv.slice(2);
const release = {};

function read(archive, file) {
    return execFileSync("tar", ["-xOf", archive, "package/" + file], { maxBuffer: 256 * 1024 * 1024 });
}

function record(archive, name, files) {
    for (const file of files) {
        release[name + "/" + file] = createHash("sha256").update(read(archive, file)).digest("hex");
    }
}

const { name, version, optionalDependencies } = JSON.parse(read(compiler, "package.json"));
if (name !== "typescript") throw new Error("Expected a TypeScript release archive");
const native = Object.keys(optionalDependencies ?? {}).some(key => key.startsWith("@typescript/typescript-"));
record(compiler, name, ["package.json", "bin/tsc", "lib/tsc.js", native ? "lib/getExePath.js" : "lib/_tsc.js"]);
for (const archive of platforms) {
    const pkg = JSON.parse(read(archive, "package.json"));
    if (!native || !pkg.name.startsWith("@typescript/typescript-") || optionalDependencies[pkg.name] !== pkg.version) {
        throw new Error("Unexpected platform package " + archive);
    }
    record(archive, pkg.name, ["package.json", "lib/tsc"]);
}
if (native && !platforms.length) throw new Error("Expected platform archives for the native compiler");
for (const file of Object.keys(releases[version] ?? {})) {
    if (release[file] !== releases[version][file]) throw new Error("Missing or changed file " + file);
}
releases[version] = Object.fromEntries(Object.entries(release).sort());
writeFileSync(catalogue, JSON.stringify(Object.fromEntries(Object.entries(releases).sort()), null, 2) + "\n");
