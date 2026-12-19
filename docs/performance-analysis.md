# UltimateSearch performance analysis

Date: 2026-12-19  
Repository: `C:\Data\Repos\UltimateSearch`  
Commit: `59679b54d8b7415017f4fe7a577f5180afc13461` (initial release)  
Scope: release-build measurements plus dev-only instrumentation; no production
behavior was changed and no optimization was implemented.

> **Follow-up implementation update (2026-12-19):** recommendation 1 was
> implemented after this analysis. `SearchPlan::run` now searches files on
> worker threads while preserving sorted result order, and `FileCache` is
> internally sharded with its global capacity and clear-all policy intact. The
> cold literal main-corpus search dropped from 356.3 ms to 146.1 ms (and a
> same-binary serial-versus-parallel A/B measured 366.5 -> 128.8 ms). See
> "Follow-up: parallel SearchPlan implementation" at the end of this document.

---

## Executive summary

UltimateSearch's search engine is **fast per file and slow per tree**. On the
103.5 MiB (108,542,230 bytes) / 10,500-file main corpus, a cold-cache literal search completed in
**356.3 ± 10.3 ms** (five fresh processes), and the stock release ripgrep
reference completed the same single-threaded search in **353.1 ± 12.2 ms**.
With ripgrep's default parallelism it took **120.4 ± 2.3 ms**. A dev-only
parallel prototype using the same embedded crates, with no cache and no sorting,
completed the same search in **139.0 ± 5.1 ms**. The dominant engine problem is
therefore not the matching code: the application walks and searches on one
thread, leaving 15 of 16 logical CPUs unused.

The Total Commander plugin has a different dominant problem. A warm per-file
cache hit still costs **~34 µs per `ContentGetValueW` call**. Roughly **15.9 µs**
of that is charged before the target file is even stat'd: converting the UTF-16
path, stat'ing `rg_tc.ini` on every call, taking the global pattern-cache mutex,
and cloning the snapshot. The plugin's 4,096-entry cache is smaller than an
ordinary large directory: repeating a 10,500-file traversal produced no speedup
at all (pass 0 and pass 1 both ~0.7-0.8 s per field; the equivalent core cache
measured **0 hits, 10,500 misses and 2-3 clear-all operations per pass**). Eight
threads on the same large file also caused eight concurrent scans because there
is no in-flight/single-flight deduplication.

The UI is not where the main CPU problem is. Its virtualized result pane kept
p95 update time below **~0.7 ms** while 20,000 files streamed and while 632k
result rows were displayed; a 3-second post-completion repaint test averaged
**~0.13 ms** per frame. Memory is the UI issue: the 50,000-entry cache retains
full result text across queries. Six distinct queries over the same tree peaked
at **466.4 MiB working set** before a clear-all dropped the live cache entries.
A 512 MiB file took **~80 ms** to scan, and cancelling during that scan took
**46-56 ms** after the cancel request because cancellation is only checked
between files, not inside a file.

The top findings, ranked by estimated impact, are:

1. **Single-threaded walk + search.** 356 ms serial vs 139 ms parallel prototype
   vs 120 ms ripgrep default; ripgrep single-threaded (353 ms) matches the
   engine, proving the gap is parallelism rather than matching throughput.
2. **WDX per-call fixed overhead and 4,096-entry clear-all cache.** ~16 µs
   before the file stat, ~34 µs warm hit, and zero effective reuse on a
   10,500-file tree. Concurrency is also serialized by the global pattern/cache
   mutexes, and duplicate same-file scans are not coalesced.
3. **The per-file cache removes scanning, not walking/metadata.** A warm repeat
   is 29.6 ms for 10,500 files, of which the sorted walk alone is 24.5 ms and
   cache-key/lookup is only ~3.5 ms. Clear-all at capacity makes large working
   sets thrash; the 50k UI cache also grows by retaining full results across
   queries.
4. **Result materialization and fuzzy matching cost.** A dense 4 MiB file
   (53.8k hits) took 14.1 ms and 20.4 MiB peak. Dense fuzzy content on the main
   corpus took **2,007 ms** versus **407 ms** literal, and the matcher re-runs
   over matched lines to compute highlight spans. Dense context-10 output
   produced 2.07M result lines and **307 MiB** peak working set.
5. **Cancellation granularity on large files.** UI cancellation is ~7 ms for
   small files, but 46-56 ms for a 512 MiB file because the searcher is not
   interruptible within a file.

UI startup is dominated by eframe/window initialization (first frame **~130-155
ms** steady state) rather than application code; settings parsing and editor
auto-detection cost **~0.3 ms**. The first scan after corpus creation and the
first launch of a freshly copied executable were much slower (44.8 s and 250 ms
to first frame respectively); those first-access outliers are kept separate from
the steady-state matrix and are consistent with real-time antivirus scanning.

---

## Methodology and environment

### Environment

| Component | Value |
|---|---|
| CPU | AMD Ryzen 7 9700X, 8 cores / 16 logical processors, 3.8 GHz base, 32 MiB L3 |
| RAM | 64 GiB (2 x 32 GiB DDR5-4800) |
| OS | Windows 11 Home, version 10.0.26300, 64-bit |
| System disk | Patriot P400L 2 TB NVMe, NTFS, ~720 GB free |
| GPU | NVIDIA GeForce RTX 5070 Ti, driver 32.0.16.1088 |
| Rust | rustc 1.100.1 (20ddd0171 2026-11-25), LLVM 23.1.5, `x86_64-pc-windows-msvc` |
| Cargo | 1.100.1 (3acc79c0c 2026-11-05) |
| Python / PowerShell | Python 3.13.14, Windows PowerShell 5.1.26100.10248 |
| Build profile | `opt-level = 3`, `lto = true`, `strip = true`, `codegen-units = 1` |
| Stock reference | ripgrep 16.0.0 (rev 669cb4c755) at `C:\Users\whita\.pi\agent\bin\rg.exe` |
| Host antivirus | Microsoft Defender real-time protection enabled |

`rg.exe` was used only as an external reference baseline; no runtime path in
UltimateSearch invokes it.

### Build and instrumentation model

The production code paths are the commit above. Instrumentation added for this
analysis is dev-only and feature-gated:

- `crates/rg_search_core` feature `perf-counters`: cache hit/miss/insert/clear
  counters and a bytes-scanned counter.
- `crates/ultimate_search` feature `perf-instrument`: JSONL event logging,
  env-driven auto-cancel and auto-exit, and frame timing. The feature is off by
  default; the normal release build contains none of the hooks.
- `crates/rg_search_core/examples/perf_bench.rs`: core harness.
- `crates/rg_search_core/examples/wdx_bench.rs`: real WDX DLL ABI harness.
- `scripts/perf_corpus.py`, `perf_suite.py`, `perf_ui.py`, `perf_wdx.py`,
  `perf_rg.py`: corpus generation and benchmark drivers.

Default builds and `cargo test --workspace` were run after the instrumentation
changes to confirm the normal path still builds and tests pass.

### Corpus

Generated into `%TEMP%\us_perf_corpus` by `scripts/perf_corpus.py`:

| Fixture | Files | Size / content |
|---|---:|---|
| `main/` | 11,101 | 111,238,121 bytes (106.1 MiB). 10,000 code-like files of ~10.2 KB plus 500 `node_modules` files, 300 `target` files, 200 `ignored_dir` files, 100 hidden files, and a `.gitignore`. |
| main default traversal | 10,500 | 108,542,230 bytes (103.5 MiB). Hidden, `.gitignore`d `target/`, and `ignored_dir/` skipped. |
| `patho/dense/` | 2 | 4 MiB file with every line matching `needle` (53,773 hits) and a tiny dense file. |
| `patho/many_small/` | 20,000 | ~30-byte files. |
| `patho/deep/` | 40 | 40-level directory chain, one file per level. |
| `patho/large/` | 7 | 100 MiB rare-match file, 64 MiB no-match, 64 MiB match-at-start, 16 MiB match every 10 lines, plus processing fixtures. |
| `patho/longlines/` | 2 | One 8 MiB single line and 8 x 1 MiB lines. |
| `patho/binary/` | 50 | NUL early, token after NUL. |
| `patho/utf16/` | 101 | 100 UTF-16LE BOM files plus one UTF-16BE file. |
| Whole corpus | 31,300 | 390,356,932 bytes (372.3 MiB). |

### Definitions and measurement rules

- **Cold** in the core/WDX matrices means a fresh process with an empty
  in-process `FileCache`. The Windows page cache and antivirus scan were warmed
  by a discarded warm-up process per scenario; "cold" therefore does **not** mean
  cold physical disk.
- **Warm/repeat** means later passes in the same process after the first pass
  populated the per-file cache.
- **TTFR** for core is `SearchPlan::run` start to the first `on_file` callback
  (i.e., the first matched file has been completely searched and materialized).
  UI TTFR is the instrumented `search_start` event to the first
  `first_result_painted` event.
