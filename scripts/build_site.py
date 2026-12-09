"""Assemble the static GitHub Pages site into ./site (or the directory given as argv[1]).

site/
  index.html, app.js, style.css,     <- web/ (index.html references app.js / style.css with ?v=<build>, and every
  strategies.js, engine-worker.js,      script's imports of the others carry ?v=<build>)
  hours.js, data.js, stream.js, payoff.js,
  benchmarks.js
  engine-<build>.wasm                <- the Rust analysis engine (engine/), compiled to WebAssembly
  manifest.json                      <- {"engine": "<wasm filename>", "build": "<build>"}
  active.json                        <- the most active options underlyings on Cboe's equity options exchanges, for the
                                        Strategy explorer's Active list (best effort: when Cboe can't be reached, the copy
                                        already deployed at the same place is kept; left out when there is none)

<build> is a hash of everything deployed, so every deployment has new file names: browsers can't serve a
stale cached copy, and the running page can tell (via manifest.json) that a newer version is live.

Needs a Rust toolchain with the wasm32-unknown-unknown target (``rustup target add wasm32-unknown-unknown``).
"""
import hashlib
import json
import os
import shutil
import time
import subprocess
import sys
import urllib.request
from collections import Counter
from pathlib import Path

root = Path(__file__).resolve().parents[1]
out = Path(sys.argv[1] if len(sys.argv) > 1 else root / "site").resolve()
engine = root / "engine"
subprocess.run(["cargo", "build", "--release", "--lib", "--target", "wasm32-unknown-unknown"], cwd=engine, check=True)
wasm = engine / "target" / "wasm32-unknown-unknown" / "release" / "alpaca_engine.wasm"

if out.exists():
    shutil.rmtree(out)
shutil.copytree(root / "web", out)


def most_active():
    """The underlyings of Cboe's most active option contracts (top 100 calls and 100 puts on each of its BZX, C2 and
    EDGX options exchanges, which list stock and ETF options; its C1 exchange lists index options only), ranked by
    their summed volume. Returns None when Cboe can't be reached: the site deploys without the list."""
    vol, date = Counter(), None
    try:
        for mkt in ("opt", "ctwo", "exo"):
            req = urllib.request.Request(f"https://www-api.cboe.com/us/options/market_statistics/most_active/data/?mkt={mkt}&limit=100",
                                         headers={"User-Agent": "Mozilla/5.0", "Accept": "application/json"})
            for attempt in range(3):  # Cboe's site sometimes fails for a moment (e.g. HTTP 521): try again before giving up
                try:
                    with urllib.request.urlopen(req, timeout=30) as r:
                        d = json.load(r)
                    break
                except Exception:  # noqa: BLE001
                    if attempt == 2:
                        raise
                    time.sleep(5 * (attempt + 1))
            date = max(date or "", d.get("dt") or "")
            for c in d.get("categories", []):
                for side in ("calls", "puts"):
                    for row in c.get(side, []):
                        if isinstance(row.get("symbol"), str) and isinstance(row.get("volume"), (int, float)):
                            vol[row["symbol"]] += int(row["volume"])
    except Exception as e:  # noqa: BLE001 - any failure just leaves the list out
        print(f"most active options: not included ({e})")
        return None
    if not vol:
        return None
    return {"date": date, "symbols": [{"symbol": s, "volume": v} for s, v in vol.most_common()]}


def deployed_active():
    """The active.json the live site serves at this build's place (the root, or /dev/ for the dev build), or None."""
    repo = os.environ.get("GITHUB_REPOSITORY", "")
    if "/" not in repo:
        return None
    owner, name = repo.split("/", 1)
    url = f"https://{owner.lower()}.github.io/{name}/{'dev/' if out.name == 'dev' else ''}active.json"
    try:
        with urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": "Mozilla/5.0"}), timeout=30) as r:
            d = json.load(r)
    except Exception as e:  # noqa: BLE001
        print(f"most active options: no deployed copy to keep ({e})")
        return None
    if not (isinstance(d, dict) and isinstance(d.get("symbols"), list) and d["symbols"]):
        return None
    print(f"most active options: keeping the deployed copy from {d.get('date') or 'an earlier deployment'}")
    return d


active = most_active() or deployed_active()
if active:
    (out / "active.json").write_text(json.dumps(active))
h = hashlib.sha256()
for f in sorted([p for p in out.rglob("*") if p.is_file()] + [wasm]):
    h.update(f.name.encode())
    h.update(f.read_bytes())
build = h.hexdigest()[:12]
name = f"engine-{build}.wasm"
built_at = int(time.time())       # when this build was made: a page only moves to a newer one
shutil.copy(wasm, out / name)
index = out / "index.html"
html = index.read_text()
for asset in ("app.js", "style.css"):
    if f'"{asset}"' not in html:
        sys.exit(f"index.html no longer references {asset}")
    html = html.replace(f'"{asset}"', f'"{asset}?v={build}&t={built_at}"' if asset == "app.js" else f'"{asset}?v={build}"')
index.write_text(html)
app = out / "app.js"
js = app.read_text()
if "'./strategies.js'" not in js:
    sys.exit("app.js no longer imports ./strategies.js")
if "'./engine-worker.js'" not in js:
    sys.exit("app.js no longer loads ./engine-worker.js")
if "'./payoff.js'" not in (out / "strategies.js").read_text():
    sys.exit("strategies.js no longer imports ./payoff.js")
# every page script's imports of the other scripts carry the build, so a module imported from several scripts
# (hours.js, data.js) is still loaded once, with one shared state
mods = sorted(p.name for p in out.glob("*.js"))
for f in mods:
    src = (out / f).read_text()
    for m in mods:
        src = src.replace(f"'./{m}'", f"'./{m}?v={build}'")
    (out / f).write_text(src)
(out / "manifest.json").write_text(json.dumps({"engine": name, "build": build, "time": built_at}))
(out / ".nojekyll").write_text("")
print(f"site built in {out}: build {build}, {name} ({(out / name).stat().st_size / 1e6:.1f} MB)")
