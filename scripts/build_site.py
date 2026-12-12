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
  factors.json                       <- Fama and French's daily 3- and 5-factor returns from Kenneth French's data
                                        library, for the header's Model at 3-factor and 5-factor (best effort, the same
                                        way as active.json)
  indices.json                       <- the latest daily close of each index Alpaca lists options on (SPX, XSP, VIX, DJX),
                                        from Yahoo Finance's chart API, shown in the Strategy explorer beside the price
                                        their options imply (best effort, the same way as active.json)

<build> is a hash of everything deployed, so every deployment has new file names: browsers can't serve a
stale cached copy, and the running page can tell (via manifest.json) that a newer version is live.

Needs a Rust toolchain with the wasm32-unknown-unknown target (``rustup target add wasm32-unknown-unknown``).
"""
import hashlib
import io
import json
import os
import shutil
import time
import subprocess
import sys
import urllib.parse
import urllib.request
import zipfile
from collections import Counter
from datetime import datetime
from pathlib import Path
from zoneinfo import ZoneInfo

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


def deployed(file, what, ok):
    """The ``file`` the live site serves at this build's place (the root, or /dev/ for the dev build) when ``ok`` accepts
    it, or None."""
    repo = os.environ.get("GITHUB_REPOSITORY", "")
    if "/" not in repo:
        return None
    owner, name = repo.split("/", 1)
    url = f"https://{owner.lower()}.github.io/{name}/{'dev/' if out.name == 'dev' else ''}{file}"
    try:
        with urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": "Mozilla/5.0"}), timeout=30) as r:
            d = json.load(r)
    except Exception as e:  # noqa: BLE001
        print(f"{what}: no deployed copy to keep ({e})")
        return None
    if not (isinstance(d, dict) and ok(d)):
        return None
    print(f"{what}: keeping the deployed copy from {d.get('date') or 'an earlier deployment'}")
    return d


active = most_active() or deployed("active.json", "most active options", lambda d: isinstance(d.get("symbols"), list) and d["symbols"])
if active:
    (out / "active.json").write_text(json.dumps(active))

FF_URL = "https://mba.tuck.dartmouth.edu/pages/faculty/ken.french/ftp/{}_CSV.zip"
FF_DAYS = 1000  # about four years of trading days: the stocks' daily betas take the last 500 calendar days


def ff_daily(name, cols):
    """One of Kenneth French's daily factor files: the last FF_DAYS rows as [date, the factors..., risk-free], simple
    returns as fractions (the file's are percents)."""
    req = urllib.request.Request(FF_URL.format(name), headers={"User-Agent": "Mozilla/5.0"})
    for attempt in range(3):
        try:
            with urllib.request.urlopen(req, timeout=60) as r:
                raw = r.read()
            break
        except Exception:  # noqa: BLE001
            if attempt == 2:
                raise
            time.sleep(5 * (attempt + 1))
    with zipfile.ZipFile(io.BytesIO(raw)) as z:
        text = z.read(z.namelist()[0]).decode("latin-1")
    rows = []
    for line in text.splitlines():
        parts = [p.strip() for p in line.split(",")]
        if len(parts) != cols + 1 or not (len(parts[0]) == 8 and parts[0].isdigit()):
            continue
        d = parts[0]
        rows.append([f"{d[:4]}-{d[4:6]}-{d[6:]}"] + [round(float(x) / 100, 6) for x in parts[1:]])
    if not rows:
        raise ValueError(f"no rows in {name}")
    return rows[-FF_DAYS:]


def fama_french():
    """The published daily 3- and 5-factor returns ({date: their last day, ff3, ff5}), or None when the library can't
    be reached: the deployed copy is kept then."""
    try:
        ff3 = ff_daily("F-F_Research_Data_Factors_daily", 4)
        ff5 = ff_daily("F-F_Research_Data_5_Factors_2x3_daily", 6)
    except Exception as e:  # noqa: BLE001 - any failure just leaves the file out
        print(f"Fama-French factors: not included ({e})")
        return None
    return {"date": min(ff3[-1][0], ff5[-1][0]), "ff3": ff3, "ff5": ff5}


factors = fama_french() or deployed("factors.json", "Fama-French factors", lambda d: isinstance(d.get("ff3"), list) and d["ff3"])
if factors:
    (out / "factors.json").write_text(json.dumps(factors, separators=(",", ":")))

# The indexes Alpaca lists options on, by their symbol on Yahoo Finance's chart API
INDEXES = {"SPX": "^SPX", "XSP": "^XSP", "VIX": "^VIX", "DJX": "^DJX"}


def index_closes():
    """Each index's latest daily close from Yahoo Finance's chart API: Alpaca has no price for an index, and the
    explorer shows this next to the price its options imply. {"date", "closes": {symbol: {"date", "close"}}}, or
    None when Yahoo can't be reached; an index it doesn't answer for is left out."""
    closes = {}
    for sym, ysym in INDEXES.items():
        url = f"https://query1.finance.yahoo.com/v8/finance/chart/{urllib.parse.quote(ysym)}?range=10d&interval=1d"
        try:
            with urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": "Mozilla/5.0"}), timeout=30) as r:
                res = json.load(r)["chart"]["result"][0]
            tz = ZoneInfo(res["meta"].get("exchangeTimezoneName") or "America/New_York")
            # the latest day with a close (the day itself in the exchange's own time zone)
            rows = [(t, c) for t, c in zip(res["timestamp"], res["indicators"]["quote"][0]["close"]) if isinstance(c, (int, float)) and c > 0]
            t, c = rows[-1]
            closes[sym] = {"date": datetime.fromtimestamp(t, tz).date().isoformat(), "close": round(c, 2)}
        except Exception as e:  # noqa: BLE001 - that index is just left out
            print(f"index close {sym}: not included ({e})")
    if not closes:
        return None
    return {"date": max(x["date"] for x in closes.values()), "closes": closes}


indexes = index_closes() or deployed("indices.json", "index closes", lambda d: isinstance(d.get("closes"), dict) and d["closes"])
if indexes:
    (out / "indices.json").write_text(json.dumps(indexes))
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
