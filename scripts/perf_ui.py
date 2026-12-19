#!/usr/bin/env python3
"""Drive an instrumented UltimateSearch build and measure UI behavior.

Dev-only tooling. It copies the executable into a temporary directory, launches
it with the corpus root and a search pattern, samples working set/CPU through
the Windows process APIs, and parses the JSONL event log produced by the
`perf-instrument` feature.

Prerequisites:
  cargo build --release -p ultimate_search --features perf-instrument
  python scripts/perf_ui.py --exe target\\release\\UltimateSearch.exe \
      --corpus C:\\Users\\you\\AppData\\Local\\Temp\\us_perf_corpus \
      --out C:\\Users\\you\\AppData\\Local\\Temp\\us_perf_ui
"""

from __future__ import annotations

import argparse
import ctypes
import json
import os
import statistics
import subprocess
import sys
import tempfile
import time
from ctypes import wintypes
from pathlib import Path

PROCESS_QUERY_INFORMATION = 0x0400
PROCESS_VM_READ = 0x0010


class PROCESS_MEMORY_COUNTERS(ctypes.Structure):
    _fields_ = [
        ("cb", wintypes.DWORD),
        ("PageFaultCount", wintypes.DWORD),
        ("PeakWorkingSetSize", ctypes.c_size_t),
        ("WorkingSetSize", ctypes.c_size_t),
        ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
        ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
        ("PagefileUsage", ctypes.c_size_t),
        ("PeakPagefileUsage", ctypes.c_size_t),
    ]


class FILETIME(ctypes.Structure):
    _fields_ = [("dwLowDateTime", wintypes.DWORD), ("dwHighDateTime", wintypes.DWORD)]


def sampler_init():
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    psapi = ctypes.WinDLL("psapi", use_last_error=True)
    kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel32.OpenProcess.restype = wintypes.HANDLE
    kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    psapi.GetProcessMemoryInfo.argtypes = [
        wintypes.HANDLE, ctypes.POINTER(PROCESS_MEMORY_COUNTERS), wintypes.DWORD
    ]
    psapi.GetProcessMemoryInfo.restype = wintypes.BOOL
    kernel32.GetProcessTimes.argtypes = [
        wintypes.HANDLE,
        ctypes.POINTER(FILETIME), ctypes.POINTER(FILETIME),
        ctypes.POINTER(FILETIME), ctypes.POINTER(FILETIME),
    ]
    kernel32.GetProcessTimes.restype = wintypes.BOOL
    return kernel32, psapi


def sample_process(kernel32, psapi, handle):
    counters = PROCESS_MEMORY_COUNTERS()
    counters.cb = ctypes.sizeof(PROCESS_MEMORY_COUNTERS)
    ok = psapi.GetProcessMemoryInfo(handle, ctypes.byref(counters), counters.cb)
    if not ok:
        return None
    creation = FILETIME()
    exit_time = FILETIME()
    kernel = FILETIME()
    user = FILETIME()
    cpu_s = None
    if kernel32.GetProcessTimes(
        handle, ctypes.byref(creation), ctypes.byref(exit_time),
        ctypes.byref(kernel), ctypes.byref(user)
    ):
        ticks = lambda ft: (ft.dwHighDateTime << 32) | ft.dwLowDateTime
        cpu_s = (ticks(kernel) + ticks(user)) / 10_000_000.0
    return {
        "ws": counters.WorkingSetSize,
        "peak_ws": counters.PeakWorkingSetSize,
        "pagefile": counters.PagefileUsage,
        "peak_pagefile": counters.PeakPagefileUsage,
        "cpu_s": cpu_s,
    }


