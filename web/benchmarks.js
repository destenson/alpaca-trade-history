// The benchmarks the account is compared against when the Benchmarks box is left at its default: each one is bought with
// the same deposits on the same days. The first one is the primary benchmark (the "vs" tile, monthly returns, beta).
// This is the only place the list is written: the page reads it from here, and the engine compiles this file in
// (engine/src/lib.rs) for runs that don't name any. Keep it one array of quoted symbols.
export const BENCHMARKS = ['SPY', 'QQQ'];
