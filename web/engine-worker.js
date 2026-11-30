// Runs the analysis engine (WebAssembly) off the page's main thread, so a rebuild never blocks scrolling.
// Each message: { id, mod (compiled WebAssembly.Module), bundleJson, optsJson, now, tz } -> { id, out } or { id, error }.
self.onmessage = async ({ data: { id, mod, bundleJson, optsJson, now, tz } }) => {
  try {
    const { exports: x } = await WebAssembly.instantiate(mod, {});   // a fresh instance (and heap) per run
    const enc = new TextEncoder();
    const put = (str) => {
      const b = enc.encode(str);
      const p = x.aa_alloc(b.length);
      new Uint8Array(x.memory.buffer, p, b.length).set(b);
      return [p, b.length];
    };
    const read = (p, n) => new TextDecoder().decode(new Uint8Array(x.memory.buffer, p, n));
    const [bp, bl] = put(bundleJson);
    const [op, ol] = put(optsJson);
    try {
      x.aa_run(bp, bl, op, ol, now, tz);
    } catch (e) {   // a panic in the engine aborts the call; it left its message behind
      const msg = read(x.aa_panic_ptr(), x.aa_panic_len());
      throw new Error('The analysis engine failed' + (msg ? `: ${msg}` : ` (${e.message})`));
    }
    const out = JSON.parse(read(x.aa_out_ptr(), x.aa_out_len()));
    if (out.error) throw new Error(out.error);
    self.postMessage({ id, out });
  } catch (e) {
    self.postMessage({ id, error: e.message || String(e) });
  }
};
