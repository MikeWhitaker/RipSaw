#!/usr/bin/env python3
"""Run and aggregate the rg_search_core performance suite.

This is dev-only tooling. It launches the release `perf_bench` example once per
process, classifies trial 0 as a cold per-file-cache pass and later trials as
warm-cache passes, and writes raw samples plus mean/median/stdev/min/max.

Example:
  python scripts/perf_suite.py \
    --corpus C:\\Users\\you\\AppData\\Local\\Temp\\us_perf_corpus \
    --bench target\\release\\examples\\perf_bench.exe \
    --out C:\\Users\\you\\AppData\\Local\\Temp\\us_perf_results
"""

from __future__ import annotations

import argparse
import json
import math
import statistics
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

RARE = "RARE_NEEDLE_7f3a"
COMMON = "needle"
NOMATCH = "ZZZ_NOT_PRESENT_9417"


def base_args(corpus: Path, **extra: Any) -> list[str]:
    args = [
        "--root", str(corpus / "main"),
        "--mode", "literal",
        "--case", "sensitive",
        "--context", "0",
        "--trials", "4",
        "--use-cache", "true",
        "--cache", "50000",
        "--retain", "true",
    ]
    for key, value in extra.items():
        key = {
            "include_globs": "include",
            "exclude_globs": "exclude",
        }.get(key, key.replace("_", "-"))
        if isinstance(value, bool):
            args += [f"--{key}", "true" if value else "false"]
        elif value is not None:
            args += [f"--{key}", str(value)]
    return args


def patho_args(corpus: Path, **extra: Any) -> list[str]:
    args = [
        "--mode", "literal",
        "--case", "sensitive",
        "--context", "0",
        "--trials", "4",
        "--use-cache", "true",
        "--cache", "50000",
        "--retain", "true",
    ]
    for key, value in extra.items():
        key = {
            "include_globs": "include",
            "exclude_globs": "exclude",
        }.get(key, key.replace("_", "-"))
        if isinstance(value, bool):
            args += [f"--{key}", "true" if value else "false"]
        elif value is not None:
            args += [f"--{key}", str(value)]
    return args