- **Peak working set** is `PROCESS_MEMORY_COUNTERS.PeakWorkingSetSize` for the
  core harness. UI working set was sampled externally every 5 ms and also
  includes the GPU/egui process baseline. Working set is not private heap.
- **Throughput** is metadata bytes of scanned candidate files divided by elapsed
  time. Warm-cache MB/s is logical throughput, not disk throughput.
- Core scenarios used 2-5 cold processes and 4-15 warm samples depending on
  cost; UI cases were repeated where practical and frame statistics aggregate
  hundreds of frames; WDX scenarios were run three times.
- Cache counters are produced only when the benchmark is built with
  `perf-counters`; the counter code is not part of the normal profile.
- No ETW/WPA/xperf CPU-symbol profile was available in the session. `wpr.exe`
  exists, but WPA and elevation were not available. Substitutes: per-phase
  instrumentation, wall/CPU/working-set counters, per-call distributions, and
  decomposition harnesses (walk-only, files-only, key lookup, parallel
  prototype). These are reproducible substitutes, not sampled call stacks.

### Reproduction commands

Run from the repository root in PowerShell. Cargo was not on `PATH` in this
session, so the toolchain bin directory was added explicitly.

```powershell
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
cargo build --release

$corpus = Join-Path $env:TEMP "us_perf_corpus"
python .\scripts\perf_corpus.py --root $corpus --force

cargo build --release -p rg_search_core --example perf_bench --features perf-counters
python .\scripts\perf_suite.py `
  --corpus $corpus `
  --bench .\target\release\examples\perf_bench.exe `
  --out (Join-Path $env:TEMP "us_perf_results")

cargo build --release -p rg_search_core --example wdx_bench
python .\scripts\perf_wdx.py `
  --dll .\dist\rg_tc.wdx64 `
  --bench .\target\release\examples\wdx_bench.exe `
  --corpus $corpus `
  --out (Join-Path $env:TEMP "us_perf_wdx")

cargo build --release -p ultimate_search --features perf-instrument
python .\scripts\perf_ui.py `
  --exe .\target\release\UltimateSearch.exe `
  --corpus $corpus `
  --out (Join-Path $env:TEMP "us_perf_ui")

python .\scripts\perf_rg.py `
  --rg "C:\Users\whita\.pi\agent\bin\rg.exe" `
  --corpus $corpus `
  --out (Join-Path $env:TEMP "us_perf_rg")
```

Representative direct harness invocations:

```powershell
# Core cold + warm cache (same query, same process; first trial cold).
.\target\release\examples\perf_bench.exe search `
  --root "$corpus\main" --pattern "RARE_NEEDLE_7f3a" `
  --mode literal --case sensitive --context 0 `
  --trials 4 --use-cache true --cache 50000 --retain true

# Parallel prototype: no sort, no filters, per-thread searchers.
.\target\release\examples\perf_bench.exe parallel `
  --root "$corpus\main" --pattern "RARE_NEEDLE_7f3a" `
  --mode literal --case sensitive --context 0 `
  --trials 5 --use-cache false --threads 16

# Multiple distinct queries sharing the 50k UI-sized cache.
.\target\release\examples\perf_bench.exe multi `
  --root "$corpus\main" `
  --patterns "needle|compute|NEEDLE_NODE_MODULES|RARE_NEEDLE_7f3a|NEEDLE_TARGET|NEEDLE_HIDDEN" `
  --mode literal --case sensitive --context 2 --cache 50000

# WDX sequence through the real DLL export.
.\target\release\examples\wdx_bench.exe sequence `
  --dll "$env:TEMP\us_perf_wdx_xxx\rg_tc.wdx64" `
  --files "$env:TEMP\us_perf_wdx_xxx\small.txt" `
  --field both --passes 2
