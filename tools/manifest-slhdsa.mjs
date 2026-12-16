// Create and use the launcher's second manifest key (SLH-DSA-SHA2-256s).
//
//   node tools/manifest-slhdsa.mjs keygen <name>              -> <name>.key (encrypted) + <name>.pub
//   node tools/manifest-slhdsa.mjs sign   <file> <name>.key   -> <file>.slhdsa
//   node tools/manifest-slhdsa.mjs verify <file> <name>.pub
//
// Needs Node 24.8 or newer and nothing else: the cryptography is the OpenSSL
// built into Node. The launcher checks the result with a different library
// (crates/manifest/src/slh_dsa.rs), and CONTEXT / ALGORITHM must match it.
//
// The passphrase is only ever read from the keyboard, without echo. It is never
// taken from an argument or the environment, where other programs could see it.

import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import process from "node:process";

const ALGORITHM = "slh-dsa-sha2-256s";
const CONTEXT = Buffer.from("ncp-launcher-manifest-v1");
const RAW_PUBLIC_BYTES = 64;
const MIN_PASSPHRASE = 12;

// Key file encryption: scrypt (128 MiB) into AES-256-GCM over the PKCS#8 key.
// Node's own encrypted PEM is not used because its password hashing is a fixed
// 2048 rounds of PBKDF2, which is weak if the file ever leaks.
const SCRYPT = { N: 2 ** 17, r: 8, p: 1, maxmem: 256 * 1024 * 1024 };
const KEY_HEADER = "ncp manifest slh-dsa secret key v1 (scrypt, aes-256-gcm)";

function fail(message) {
  console.error(`error: ${message}`);
  process.exit(1);
}

/** Read one line from the terminal without echoing it. */
function askHidden(prompt) {
  if (!process.stdin.isTTY) fail("run this in a terminal window: the passphrase must be typed");
  return new Promise((resolve) => {
    process.stdout.write(prompt);
    process.stdin.setRawMode(true);
    process.stdin.resume();
    process.stdin.setEncoding("utf8");
    let text = "";
    const onData = (chunk) => {
      for (const ch of chunk) {
        if (ch === "\u0003") {
          process.stdin.setRawMode(false);
          process.stdout.write("\n");
          process.exit(130);
        } else if (ch === "\r" || ch === "\n") {
          process.stdin.off("data", onData);
          process.stdin.setRawMode(false);
          process.stdin.pause();
          process.stdout.write("\n");
          resolve(text);
          return;
        } else if (ch === "\u007f" || ch === "\b") {
          text = text.slice(0, -1);
        } else if (ch >= " ") {
          text += ch;
        }
      }
    };
    process.stdin.on("data", onData);
  });
}

function rawPublic(publicKey) {
  const der = publicKey.export({ type: "spki", format: "der" });
  return der.subarray(der.length - RAW_PUBLIC_BYTES);
}

/** The inverse of rawPublic: borrow the DER prefix from a key of the same type. */
function publicFromRaw(raw) {
  const sample = crypto.generateKeyPairSync(ALGORITHM).publicKey.export({ type: "spki", format: "der" });
  const der = Buffer.concat([sample.subarray(0, sample.length - RAW_PUBLIC_BYTES), raw]);
  return crypto.createPublicKey({ key: der, type: "spki", format: "der" });
}

export function encryptKey(privateKey, passphrase) {
  const salt = crypto.randomBytes(32);
  const iv = crypto.randomBytes(12);
  const cipher = crypto.createCipheriv("aes-256-gcm", crypto.scryptSync(passphrase, salt, 32, SCRYPT), iv);
  cipher.setAAD(Buffer.from(KEY_HEADER));
  const body = Buffer.concat([cipher.update(privateKey.export({ type: "pkcs8", format: "der" })), cipher.final()]);
  return `${KEY_HEADER}\n${Buffer.concat([salt, iv, cipher.getAuthTag(), body]).toString("base64")}\n`;
}

export function decryptKey(text, passphrase) {
  const [header, encoded] = text.split(/\r?\n/);
  if (header !== KEY_HEADER || !encoded) throw new Error("this is not a manifest key file");
  const blob = Buffer.from(encoded, "base64");
  const key = crypto.scryptSync(passphrase, blob.subarray(0, 32), 32, SCRYPT);
  const decipher = crypto.createDecipheriv("aes-256-gcm", key, blob.subarray(32, 44));
  decipher.setAAD(Buffer.from(KEY_HEADER));
  decipher.setAuthTag(blob.subarray(44, 60));
  let der;
  try {
    der = Buffer.concat([decipher.update(blob.subarray(60)), decipher.final()]);
  } catch {
    throw new Error("wrong passphrase, or the key file is damaged");
  }
  return crypto.createPrivateKey({ key: der, type: "pkcs8", format: "der" });
}

