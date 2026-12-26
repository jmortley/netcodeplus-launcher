// Builds the UT2004 tab's manifest from a folder of files.
//
//   node tools/ut2004-manifest.mjs <source folder> <output folder>
//
// docs/UT2004-PUBLISHING.md says what goes in the source folder. The output
// folder is what to upload: manifest.json (sign it before uploading) and the
// maps and packages under content/. Needs Node 20 or newer, nothing else.

import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import process from "node:process";

function fail(message) {
  console.error(`error: ${message}`);
  process.exit(1);
}

const [source, output] = process.argv.slice(2);
if (!source || !output) fail("usage: node tools/ut2004-manifest.mjs <source folder> <output folder>");
const configPath = path.join(source, "config.json");
if (!fs.existsSync(configPath)) fail(`${configPath} is missing`);
const config = JSON.parse(fs.readFileSync(configPath, "utf8"));
const inside = path.relative(path.resolve(source), path.resolve(output));
if (inside === "" || !(inside.startsWith("..") || path.isAbsolute(inside))) fail("the output folder can't be in the source folder");
if (!/^https:\/\/.+[^/]$/.test(config.base_url ?? "")) fail("base_url must be an https:// address without a closing slash");

const sha256 = (file) => {
  const hash = crypto.createHash("sha256");
  const fd = fs.openSync(file, "r");
  const buffer = Buffer.alloc(1 << 20);
  for (let n; (n = fs.readSync(fd, buffer)) > 0; ) hash.update(buffer.subarray(0, n));
  fs.closeSync(fd);
  return hash.digest("hex");
};

/** The game's ini files are UTF-16 with a byte order mark, or Windows-1252. */
function readIni(file) {
  const bytes = fs.readFileSync(file);
  if (bytes[0] === 0xff && bytes[1] === 0xfe) return bytes.subarray(2).toString("utf16le");
  if (bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf) return bytes.subarray(3).toString("utf8");
  return new TextDecoder("windows-1252").decode(bytes);
}

/** Every value of a preset's ini; a key given twice gets both values. */
function settingsOf(folder) {
  const settings = [];
  for (const file of ["UT2004.ini", "User.ini"]) {
    const full = path.join(folder, file);
    if (!fs.existsSync(full)) continue;
    const seen = new Map();
    let section = null;
    for (const raw of readIni(full).split(/\r?\n/)) {
      const line = raw.trim();
      if (!line || line.startsWith(";")) continue;
      const header = /^\[(.+)\]$/.exec(line);
      if (header) {
        section = header[1];
        continue;
      }
      const at = line.indexOf("=");
      if (section === null || at < 1) fail(`${full}: can't read "${line}"`);
      const key = line.slice(0, at).trim();
      const id = `${section}\n${key}`.toLowerCase();
      if (!seen.has(id)) {
        seen.set(id, { file, section, key, values: [] });
        settings.push(seen.get(id));
      }
      seen.get(id).values.push(line.slice(at + 1));
    }
  }
  if (settings.length === 0) fail(`${folder} has no UT2004.ini or User.ini with settings`);
  return settings;
}

const presets = (config.presets ?? []).map(({ id, name, description }) => ({
  id,
  name,
  description,
  settings: settingsOf(path.join(source, "presets", id)),
}));

const content = [];
const contentFolder = path.join(source, "content");
if (fs.existsSync(contentFolder)) {
  for (const entry of fs.readdirSync(contentFolder, { recursive: true, withFileTypes: true })) {
    if (!entry.isFile()) continue;
    const full = path.join(entry.parentPath ?? entry.path, entry.name);
    const relative = path.relative(contentFolder, full).split(path.sep).join("/");
    const target = path.join(output, "content", relative);
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.copyFileSync(full, target);
    content.push({
      path: relative,
      url: `${config.base_url}/content/${relative.split("/").map(encodeURIComponent).join("/")}`,
      sha256: sha256(target),
      size_bytes: fs.statSync(target).size,
    });
  }
}
content.sort((a, b) => (a.path < b.path ? -1 : 1));

const now = new Date();
const days = config.valid_days ?? 180;
const manifest = {
  schema_version: 1,
  generated_at: now.toISOString(),
  expires_at: new Date(now.getTime() + days * 86400e3).toISOString(),
  // Must grow with every publish: launchers refuse an older one.
  sequence: Math.floor(now.getTime() / 1000),
  min_launcher_version: config.min_launcher_version ?? "1.10.0",
  ...(config.stable_patch ? { stable_patch: config.stable_patch } : {}),
  ...(config.testing_patch ? { testing_patch: config.testing_patch } : {}),
  presets,
  content,
  servers: config.servers ?? [],
};
fs.mkdirSync(output, { recursive: true });
const target = path.join(output, "manifest.json");
fs.writeFileSync(target, `${JSON.stringify(manifest, null, 2)}\n`);
// They were for the manifest this one replaces.
for (const old of [`${target}.minisig`, `${target}.slhdsa`]) fs.rmSync(old, { force: true });
console.log(`${target}: ${presets.length} presets, ${content.length} files, ${manifest.servers.length} servers, valid ${days} days`);