```

To reproduce the "fixed overhead without file stat" microbenchmark, copy the
DLL and `rg_tc.ini` to a temp directory, set `Pattern=` (empty), and run
`wdx_bench.exe baseline --field 0 --calls 200000 --file <existing-file>`, then
restore the INI. The detailed WDX results were collected with the scripts above;
the sequence scenarios reset the INI before each fresh process.

The benchmark scripts create all fixtures under `%TEMP%`, copy the DLL/executable
to temporary directories, leave the user's Total Commander configuration and the
running Total Commander instance untouched, and never scan `C:\`.

---

## Benchmark matrix

### Main corpus: query, cache, and result-size scenarios

Values are mean ± sample stdev (n samples). `Repeat` is the same process after
trial 0. `WS` is peak working set. Cache entries are hits/misses; clears are
clear-all operations in that pass.

| Scenario | Cold ms | Repeat ms | TTFR cold/repeat ms | Peak WS cold/repeat MiB | Cache cold -> repeat |
|---|---:|---:|---:|---:|---|
| Literal rare (`RARE_NEEDLE_7f3a`), ctx 0 | 356.3 ± 10.3 (5) | 29.6 ± 1.6 (15) | 20.7 / 3.8 | 11.3 / 11.4 | 0/10500 -> 10500/0 |
| Literal no-match, ctx 0 | 356.1 ± 9.3 (5) | 30.2 ± 2.0 (15) | — | 11.2 / 11.3 | 0/10500 -> 10500/0 |
| Regex rare, ctx 0 | 356.5 ± 9.0 (5) | 29.5 ± 1.4 (15) | 21.0 / 3.8 | 11.4 / 11.5 | 0/10500 -> 10500/0 |
| Fuzzy rare (`RARENEEDLE`), ctx 0 | 465.3 ± 7.5 (5) | 30.1 ± 1.2 (15) | 27.8 / 3.9 | 13.1 / 13.1 | 0/10500 -> 10500/0 |
| Literal dense (`needle`), ctx 0 | 406.6 ± 15.3 (5) | 31.3 ± 0.9 (15) | 2.1 / 1.3 | 51.8 / 52.1 | 0/10500 -> 10500/0 |
| Literal dense, ctx 2 | 479.3 ± 5.5 (3) | 34.9 ± 2.8 (9) | 2.0 / 1.3 | 103.1 / 103.3 | 0/10500 -> 10500/0 |
| Literal dense, ctx 10 | 620.6 ± 4.2 (2) | 39.6 ± 1.4 (4) | 2.1 / 1.5 | 307.1 / 307.2 | 0/10500 -> 10500/0 |
| Fuzzy dense (`needle`), ctx 0 | 2007.1 ± 29.9 (2) | 33.4 ± 3.3 (4) | 2.5 / 1.2 | 19.8 / 19.8 | 0/10500 -> 10500/0 |
| Literal rare, include `*.rs` | 72.5 ± 1.5 (3) | 29.5 ± 1.9 (9) | 4.8 / 4.1 | 6.7 / 6.8 | 0/1250 -> 1250/0 |
| Literal dense, exclude `node_modules` | 391.0 ± 10.3 (3) | 35.6 ± 2.9 (9) | 2.0 / 1.3 | 50.5 / 50.8 | 0/10000 -> 10000/0 |
| Literal rare, cache 4,096 | 349.1 ± 4.1 (3) | 356.8 ± 12.5 (9) | 21.1 / 19.5 | 8.5 / 8.5 | 0/10500 -> 0/10500; 2.0-2.7 clears/pass |
| Literal rare, no cache | — | 347.4 ± 8.4 (9) | — / 19.8 | — / 6.0 | no cache |
| Literal no-match, no cache | — | 354.2 ± 17.5 (9) | — | — / 5.9 | no cache |

Result sizes behind the rows:

- Dense ctx 0: 103,500 hit lines, 4.94 MiB text; dense ctx 2: 517,500 result
  lines, 25.2 MiB text; dense ctx 10: 2,070,500 result lines, 101.2 MiB text.
- Fuzzy dense: 13,545 hit lines but 2,007 ms cold, showing the per-line fuzzy
  cost is mostly matcher work, not result volume.
- Include `*.rs` reduced scanned files from 10,500 to 1,250 and cold time from
  356 ms to 72.5 ms, but the warm floor stayed at 29.5 ms because the walker
  still visits and filters all entries.
- Excluding `node_modules` removed 500 scanned files; cold time fell only
  ~10 ms relative to the dense baseline.

### Filters and toggles

| Scenario | Files scanned | Matches | Cold ms | Repeat ms | Cache cold -> repeat |
|---|---:|---:|---:|---:|---|
| hidden off, token in `.hidden/` | 10,500 | 0 | 361.4 ± 11.5 (3) | 30.2 ± 1.5 (9) | 0/10500 -> 10500/0 |
| hidden on, token in `.hidden/` | 10,601 | 100 | 368.5 ± 3.5 (3) | 30.4 ± 2.2 (9) | 0/10601 -> 10601/0 |
| gitignore on, token in ignored dirs | 10,500 | 0 | 359.4 ± 12.6 (3) | 30.1 ± 3.0 (9) | 0/10500 -> 10500/0 |
| gitignore off, token in ignored dirs | 11,000 | 200 | 355.8 ± 5.1 (3) | 18.2 ± 0.4 (9) | 0/11000 -> 11000/0 |

The gitignore-off repeat is faster than gitignore-on (18.2 vs 30.1 ms) because
the walker no longer parses and checks `.gitignore` rules; it scans 500 more
files yet does less per-entry ignore work.

### Decomposition, parallelism, and key lookup

| Measurement | n | Mean ± sd ms | Throughput | CPU ms | Peak WS MiB |
|---|---:|---:|---:|---:|---:|
| Walk only, 10,500 files, sorted | 5 | 24.5 ± 1.0 | 429,535 files/s; 4,235 MB/s | 21.9 | 5.7 |
| Walk only, unsorted | 5 | 20.5 ± 0.8 | 513,254 files/s; 5,060 MB/s | 18.8 | 5.4 |
| Per-file scan only, rare (no walk/cache) | 5 | 309.8 ± 11.1 | 33,927 files/s; 334 MB/s | 306.2 | 7.4 |
| Per-file scan only, dense ctx 0 | 5 | 338.9 ± 13.2 | 31,021 files/s; 306 MB/s | 321.9 | 7.3 |
| Parallel prototype, no cache, rare, 16 threads | 5 | 139.0 ± 5.1 | 75,625 files/s; 746 MB/s | 862.5 | 9.6 |
| Parallel prototype, no cache, dense, 16 threads | 5 | 141.6 ± 2.5 | 74,168 files/s; 731 MB/s | 912.5 | 10.2 |
| Parallel prototype, shared cache, rare, cold | 1 | 140.2 | 74,904 files/s; 738 MB/s | 828.1 | 14.3 |
| Parallel prototype, shared cache, rare, warm | 3 | 14.7 ± 0.6 | 713,510 files/s; 7,034 MB/s logical | 83.3 | 16.4 |

The prototype used `ignore::WalkBuilder::build_parallel` with per-thread
`FileSearcher`s, a shared `FileCache`, 16 threads, no sorting, no glob/filename
filters, no UI callbacks, and no result retention. It is a ceiling probe, not a
production patch. Its 139 ms wall time consumed ~862 ms of CPU, versus 347 ms
CPU for the 356 ms serial search: it uses more CPU but reduces wall time.

Cache-key microbenchmark on the same 10,500 files (warm, full cache):

- Construct 10,500 `FileCacheKey`s: **0.43-0.55 ms**.
- Construct key + `FileCache::get` (all 10,500 hit): **2.08-3.35 ms**.
- So the whole key/lookup path is ~3-3.5 ms of the 29.6 ms warm search; the
  remaining ~24.5 ms is the sorted walk plus per-file metadata and callback
  overhead.

### Pathological fixtures

| Fixture / query | Files | Result | Cold ms | Repeat ms | Peak WS MiB |
|---|---:|---|---:|---:|---:|
| 20,000 tiny files, `needle` | 20,000 | 20,000 hits; 0.31 MiB text | 667.6 ± 25.1 (3) | 32.8 ± 2.7 (9) | 24.8 / 25.3 |
| Deep tree, 40 levels, `needle` | 40 | 40 hits | 6.9 ± 0.5 (3) | 4.0 ± 0.1 (9) | 5.6 / 5.8 |
| 50 binary files, token after NUL | 50 | 0 hits (skipped) | 3.9 ± 1.1 (3) | 1.1 ± 0.3 (9) | 5.4 / 5.5 |
| 101 UTF-16 files, `needle` | 101 | 10,001 hits | 6.9 ± 0.8 (3) | 0.9 ± 0.1 (9) | 7.2 / 7.2 |
| Long lines: one 8 MiB line + 8 x 1 MiB, token in each | 2 | 9 result lines; 16 MiB text | 14.2 ± 0.1 (2) | 1.1 ± 0.3 (4) | 37.4 / 37.4 |
| Dense 4 MiB file, `needle` | 1 | 53,773 hits; 3.95 MiB text | 14.1 ± 0.2 (3) | 0.8 ± 0.1 (9) | 20.4 / 20.4 |
| 100 MiB rare match near EOF | 1 | 1 hit | 19.0 ± 0.8 (3) | 0.84 ± 0.17 (9) | 5.9 / 5.9 |
| 64 MiB no-match | 1 | 0 hits | 13.0 ± 1.1 (3) | 0.93 ± 0.18 (9) | 6.4 / 6.4 |
| 64 MiB match at first line | 1 | 1 hit (first line) | 12.8 ± 0.9 (3) | 0.83 ± 0.14 (9) | 6.4 / 6.4 |
| 16 MiB match every 10 lines | 1 | 24,673 hits; 1.58 MiB text | 12.1 ± 0.4 (3) | 0.95 ± 0.17 (9) | 17.7 / 17.7 |

The large single-file rows include only a single file and a warm OS cache, so
13-19 ms for 64-100 MiB reflects ~5 GB/s logical scan speed, not a bottleneck.
The many-small row is the opposite shape: 20,000 opens/metadata operations in
668 ms, a per-file wall cost of ~33 µs, with almost no text.

### Stock ripgrep reference baseline

All runs used `--no-config --no-messages --color never --no-require-git`
(`--no-require-git` matches the engine's `require_git(false)` behavior, so the
same 10,500 candidate files are considered). Output was discarded during timing.
Five trials per command; times are mean ± sd.

| Command | Semantics | Mean ms | SD | Output lines |
|---|---|---:|---:|---:|
| `rg --files` (default 16 threads) | file listing | 15.5 | 0.45 | 10,500 |
| `rg --files --threads 1` | file listing, single thread | 28.4 | 0.58 | 10,500 |
| `rg -F -l RARE_NEEDLE_7f3a` | file list, literal rare | 120.4 | 2.27 | 100 |
| same, `--threads 1` | file list, literal rare | 353.1 | 12.22 | 100 |
| `rg -F -l ZZZ_NOT_PRESENT_9417` | file list, no match | 126.1 | 4.06 | 0 |
| `rg -F -l needle` | file list, dense | 128.4 | 3.72 | 10,500 |
| `rg -F --count-matches needle` | all match counts | 123.0 | 3.68 | 10,500 |
| `rg -e RARE_NEEDLE_[0-9a-f]{4} -l` | regex, file list | 123.5 | 2.75 | 100 |

These are not identical semantics: `-l` lists files and can stop after a confirmed
file match, and ripgrep has no equivalent to the UI's fuzzy content mode or
result-line context. They are a reference for the engine's walk+scan ceiling.
The single-threaded reference (353 ms) is effectively identical to the engine's
356 ms, while default ripgrep (120 ms) is 2.7x faster than the serial engine and
still ~1.15x faster than the simple parallel prototype (139 ms).

### UI measurements

Steady-state startup used one discarded warm-up launch of the copied executable.
"First frame" is process launch to the first egui `update`; TTFR is search start
to first painted result; done is search start to the `done_received` event.

| Case | n | First frame ms | TTFR ms | Done ms | Active update p95 ms | Post-done render p95 ms | Peak WS MiB | Rows / files |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| no-match startup/idle | 3 | 134.5 (130.0-141.0) | — | 405.5 (396.7-414.4) | 0.13 | 0.011 | 91.8 | 0 / 0 |
| rare stream (100 hits) | 3 | 135.7 (131.8-140.1) | 33.9 (32.7-35.4) | 408.0 (390.7-432.7) | 0.22 | 0.063 | 92.8 | 499 / 100 |
| dense ctx 2, 3 s hold | 2 | 141.4 (140.3-142.4) | 33.0 (32.5-33.4) | 519.8 (506.7-533.0) | 0.54-0.63 | 0.068-0.069 | 203.7-203.8 | 631,899 / 10,500 |
| 20,000 tiny files | 2 | 155.2 (154.7-155.7) | 31.2 (29.9-32.6) | 705.6 (705.1-706.0) | 0.22 | 0.063 | 110.1 | 99,999 / 20,000 |
| cancel while dense results queue | 2 | 137.8 (131.8-143.9) | 17.7 (3.7-31.7) | 161.3 (160.2-162.5) | 0.67-0.73 | 0.072 | 119.1-120.0 | 168k-173k / ~2.9k |
| cancel while scanning 512 MiB | 3 | 136.0 (132.2-139.1) | — | 82.5 (79.6-87.2) | 0.19 | 0.011 | 82.2 | 0 / 0 |
| 4 x 64 KiB long lines | 2 | 134.2 (131.2-137.1) | 21.9 (8.2-35.5) | 16.7 (2.9-30.6) | post-done update p95 0.89-1.08, max 5.0-5.4 | 0.79-0.97 | 214.8-220.0 | 5 / 1 |

Additional UI facts from the event logs:

- Frame cadence while active and during the hold was **~7.0 ms** (about 144 Hz),
  not 40 ms; the active spinner animation (`app.rs:821`) keeps repainting faster
  than the explicit 40 ms request. `dt_ms` p95 was ~7.1 ms.
- Dense ctx 2 active phase: 70-74 frames, ~10.4k messages consumed, max 383-460
  messages in one frame; **no frame hit the 512-message cap**. Active update
  mean 0.29-0.31 ms, max 2.1-2.7 ms. Post-done 3 s hold: 433 frames, update mean
  ~0.13 ms, max 0.33 ms. The large result view is fully virtualized and cheap to
  paint; its cost is memory.
- Many-small active phase: 99 frames, up to 512 messages in one frame; the
  512-message cap was hit once in each of the repeated runs (the first run
  peaked at 469), update max 0.49 ms. The UI kept up with the 20,000-file
  producer.
- Cancellation of dense results: cancel was requested at 153-156 ms with
  ~2,900 files / 168k-173k rows already appended; `cancel_to_done` was
  **6.9-7.2 ms**. Worker and UI mostly kept pace, so there was no deep backlog.
- 512 MiB file cancellation: cancel was requested at 31-33 ms (20 ms env delay
  plus frame boundary); worker stopped after the file finished; `cancel_to_done`
  was **46.3-56.0 ms**. This is the measured worst case of current-file
  granularity, not a UI event-loop problem.
- Long 64 KiB lines: four result rows raised peak working set by ~123 MiB over
  the ~92 MiB UI baseline and pagefile peak to ~253 MiB; post-done render p95
  was 0.79-0.97 ms with a 5 ms max at 144 Hz. This is noticeably heavier than
  normal lines but still not a frame-rate collapse at 64 KiB. Larger lines are
  untested (see hypotheses below).
- Startup: `startup_config_done` took 0.27-1.04 ms; `app_new_end` took ~1.4 ms;
  first `process_main` event was 9-11 ms after launch (after the discarded
  warm-up), while first frame was 130-155 ms. The first launch of a freshly
  copied executable was an outlier: 91 ms to the first event and 250.7 ms to
  first frame, consistent with first-access scanning of the new binary.

### WDX ABI measurements

All calls were made through the real `rg_tc.wdx64` export via
`ContentGetValueW` in a fresh process per scenario. The DLL and `rg_tc.ini`
were copies in a temp directory. Three process-level repetitions were run for
the sequence scenarios; per-call median/p95 come from the calls within a pass.
The first call of a process includes lazy initialization/regex compilation and
was 0.8-1.1 ms in the small-file scenarios.

#### Fixed per-call overhead

| Call pattern | Median µs | Mean µs | p95 µs | Interpretation |
|---|---:|---:|---:|---|
| Invalid field index 99 | below 0.1 | 0.024 | 0.1 | FFI/call overhead is negligible; timer resolution hides it |
| Field 0 with empty pattern (path conversion + INI stat + pattern mutex; no target stat) | 15.9 | 16.77 | 18.7 | ~16 µs paid before the target file is touched |
| Field 0, nonexistent target (+ target metadata stat) | 24.3-24.7 | 25.85 | 29.7 | Target stat adds ~8-9 µs |
| Warm cache hit, FirstMatch (1 file x 1,000 repeats) | 33.6 | 36.8 | 39.4 | ~34 µs per warm `ContentGetValueW` |
| Warm cache hit, Matches (1 file x 1,000 repeats) | 33.6 | 36.0 | 41.0 | same fixed path for the boolean field |
| Cold FirstMatch, 10 KiB file (10,500-file pass, median) | 63-70 | — | 81-101 | cache miss adds file open/scan/insert |
| Cold Matches, 10 KiB file (10,500-file pass, median) | 61-64 | — | 82-110 | same miss path; field 1 has its own call |

The empty-pattern number uses a valid INI but no snapshot, so it exits before
`fs::metadata(&path)`. The missing-file number includes path conversion, INI
stat, pattern-cache lock, and the failed target stat. The difference shows that
the INI metadata/pattern path, not the ABI or matching, is the fixed cost.

#### Cache-pass behavior

| Scenario | Files / calls per pass | Pass 0 wall ms | Pass 1 wall ms | Pass 0 median µs | Pass 1 median µs | Note |
|---|---:|---:|---:|---:|---:|---|
| Small FirstMatch | 3,000 / 3,000 | 207-238 | 108-118 | 64-73 | 35-36 | fits in 4,096 cap; repeat gets hits |
| Small Matches | 3,000 / 3,000 | 199-211 | 109-123 | 61-65 | 35-36 | same |
| Small both fields | 3,000 / 6,000 | 313-324 | 210-214 | 63 (FirstMatch) | 35 | first field scans, second hits cache |
| Large FirstMatch | 10,500 / 10,500 | 710-793 | 709-747 | 63-66 | 63-64 | pass 1 is not warm: 4,096 cap clear-all |
| Large Matches | 10,500 / 10,500 | 682-767 | 693-738 | 61-64 | 62-64 | same |
| Large both fields | 10,500 / 21,000 | 1,085-1,172 | 1,100-1,131 | 62-64 | 62-64 | ~1.1 s per pass (21k calls per pass) |
| 100 MiB rare match at EOF | 1 / 2 calls | 17.6-20.8 (FirstMatch) | 44-53 µs (FirstMatch) | 19,409 (mean, n=3) | 46.9 (mean) | Matches second field after FirstMatch was 146-150 µs cold, 37-38 µs warm |
| 64 MiB no-match | 1 / 2 calls | 12.4-13.8 ms | 40-44 µs | 12,916 | 42.7 | no match still scans whole file, then caches empty result |
| 64 MiB match at line 1 | 1 / 2 calls | 0.75-0.90 ms | 41-44 µs | 806 | 42.5 | stop-after-first exits early |
| 4 MiB dense file | 1 / 2 calls | 0.81-1.02 ms | 41-42 µs | 922 | 41.3 | first match is very early; first call dominated by fixed cost |

The large-list pass timing is consistent with the cache's fixed 4,096-entry
capacity. The core equivalent with `cache 4096` measured zero hits on both
passes, 10,500 misses, and 2-3 clear-all operations per pass. The 10,500-file
WDX passes also show no meaningful pass-1 improvement (median 63 vs 66 µs and
wall 709 vs 763 ms for FirstMatch; Matches and both are similar).

#### Concurrency and duplicate work

| Scenario | Threads | Wall ms (pass 1 unless noted) | Per-call median µs | p95 µs | Scaling note |
|---|---:|---:|---:|---:|---|
| 3,000 distinct files, FirstMatch | 1 | 112.1 | 35.6 | 44.7 | baseline |
| same | 4 | 41.0 | 48.0 | 91.5 | ~2.7x wall throughput |
| same | 8 | 51.6 | 128.9 | 213.5 | ~2.2x wall; median latency 3.6x |
| 4,000 calls to one small file | 1 | 142.4 | 33.0 | 38.6 | warm cache |
| same | 8 | 73.8 | 134.6 | 242.6 | ~1.9x wall; median 4.1x |
| 4,000 calls, both fields, one file | 1 | 275.0 | 32.7 | 36.7 | 8,000 calls |
| same | 8 | 145.8 | 131.9 | 267.5 | ~1.9x wall; both fields still 2 calls |
| 8 calls to the same 100 MiB file | 1 | 18.2 | ~37 (7 hits) | — | one cold scan + 7 cache hits |
| same | 8 | 24.5 | ~24,442 | — | all 8 threads scan concurrently; wall is 1.35x slower and CPU ~8x |

The global `PATTERN_CACHE` mutex, the global `FileCache` mutex, and the
per-call `fs::metadata` on the INI are the serialization points. The same-large
test shows missing single-flight deduplication: all eight threads miss the cache
and scan the same 100 MiB file. Pattern reload itself is cheap when it happens:
initial cold call 4.7-6.0 ms, a changed-pattern call 0.30-0.99 ms, and repeating
the same unchanged pattern 0.039-0.060 ms. Reload is not the problem; checking
for it on every call is.

The existing `scripts/test_wdx.py` path passed in all three runs:
**0.371-0.397 s** wall, return code 0. That time includes the script's own
fixture setup and sleep-based pattern-reload checks and is not a per-call
latency measurement; it verifies ABI, bounds, truncation, Unicode, binary,
UTF-16, and reload behavior end to end.

---

## Per-module hotspot analysis

### `rg_search_core/src/search.rs`: the whole tree is single-threaded

`SearchPlan::run` builds a serial walker with `WalkBuilder::new` and
`walk_builder.build()` (`search.rs:414-439`), then consumes entries in a plain
`for` loop. It configures `sort_by_file_path` (`search.rs:424`), calls
`entry.metadata()` for every file (`search.rs:464`), applies the filename filter
(`search.rs:458-461`), and then calls one `Runner::process` (`search.rs:472`).
`Runner` owns one `FileSearcher` (`search.rs:488-490`); there is no worker pool
and no parallel walker. The code path is therefore one core doing directory
reads, metadata, open/read, matching, result construction, and cache writes.

Why this is the top bottleneck: the serial search consumed **347 ms CPU in
356 ms wall** on the main corpus, while the parallel prototype used **862 ms
CPU in 139 ms wall**. The single-threaded ripgrep reference (353 ms) matches the
engine almost exactly, and parallel ripgrep (120 ms) is close to the prototype.
The matching crate is therefore not the limiting factor; concurrency is.
`sort_by_file_path` also forces deterministic traversal order and is not usable
with the ignore crate's parallel walker without accepting a different ordering
or sorting results afterward. Sorting itself costs ~4 ms (24.5 ms sorted vs
20.5 ms unsorted walk); it is not the main reason for the 2.5x gap.

`Runner::process` (`search.rs:505-532`) always constructs `FileCacheKey` before
checking whether the cache can answer (`search.rs:515-517`), and on a miss it
searches and then stores the entire `FileSearchResult` (`search.rs:520-523`).
On a hit it still calls the user callback for every matched file; the UI then
re-appends every row. The cache lookup itself is cheap (key + get ~3.5 ms for
10,500 files), but the traversal and callback replay are not.

### `rg_search_core/src/search.rs`: result collection and double matching

`CollectSink::push_line` (`search.rs:202-211`) converts every match/context
line into an owned `String` via `display_text` (`search.rs:250-258`), then, for
matched lines, calls `self.matcher.find_spans(&text)` (`search.rs:205`). The
searcher has already evaluated the matcher to decide the line matched; this
second call re-runs the regex or fuzzy algorithm to get highlight byte ranges.
`ContentMatcher::find_spans` calls `RegexMatcher::find_iter` over the whole
line (`matcher.rs:97-113`), and the fuzzy version calls `fuzzy_indices` again
(`matcher.rs:167-183`). That is deliberate for highlights, but it is duplicate
work on every matched line.

`build_result` sorts `RawLine`s by line number (`search.rs:269`) even though the
searcher emits increasing line numbers, then dedups. For dense files this adds
a sort proportional to result lines. The result also stores full text for every
line, even if the UI will clip it horizontally or the WDX plugin will truncate
it to its output buffer. Context lines (`search.rs:231-239`) are also converted
to owned strings and retained, which is why context 2 raised dense working set
from 52 MiB to 103 MiB and context 10 to 307 MiB.

The sink returns `false` from `matched` only for the stop-after-first mode
(`search.rs:218-221`). The WDX plugin uses that mode and reuses one result for
both fields; the UI uses the full scan.

### `rg_search_core/src/search.rs`: filters

Include/exclude globs are implemented with `OverrideBuilder` and a
`filter_entry` callback (`search.rs:425-437`, `554-578`). This preserves the
required semantics (include globs do not un-ignore hidden/gitignored files), but
the callback runs for every directory entry. The measured result is that an
include glob can cut file reads (`*.rs`: 10,500 -> 1,250 files, 356 -> 72.5 ms
cold) while the warm walk floor stays ~29.5 ms because all entries are still
visited and matched. The filename filter is similar: plain substrings use a
`GlobSet`, while fuzzy file names allocate `file_name.to_owned()` for every file
and call `SkimMatcherV2::fuzzy_match` (`search.rs:669-689`). The fuzzy filename
path is a per-entry cost even on cache hits; it was not part of the primary
matrix.

### `rg_search_core/src/matcher.rs`: fuzzy matching is the expensive mode

For fuzzy content, `find_candidate_line` calls `fuzzy_indices` to confirm a line
and returns a confirmed match (`matcher.rs:135-144`), then `find_at` and
`find_spans` both call `fuzzy_indices` again (`matcher.rs:148-183`). Each call
also builds `char_offsets` as a `Vec<usize>` of every character offset
(`matcher.rs:186-188`). On the main corpus, fuzzy rare took 465 ms versus 356 ms
literal (31% slower); fuzzy dense took **2,007 ms** versus 407 ms literal
(4.9x). This is CPU-bound (1,969 ms CPU in 2,007 ms wall), unlike the large-file
rows which are dominated by I/O/kernel work. Fuzzy mode is therefore the one
content mode where per-line matcher work is a primary throughput cost.

Regex and literal are effectively identical for the rare query (356.5 vs
356.3 ms); regex compilation is not expensive (plan creation 0.06-0.22 ms), and
fixed-string vs regex matching does not dominate. For dense lines the regex
highlight re-scan contributes to the 407 ms dense time, but the bigger dense
costs are output materialization and retained memory.

### `rg_search_core/src/cache.rs`: clear-all and no memory budget

`FileCacheKey` contains the path, size, modification time, and a cloned
`FileSearchSpec` (`cache.rs:16-33`); every lookup therefore clones the pattern
string and path via `FileCacheKey::new`. `FileCache` is one global
`Mutex<HashMap<...>>` (`cache.rs:39-40`). `get` locks for every file
(`cache.rs:68-73`). `insert` clears the entire map when
`entries.len() >= max_entries` and the key is new (`cache.rs:86-93`). There is
no byte budget, LRU, or per-generation eviction.

Measured consequences:

- UI-sized capacity 50,000 with 10,500 files gives full hits on repeats, but
  distinct queries accumulate entries. Six distinct queries over the same tree
  peaked at **466.4 MiB working set**; the fifth query hit the 50k limit and
  cleared, dropping live working set to 16.8 MiB, but the process peak stayed at
  466.4 MiB. The cleared memory may be reusable by the allocator, but the
  high-water mark is real.
- WDX capacity 4,096 on 10,500 files produced **zero hits on every pass** and
  2-3 clear-all operations per pass; the live cache length at pass end varied
  between 520 and 2,828 entries. Raising cache size or reducing entry size is
  necessary for full reuse on a tree larger than the cap; LRU alone does not
  help a strict full second pass when the working set exceeds capacity, though
  it would help partial/recency reuse.
- 50k entries can also hold large results: the `multi` test's `compute` query
  cached 10,500 results with ~2M hits and pushed peak working set to 450 MiB
  before the next queries. For WDX, `stop_after_first` keeps each result small
  in normal use, but a single very long matching line is still stored in full
  (see the output/truncation note below).

### `ultimate_search/src/app.rs`: UI streaming is responsive; memory is not bounded by result size

The worker sends `SearchMessage::File` for each matching file over an unbounded
`mpsc::channel` (`app.rs:383-408`). `poll_search` drains at most
`MAX_MESSAGES_PER_FRAME = 512` messages per frame (`app.rs:24`, `app.rs:438-449`).
`append_file` expands each file into `RowRef` entries (header, spacer, gap per
block, line per result line) (`app.rs:530-560`), so memory is proportional to
the entire result pane, not just visible rows. Rendering uses
`ScrollArea::show_rows` (`app.rs:892`), which is why frame time stayed low for
632k rows. The data model and the 50,000-entry cache are the memory issue.

In the tested runs the producer and consumer were comparable: dense ctx 2
consumed up to 460 messages per frame and never hit the 512 cap; 20,000 tiny
files hit the cap exactly once. A larger result-per-file workload could hit the
cap repeatedly, but `MAX_MESSAGES_PER_FRAME` was not the limiting factor in
these tests. The unbounded channel still means queued result memory can grow if
the UI falls behind in a faster/more result-heavy workload.

Per visible row, the render path allocates a path string and `LayoutJob` for
headers (`app.rs:1163-1170`), a formatted gutter string (`app.rs:1179-1189`),
and calls `expand_tabs`, which allocates an output `String` and a `map` vector
of `text.len() + 1` entries for every visible line on every frame
(`app.rs:1194`, `app.rs:1227-1266`). The measured p95 render time was still
<0.11 ms for normal rows and ~0.8-1.0 ms for 64 KiB lines, so this is a
secondary allocation/CPU cost. It becomes more important as lines approach the
1 MiB/8 MiB pathological sizes tested in the core; those larger UI views were
not run.

`context_lines` defaults to 2 and the cache is created at
`FileCache::new(50_000)` (`app.rs:177`). The cache is retained across searches;
starting a new search clears `files` and `rows` but not the old cache entries,
which is why multi-query memory can rise.

Cancellation requests are checked by the worker only at the top of the entry
loop (`search.rs:440-442`) and the top of `Runner::process` (`search.rs:505`).
The searcher itself is not interruptible; `WorkerDone` is sent after
`SearchPlan::run` returns. The 512 MiB file test measured 46-56 ms from cancel
to delivered `Done`, because the worker had to finish the current file. For
small files the measured latency was 6.9-7.2 ms.

### `rg_tc/src/lib.rs`: per-call fixed path

Every `ContentGetValueW` call goes through `content_get_value_w_impl`
(`rg_tc/lib.rs:252-323`). Before reading the target file it:

1. scans the UTF-16 path and allocates a `PathBuf` (`lib.rs:160-179`,
   `lib.rs:267`);
2. calls `current_snapshot` (`lib.rs:132-158`), which calls `fs::metadata` on
   `rg_tc.ini` (`lib.rs:134`), locks the global `PATTERN_CACHE`
   (`lib.rs:139-145`), compares mtime/len, and clones a `SearchSnapshot`
   (`lib.rs:157`; the snapshot also owns a cloned `ContentOptions`/pattern, so
   this is more than an `Arc` bump);
3. calls `fs::metadata` on the target file (`lib.rs:274`);
4. constructs a `FileSearchSpec` and `FileCacheKey` (`lib.rs:282-289`), cloning
   the pattern/options and path;
5. locks the global 4,096-entry `FILE_CACHE` (`lib.rs:44`, `lib.rs:290-296`);
6. on a miss, `search_file` constructs a fresh `FileSearcher`/`Searcher`
   (`lib.rs:293`, `search.rs:169-177`).

The empty-pattern microbenchmark measured **15.9 µs median** for steps 1-2 alone;
adding the failed target stat gave **24.5 µs**. A warm cache hit measured
**33.6 µs median** for the full path. For a boolean `Matches` query the same
path runs; field index is not part of the cache key, so a `FirstMatch` followed
by `Matches` on the same file gets the second call from cache. That is good for
field-pair cost, but both calls still pay the fixed path, and both fields are
re-requested on subsequent Total Commander refreshes.

The 4,096-entry cap plus clear-all (`cache.rs:86-93`) explains the large-list
test. The cache key includes `revision` from the INI metadata
(`lib.rs:106-114`, `options.rs:82-89`), so editing the pattern invalidates the
whole generation; old entries remain until the cap is hit. Pattern reload itself
is only 0.30-0.99 ms when it happens (and 4.7-6.0 ms for the first-call
initialization), so per-call change detection is the expensive part, not regex
compilation.

`write_utf16_buffer` allocates a full `Vec<u16>` of the returned line before
truncating and copying it (`lib.rs:197-221`). This is small for normal lines but
can copy a very long first-match line even when the output buffer is much
smaller. More importantly, the cached `FileSearchResult` stores the full first
line text (`search.rs:202-211`), not just the truncated output. A pathological
long-line file could therefore put a large string into each cache entry even
though Total Commander receives only the buffer-sized prefix.

Concurrency: the `PATTERN_CACHE` mutex is taken on every call, and `FILE_CACHE`
is one mutex. The measured 8-thread distinct-file pass-1 wall time was 51.6 ms
versus 41.0 ms at 4 threads and 112.1 ms at 1 thread; per-call median rose from
35.6 µs to 128.9 µs. Same-file 8-thread per-call median rose from 33.0 to
134.6 µs, and wall time only improved 1.9x despite 8 threads. The same 100 MiB
file requested by 8 threads was scanned eight times (per-call ~24 ms, wall
24.5 ms vs 18.2 ms for one scan plus seven hits). There is no in-flight map or
single-flight coalescing of concurrent misses.

### Startup (`main.rs`, `settings.rs`, `open.rs`)

`Startup::from_env` reads the optional INI and tries editor auto-detection
(`settings.rs:18-69`), which walks PATH candidates in `open.rs:126-160`. In this
environment `startup_config_done` took **0.27-1.04 ms** and `app_new_end` took
~1.4 ms. First `process_main` logging was 9-11 ms after launch; first frame was
**130-155 ms** steady state. The gap is eframe/window/GPU initialization, not
settings or editor detection. The first run of a freshly copied executable was
much slower (first event 91 ms, first frame 250.7 ms), consistent with
first-access scanning of the new binary. No code-side startup optimization
appears worthwhile relative to window creation.

---

## Memory and concurrency findings

### Memory

- Core search with cache and retained results peaked at **103 MiB** for dense
  ctx 2 (517k result lines), **307 MiB** for dense ctx 10 (2.07M lines), and
  **466 MiB** after six distinct queries with the 50k cache. The cache and the
  result pane share `Arc<FileSearchResult>`, so the same text is not duplicated;
  the growth is from retaining many distinct generations.
- Without retention/cache, dense ctx 2 is much smaller; the retained-result
  benchmark deliberately models the UI's `files` vector. `nocache-rare` peaked at
  ~6 MiB, showing how much of the memory is the retained/cached output rather
  than engine workspace.
- Pathological long lines: 16 MiB of matching text produced **37.4 MiB** peak
  working set even though only 9 result lines were retained. This reflects
  line buffers, owned strings, and allocator high-water behavior.
- UI baseline (no-match, empty results) was **91.8 MiB**; dense ctx 2 reached
  **203.8 MiB** (632k rows + cached results); 20,000 tiny files reached **110.1
  MiB**; 4 x 64 KiB long lines reached **214.8-220.0 MiB** (pagefile peak
  ~253-254 MiB). Virtualization keeps CPU/memory for painting low, but the
  model, cache, and text storage still scale with total results.
- WDX tests stayed modest: ~8.7 MiB for 3,000 cached files, ~11.6-13 MiB for the
  10,500-file thrash case, and ~5 MiB for the 100 MiB and 64 MiB single-file
  scans. The cache is capped at 4,096 entries, but per-entry result size is not
  bounded by bytes; a very long first-match line can make an entry large. The
  WDX cache is also not scrubbed except by clear-all, so old-revision entries
  coexist with the new generation until the cap is reached.

### Concurrency

- Engine: one worker thread; parallel prototype at 16 threads reduced wall time
  from 356 ms to 139 ms (2.56x) for rare and 407 ms to 142 ms (2.9x) for dense,
  at the cost of 2.5x more CPU. Warm-cache walking also improved from 29.6 ms to
  14.7 ms in the prototype. The prototype's shared cache mutex did not prevent
  the cold win, but a production implementation should avoid a single global
  lock since every file does a lock on hit/miss and insert.
- WDX: global pattern/cache mutexes and per-call metadata calls serialize.
  Throughput scales ~2.7x at 4 threads but only ~2.2x at 8 threads; latency rises
  3.6-4.1x at 8 threads. No single-flight for concurrent same-file misses.
- UI: one worker and one UI thread. The UI kept up with the tested producer; the
  unbounded channel is still a risk if future engines produce results faster than
  512 messages/frame can be appended, especially with larger per-file results.
  Cancellation is cooperative only between files and at entry boundaries.

---

## Prioritized recommendations

| Priority | Change | Estimated benefit | Effort | Risk | Evidence / caveat |
|---:|---|---|---|---|---|
| 1 | Parallelize the walk and search: `WalkParallel` (or parallel directory traversal) + per-thread `FileSearcher` + sharded/atomic cache inserts and lookups. Remove the strict sorted-walk requirement or sort only results needed by the UI. | ~2.5-3x wall for cold large trees (356 -> ~139 ms prototype; ripgrep default 120 ms). Warm-cache walk floor 29.6 -> ~15 ms. | Medium-high: cancellation/error aggregation, cache sharding, deterministic ordering and result callback ordering must be redesigned. | Ordering changes; cache contention if still one mutex; CPU usage rises on large trees; avoid oversubscribing small queries. | Serial CPU 347 ms / wall 356 ms; parallel prototype wall 139 ms, CPU 862 ms. Sorting alone is only ~4 ms, so preserving order in the walker is not a reason to stay serial. |
| 2 | Rework the WDX per-call hot path: stop stat'ing `rg_tc.ini` and locking the pattern cache on every call (directory-change notification or bounded-TTL snapshot); avoid cloning pattern/path per lookup (shared key generation or cache lookup without constructing full key); coalesce concurrent misses; replace clear-all with a capacity/size policy. | Warm calls can drop from ~34 us toward the ~25 us floor still implied by the target-file stat; 3000-file pass-1 108 ms vs 207 ms suggests roughly 2x for cacheable trees; 10.5k-file repeat can potentially be ~2x instead of no speedup if capacity covers the working set. 8-thread latency and duplicate same-file scans improve substantially. | Medium: reload correctness, lock-free/sharded cache, in-flight map, eviction policy, memory bound. | Stale pattern if TTL is used; memory if capacity is raised; deadlock/complexity in single-flight. Do not claim LRU alone fixes a strict second pass larger than capacity: capacity or entry size must change too. | ~15.9 us empty-pattern median, ~24.5 us with missing target, ~34 us warm hit; 0/10500 hits with 4096 cache; 8-thread same-100MiB all-scan. |
| 3 | Make cache memory bounded by bytes and by usefulness: keep only current/recent generations, evict LRU/CLOCK rather than clearing all, exclude oversized result entries or store references/truncated summaries, and give UI cache a byte budget. | Avoid the 466 MiB peak and clear-all pathologies; predictable memory under varied queries; retain high-value hot files. | Medium: size accounting, eviction, sharing with result pane; need to define which results are evictable. | Recomputation on eviction; more bookkeeping; correctness if file metadata changes. | 50k cache grew to 466.4 MiB peak over six queries, then clear-all dropped live data to 16.8 MiB. |
| 4 | Reduce result materialization and duplicate matching: avoid storing more text than the consumer needs; for fuzzy, cache the first `fuzzy_indices` result per line or avoid re-evaluating in `find_spans`/`find_at`; skip the `build_result` sort if ordering is guaranteed; consider returning only match ranges rather than full spans for unrendered rows. | Fuzzy dense up to ~4x faster (2,007 -> ~407 ms if matcher overhead is removed); dense literal 407 -> ~356 ms; less CPU and memory for high-result queries. | Medium: matcher/searcher API constraints; highlight correctness; UI still needs spans for visible rows. | Fuzzy highlight correctness; changes to public result representation; risk of losing context semantics. | Fuzzy dense 2,007 ms vs literal 407 ms; `find_spans` re-runs matcher; context 10 307 MiB, 2.07M lines. |
| 5 | Make scanning cancellable inside a file: check the atomic cancel flag in a custom reader/wrapper fed to `Searcher` (or equivalent), not only between files. | 512 MiB cancel latency 46-56 ms -> a few ms; protects responsiveness on huge files. | Medium: searcher/reader API changes, error mapping, no change for small files. | Cancellation error semantics; partial buffers; need to avoid per-byte checks. | Cancel requested at ~31-33 ms, worker done at ~80-87 ms; 46-56 ms cancel-to-done. |
| 6 | Precompute/cache per-row display data in the UI (expanded tabs, formatted gutter, header strings) or avoid allocating the full byte-to-column map for lines without tabs; keep the virtualized row model. | Lower CPU/allocation for long lines and high repaint rates; measured normal-row frame times are already sub-ms, so this is mainly insurance for very long lines. | Low-medium: cache invalidation and memory tradeoff; precomputed text may increase memory. | Memory for cached layouts; correctness on theme/font changes; not a top win for the measured normal workloads. | 64 KiB lines: post-done update p95 ~0.9-1.1 ms, max ~5 ms, +~123 MiB peak over baseline; normal dense view p95 ~0.07 ms. |
| 7 | Add performance regression coverage (see below) and preserve the decomposition scripts. | Prevents regressions in parallelism, cache sizing, WDX latency, and UI memory. | Low-medium. | Timing flakiness on shared CI; use ratios/hit counts and generous bounds. | The suite already separates walk, scan, cache, and UI phases. |

**First fix I would implement:** parallelize `SearchPlan::run` with the embedded
`ignore` parallel walker and per-thread `FileSearcher`s, backed by a sharded
cache and optional deterministic output ordering for the UI. It has the largest
measured benefit (2.5-3x wall on the main workload) and the prototype already
shows it can approach the stock ripgrep default (139 ms vs 120 ms) using only
the required embedded crates. The first follow-up should be the WDX hot path,
because its ~34 us warm call and 4,096-entry thrash are the dominant cost for
Total Commander's repeated column reads.

---

## Proposed regression benchmarks and performance tests

Manual suites are already split so they can be run on a developer machine:

1. **Core tree suite** (`scripts/perf_suite.py`):
   - Fixed synthetic corpus: cold rare, no-match, dense ctx 0/2/10, fuzzy rare,
     fuzzy dense, include/exclude, hidden/gitignore toggles, cache 4096 vs
     50000, no-cache, walk-only sorted/unsorted, files-only, parallel prototype,
     key lookup, and all pathological fixtures.
   - Report: wall time, TTFR, files/s, MB/s, CPU, peak working set, cache
     hit/miss/insert/clear counts, result lines/text bytes.
   - Gate ideas (generous, machine-tolerant): parallel prototype wall at least
     1.8x faster than serial on the 10,500-file tree; cache with capacity >=
     working set has >99% hits on a repeat; cache smaller than working set
     reports the clear/thrash behavior; every source scenario still produces
     the expected hit/file counts.
2. **WDX ABI suite** (`scripts/perf_wdx.py`):
   - Run through a temp copy of `rg_tc.wdx64` with a temp INI.
   - Measure invalid-field (call overhead), empty-pattern (INI/pattern path),
     missing target, warm same-file repeats, small vs large lists, large-file
     FirstMatch/Matches, both-field pairs, 4/8-thread distinct and same-file
     contention, and pattern reload.
   - Gate ideas: warm-call median budget (e.g., no regression beyond a fixed
     multiple of the recorded baseline on the same machine); 3000-file repeat
     must be measurably faster than pass 0; 8-thread distinct-file median must
     not regress by more than x%; same-file concurrent cold calls should trigger
     at most one scan if single-flight is implemented.
3. **UI instrumentation suite** (`scripts/perf_ui.py`):
   - Copy the executable to a temp directory; use only temp fixtures.
   - Cases: startup/idle, rare streaming, dense stream with 3 s hold, 20k tiny
     files, cancel while queued, cancel during a 512 MiB file, long-line view.
   - Gate ideas: no active frame >16 ms on the dense/20k cases; first frame
     within the local baseline; peak working set below a byte budget; cancel
     latency for a large file below 100 ms (or a tighter target after the
     reader-cancellation fix); TTFR below the baseline + tolerance.
4. **WDX functional path**: keep `scripts/test_wdx.py` in CI and continue
   timing it as an end-to-end sanity check; it is not a microbenchmark because
   it includes sleeps and fixture I/O.
5. **Unit/structural tests**:
   - Add a cache test that verifies a capacity larger than the working set
     yields hits on repeat and that a smaller capacity records clears; after
     the cache change, assert the chosen eviction policy.
   - Add a parallel-vs-serial equivalence test for match counts, context blocks,
     binary/UTF-16 handling, and include/exclude filters.
   - Add a cancellation test that starts a search on a large temp file, cancels
     from another thread, and asserts bounded time to `Done`.
   - Add a WDX same-file concurrency test asserting that concurrent misses share
     one underlying scan if single-flight is implemented.
   - Keep the newly added scripts and dev-only features out of the default
     release build; run them in a separate `perf` CI job or on demand.

CI caveats: absolute timings are noisy on shared runners and antivirus/hardware
differ; prefer structural assertions (hit counts, clear counts, deterministic
result equality, bounded memory), ratios with generous bounds, and release
builds only. Store the machine-readable JSON next to the run for trend analysis.

---

## Things investigated and ruled out

- **Regex compilation / plan creation**: `plan_ms` was 0.06-0.22 ms on the main
  corpus; regex and literal rare searches were identical (356.5 vs 356.3 ms).
  Not a bottleneck.
- **Pattern reload compilation in WDX**: changing the pattern cost 0.30-0.99 ms
  once, versus ~34 µs for every cached call; the per-call change detection, not
  compilation, is the issue.
- **Startup settings and editor auto-detection**: 0.27-1.04 ms; first frame
  ~130-155 ms is eframe/window/GPU initialization. Not a code-side hotspot.
  (Worst-case PATH scans on other machines were not measured.)
- **Sorting the walk**: sorted walk 24.5 ms vs unsorted 20.5 ms (~4 ms). It is
  not the cause of the serial/parallel gap, though it is incompatible with a
  straightforward parallel walker and must be reconsidered.
- **Include/exclude globs as a magic fix**: include `*.rs` cut cold time to
  72.5 ms by cutting file reads to 1,250, but warm repeat stayed at 29.5 ms;
  excluded 500 `node_modules` files saved only ~10 ms on a dense search. Not
  the primary lever.
- **Large single files**: 100 MiB in 19 ms, 64 MiB no-match in 13 ms, 16 MiB
  dense in 12 ms. Per-file scanning is efficient; many files and repeated
  per-file overhead are the issue.
- **UTF-16 and binary handling**: 101 UTF-16 files searched in 6.9 ms cold
  (10,001 hits); 50 binary files skipped in 3.9 ms. Not bottlenecks.
- **UI frame rendering / virtualization**: dense ctx 2 (632k rows) post-done
  render p95 was 0.069 ms; 20k files p95 update 0.22 ms; UI kept up. The
  `MAX_MESSAGES_PER_FRAME` cap was hit once for 20k tiny files and never for
  dense main results. CPU rendering is not the main UI problem; result/cache
  memory is.
- **UI spinner/40 ms repaint as a throughput cap**: observed ~7 ms frame cadence
  while active; the spinner animation drives repaints faster than the 40 ms
  request. The 512-message cap, not the repaint delay, is the effective bound in
  these tests.
- **Cache key construction / lookup as the warm-cache bottleneck**: 0.43-0.55 ms
  for 10,500 keys plus 2.08-3.35 ms for 10,500 gets versus a 24.5 ms walk.
  Optimization potential is small relative to traversal.
- **FFI overhead in WDX**: invalid-field calls were below timing resolution
  (~0.024 µs mean); the fixed cost is in INI/path/file metadata and locks.
- **WDX cache conflict with field index**: field index is deliberately not part
  of the key; FirstMatch and Matches share one cached result. This is correct
  and beneficial; the cost is the second ABI call's fixed path, not a duplicate
  scan.
- **First-access effects**: the first-ever main scan after corpus creation took
  44.76 s with only 1.53 s CPU; the first launch of a freshly copied executable
  showed 250.7 ms to first frame vs 130-155 ms warm. Defender real-time
  protection was enabled. These are retained as first-access data, not used for
  steady-state conclusions. A true cold-disk measurement could not be performed
  without flushing the OS file cache/elevation; no such claim is made.
- **ETW/WPA sampling**: not available for symbol-level CPU attribution in this
  session; the measurements above are reproducible alternatives (per-phase
  timings, process CPU, per-call distributions, decomposition harnesses).
- **Unexplored/unmeasured**: fuzzy filename-filter cost on large trees, UI
  rendering of 1 MiB+ lines, WDX behavior with a truly cold OS cache, and
  multi-threaded UI with repeated queries. These are called out as hypotheses/
  follow-ups rather than measured facts.

---

## Summary of experiments and artifacts

All measured data were produced by release builds in the session. Generated
artifacts are in `%TEMP%`:

- Corpus and manifest: `%TEMP%\us_perf_corpus\manifest.json`
- Core suite: `%TEMP%\us_perf_results\suite.json` and `summary.csv`
- WDX runs: `%TEMP%\us_perf_wdx{,2,3}\wdx_results.json`
- UI runs: `%TEMP%\us_perf_ui{,2,3}\ui_results.json`
- Stock rg: `%TEMP%\us_perf_rg\rg_results.json`
- Empty-pattern WDX microbenchmark: `%TEMP%\us_perf_wdx_empty_pattern.json`
- Multi-query cache memory: `%TEMP%\us_perf_multi.json`

No production optimizations were implemented, no commit/push was performed, and
the repository's existing Total Commander configuration was not modified.

---

## Appendix: raw core trial wall times (ms)

Selected scenarios from `us_perf_results2\suite.json`; each "cold" entry is one
fresh process, each "warm" entry is a later trial in one of those processes.

| Scenario | Cold samples (ms) | Warm samples (ms) |
|---|---|---|
| Literal rare | 347.598, 371.042, 363.248, 348.854, 350.687 | 29.193, 29.328, 31.513, 27.903, 27.349, 28.975, 29.104, 28.289, 30.490, 29.147, 29.879, 32.909, 31.647, 29.823, 27.755 |
| Literal no-match | 356.296, 358.954, 362.365, 340.129, 362.554 | 29.504, 31.464, 32.048, 35.465, 32.262, 29.889, 28.218, 31.474, 28.861, 28.626, 28.585, 27.598, 29.576, 30.118, 29.321 |
| Dense ctx 2 | 473.169, 483.871, 480.718 | 35.440, 36.416, 34.413, 35.338, 31.538, 31.510, 32.722, 35.744, 40.541 |
| Fuzzy dense | 2028.207, 1985.936 | 36.189, 30.525, 30.579, 36.294 |
| Cache 4,096 rare | 346.830, 353.890, 346.610 | 341.606, 349.092, 381.153, 344.246, 365.741, 363.292, 348.480, 359.855, 357.820 |
| Many small | 687.047, 639.351, 676.538 | 33.035, 32.104, 31.323, 30.915, 30.553, 31.504, 39.389, 33.157, 33.293 |
| Parallel no-cache rare | 140.108, 130.061, 141.591, 142.851, 140.395 (all passes are scans) | — |
| Parallel cache rare | 140.180 | 14.930, 15.154, 14.106 |

---

## Follow-up: parallel SearchPlan implementation (2026-12-19)

Recommendation 1 was implemented after the measurements above; those numbers
remain the pre-change baseline.

### Design chosen

- `SearchPlan::run` keeps the deterministic sorted serial `ignore::Walk` on the
  calling thread. That thread also performs each per-file cache lookup and
  invokes the user callback, so result ordering is exactly the old sorted-walk
  order.
- Cache hits are committed immediately in walk order with no worker
  involvement. Only cache misses are pushed to a pool of lazily spawned worker
  threads. Each worker owns its own `grep_searcher::Searcher`/`FileSearcher`.
  The worker count defaults to `available_parallelism` (capped at 64); a
  one-worker run uses the retained serial reference path.
- Worker outcomes are committed in sequence order through a bounded reorder
  window of `2 * worker_count` in-flight files. Outcomes are delivered on the
  calling thread. Early callback return sets a stop flag; cancellation is
  checked by the coordinator and workers before each file, with a 10 ms
  coordinator poll while waiting for an outcome. In-file cancellation
  granularity is unchanged from the baseline.
- Walk, filter and metadata errors consume a sequence number so error counts
  are committed at the same ordered position as in the serial walker.
- `FileCache` is striped across 16 internal shards. Capacity accounting remains
  global and the clear-all-when-full policy is preserved exactly (not a
  per-shard capacity).
- Rejected design: using `WalkBuilder::build_parallel` and reordering results
  would require a pre-pass to establish sorted order (or a global sort), which
  delays time-to-first-result and adds path-list memory. The sorted serial walk
  is only ~24.5 ms on the main corpus and overlaps worker searches, and TTFR
  improved. Parallel traversal remains a possible future improvement for
  traversal-bound trees such as the 20,000-file fixture (still ~268 ms cold,
  walk-limited).

### Measurements

Release build, same binary, three fresh processes x three trials (cold = trial
0 in each process; warm = a later trial; `perf_bench search --threads 1` is the
serial reference, the default uses 16 workers on this 16-logical-CPU host):

| Scenario | Serial cold ms | Parallel cold ms | Serial warm ms | Parallel warm ms | Serial TTFR ms | Parallel TTFR ms |
|---|---:|---:|---:|---:|---:|---:|
| Literal rare, ctx 0 | 366.5 | 128.8 | 31.7 | 31.9 | 22.6 | 9.5 |
| Literal dense, ctx 2 | 469.7 | 140.3 | 33.7 | 35.4 | 2.0 | 2.8 |
| Fuzzy dense | 2008.5 | 340.7 | 33.1 | 35.7 | 2.5 | 4.5 |
| Include `*.rs`, rare | 69.7 | 41.2 | 27.9 | 28.9 | 4.5 | 5.5 |
| Cache 4,096, rare | 349.7 | 135.9 | 356.2 | 135.1 | 21.0 | 9.6 |
| Many small (20,000 files) | 645.6 | 264.6 | 32.4 | 35.0 | 2.1 | 2.4 |

Full `perf_suite.py` on the regenerated corpus (cold mean +/- sample stdev):

- Literal rare: **146.1 +/- 6.1 ms** (n=5) versus the 356.3 +/- 10.3 ms
  baseline; TTFR 10.9 ms (max 11.3) versus 20.7 ms; warm 33.2 +/- 2.7 ms
  (n=15) versus 29.6 +/- 1.6 ms; peak working set 14.2 MiB versus 11.3 MiB.
  Cache hit/miss counters remain 0/10,500 cold and 10,500/0 warm.
- Literal dense ctx 0: 148.2 +/- 4.1 ms versus 406.6 +/- 15.3 ms.
  Dense ctx 2: 144.3 +/- 3.0 ms versus 479.3 +/- 5.5 ms. Dense ctx 10:
  155.1 +/- 4.7 ms versus 620.6 +/- 4.2 ms.
- Fuzzy dense: 354.0 +/- 5.6 ms versus 2,007.1 +/- 29.9 ms. Fuzzy rare:
  152.7 +/- 8.7 ms versus 465.3 +/- 7.5 ms.
- Include `*.rs`: 46.6 +/- 1.9 ms versus 72.5 +/- 1.5 ms. Many small (20,000
  files): 267.5 +/- 4.0 ms versus 667.6 +/- 25.1 ms.
- Cache 4,096 rare: cold/warm 138.4/141.0 ms versus 349.1/356.8 ms; the
  4,096-entry thrash behavior is unchanged (0 hits, 10,500 misses, 2-3
  clear-all operations per pass).
- No-cache rare: cold/warm 148.7 ms versus the 347.4 ms baseline repeat.
- Peak working set: literal rare 14.2 versus 11.3 MiB; dense ctx 2 115.8 versus
  103.1 MiB; dense ctx 10 331.0 versus 307.1 MiB; fuzzy dense 49.5 versus
  19.8 MiB. The fuzzy increase comes from per-thread fuzzy-matcher scratch
  buffers and is bounded by the worker count and in-flight window.

### Validation commands

```powershell
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
cargo build --release
cargo test --workspace
python .\scripts\test_wdx.py

$corpus = Join-Path $env:TEMP "us_perf_corpus"
python .\scripts\perf_corpus.py --root $corpus --force
cargo build --release -p rg_search_core --example perf_bench --features perf-counters
python .\scripts\perf_suite.py `
  --corpus $corpus `
  --bench .\target\release\examples\perf_bench.exe `
  --out (Join-Path $env:TEMP "us_perf_results_parallel_final")

# Serial-vs-parallel A/B using the same binary (perf-counters build):
.\target\release\examples\perf_bench.exe search `
  --root "$corpus\main" --pattern "RARE_NEEDLE_7f3a" `
  --mode literal --case sensitive --context 0 `
  --trials 3 --use-cache true --cache 50000 --retain true --threads 1
```

`test_wdx.py` passed against the shipped DLL, and the same ABI checks passed
against a temporary copy of the newly built `target\release\rg_tc.dll`. No
`dist\` files, Total Commander configuration, or running instances were
modified.
