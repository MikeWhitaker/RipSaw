#!/usr/bin/env python3
"""Generate the deterministic synthetic corpus used by the performance analysis.

This is dev-only tooling. It writes into the directory passed with --root (or a
fresh temp directory) and never touches the repository or user data.

Layout (all generated relative to <root>):

  main/                  realistic-ish tree: 10,000 code-like files of ~10 KiB
                         plus node_modules/, target/, ignored_dir/, .hidden/
                         and a .gitignore.
  patho/dense/           dense-match files
  patho/many_small/      20,000 tiny files
  patho/deep/            a 40-level directory chain
  patho/large/           100 MiB sparse-match file, 16 MiB denser file,
                         64 MiB no-match and match-at-start files
  patho/longlines/       one 8 MiB line, and 8 lines of 1 MiB each
  patho/binary/          50 binary files
  patho/utf16/           100 UTF-16LE BOM files + one UTF-16BE file

Run:
  python scripts/perf_corpus.py --root C:\\Users\\you\\AppData\\Local\\Temp\\us_perf_corpus
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import random
import shutil
import string
import sys
import tempfile
import time
from pathlib import Path

MAIN_FILES = 10_000
MAIN_DIRS = 100
LINES_PER_FILE = 200
LINE_BYTES = 50
EXTS = [".rs", ".ts", ".py", ".md", ".json", ".toml", ".txt", ".log"]
RARE_TOKEN = "RARE_NEEDLE_7f3a"
COMMON_TOKEN = "needle"


def human(n: int) -> str:
    for unit in ("B", "KiB", "MiB", "GiB"):
        if abs(n) < 1024 or unit == "GiB":
            return f"{n:.1f} {unit}"
        n /= 1024.0
    return f"{n} B"


def make_line(index: int, line_no: int, padding: bytes) -> bytes:
    prefix = f"let v{index:05d}_{line_no:03d} = compute".encode()
    if line_no % 20 == 10:
        prefix += b" needle"
    if index % 100 == 0 and line_no == LINES_PER_FILE - 1:
        prefix += b" " + RARE_TOKEN.encode()
    if len(prefix) < LINE_BYTES:
        prefix += b" " + padding[: LINE_BYTES - len(prefix) - 1]
    else:
        prefix = prefix[:LINE_BYTES]
    line = prefix.ljust(LINE_BYTES, b" ")
    assert len(line) == LINE_BYTES
    return line + b"\n"


def main_file_bytes(index: int) -> bytes:
    rng = random.Random(index)
    alphabet = string.ascii_lowercase + string.digits
    padding = bytes(rng.choice(alphabet.encode()) for _ in range(256))
    out = bytearray()
    for line_no in range(LINES_PER_FILE):
        out += make_line(index, line_no, padding)
    return bytes(out)


def write_file(path: Path, data: bytes) -> int:
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "wb") as fh:
        fh.write(data)
    return len(data)


def stats_for(root: Path) -> dict:
    count = 0
    total = 0
    by_ext: dict[str, dict[str, int]] = {}
    for dirpath, _dirnames, filenames in os.walk(root):
        for name in filenames:
            p = Path(dirpath) / name
            try:
                size = p.stat().st_size
            except OSError:
                continue
            count += 1
            total += size
            ext = p.suffix.lower() or "(none)"
            entry = by_ext.setdefault(ext, {"files": 0, "bytes": 0})
            entry["files"] += 1
            entry["bytes"] += size
    return {"files": count, "bytes": total, "by_extension": by_ext}


def generate_main(root: Path) -> dict:
    main = root / "main"
    started = time.perf_counter()
    total = 0
    for index in range(MAIN_FILES):
        ext = EXTS[index % len(EXTS)]
        path = main / f"pkg{index // (MAIN_FILES // MAIN_DIRS):03d}" / f"mod_{index:05d}{ext}"
        total += write_file(path, main_file_bytes(index))

    filler_line = (
        b"this line is filler text used by the synthetic corpus and contains no query token at all\n"
    )
    # node_modules: not gitignored, matched by `needle`, large enough to matter
    for i in range(500):
        lines = []
        for ln in range(150):
            if ln % 20 == 10:
                lines.append(f"node module {i} line {ln} needle NEEDLE_NODE_MODULES\n".encode())
            else:
                lines.append(filler_line)
        total += write_file(main / "node_modules" / f"pkg{i // 25:02d}" / f"index_{i:03d}.js",
                            b"".join(lines))

    # target/: gitignored
    for i in range(300):
        data = (f"// target artifact {i}\nNEEDLE_TARGET needle\n" + filler_line.decode() * 50).encode()
        total += write_file(main / "target" / f"build_{i:03d}.rs", data)

    # ignored_dir/: gitignored
    for i in range(200):
        data = (f"// ignored file {i}\nNEEDLE_GITIGNORED needle\n" + filler_line.decode() * 50).encode()
        total += write_file(main / "ignored_dir" / f"ign_{i:03d}.rs", data)

    # hidden directory: skipped unless search_hidden
    for i in range(100):
        data = (f"// hidden file {i}\nNEEDLE_HIDDEN needle\n" + filler_line.decode() * 50).encode()
        total += write_file(main / ".hidden" / f"secret_{i:03d}.rs", data)

    total += write_file(main / ".gitignore", b"target/\nignored_dir/\n")

    elapsed = time.perf_counter() - started
    return {"path": str(main), "files_generated": MAIN_FILES + 1101,
            "bytes": total, "elapsed_s": elapsed, "stats": stats_for(main)}


def generate_patho(root: Path) -> dict:
    patho = root / "patho"
    out: dict[str, dict] = {}
    started = time.perf_counter()

    # Dense 4 MiB file: every line matches `needle`.
    dense = patho / "dense"
    line = b"needle " + b"abcdefghij" * 7 + b"\n"  # 79 bytes
    count = (4 * 1024 * 1024) // len(line)
    data = line * count
    write_file(dense / "dense_4mb.txt", data)
    out["dense_4mb"] = {"path": str(dense / "dense_4mb.txt"), "bytes": len(data),
                        "lines": count}
    data = (b"prefix text " + b"x" * 60 + b"\n") * 4
    write_file(dense / "tiny_dense.txt", b"needle\n" * 1000)

    # Many small files.
    many = patho / "many_small"
    for i in range(20_000):
        data = f"alpha {i}\nneedle here {i}\nomega\n".encode()
        write_file(many / f"f{i // 1000:02d}" / f"s{i:05d}.txt", data)
    out["many_small"] = {"path": str(many), "stats": stats_for(many)}

    # Deep tree (40 levels).
    deep = patho / "deep"
    cur = deep
    for depth in range(40):
        cur = cur / f"d{depth}"
        write_file(cur / f"l{depth}.txt", f"depth {depth} needle\n".encode())
    out["deep"] = {"path": str(deep), "stats": stats_for(deep)}

    # Large files.
    large = patho / "large"
    large.mkdir(parents=True, exist_ok=True)
    large_line = b"lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor\n"  # 76
    target = 100 * 1024 * 1024
    with open(large / "large_rare_100mb.txt", "wb") as fh:
        batch = large_line * 4096
        written = 0
        while written + len(batch) + 256 < target:
            fh.write(batch)
            written += len(batch)
        tail_line = b"tail padding " * 15
        while written + len(tail_line) < target - 128:
            fh.write(tail_line)
            written += len(tail_line)
        fh.write(b"\nRARE_LARGE_NEEDLE_END\n")
        written += len(b"\nRARE_LARGE_NEEDLE_END\n")
        # Finish to exactly target with padding that does not contain the token.
        if written < target:
            fh.write(b"z" * (target - written))
    out["large_rare"] = {"path": str(large / "large_rare_100mb.txt"),
                         "bytes": (large / "large_rare_100mb.txt").stat().st_size}

    # 16 MiB with a match every 10 lines.
    target16 = 16 * 1024 * 1024
    with open(large / "large_dense_16mb.txt", "wb") as fh:
        written = 0
        n = 0
        while written < target16:
            if n % 10 == 0:
                chunk = (b"needle " + b"abcdefghij" * 6 + b"\n")
            else:
                chunk = (b"filler " + b"abcdefghij" * 6 + b"\n")
            fh.write(chunk)
            written += len(chunk)
            n += 1
    out["large_dense"] = {"path": str(large / "large_dense_16mb.txt"),
                          "bytes": (large / "large_dense_16mb.txt").stat().st_size}

    # 64 MiB with no match.
    target64 = 64 * 1024 * 1024
    with open(large / "no_match_64mb.txt", "wb") as fh:
        batch = large_line * 4096
        written = 0
        while written + len(batch) <= target64:
            fh.write(batch)
            written += len(batch)
        fh.write(b"x" * (target64 - written))
    out["large_nomatch"] = {"path": str(large / "no_match_64mb.txt"),
                            "bytes": (large / "no_match_64mb.txt").stat().st_size}

    # 64 MiB with a match on the first line.
    with open(large / "match_at_start_64mb.txt", "wb") as fh:
        fh.write(b"needle FIRST_LINE_MATCH\n")
        written = len(b"needle FIRST_LINE_MATCH\n")
        batch = large_line * 4096
        while written + len(batch) <= target64:
            fh.write(batch)
            written += len(batch)
        fh.write(b"x" * (target64 - written))
    out["large_start"] = {"path": str(large / "match_at_start_64mb.txt"),
                          "bytes": (large / "match_at_start_64mb.txt").stat().st_size}

    # Long lines: one 8 MiB line, and 8 x 1 MiB lines.
    longlines = patho / "longlines"
    longlines.mkdir(parents=True, exist_ok=True)
    prefix = b"LONGLINEPREFIX " + b"q" * (1024 * 1024 - 32)
    middle = b" NEEDLE_IN_LONG_LINE "
    with open(longlines / "single_long_8mb.txt", "wb") as fh:
        fh.write(prefix * 8)
        fh.write(middle)
        fh.write(b"q" * (8 * 1024 * 1024 - 8 * len(prefix) - len(middle)))
        fh.write(b"\n")
    one_line = prefix + middle + b"q" * 0 + b"\n"
    with open(longlines / "long_lines_1mb_x8.txt", "wb") as fh:
        for _ in range(8):
            fh.write(prefix)
            fh.write(middle)
            fh.write(b"q" * (1024 * 1024 - len(prefix) - len(middle) - 1))
            fh.write(b"\n")
    out["longlines"] = {"path": str(longlines), "stats": stats_for(longlines)}

    # Binary files: NUL early, then the token so the file is skipped.
    binary = patho / "binary"
    binary.mkdir(parents=True, exist_ok=True)
    for i in range(50):
        data = (b"binary header " * 278) + b"\x00" + (b"needle NEEDLE_BINARY " * 1000)
        write_file(binary / f"bin_{i:03d}.dat", data)
    out["binary"] = {"path": str(binary), "stats": stats_for(binary)}

    # UTF-16 files.
    utf16 = patho / "utf16"
    utf16.mkdir(parents=True, exist_ok=True)
    for i in range(100):
        text = (f"UTF-16 file {i}\r\n" + "needle in utf16\r\n" * 100 + "tail\r\n")
        data = b"\xff\xfe" + text.encode("utf-16-le")
        write_file(utf16 / f"utf16_{i:03d}.txt", data)
    text = "BE utf16\r\nneedle in utf16be\r\n"
    write_file(utf16 / "utf16be.txt", b"\xfe\xff" + text.encode("utf-16-be"))
    out["utf16"] = {"path": str(utf16), "stats": stats_for(utf16)}

    out["elapsed_s"] = time.perf_counter() - started
    return out


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", default="")
    parser.add_argument("--force", action="store_true")
    parser.add_argument("--skip-main", action="store_true")
    parser.add_argument("--skip-patho", action="store_true")
    args = parser.parse_args()

    if args.root:
        root = Path(args.root).resolve()
    else:
        root = Path(tempfile.mkdtemp(prefix="us_perf_corpus_"))
    if root.exists() and any(root.iterdir()):
        if not args.force:
            print(f"ERROR: {root} exists and is not empty; pass --force to replace", file=sys.stderr)
            return 2
        shutil.rmtree(root)
    root.mkdir(parents=True, exist_ok=True)

    started = time.perf_counter()
    manifest: dict = {
        "root": str(root),
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "tokens": {
            "rare": RARE_TOKEN,
            "common": COMMON_TOKEN,
            "node_modules": "NEEDLE_NODE_MODULES",
            "target": "NEEDLE_TARGET",
            "gitignored": "NEEDLE_GITIGNORED",
            "hidden": "NEEDLE_HIDDEN",
            "large_rare": "RARE_LARGE_NEEDLE_END",
            "long_line": "NEEDLE_IN_LONG_LINE",
        },
    }
    if not args.skip_main:
        manifest["main"] = generate_main(root)
        print(f"main: {manifest['main']['stats']['files']} files, "
              f"{human(manifest['main']['stats']['bytes'])}", flush=True)
    if not args.skip_patho:
        manifest["patho"] = generate_patho(root)
        print(f"patho generated in {manifest['patho']['elapsed_s']:.1f}s", flush=True)
    manifest["total_elapsed_s"] = time.perf_counter() - started
    manifest["main_stats"] = stats_for(root / "main") if (root / "main").exists() else None
    manifest["total_stats"] = stats_for(root)
    manifest_path = root / "manifest.json"
    manifest_path.write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    print(json.dumps({
        "root": str(root),
        "manifest": str(manifest_path),
        "main_files": manifest["main_stats"]["files"] if manifest["main_stats"] else None,
        "main_bytes": manifest["main_stats"]["bytes"] if manifest["main_stats"] else None,
        "total_files": manifest["total_stats"]["files"],
        "total_bytes": manifest["total_stats"]["bytes"],
        "elapsed_s": manifest["total_elapsed_s"],
    }, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