def scenarios(corpus: Path) -> list[dict[str, Any]]:
    main = corpus / "main"
    patho = corpus / "patho"
    s: list[dict[str, Any]] = []

    def add(name, command, args, processes=3, trials=4, cache_aware=True,
            category="main", notes=""):
        s.append({
            "name": name, "command": command, "args": args,
            "processes": processes, "trials": trials,
            "cache_aware": cache_aware, "category": category, "notes": notes,
        })

    # Main corpus, realistic queries.
    add("literal-rare", "search",
        base_args(corpus, pattern=RARE, context=0), processes=5, trials=4,
        notes="100 matching files, one hit each; cold and warm cache")
    add("literal-nomatch", "search",
        base_args(corpus, pattern=NOMATCH, context=0), processes=5, trials=4,
        notes="full traversal, zero callbacks")
    add("literal-dense-ctx0", "search",
        base_args(corpus, pattern=COMMON, context=0), processes=5, trials=4,
        notes="10 hits/file, ~103.5k hits, no context")
    add("literal-dense-ctx2", "search",
        base_args(corpus, pattern=COMMON, context=2), processes=3, trials=4,
        notes="~517k result lines at default UI context")
    add("literal-dense-ctx10", "search",
        base_args(corpus, pattern=COMMON, context=10), processes=2, trials=3,
        notes="~2.1M result lines; context blocks merge")
    add("regex-rare", "search",
        base_args(corpus, pattern=r"RARE_NEEDLE_[0-9a-f]{4}", mode="regex"), processes=5, trials=4)
    add("fuzzy-rare", "search",
        base_args(corpus, pattern="RARENEEDLE", mode="fuzzy"), processes=5, trials=4)
    add("fuzzy-dense", "search",
        base_args(corpus, pattern="needle", mode="fuzzy"), processes=2, trials=3)
    add("include-rs", "search",
        base_args(corpus, pattern=RARE, include_globs="*.rs"), processes=3, trials=4)
    add("exclude-node_modules", "search",
        base_args(corpus, pattern=COMMON, exclude_globs="node_modules"), processes=3, trials=4)
    add("hidden-off-token", "search",
        base_args(corpus, pattern="NEEDLE_HIDDEN"), processes=3, trials=4)
    add("hidden-on-token", "search",
        base_args(corpus, pattern="NEEDLE_HIDDEN", hidden=True), processes=3, trials=4)
    add("gitignore-on-token", "search",
        base_args(corpus, pattern="NEEDLE_GITIGNORED"), processes=3, trials=4)
    add("gitignore-off-token", "search",
        base_args(corpus, pattern="NEEDLE_GITIGNORED", gitignore=False), processes=3, trials=4)
    add("cache4096-rare", "search",
        base_args(corpus, pattern=RARE, cache=4096), processes=3, trials=4,
        notes="plugin-size cache on a 10.5k-file tree")
    add("nocache-rare", "search",
        base_args(corpus, pattern=RARE, use_cache=False), processes=3, trials=3,
        cache_aware=False, notes="per-file cache disabled; every pass is a scan")
    add("nocache-nomatch", "search",
        base_args(corpus, pattern=NOMATCH, use_cache=False), processes=3, trials=3,
        cache_aware=False)

    # Walk / scan decomposition.
    add("walk-main-sorted", "walk",
        ["--root", str(main), "--trials", "5", "--sort", "true"], processes=1, trials=5,
        cache_aware=False, category="decomposition")
    add("walk-main-unsorted", "walk",
        ["--root", str(main), "--trials", "5", "--sort", "false"], processes=1, trials=5,
        cache_aware=False, category="decomposition")
    add("files-only-rare", "files",
        ["--root", str(main), "--pattern", RARE, "--mode", "literal", "--case", "sensitive",
         "--context", "0", "--trials", "5"], processes=1, trials=5,
        cache_aware=False, category="decomposition")
    add("files-only-dense", "files",
        ["--root", str(main), "--pattern", COMMON, "--mode", "literal", "--case", "sensitive",
         "--context", "0", "--trials", "5"], processes=1, trials=5,
        cache_aware=False, category="decomposition")
    add("parallel-nocache-rare", "parallel",
        ["--root", str(main), "--pattern", RARE, "--mode", "literal", "--case", "sensitive",
         "--context", "0", "--trials", "5", "--use-cache", "false", "--threads", "16"],
        processes=1, trials=5, cache_aware=False, category="prototype",
        notes="parallel walker ceiling probe, no sort/filters/cache")
    add("parallel-nocache-dense", "parallel",
        ["--root", str(main), "--pattern", COMMON, "--mode", "literal", "--case", "sensitive",
         "--context", "0", "--trials", "5", "--use-cache", "false", "--threads", "16"],
        processes=1, trials=5, cache_aware=False, category="prototype")
    add("parallel-cache-rare", "parallel",
        ["--root", str(main), "--pattern", RARE, "--mode", "literal", "--case", "sensitive",
         "--context", "0", "--trials", "4", "--use-cache", "true", "--cache", "50000",
         "--threads", "16"], processes=1, trials=4, cache_aware=True, category="prototype")
    add("key-microbench", "key",
        ["--root", str(main), "--pattern", RARE, "--mode", "literal", "--case", "sensitive",
         "--context", "0", "--trials", "3", "--cache", "50000"], processes=1, trials=3,
        cache_aware=False, category="decomposition")

    # Pathological fixtures.
    add("many-small", "search",
        patho_args(corpus, root=patho / "many_small", pattern=COMMON), processes=3, trials=4,
        category="pathological")
    add("deep-tree", "search",
        patho_args(corpus, root=patho / "deep", pattern=COMMON), processes=3, trials=4,
        category="pathological")
    add("binary-excluded", "search",
        patho_args(corpus, root=patho / "binary", pattern="NEEDLE_BINARY"), processes=3, trials=4,
        category="pathological")
    add("utf16", "search",
        patho_args(corpus, root=patho / "utf16", pattern=COMMON), processes=3, trials=4,
        category="pathological")
    add("long-lines", "search",
        patho_args(corpus, root=patho / "longlines", pattern="NEEDLE_IN_LONG_LINE"), processes=2, trials=3,
        category="pathological")
    add("dense-4mb", "search",
        patho_args(corpus, root=patho / "dense", pattern=COMMON, include_globs="*dense_4mb*"),
        processes=3, trials=4, category="pathological")
    add("large-rare-100mb", "search",
        patho_args(corpus, root=patho / "large", pattern="RARE_LARGE_NEEDLE_END",
                   include_globs="*large_rare_100mb*"), processes=3, trials=4,
        category="pathological")
    add("large-nomatch-64mb", "search",
        patho_args(corpus, root=patho / "large", pattern="needle",
                   include_globs="*no_match_64mb*"), processes=3, trials=4,
        category="pathological")
    add("large-match-start-64mb", "search",
        patho_args(corpus, root=patho / "large", pattern=COMMON,
                   include_globs="*match_at_start_64mb*"), processes=3, trials=4,
        category="pathological")
    add("large-dense-16mb", "search",
        patho_args(corpus, root=patho / "large", pattern=COMMON,
                   include_globs="*large_dense_16mb*"), processes=3, trials=4,
        category="pathological")
    return s


