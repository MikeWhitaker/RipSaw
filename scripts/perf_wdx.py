#!/usr/bin/env python3
"""Time the real rg_tc WDX DLL through ContentGetValueW.

Dev-only tooling. It copies the DLL and an rg_tc.ini into a temporary work
directory, generates file lists from the synthetic corpus, runs the
`wdx_bench` example, and also times the existing scripts/test_wdx.py path.

Example:
  python scripts/perf_wdx.py \
    --dll dist\\rg_tc.wdx64 \
    --bench target\\release\\examples\\wdx_bench.exe \
    --corpus C:\\Users\\you\\AppData\\Local\\Temp\\us_perf_corpus \
    --out C:\\Users\\you\\AppData\\Local\\Temp\\us_perf_wdx
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent


def run_json(cmd: list[str], timeout: int = 900) -> dict:
    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    if proc.returncode != 0:
        raise RuntimeError(f"command failed ({proc.returncode}): {' '.join(cmd)}\n{proc.stderr}\n{proc.stdout[:1000]}")
    return json.loads(proc.stdout)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--dll", required=True)
    parser.add_argument("--bench", required=True)
    parser.add_argument("--corpus", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--only", default="")
    args = parser.parse_args()

    dll_source = Path(args.dll).resolve()
    bench = Path(args.bench).resolve()
    corpus = Path(args.corpus).resolve()
    out = Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="us_perf_wdx_"))
    dll = work / "rg_tc.wdx64"
    ini = work / "rg_tc.ini"
    shutil.copy2(dll_source, dll)
    ini.write_text("[Search]\nPattern=needle\n", encoding="utf-8", newline="\n")

    # The default UI file set: everything except .hidden, target, ignored_dir.
    main_files = []
    excluded = {".hidden", "target", "ignored_dir"}
    for dirpath, dirnames, filenames in os.walk(corpus / "main"):
        dirnames[:] = sorted(d for d in dirnames if d not in excluded)
        for name in sorted(filenames):
            if name.startswith("."):
                continue
            main_files.append(str(Path(dirpath) / name))
    main_files.sort()
    small = main_files[:3000]
    large = main_files
    one_file = corpus / "main" / "pkg000" / "mod_00000.rs"
    long_line_file = work / "reload.txt"
    long_line_file.write_text(
        "alpha needle here\nbeta needle second\ngamma needle third\n", encoding="utf-8"
    )

    def write_list(name: str, files: list[str]) -> Path:
        path = work / name
        path.write_text("\n".join(files) + "\n", encoding="utf-8")
        return path

    lists = {
        "small": write_list("small.txt", small),
        "large": write_list("large.txt", large),
        "one": write_list("one.txt", [str(one_file)]),
        "same_small": write_list("same_small.txt", [str(one_file)] * 4000),
        "same_large": write_list("same_large.txt", [str(corpus / "patho" / "large" / "large_rare_100mb.txt")] * 8),
        "large_rare": write_list("large_rare.txt", [str(corpus / "patho" / "large" / "large_rare_100mb.txt")]),
        "large_nomatch": write_list("large_nomatch.txt", [str(corpus / "patho" / "large" / "no_match_64mb.txt")]),
        "large_start": write_list("large_start.txt", [str(corpus / "patho" / "large" / "match_at_start_64mb.txt")]),
        "dense_4mb": write_list("dense_4mb.txt", [str(corpus / "patho" / "dense" / "dense_4mb.txt")]),
        "reload": write_list("reload.txt", [str(long_line_file)]),
    }

    scenarios: list[tuple[str, list[str]]] = [
        ("baseline-invalid-field", ["baseline", "--field", "99", "--calls", "200000"]),
        ("baseline-missing-file", ["baseline", "--field", "0", "--calls", "200000",
                                   "--file", str(work / "does-not-exist.txt")]),
        ("small-firstmatch-2pass", ["sequence", "--files", str(lists["small"]), "--field", "0",
                                    "--passes", "2"]),
        ("small-matches-2pass", ["sequence", "--files", str(lists["small"]), "--field", "1",
                                 "--passes", "2"]),
        ("small-both-2pass", ["sequence", "--files", str(lists["small"]), "--field", "both",
                              "--passes", "2"]),
        ("large-firstmatch-2pass", ["sequence", "--files", str(lists["large"]), "--field", "0",
                                    "--passes", "2"]),
        ("large-matches-2pass", ["sequence", "--files", str(lists["large"]), "--field", "1",
                                 "--passes", "2"]),
        ("large-both-2pass", ["sequence", "--files", str(lists["large"]), "--field", "both",
                              "--passes", "2"]),
        ("repeat-one-firstmatch", ["sequence", "--files", str(lists["one"]), "--field", "0",
                                   "--passes", "1", "--repeat", "1000"]),
        ("repeat-one-matches", ["sequence", "--files", str(lists["one"]), "--field", "1",
                                "--passes", "1", "--repeat", "1000"]),
        ("repeat-one-both", ["sequence", "--files", str(lists["one"]), "--field", "both",
                             "--passes", "1", "--repeat", "500"]),
        ("large-rare-100mb", ["sequence", "--files", str(lists["large_rare"]), "--field", "both",
                              "--passes", "2"]),
        ("large-nomatch-64mb", ["sequence", "--files", str(lists["large_nomatch"]), "--field", "both",
                                "--passes", "2"]),
        ("large-match-start-64mb", ["sequence", "--files", str(lists["large_start"]), "--field", "both",
                                    "--passes", "2"]),
        ("dense-4mb", ["sequence", "--files", str(lists["dense_4mb"]), "--field", "both",
                       "--passes", "2"]),
        ("same-small-1thread-warm", ["sequence", "--files", str(lists["same_small"]), "--field", "0",
                                     "--passes", "2", "--threads", "1"]),
        ("same-small-8threads-warm", ["sequence", "--files", str(lists["same_small"]), "--field", "0",
                                      "--passes", "2", "--threads", "8"]),
        ("same-small-1thread-both", ["sequence", "--files", str(lists["same_small"]), "--field", "both",
                                     "--passes", "2", "--threads", "1"]),
        ("same-small-8threads-both", ["sequence", "--files", str(lists["same_small"]), "--field", "both",
                                      "--passes", "2", "--threads", "8"]),
        ("distinct-small-1thread", ["sequence", "--files", str(lists["small"]), "--field", "0",
                                    "--passes", "2", "--threads", "1"]),
        ("distinct-small-4threads", ["sequence", "--files", str(lists["small"]), "--field", "0",
                                     "--passes", "2", "--threads", "4"]),
        ("distinct-small-8threads", ["sequence", "--files", str(lists["small"]), "--field", "0",
                                     "--passes", "2", "--threads", "8"]),
        ("same-large-1thread", ["sequence", "--files", str(lists["same_large"]), "--field", "0",
                                "--passes", "1", "--threads", "1"]),
        ("same-large-8threads", ["sequence", "--files", str(lists["same_large"]), "--field", "0",
                                 "--passes", "1", "--threads", "8"]),
        ("pattern-reload", ["reload", "--file", str(long_line_file), "--ini", str(ini),
                            "--pattern1", "needle second", "--pattern2", "gamma needle third"]),
    ]
    only = [word.strip() for word in args.only.split(",") if word.strip()]
    if only:
        scenarios = [s for s in scenarios if any(word in s[0] for word in only)]

    results = []
    for name, suffix in scenarios:
        # Reset the sidecar before each scenario; each scenario is a new process,
        # so its pattern cache starts empty.
        ini.write_text("[Search]\nPattern=needle\n", encoding="utf-8", newline="\n")
        cmd = [str(bench), *suffix, "--dll", str(dll)]
        print(f"running {name} ...", flush=True)
        started = time.perf_counter()
        data = run_json(cmd)
        elapsed = time.perf_counter() - started
        results.append({
            "name": name,
            "command": cmd,
            "wall_s": elapsed,
            "data": data,
        })
        print(f"  done {elapsed:.2f}s", flush=True)
        (out / "wdx_results.json").write_text(
            json.dumps({"work_dir": str(work), "dll_source": str(dll_source),
                        "results": results}, indent=2),
            encoding="utf-8",
        )

    # The existing end-to-end ABI test path.
    test_script = REPO / "scripts" / "test_wdx.py"
    test_started = time.perf_counter()
    test_proc = subprocess.run(
        [sys.executable, str(test_script)],
        cwd=str(REPO), capture_output=True, text=True, timeout=300,
    )
    test_elapsed = time.perf_counter() - test_started
    test_result = {
        "command": [sys.executable, str(test_script)],
        "returncode": test_proc.returncode,
        "wall_s": test_elapsed,
        "stdout": test_proc.stdout,
        "stderr": test_proc.stderr,
    }
    payload = {
        "work_dir": str(work),
        "dll_source": str(dll_source),
        "results": results,
        "existing_test_wdx_py": test_result,
    }
    (out / "wdx_results.json").write_text(json.dumps(payload, indent=2), encoding="utf-8")
    print(f"wrote {out / 'wdx_results.json'}")
    print(f"test_wdx.py: rc={test_proc.returncode} wall={test_elapsed:.3f}s")
    return 0 if test_proc.returncode == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
