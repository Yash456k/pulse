// A resource name can survive in the executable even if Cargo embedded a
// truncated stream. Check the actual release file, not just the test build.
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";
import { brotliDecompressSync } from "node:zlib";

const [exePath, dist] = process.argv.slice(2);
const exe = readFileSync(exePath);
const deps = readFileSync(exePath.replace(/\.exe$/, ".d"), "utf8").split("\n")[0];
const assets = deps.split(/(?<!\\)\s+/)
  .filter(file => file.includes("/tauri-codegen-assets/"))
  .map(file => readFileSync(file.replaceAll("\\ ", " ")));
if (!assets.length) throw Error("No embedded resources listed in the Windows build dependencies");

const embedded = assets.filter(asset => asset.length && exe.includes(asset))
  .map(asset => brotliDecompressSync(asset));
// With CSP enabled Tauri parses and serializes the HTML before compression.
// Compare the complete page, allowing only the serializer's spelling of
// the doctype, void tags, boolean attributes and inter-tag whitespace.
function canonicalPage(bytes) {
  return bytes.toString("utf8")
    .replace(/^<!doctype html>/i, "<!doctype html>")
    .replace(/(<meta [^<>]+?)\s*\/>/g, "$1>")
    .replace(/ crossorigin=""/g, " crossorigin")
    .replace(/>\s+</g, "><")
    .trim();
}

for (const name of readdirSync(dist, { recursive: true })) {
  const path = join(dist, name);
  if (!statSync(path).isFile()) continue;
  const source = readFileSync(path);
  const matches = name === "index.html"
    ? embedded.some(asset => asset[0] === 60 && canonicalPage(asset) === canonicalPage(source))
    : embedded.some(asset => asset.equals(source));
  if (!source.length || !matches) {
    throw Error(`Missing or corrupt embedded content for ${name} in the release executable`);
  }
}
console.log("PASS: release executable contains the complete compressed content of every frontend asset");