def summarize(samples: list[dict[str, Any]], keys: list[str]) -> dict[str, Any]:
    out: dict[str, Any] = {"n": len(samples)}
    for key in keys:
        values = []
        for sample in samples:
            value = sample.get(key)
            if value is None:
                continue
            values.append(float(value))
        if not values:
            out[key] = None
            continue
        mean = statistics.fmean(values)
        stdev = statistics.stdev(values) if len(values) > 1 else 0.0
        out[key] = {
            "mean": mean,
            "median": statistics.median(values),
            "stdev": stdev,
            "cv": (stdev / mean) if mean else 0.0,
            "min": min(values),
            "max": max(values),
            "n": len(values),
        }
    return out


def run_scenario(bench: Path, scenario: dict[str, Any], warmup: bool) -> dict[str, Any]:
    args = list(scenario["args"])
    # Replace --trials value with the requested per-process trial count.
    if "--trials" in args:
        idx = args.index("--trials")
        args[idx + 1] = str(scenario["trials"])
    else:
        args += ["--trials", str(scenario["trials"])]
    cmd = [str(bench), scenario["command"], *args]
    if warmup:
        # Discard one full process/trial. This warms the OS page cache and
        # lets antivirus first-access scanning finish without contaminating the
        # measured samples. The measured process still has a cold in-process
        # FileCache.
        warm_args = list(args)
        if "--trials" in warm_args:
            idx = warm_args.index("--trials")
            warm_args[idx + 1] = "1"
        else:
            warm_args += ["--trials", "1"]
        warm_cmd = [str(bench), scenario["command"], *warm_args]
        warm = subprocess.run(warm_cmd, capture_output=True, text=True, timeout=900)
        if warm.returncode != 0:
            raise RuntimeError(
                f"{scenario['name']} warmup failed ({warm.returncode}): {warm.stderr}"
            )
    cold: list[dict[str, Any]] = []
    warm: list[dict[str, Any]] = []
    all_trials: list[dict[str, Any]] = []
    process_meta = []
    raw_outputs = []
    started = time.perf_counter()
    for p in range(scenario["processes"]):
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=900)
        if proc.returncode != 0:
            raise RuntimeError(
                f"{scenario['name']} process {p} failed ({proc.returncode}): {proc.stderr}\n{proc.stdout[:500]}"
            )
        data = json.loads(proc.stdout)
        raw_outputs.append(data)
        process_meta.append({
            "ws_start": data.get("process_ws_start_bytes"),
            "peak_ws": data.get("process_peak_ws_end_bytes"),
            "cpu_ms": data.get("cpu_ms_end"),
        })
        for trial in data["trials"]:
            item = dict(trial)
            item["process"] = p
            all_trials.append(item)
            if scenario["cache_aware"]:
                if trial["trial"] == 0:
                    cold.append(item)
                else:
                    warm.append(item)
            else:
                warm.append(item)
    elapsed = time.perf_counter() - started
    keys = [
        "wall_ms", "plan_ms", "first_result_ms", "files_per_s", "mb_per_s",
        "cpu_ms", "ws_bytes", "peak_ws_bytes", "cache_hits", "cache_misses",
        "cache_inserts", "cache_clears", "cache_len", "result_lines",
        "text_bytes", "span_count", "files_scanned", "files_matched", "hits",
    ]
    result = {
        "name": scenario["name"],
        "category": scenario["category"],
        "notes": scenario["notes"],
        "command": cmd,
        "processes": scenario["processes"],
        "trials_per_process": scenario["trials"],
        "cache_aware": scenario["cache_aware"],
        "process_elapsed_s": elapsed,
        "process_meta": process_meta,
        "cold": {"summary": summarize(cold, keys), "samples": cold},
        "warm": {"summary": summarize(warm, keys), "samples": warm},
        "raw_processes": raw_outputs,
    }
    return result


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--corpus", required=True)
    parser.add_argument("--bench", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--only", default="")
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--no-warmup", action="store_true")
    args = parser.parse_args()
    corpus = Path(args.corpus).resolve()
    bench = Path(args.bench).resolve()
    out = Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    all_scenarios = scenarios(corpus)
    if args.list:
        for scenario in all_scenarios:
            print(scenario["name"])
        return 0
    selected = all_scenarios
    if args.only:
        words = [w.strip() for w in args.only.split(",") if w.strip()]
        selected = [s for s in all_scenarios if any(w in s["name"] for w in words)]
    results = []
    for scenario in selected:
        print(f"running {scenario['name']} ...", flush=True)
        started = time.perf_counter()
        result = run_scenario(bench, scenario, warmup=not args.no_warmup)
        result["suite_elapsed_s"] = time.perf_counter() - started
        result["warmup_discarded"] = not args.no_warmup
        results.append(result)
        cold = result["cold"]["summary"]
        warm = result["warm"]["summary"]
        def mm(section, key):
            v = section.get(key)
            return "n/a" if not v else f"{v['mean']:.2f}"
        print(
            f"  done {result['suite_elapsed_s']:.1f}s  "
            f"cold={mm(cold, 'wall_ms')}ms warm={mm(warm, 'wall_ms')}ms "
            f"peak_ws={mm(cold, 'peak_ws_bytes')}",
            flush=True,
        )
        # Persist incrementally so an interrupted suite keeps completed cases.
        (out / "suite.json").write_text(
            json.dumps({"corpus": str(corpus), "bench": str(bench), "scenarios": results},
                       indent=2),
            encoding="utf-8",
        )
    # A compact CSV summary.
    lines = [
        "scenario,category,phase,n,wall_ms_mean,wall_ms_median,wall_ms_stdev,wall_ms_cv,"
        "first_result_ms_mean,first_result_ms_max,files_per_s_mean,mb_per_s_mean,"
        "peak_ws_bytes_mean,ws_bytes_mean,cpu_ms_mean,cache_hits_mean,cache_misses_mean,"
        "cache_clears_mean,result_lines_mean,text_bytes_mean"
    ]
    for result in results:
        for phase in ("cold", "warm"):
            summary = result[phase]["summary"]
            def get(key, stat="mean"):
                v = summary.get(key)
                if not v:
                    return ""
                return f"{v[stat]:.4f}" if isinstance(v[stat], float) else str(v[stat])
            lines.append(",".join([
                result["name"], result["category"], phase, str(summary["n"]),
                get("wall_ms"), get("wall_ms", "median"), get("wall_ms", "stdev"),
                get("wall_ms", "cv"), get("first_result_ms"), get("first_result_ms", "max"),
                get("files_per_s"), get("mb_per_s"), get("peak_ws_bytes"),
                get("ws_bytes"), get("cpu_ms"), get("cache_hits"), get("cache_misses"),
                get("cache_clears"), get("result_lines"), get("text_bytes"),
            ]))
    (out / "summary.csv").write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(f"wrote {out / 'suite.json'} and {out / 'summary.csv'}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
