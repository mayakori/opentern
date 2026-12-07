"""Replay the fork's Binance fixtures in new temporary databases."""
from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile

def check(condition, description):
    if not condition:
        raise RuntimeError(description)

def verify(exe):
    here = Path(__file__).resolve().parent
    expected = json.loads((here / "expected.json").read_text(encoding="utf-8"))
    with tempfile.TemporaryDirectory(prefix="opentern-replay-") as scratch:
        root = Path(scratch)
        env = dict(os.environ, OPENTERN_HEADLESS="1", TEMP=scratch, TMP=scratch, TMPDIR=scratch)
        for name, want in sorted(expected.items()):
            data = root / name
            p = subprocess.run([str(exe), "--replay-alert-ticks", str(here / (name + ".json")), "--data-dir", str(data)],
                               cwd=root, env=env, capture_output=True, check=True, timeout=30)
            got = json.loads(p.stdout.decode("utf-8-sig"))
            with closing(sqlite3.connect((data / "opentern.db").as_uri() + "?mode=ro", uri=True)) as c:
                active = [json.loads(r[0])["active"] for r in c.execute("select json from alerts")]
                log = [json.loads(r[0]) for r in c.execute("select json from alert_log order by id")]
            check(len(log) == want["firings"] and got["firings"] == log, name + " history")
            check(active == [not bool(log)] and active == [got["active"]], name + " armed state")
            for key in ("missing_metadata", "outside_time_window"):
                check(got[key] == want[key], name + " " + key)
            if name == "incident-fresh-trade":
                d = log[0]["price_decision"]
                check((d["previous"]["price"], d["current"]["price"], log[0]["market_price"]) ==
                      (46850.91, 42256.37, 42256.37), name + " decision prices")
                check(d["previous"]["exchange_time_ms"] < d["current"]["exchange_time_ms"] and
                      d["previous"]["source"] == d["current"]["source"] == "binance_spot_agg_trade", name + " provenance")
            print(f"{name}: {len(log)} firing(s), active={active[0]}")

if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("Usage: python verify.py PATH_TO_OPENTERN")
    verify(Path(sys.argv[1]).resolve(strict=True))
