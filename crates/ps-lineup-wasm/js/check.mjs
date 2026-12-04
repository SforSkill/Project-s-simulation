// Runs the real .wasm on the requests of the native reference and compares
// the answers byte for byte (same engine, same results). Only `elapsed_ms`
// may differ: there is no clock in wasm32-unknown-unknown (always 0).
//
//   node crates/ps-lineup-wasm/js/check.mjs <ps_lineup_wasm.wasm> <content dir> <reference.json>
//
// reference.json: output of `cargo run --release -p ps-lineup-wasm --example reference`.

import { readFile, readdir } from "node:fs/promises";
import { join } from "node:path";
import { loadLineupEngine } from "./ps-lineup.mjs";

const [wasmPath, contentDir, refPath] = process.argv.slice(2);
if (!refPath) {
  console.error("usage: check.mjs <wasm> <content dir> <reference.json>");
  process.exit(2);
}

const ref = JSON.parse(await readFile(refPath, "utf8"));
const cfg = (name) => readFile(join(contentDir, "configs", name), "utf8");
const mapFiles = (await readdir(join(contentDir, "maps"))).filter((f) => f.endsWith(".ron")).sort();
const maps = [];
for (const f of mapFiles) {
  maps.push([f, await readFile(join(contentDir, "maps", f), "utf8")]);
}

const engine = await loadLineupEngine(await readFile(wasmPath));
const init = engine.init({
  weapons: await cfg("weapons.toml"),
  materials: await cfg("materials.toml"),
  movement: await cfg("movement.toml"),
  rules: await cfg("rules.toml"),
  maps,
  map: ref.map,
});

let failures = 0;
const same = (label, a, b) => {
  if (a === b) {
    console.log(`ok   ${label}`);
  } else {
    failures += 1;
    console.log(`FAIL ${label}\n  wasm:   ${a.slice(0, 300)}\n  native: ${b.slice(0, 300)}`);
  }
};

// Key order differs between serde_json::Value (sorted) and JS: sort keys.
const canonical = (v) =>
  Array.isArray(v)
    ? v.map(canonical)
    : v && typeof v === "object"
      ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canonical(v[k])]))
      : v;
same("init (fingerprint and hashes)", JSON.stringify(canonical(init)), JSON.stringify(canonical(ref.init)));
const noClock = (text) => text.replace(/"elapsed_ms":\d+/g, "\"elapsed_ms\":0");
for (const c of ref.cases) {
  const t0 = performance.now();
  const out = engine.callRaw(c.op, c.input);
  const ms = (performance.now() - t0).toFixed(0);
  same(`op ${c.op} (${ms} ms, ${out.length} bytes)`, noClock(out), noClock(c.output));
}

// Errors come back as exceptions, not as crashes.
try {
  engine.callRaw(1, "{not json");
  failures += 1;
  console.log("FAIL invalid JSON accepted");
} catch (e) {
  console.log(`ok   invalid JSON refused: ${e.message.slice(0, 60)}`);
}

process.exit(failures === 0 ? 0 : 1);
