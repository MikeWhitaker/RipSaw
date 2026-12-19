#!/usr/bin/env python3
"""Stock ripgrep reference timings (dev-only, external baseline).

riprgrep is never a runtime dependency of UltimateSearch; these numbers are a
reference baseline only. The file-list (`-l`) and file-count (`--count-matches`)
semantics differ from the engine, so they are labelled accordingly.

Example:
  python scripts/perf_rg.py --rg C:\\path\\rg.exe \
      --corpus C:\\Users\\you\\AppData\\Local\\Temp\\us_perf_corpus \
      --out C:\\Users\\you\\AppData\\Local\\Temp\\us_perf_rg
"""

from __future__ import annotations

import argparse
import json
import statistics
import subprocess
import time
from pathlib import Path

RARE = "RARE_NEEDLE_7f3a"
NOMATCH = "ZZZ_NOT_PRESENT_9417"
COMMON = "needle"
REGEX = r"RARE_NEEDLE_[0-9a-f]{4}"


def stats(values):
    return {
        "n": len(values),
        "mean_s": statistics.fmean(values),
        "median_s": statistics.median(values),
        "stdev_s": statistics.stdev(values) if len(values) > 1 else 0.0,
        "min_s": min(values),
        "max_s": max(values),
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--rg", required=True)
    parser.add_argument("--corpus", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--trials", type=int, default=5)
    args = parser.parse_args()
    rg = args.rg
    main = Path(args.corpus).resolve() / "main"
    out = Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=True)

    version = subprocess.run([rg, "--version"], capture_output=True, text=True).stdout

    scenarios = [
        ("rg-files-default", ["--files", str(main)], "walk/file listing"),
        ("rg-files-threads1", ["--files", "--threads", "1", str(main)], "walk/file listing, single thread"),
        ("rg-literal-rare-default", ["-F", "-l", RARE, str(main)], "file list (-l)"),
        ("rg-literal-rare-threads1", ["-F", "-l", "--threads", "1", RARE, str(main)], "file list (-l), single thread"),
        ("rg-literal-nomatch-default", ["-F", "-l", NOMATCH, str(main)], "file list (-l), no matches"),
        ("rg-literal-dense-default", ["-F", "-l", COMMON, str(main)], "file list (-l), dense matches"),
        ("rg-literal-dense-count", ["-F", "--count-matches", COMMON, str(main)], "all match counts per file"),
        ("rg-regex-rare-default", ["-e", REGEX, "-l", str(main)], "file list (-l), regex"),
    ]
    results = []
    for name, command, semantics in scenarios:
        print(f"running {name} ...", flush=True)
        # One warm-up pass, discarded.
        base = [rg, "--no-config", "--no-messages", "--color", "never", "--no-require-git", *command]
        subprocess.run(base, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=300)
        times = []
        for _ in range(args.trials):
            start = time.perf_counter()
            proc = subprocess.run(
                base,
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=300,
            )
            elapsed = time.perf_counter() - start
            if proc.returncode not in (0, 1):
                raise RuntimeError(f"{name} failed with {proc.returncode}")
            times.append(elapsed)
        # Count output once.
        captured = subprocess.run(
            base,
            capture_output=True, text=True, timeout=300,
        )
        lines = [line for line in captured.stdout.splitlines() if line]
        result = {
            "name": name,
            "command": base,
            "semantics": semantics,
            "output_lines": len(lines),
            "timings_s": times,
            "stats": stats(times),
        }
        results.append(result)
        (out / "rg_results.json").write_text(
            json.dumps({"rg_version": version, "results": results}, indent=2),
            encoding="utf-8",
        )
        print(f"  mean={result['stats']['mean_s']*1000:.1f}ms lines={len(lines)}", flush=True)
    (out / "rg_results.json").write_text(
        json.dumps({"rg_version": version, "results": results}, indent=2),
        encoding="utf-8",
    )
    print(f"wrote {out / 'rg_results.json'}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