export function signText(bytes, privateKey) {
  const signature = crypto.sign(null, bytes, { key: privateKey, context: CONTEXT });
  return `${ALGORITHM}\n${signature.toString("base64")}\n`;
}

export function verifyText(bytes, text, publicKey) {
  const [algorithm, encoded, ...rest] = text.split(/\r?\n/);
  if (algorithm !== ALGORITHM || !encoded || rest.some((l) => l !== "")) return false;
  return crypto.verify(null, bytes, { key: publicKey, context: CONTEXT }, Buffer.from(encoded, "base64"));
}

export function publicText(publicKey) {
  return `${rawPublic(publicKey).toString("base64")}\n`;
}

export function readPublicText(text) {
  const raw = Buffer.from(text.trim(), "base64");
  if (raw.length !== RAW_PUBLIC_BYTES) throw new Error("this is not a manifest public key file");
  return publicFromRaw(raw);
}

async function keygen(name) {
  const keyFile = `${name}.key`;
  const pubFile = `${name}.pub`;
  for (const f of [keyFile, pubFile]) if (fs.existsSync(f)) fail(`${f} already exists; not overwriting it`);
  const first = await askHidden("New passphrase (nothing is shown while you type): ");
  if (first.length < MIN_PASSPHRASE) fail(`use at least ${MIN_PASSPHRASE} characters`);
  if ((await askHidden("Same passphrase again: ")) !== first) fail("the two passphrases differ; nothing was written");

  const { publicKey, privateKey } = crypto.generateKeyPairSync(ALGORITHM);
  const keyText = encryptKey(privateKey, first);
  // Prove the pair works through the files' own formats before writing it.
  const probe = crypto.randomBytes(32);
  if (!verifyText(probe, signText(probe, decryptKey(keyText, first)), readPublicText(publicText(publicKey)))) {
    fail("self-test failed; nothing was written");
  }
  fs.writeFileSync(keyFile, keyText, { flag: "wx", mode: 0o600 });
  fs.writeFileSync(pubFile, publicText(publicKey), { flag: "wx" });
  console.log(`wrote ${path.resolve(keyFile)}   SECRET: keep it private and back it up`);
  console.log(`wrote ${path.resolve(pubFile)}   public: goes into the launcher`);
}

async function sign(file, keyFile) {
  const bytes = fs.readFileSync(file);
  const keyText = fs.readFileSync(keyFile, "utf8");
  console.log(`signing ${path.resolve(file)}`);
  console.log(`  ${bytes.length} bytes, sha256 ${crypto.createHash("sha256").update(bytes).digest("hex")}`);
  let privateKey;
  try {
    privateKey = decryptKey(keyText, await askHidden("Passphrase: "));
  } catch (e) {
    fail(e.message);
  }
  const text = signText(bytes, privateKey);
  if (!verifyText(bytes, text, crypto.createPublicKey(privateKey))) fail("the new signature does not verify; nothing was written");
  fs.writeFileSync(`${file}.slhdsa`, text);
  console.log(`wrote ${path.resolve(`${file}.slhdsa`)}`);
}

function verify(file, pubFile) {
  const good = verifyText(
    fs.readFileSync(file),
    fs.readFileSync(`${file}.slhdsa`, "utf8"),
    readPublicText(fs.readFileSync(pubFile, "utf8")),
  );
  if (!good) fail("signature does NOT verify");
  console.log("second signature verified");
}

const USAGE = `usage:
  node manifest-slhdsa.mjs keygen <name>
  node manifest-slhdsa.mjs sign <file> <name>.key
  node manifest-slhdsa.mjs verify <file> <name>.pub`;

async function main([command, a, b]) {
  if (command === "keygen" && a && !b) return keygen(a);
  if (command === "sign" && a && b) return sign(a, b);
  if (command === "verify" && a && b) return verify(a, b);
  console.error(USAGE);
  process.exit(2);
}

if (process.argv[1] && path.resolve(process.argv[1]) === import.meta.filename) {
  const [major, minor] = process.versions.node.split(".").map(Number);
  if (major < 24 || (major === 24 && minor < 8)) fail(`needs Node 24.8 or newer, this is ${process.version}`);
  main(process.argv.slice(2)).catch((e) => fail(e.message));
}
