// Loader of the lineup engine compiled to WebAssembly (ps-lineup-wasm).
// No dependency: works in browsers (module or worker) and in Node.
//
//   import { loadLineupEngine } from "./ps-lineup.mjs";
//   const engine = await loadLineupEngine(await (await fetch("ps_lineup_wasm.wasm")).arrayBuffer());
//   engine.init({ weapons, materials, movement, rules, maps: [["ps_citadel.ron", ron]], map: "ps_citadel" });
//   const result = engine.search(request); // SearchRequest JSON, see docs/lineup-engine.md
//
// A search blocks the thread it runs on: run it in a Web Worker on a page.

export const Op = Object.freeze({ Init: 0, Simulate: 1, Search: 2, Record: 3, Revalidate: 4, Floor: 5 });

export async function loadLineupEngine(bytes) {
  const { instance } = await WebAssembly.instantiate(bytes, {});
  const x = instance.exports;
  const enc = new TextEncoder();
  const dec = new TextDecoder();

  // Raw call: JSON text in, JSON text out. Throws on an engine error.
  function callRaw(op, text) {
    const input = enc.encode(text);
    const ptr = x.ps_buffer(input.length);
    if (ptr === 0) {
      throw new Error(`requête trop grande (${input.length} octets)`);
    }
    // The memory may have grown: take a fresh view after every allocation.
    new Uint8Array(x.memory.buffer, ptr, input.length).set(input);
    const code = x.ps_call(op);
    const out = dec.decode(new Uint8Array(x.memory.buffer, x.ps_output_ptr(), x.ps_output_len()));
    if (code !== 0) {
      throw new Error(JSON.parse(out).error);
    }
    return out;
  }

  const call = (op, value) => JSON.parse(callRaw(op, JSON.stringify(value)));

  return {
    callRaw,
    init: (request) => call(Op.Init, request),
    simulate: (spec) => call(Op.Simulate, spec),
    search: (request) => call(Op.Search, request),
    record: (target, solution) => call(Op.Record, { target, solution }),
    revalidate: (record) => call(Op.Revalidate, record),
    floor: (x, z, fromY) => call(Op.Floor, { x, z, from_y: fromY ?? null }),
  };
}
