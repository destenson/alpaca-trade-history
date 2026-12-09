// Runs the analysis engine (WebAssembly) off the page's main thread, so a rebuild never blocks scrolling.
// Each message: { id, mod (compiled WebAssembly.Module), bundleJson, optsJson, now, tz } -> { id, out } or { id, error };
// or, for the Backtesting tab (its own worker, so a replay never holds up the report): { id, mod, backtest (0: the
// forecasts, 1: their score), reqJson } -> the same.
// One engine instance is kept between runs (a new one after a failure): it keeps what it worked out from the last
// account data, so a run on the same data (switching Pricing) only redraws. (The page loads the engine once, and
// each message carries a copy of it, so the first one is kept.)
let inst = null;
self.onmessage = async ({ data: { id, mod, bundleJson, optsJson, now, tz, backtest, reqJson } }) => {
  try {
    if (!inst) inst = (await WebAssembly.instantiate(mod, {})).exports;
    const x = inst;
    const enc = new TextEncoder();
    const put = (str) => {
      const b = enc.encode(str);
      const p = x.aa_alloc(b.length);
      new Uint8Array(x.memory.buffer, p, b.length).set(b);
      return [p, b.length];
    };
    const read = (p, n) => new TextDecoder().decode(new Uint8Array(x.memory.buffer, p, n));
    if (backtest !== undefined) {
      const [rp, rl] = put(reqJson);
      try { x.aa_backtest(backtest, rp, rl); }
      catch (e) { const msg = read(x.aa_panic_ptr(), x.aa_panic_len()); inst = null; throw new Error('The backtest failed' + (msg ? `: ${msg}` : ` (${e.message})`)); }
      x.aa_free(rp, rl);
      const out = JSON.parse(read(x.aa_out_ptr(), x.aa_out_len()));
      if (out.error) throw new Error(out.error);
      self.postMessage({ id, out });
      return;
    }
    const [bp, bl] = put(bundleJson);
    const [op, ol] = put(optsJson);
    try {
      x.aa_run(bp, bl, op, ol, now, tz);
    } catch (e) {   // a panic in the engine aborts the call; it left its message behind
      const msg = read(x.aa_panic_ptr(), x.aa_panic_len());
      inst = null;
      throw new Error('The analysis engine failed' + (msg ? `: ${msg}` : ` (${e.message})`));
    }
    x.aa_free(bp, bl); x.aa_free(op, ol);
    const out = JSON.parse(read(x.aa_out_ptr(), x.aa_out_len()));
    if (out.error) throw new Error(out.error);
    self.postMessage({ id, out });
  } catch (e) {
    self.postMessage({ id, error: e.message || String(e) });
  }
};