def stats(values):
    if not values:
        return None
    ordered = sorted(values)
    n = len(ordered)

    def pct(p):
        if n == 1:
            return ordered[0]
        rank = p * (n - 1)
        lo = int(rank)
        hi = min(lo + 1, n - 1)
        frac = rank - lo
        return ordered[lo] + (ordered[hi] - ordered[lo]) * frac

    return {
        "n": n,
        "mean": statistics.fmean(values),
        "median": pct(0.5),
        "p95": pct(0.95),
        "max": max(values),
        "min": min(values),
    }


def make_large_cancel_fixture(path: Path, target_bytes: int = 512 * 1024 * 1024) -> None:
    if path.is_file() and path.stat().st_size >= target_bytes:
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    chunk = (b"lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor "
             b"incididunt ut labore et dolore magna aliqua\n") * 1000
    written = 0
    with open(path, "wb") as fh:
        while written + len(chunk) <= target_bytes:
            fh.write(chunk)
            written += len(chunk)
        fh.write(b"x" * (target_bytes - written))


def make_long_line_fixture(path: Path, line_bytes: int = 64 * 1024,
                           lines: int = 4) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    token = b" NEEDLE_LONG_UI "
    with open(path, "wb") as fh:
        for _ in range(lines):
            fh.write(b"prefix ")
            fh.write(b"a" * (line_bytes // 2))
            fh.write(token)
            fh.write(b"b" * (line_bytes - line_bytes // 2 - len(token)))
            fh.write(b"\n")


def summarize(events, monitor, wall_s, popen_wall_ms):
    by_event = {}
    for event in events:
        by_event.setdefault(event["event"], []).append(event)
    log_start = events[0]["t_ms"] if events else popen_wall_ms

    def first_elapsed(name):
        items = by_event.get(name)
        return items[0]["elapsed_ms"] if items else None

    def first_wall(name):
        items = by_event.get(name)
        return items[0]["t_ms"] if items else None

    frames = by_event.get("frame", [])
    active_frames = [f for f in frames if f.get("active")]
    done_frames = [f for f in frames if not f.get("active") and f.get("rows", 0) > 0]
    idle_frames = [f for f in frames if not f.get("active") and f.get("rows", 0) == 0]

    def frame_summary(items):
        if not items:
            return None
        return {
            "frames": len(items),
            "update_ms": stats([f["update_ms"] for f in items]),
            "poll_ms": stats([f["poll_ms"] for f in items]),
            "render_ms": stats([f["render_ms"] for f in items]),
            "dt_ms": stats([f["dt_ms"] for f in items]),
            "messages": stats([f["messages"] for f in items]),
            "max_rows": max(f["rows"] for f in items),
            "max_files": max(f["files"] for f in items),
            "total_messages": sum(f["messages"] for f in items),
            "cap_frames": sum(1 for f in items if f["messages"] == 512),
        }

    def delta_from_search(name):
        start = first_wall("search_start")
        target = first_wall(name)
        if start is None or target is None:
            return None
        return target - start

    def delta(name_a, name_b):
        a = first_wall(name_a)
        b = first_wall(name_b)
        if a is None or b is None:
            return None
        return b - a

    return {
        "event_names": sorted(by_event),
        "launch_to_first_event_ms": (log_start - popen_wall_ms) if events else None,
        "launch_to_first_frame_ms": (first_wall("first_frame") - popen_wall_ms)
        if first_wall("first_frame") is not None else None,
        "startup_config_done_event": by_event.get("startup_config_done", [None])[0],
        "app_new_start_event": by_event.get("app_new_start", [None])[0],
        "app_new_end_event": by_event.get("app_new_end", [None])[0],
        "search_plan_ready_event": by_event.get("search_plan_ready", [None])[0],
        "search_start_to_worker_first_sent_ms": delta_from_search("worker_first_file_sent"),
        "search_start_to_first_file_appended_ms": delta_from_search("first_file_appended"),
        "search_start_to_first_result_painted_ms": delta_from_search("first_result_painted"),
        "search_start_to_done_ms": delta_from_search("done_received"),
        "worker_start_to_first_sent_ms": delta("worker_start", "worker_first_file_sent"),
        "cancel_requested_event": by_event.get("cancel_requested", [None])[0],
        "cancel_to_done_ms": by_event.get("cancel_to_done", [None])[0],
        "done_received_event": by_event.get("done_received", [None])[0],
        "worker_done_event": by_event.get("worker_done", [None])[0],
        "frames": {
            "active": frame_summary(active_frames),
            "post_done_with_rows": frame_summary(done_frames),
            "post_done_empty": frame_summary(idle_frames),
        },
        "all_frames": len(frames),
        "final_rows": frames[-1]["rows"] if frames else None,
        "final_files": frames[-1]["files"] if frames else None,
        "exit_auto": bool(by_event.get("exit_auto")),
        "monitor": monitor,
        "wall_s": wall_s,
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", required=True)
    parser.add_argument("--corpus", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--only", default="")
    parser.add_argument("--timeout", type=int, default=120)
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--no-warmup", action="store_true")
    args = parser.parse_args()

    exe_source = Path(args.exe).resolve()
    corpus = Path(args.corpus).resolve()
    out = Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="us_perf_ui_"))
    exe = work / "UltimateSearch.exe"
    # Copy2 the binary only; no UltimateSearch.ini, so startup exercises editor
    # auto-detection and does not read any user configuration.
    subprocess.run(["cmd", "/c", "copy", "/Y", str(exe_source), str(exe)],
                   check=True, capture_output=True)
    fixtures = work / "fixtures"
    large_root = fixtures / "large_cancel"
    make_large_cancel_fixture(large_root / "huge_no_match.txt")
    longline_root = fixtures / "long_line"
    make_long_line_fixture(longline_root / "long_64k_x4.txt")

    main_root = corpus / "main"
    cases = [
        {
            "name": "startup-nomatch",
            "root": str(main_root),
            "pattern": "ZZZ_NOT_PRESENT_9417",
            "env": {"ULTIMATESEARCH_PERF_HOLD_MS": "1000"},
            "notes": "startup plus no-result traversal; idle frame baseline",
        },
        {
            "name": "stream-rare",
            "root": str(main_root),
            "pattern": "RARE_NEEDLE_7f3a",
            "env": {"ULTIMATESEARCH_PERF_HOLD_MS": "1000"},
            "notes": "small streaming result set (100 files)",
        },
        {
            "name": "dense-ctx2-hold3s",
            "root": str(main_root),
            "pattern": "needle",
            "env": {"ULTIMATESEARCH_PERF_HOLD_MS": "3000"},
            "notes": "10.5k file messages, ~517k rows, 3s post-done rendering",
        },
        {
            "name": "many-small",
            "root": str(corpus / "patho" / "many_small"),
            "pattern": "needle",
            "env": {"ULTIMATESEARCH_PERF_HOLD_MS": "1000"},
            "notes": "20k file messages",
        },
        {
            "name": "cancel-queued-dense",
            "root": str(main_root),
            "pattern": "needle",
            "env": {"ULTIMATESEARCH_PERF_HOLD_MS": "800",
                    "ULTIMATESEARCH_PERF_CANCEL_MS": "150"},
            "notes": "cancel while many File messages are queued",
        },
        {
            "name": "cancel-huge-file",
            "root": str(large_root),
            "pattern": "ZZZ_NOT_PRESENT_9417",
            "env": {"ULTIMATESEARCH_PERF_HOLD_MS": "500",
                    "ULTIMATESEARCH_PERF_CANCEL_MS": "20"},
            "notes": "cancel while one 512 MiB file is being scanned",
        },
        {
            "name": "long-line-view",
            "root": str(longline_root),
            "pattern": "NEEDLE_LONG_UI",
            "env": {"ULTIMATESEARCH_PERF_HOLD_MS": "2000"},
            "notes": "4 lines x 64 KiB rendered after completion",
        },
    ]
    only = [word.strip() for word in args.only.split(",") if word.strip()]
    if only:
        cases = [case for case in cases if any(word in case["name"] for word in only)]

    kernel32, psapi = sampler_init()
    if not args.no_warmup:
        # Discard one launch of the copied executable: Windows/antivirus first
        # access to a freshly copied exe can add tens of milliseconds to loader
        # time. This launch does not touch the measured scenarios.
        warm_root = fixtures / "warmup"
        warm_root.mkdir(parents=True, exist_ok=True)
        (warm_root / "a.txt").write_text("alpha\nbeta\n", encoding="utf-8")
        warm_env = os.environ.copy()
        warm_env["ULTIMATESEARCH_PERF_LOG"] = str(work / "warmup.jsonl")
        warm_env["ULTIMATESEARCH_PERF_EXIT"] = "1"
        warm_env["ULTIMATESEARCH_PERF_HOLD_MS"] = "0"
        subprocess.run(
            [str(exe), str(warm_root), "ZZZ_WARMUP"],
            env=warm_env, timeout=args.timeout,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
    results = []
    for repeat in range(args.repeats):
        for case in cases:
            log_path = work / f"{case['name']}.{repeat}.jsonl"
            if log_path.exists():
                log_path.unlink()
            env = os.environ.copy()
            env["ULTIMATESEARCH_PERF_LOG"] = str(log_path)
            env["ULTIMATESEARCH_PERF_EXIT"] = "1"
            env.update(case["env"])
            print(f"running {case['name']} [{repeat}] ...", flush=True)
            popen_wall_ms = time.time() * 1000.0
            started = time.perf_counter()
            proc = subprocess.Popen([str(exe), case["root"], case["pattern"]], env=env)
            handle = kernel32.OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, False, proc.pid)
            monitor = {"ws_samples": 0, "peak_ws": 0, "peak_pagefile": 0, "cpu_s": None}
            try:
                while proc.poll() is None:
                    if handle:
                        sample = sample_process(kernel32, psapi, handle)
                        if sample:
                            monitor["ws_samples"] += 1
                            monitor["peak_ws"] = max(monitor["peak_ws"], sample["peak_ws"])
                            monitor["peak_pagefile"] = max(monitor["peak_pagefile"], sample["peak_pagefile"])
                            if sample["cpu_s"] is not None:
                                monitor["cpu_s"] = sample["cpu_s"]
                    time.sleep(0.005)
            finally:
                if handle:
                    kernel32.CloseHandle(handle)
            try:
                proc.wait(timeout=args.timeout)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=10)
            wall_s = time.perf_counter() - started
            events = []
            if log_path.exists():
                for line in log_path.read_text(encoding="utf-8", errors="replace").splitlines():
                    line = line.strip()
                    if not line:
                        continue
                    try:
                        events.append(json.loads(line))
                    except json.JSONDecodeError:
                        pass
            summary = summarize(events, monitor, wall_s, popen_wall_ms)
            summary["name"] = case["name"]
            summary["repeat"] = repeat
            summary["notes"] = case["notes"]
            summary["returncode"] = proc.returncode
            summary["env"] = case["env"]
            summary["argv"] = [str(exe), case["root"], case["pattern"]]
            summary["work_dir"] = str(work)
            results.append(summary)
            print(
                f"  rc={proc.returncode} wall={wall_s:.2f}s "
                f"first_frame={summary['launch_to_first_frame_ms']}ms "
                f"ttfr={summary['search_start_to_first_result_painted_ms']}ms "
                f"done={summary['search_start_to_done_ms']}ms "
                f"peak_ws={monitor['peak_ws']/1048576:.1f}MiB",
                flush=True,
            )
            (out / "ui_results.json").write_text(
                json.dumps({"work_dir": str(work), "results": results}, indent=2),
                encoding="utf-8",
            )
    print(f"wrote {out / 'ui_results.json'}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
