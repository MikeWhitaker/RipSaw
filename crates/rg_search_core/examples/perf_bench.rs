//! Dev-only performance harness for rg_search_core.
//!
//! Build with the dev-only counters enabled:
//!   cargo build --release -p rg_search_core --example perf_bench --features perf-counters
//!
//! Commands:
//!   search   real SearchPlan + FileCache path (models the UI/plugin engine;
//!            with --features perf-counters, --threads N selects 1 = serial
//!            vs more = parallel workers)
//!   walk     only the ignore walker + metadata (no file reads)
//!   files    only per-file FileSearcher scans (walk/metadata excluded)
//!   parallel prototype parallel walker + per-thread searchers (ceiling probe)
//!   key      FileCacheKey construction + cache lookup microbenchmark
//!   multi    several different queries sharing one FileCache (memory growth)
//!
//! All commands emit one JSON object on stdout. No production behavior is
//! changed; the `perf-counters` feature is off by default.

use std::collections::HashMap;
use std::env;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use ignore::WalkBuilder;
use rg_search_core::{
    CaseMode, ContentMatcher, ContentOptions, FileCache, FileCacheKey, FileSearchSpec,
    FileSearcher, MatchMode, SearchControl, SearchOptions, SearchPlan,
};

const NONE_FIRST: u64 = u64::MAX;

struct Args {
    command: String,
    values: HashMap<String, String>,
}

impl Args {
    fn parse() -> Result<Args, String> {
        let mut iter = env::args().skip(1);
        let command = iter.next().ok_or_else(|| "missing command".to_string())?;
        let mut values = HashMap::new();
        while let Some(arg) = iter.next() {
            if let Some(rest) = arg.strip_prefix("--") {
                if let Some((key, value)) = rest.split_once('=') {
                    values.insert(key.to_string(), value.to_string());
                } else {
                    let value = iter
                        .next()
                        .ok_or_else(|| format!("missing value for --{rest}"))?;
                    values.insert(rest.to_string(), value);
                }
            } else {
                return Err(format!("unexpected argument {arg}"));
            }
        }
        Ok(Args { command, values })
    }

    fn str(&self, key: &str, default: &str) -> String {
        self.values
            .get(key)
            .cloned()
            .unwrap_or_else(|| default.to_string())
    }

    fn bool(&self, key: &str, default: bool) -> bool {
        self.values
            .get(key)
            .map(|value| matches!(value.as_str(), "1" | "true" | "True" | "yes"))
            .unwrap_or(default)
    }

    fn usize(&self, key: &str, default: usize) -> usize {
        self.values
            .get(key)
            .and_then(|value| value.parse().ok())
            .unwrap_or(default)
    }
}

fn esc(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn jstr(value: &str) -> String {
    format!("\"{}\"", esc(value))
}

#[cfg(windows)]
fn memory_counters() -> (u64, u64) {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    if ok == 0 {
        (0, 0)
    } else {
        (
            counters.WorkingSetSize as u64,
            counters.PeakWorkingSetSize as u64,
        )
    }
}

#[cfg(not(windows))]
fn memory_counters() -> (u64, u64) {
    (0, 0)
}

#[cfg(windows)]
fn process_cpu_ms() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut creation, mut exit, mut kernel, mut user) = (zero, zero, zero, zero);
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return 0.0;
    }
    fn ticks(ft: FILETIME) -> u64 {
        ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
    }
    // FILETIME is in 100 ns units.
    (ticks(kernel) + ticks(user)) as f64 / 10_000.0
}

#[cfg(not(windows))]
fn process_cpu_ms() -> f64 {
    0.0
}

fn content_options(args: &Args, pattern: &str) -> ContentOptions {
    let mode = match args.str("mode", "literal").as_str() {
        "regex" => MatchMode::Regex,
        "fuzzy" => MatchMode::Fuzzy,
        _ => MatchMode::Literal,
    };
    let case_mode = match args.str("case", "smart").as_str() {
        "sensitive" => CaseMode::Sensitive,
        "insensitive" => CaseMode::Insensitive,
        _ => CaseMode::Smart,
    };
    ContentOptions {
        pattern: pattern.to_string(),
        mode,
        case_mode,
        whole_word: args.bool("word", false),
    }
}

#[derive(Default, Clone, Copy)]
struct Payload {
    result_lines: u64,
    text_bytes: u64,
    spans: u64,
    blocks: u64,
}

fn payload_of(result: &rg_search_core::FileSearchResult) -> Payload {
    let mut payload = Payload {
        blocks: result.blocks.len() as u64,
        ..Default::default()
    };
    for block in &result.blocks {
        for line in &block.lines {
            payload.result_lines += 1;
            payload.text_bytes += line.text.len() as u64;
            payload.spans += line.spans.len() as u64;
        }
    }
    payload
}

fn base_walker(root: &Path, args: &Args, sort: bool) -> WalkBuilder {
    let search_hidden = args.bool("hidden", false);
    let respect_gitignore = args.bool("gitignore", true);
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(!search_hidden)
        .git_ignore(respect_gitignore)
        .git_global(respect_gitignore)
        .git_exclude(respect_gitignore)
        .ignore(respect_gitignore)
        .parents(respect_gitignore)
        .require_git(false)
        .follow_links(false);
    if sort {
        builder.sort_by_file_path(|a, b| a.cmp(b));
    }
    builder
}

fn print_common_start(command: &str, args: &Args, extra: &str) {
    let (ws, peak) = memory_counters();
    println!("{{");
    println!("  \"command\": {},", jstr(command));
    println!("  \"root\": {},", jstr(&args.str("root", "")));
    println!("  \"pattern\": {},", jstr(&args.str("pattern", "")));
    println!("  \"mode\": {},", jstr(&args.str("mode", "literal")));
    println!("  \"case\": {},", jstr(&args.str("case", "smart")));
    println!("  \"context\": {},", args.usize("context", 0));
    println!("  \"use_cache\": {},", args.bool("use-cache", true));
    println!("  \"cache_capacity\": {},", args.usize("cache", 50_000));
    println!("  \"hidden\": {},", args.bool("hidden", false));
    println!("  \"gitignore\": {},", args.bool("gitignore", true));
    println!("  \"retain\": {},", args.bool("retain", true));
    println!("  \"threads\": {},", args.usize("threads", 0));
    println!("  \"process_ws_start_bytes\": {},", ws);
    println!("  \"process_peak_ws_bytes\": {},", peak);
    println!("  \"cpu_ms_start\": {:.3},", process_cpu_ms());
    if !extra.is_empty() {
        println!("  {extra},");
    }
    println!("  \"trials\": [");
}

fn print_common_end() {
    println!("  ],");
    let (ws, peak) = memory_counters();
    println!("  \"process_ws_end_bytes\": {},", ws);
    println!("  \"process_peak_ws_end_bytes\": {},", peak);
    println!("  \"cpu_ms_end\": {:.3}", process_cpu_ms());
    println!("}}");
}

fn trial_fields(
    trial: usize,
    wall_ms: f64,
    plan_ms: f64,
    first_ms: Option<f64>,
    files_scanned: u64,
    files_matched: u64,
    hits: u64,
    errors: u64,
    cancelled: bool,
    bytes_scanned: u64,
    payload: Payload,
    cache: CacheSnapshot,
    retain_count: usize,
    cpu_ms: f64,
) -> String {
    let secs = wall_ms / 1000.0;
    let files_per_s = if secs > 0.0 {
        files_scanned as f64 / secs
    } else {
        0.0
    };
    let mb_per_s = if secs > 0.0 {
        bytes_scanned as f64 / 1_048_576.0 / secs
    } else {
        0.0
    };
    let (ws, peak) = memory_counters();
    let first = first_ms
        .map(|v| format!("{v:.3}"))
        .unwrap_or_else(|| "null".to_string());
    format!(
        "    {{\"trial\": {trial}, \"wall_ms\": {wall_ms:.3}, \"plan_ms\": {plan_ms:.3}, \
\"first_result_ms\": {first}, \"files_scanned\": {files_scanned}, \
\"files_matched\": {files_matched}, \"hits\": {hits}, \"errors\": {errors}, \
\"cancelled\": {cancelled}, \"bytes_scanned\": {bytes_scanned}, \
\"files_per_s\": {files_per_s:.1}, \"mb_per_s\": {mb_per_s:.2}, \
\"result_lines\": {}, \"text_bytes\": {}, \"span_count\": {}, \"block_count\": {}, \
\"retained_results\": {retain_count}, \"cache_hits\": {}, \"cache_misses\": {}, \
\"cache_inserts\": {}, \"cache_clears\": {}, \"cache_len\": {}, \
\"cpu_ms\": {cpu_ms:.3}, \"ws_bytes\": {ws}, \"peak_ws_bytes\": {peak}}}",
        payload.result_lines,
        payload.text_bytes,
        payload.spans,
        payload.blocks,
        cache.hits,
        cache.misses,
        cache.inserts,
        cache.clears,
        cache.len,
    )
}

#[derive(Default, Clone, Copy)]
struct CacheSnapshot {
    hits: u64,
    misses: u64,
    inserts: u64,
    clears: u64,
    len: usize,
}

#[cfg(feature = "perf-counters")]
fn cache_snapshot(cache: Option<&FileCache>) -> CacheSnapshot {
    match cache.map(FileCache::stats) {
        Some(stats) => CacheSnapshot {
            hits: stats.hits,
            misses: stats.misses,
            inserts: stats.inserts,
            clears: stats.clears,
            len: stats.len,
        },
        None => CacheSnapshot::default(),
    }
}

#[cfg(not(feature = "perf-counters"))]
fn cache_snapshot(cache: Option<&FileCache>) -> CacheSnapshot {
    match cache {
        Some(cache) => CacheSnapshot {
            len: cache.len(),
            ..Default::default()
        },
        None => CacheSnapshot::default(),
    }
}

#[cfg(feature = "perf-counters")]
fn bytes_scanned(control: &SearchControl) -> u64 {
    control.bytes_scanned()
}

#[cfg(not(feature = "perf-counters"))]
fn bytes_scanned(_control: &SearchControl) -> u64 {
    0
}

fn reset_cache(cache: Option<&FileCache>) {
    #[cfg(feature = "perf-counters")]
    if let Some(cache) = cache {
        cache.reset_stats();
    }
    #[cfg(not(feature = "perf-counters"))]
    let _ = cache;
}

fn run_search(args: &Args) -> Result<(), String> {
    let root = PathBuf::from(args.str("root", "."));
    let pattern = args.str("pattern", "");
    let context = args.usize("context", 0);
    let include = args.str("include", "");
    let exclude = args.str("exclude", "");
    let file_name = args.str("file-name", "");
    let use_cache = args.bool("use-cache", true);
    let retain = args.bool("retain", true);
    let cache = use_cache.then(|| FileCache::new(args.usize("cache", 50_000)));
    let trials = args.usize("trials", 1);
    // Dev-only: let the search command compare the production serial and
    // parallel paths from the same binary. The production build has no such
    // override; it always uses available parallelism.
    #[cfg(feature = "perf-counters")]
    {
        let threads = args.usize("threads", 0);
        if threads > 0 {
            std::env::set_var("ULTIMATESEARCH_SEARCH_THREADS", threads.to_string());
        }
    }
    let extra = format!(
        "\"include\": {}, \"exclude\": {}, \"file_name\": {}",
        jstr(&include),
        jstr(&exclude),
        jstr(&file_name)
    );
    print_common_start("search", args, &extra);
    for trial in 0..trials {
        let options = SearchOptions {
            root: root.clone(),
            content: content_options(args, &pattern),
            file_name: file_name.clone(),
            fuzzy_file_names: args.bool("fuzzy-file-names", false),
            include_globs: include.clone(),
            exclude_globs: exclude.clone(),
            search_hidden: args.bool("hidden", false),
            respect_gitignore: args.bool("gitignore", true),
            exclude_binary: args.bool("exclude-binary", false),
            context_before: context,
            context_after: context,
        };
        let plan_start = Instant::now();
        let plan =
            SearchPlan::new(options).map_err(|err| format!("SearchPlan::new failed: {err}"))?;
        let plan_ms = plan_start.elapsed().as_secs_f64() * 1000.0;
        reset_cache(cache.as_ref());
        let control = SearchControl::new();
        let start = Instant::now();
        let cpu_start = process_cpu_ms();
        let mut first_result: Option<f64> = None;
        let mut kept: Vec<Arc<rg_search_core::FileSearchResult>> = Vec::new();
        let mut payload = Payload::default();
        let summary = plan.run(cache.as_ref(), &control, 0, |result| {
            if first_result.is_none() {
                first_result = Some(start.elapsed().as_secs_f64() * 1000.0);
            }
            let current = payload_of(&result);
            payload.result_lines += current.result_lines;
            payload.text_bytes += current.text_bytes;
            payload.spans += current.spans;
            payload.blocks += current.blocks;
            if retain {
                kept.push(result);
            }
            true
        });
        let wall_ms = start.elapsed().as_secs_f64() * 1000.0;
        let cpu_ms = process_cpu_ms() - cpu_start;
        let cache = cache_snapshot(cache.as_ref());
        println!(
            "{}{}",
            trial_fields(
                trial,
                wall_ms,
                plan_ms,
                first_result,
                summary.files_scanned,
                summary.files_matched,
                summary.hits,
                summary.errors,
                summary.cancelled,
                bytes_scanned(&control),
                payload,
                cache,
                kept.len(),
                cpu_ms,
            ),
            if trial + 1 == trials { "" } else { "," }
        );
        drop(kept);
    }
    print_common_end();
    Ok(())
}

fn run_walk(args: &Args) -> Result<(), String> {
    let root = PathBuf::from(args.str("root", "."));
    let sort = args.bool("sort", true);
    let trials = args.usize("trials", 1);
    let extra = format!("\"sort\": {sort}");
    print_common_start("walk", args, &extra);
    for trial in 0..trials {
        let start = Instant::now();
        let cpu_start = process_cpu_ms();
        let mut scanned = 0u64;
        let mut bytes = 0u64;
        let mut errors = 0u64;
        let mut entries = 0u64;
        for entry in base_walker(&root, args, sort).build() {
            entries += 1;
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    errors += 1;
                    continue;
                }
            };
            let Some(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_file() {
                continue;
            }
            match entry.metadata() {
                Ok(metadata) => {
                    scanned += 1;
                    bytes += metadata.len();
                }
                Err(_) => errors += 1,
            }
        }
        let wall_ms = start.elapsed().as_secs_f64() * 1000.0;
        let cpu_ms = process_cpu_ms() - cpu_start;
        println!(
            "{}{}",
            trial_fields(
                trial,
                wall_ms,
                0.0,
                None,
                scanned,
                0,
                0,
                errors,
                false,
                bytes,
                Payload::default(),
                CacheSnapshot::default(),
                0,
                cpu_ms,
            ),
            if trial + 1 == trials { "" } else { "," }
        );
        let _ = entries;
    }
    print_common_end();
    Ok(())
}

fn run_files(args: &Args) -> Result<(), String> {
    let root = PathBuf::from(args.str("root", "."));
    let pattern = args.str("pattern", "");
    let context = args.usize("context", 0);
    let retain = args.bool("retain", false);
    let trials = args.usize("trials", 1);
    let sort = args.bool("sort", true);

    let walker = base_walker(&root, args, sort);
    let mut units: Vec<(PathBuf, u64)> = Vec::new();
    let mut errors = 0u64;
    for entry in walker.build() {
        let Ok(entry) = entry else {
            errors += 1;
            continue;
        };
        if entry.file_type().is_some_and(|ft| ft.is_file()) {
            if let Ok(metadata) = entry.metadata() {
                units.push((entry.path().to_path_buf(), metadata.len()));
            } else {
                errors += 1;
            }
        }
    }
    let compile_start = Instant::now();
    let matcher = ContentMatcher::compile(content_options(args, &pattern))
        .map_err(|err| format!("matcher compile failed: {err}"))?;
    let compile_ms = compile_start.elapsed().as_secs_f64() * 1000.0;
    let extra = format!(
        "\"compile_ms\": {compile_ms:.3}, \"file_list\": {}",
        units.len()
    );
    print_common_start("files", args, &extra);
    let total_bytes: u64 = units.iter().map(|(_, size)| *size).sum();
    for trial in 0..trials {
        let mut searcher = FileSearcher::new(context, context, false);
        let start = Instant::now();
        let cpu_start = process_cpu_ms();
        let mut first_result: Option<f64> = None;
        let mut matched = 0u64;
        let mut hits = 0u64;
        let mut scan_errors = 0u64;
        let mut payload = Payload::default();
        let mut kept: Vec<Arc<rg_search_core::FileSearchResult>> = Vec::new();
        for (path, _) in &units {
            match searcher.search(path, &matcher) {
                Ok(result) => {
                    if result.matched_lines > 0 {
                        if first_result.is_none() {
                            first_result = Some(start.elapsed().as_secs_f64() * 1000.0);
                        }
                        matched += 1;
                        hits += result.matched_lines as u64;
                        let current = payload_of(&result);
                        payload.result_lines += current.result_lines;
                        payload.text_bytes += current.text_bytes;
                        payload.spans += current.spans;
                        payload.blocks += current.blocks;
                        if retain {
                            kept.push(Arc::new(result));
                        }
                    }
                }
                Err(_) => scan_errors += 1,
            }
        }
        let wall_ms = start.elapsed().as_secs_f64() * 1000.0;
        let cpu_ms = process_cpu_ms() - cpu_start;
        println!(
            "{}{}",
            trial_fields(
                trial,
                wall_ms,
                0.0,
                first_result,
                units.len() as u64,
                matched,
                hits,
                errors + scan_errors,
                false,
                total_bytes,
                payload,
                CacheSnapshot::default(),
                kept.len(),
                cpu_ms,
            ),
            if trial + 1 == trials { "" } else { "," }
        );
        drop(kept);
    }
    print_common_end();
    Ok(())
}

fn run_parallel(args: &Args) -> Result<(), String> {
    let root = PathBuf::from(args.str("root", "."));
    let pattern = args.str("pattern", "");
    let context = args.usize("context", 0);
    let use_cache = args.bool("use-cache", false);
    let threads = args.usize("threads", 0);
    let cache = use_cache.then(|| Arc::new(FileCache::new(args.usize("cache", 50_000))));
    let matcher = Arc::new(
        ContentMatcher::compile(content_options(args, &pattern))
            .map_err(|err| format!("matcher compile failed: {err}"))?,
    );
    let spec = FileSearchSpec {
        content: matcher.options().clone(),
        context_before: context,
        context_after: context,
        stop_after_first: false,
        revision: 0,
    };
    let extra = "\"prototype\": \"parallel walker, no sort, no globs, no FileNameFilter\"";
    print_common_start("parallel", args, extra);
    let trials = args.usize("trials", 1);
    for trial in 0..trials {
        if let Some(cache) = &cache {
            reset_cache(Some(cache.as_ref()));
        }
        let scanned = Arc::new(AtomicU64::new(0));
        let bytes = Arc::new(AtomicU64::new(0));
        let matched = Arc::new(AtomicU64::new(0));
        let hits = Arc::new(AtomicU64::new(0));
        let errors = Arc::new(AtomicU64::new(0));
        let first_us = Arc::new(AtomicU64::new(NONE_FIRST));
        let start = Instant::now();
        let cpu_start = process_cpu_ms();
        let mut builder = base_walker(&root, args, false);
        if threads > 0 {
            builder.threads(threads);
        }
        let matcher_for_visit = matcher.clone();
        let spec_for_visit = spec.clone();
        let cache_for_visit = cache.clone();
        let scanned_v = scanned.clone();
        let bytes_v = bytes.clone();
        let matched_v = matched.clone();
        let hits_v = hits.clone();
        let errors_v = errors.clone();
        let first_v = first_us.clone();
        builder.build_parallel().run(move || {
            let mut searcher = FileSearcher::new(context, context, false);
            let matcher = matcher_for_visit.clone();
            let spec = spec_for_visit.clone();
            let cache = cache_for_visit.clone();
            let scanned = scanned_v.clone();
            let bytes = bytes_v.clone();
            let matched = matched_v.clone();
            let hits = hits_v.clone();
            let errors = errors_v.clone();
            let first = first_v.clone();
            let started = start;
            Box::new(move |entry| {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(_) => {
                        errors.fetch_add(1, Ordering::Relaxed);
                        return ignore::WalkState::Continue;
                    }
                };
                let Some(file_type) = entry.file_type() else {
                    return ignore::WalkState::Continue;
                };
                if !file_type.is_file() {
                    return ignore::WalkState::Continue;
                }
                scanned.fetch_add(1, Ordering::Relaxed);
                let metadata = match entry.metadata() {
                    Ok(metadata) => metadata,
                    Err(_) => {
                        errors.fetch_add(1, Ordering::Relaxed);
                        return ignore::WalkState::Continue;
                    }
                };
                bytes.fetch_add(metadata.len(), Ordering::Relaxed);
                let result = if let Some(cache) = &cache {
                    let key = FileCacheKey::new(entry.path(), &metadata, &spec);
                    if let Some(hit) = cache.get(&key) {
                        Some(hit)
                    } else {
                        match searcher.search(entry.path(), &matcher) {
                            Ok(result) => {
                                let result = Arc::new(result);
                                cache.insert(key, result.clone());
                                Some(result)
                            }
                            Err(_) => {
                                errors.fetch_add(1, Ordering::Relaxed);
                                None
                            }
                        }
                    }
                } else {
                    match searcher.search(entry.path(), &matcher) {
                        Ok(result) => Some(Arc::new(result)),
                        Err(_) => {
                            errors.fetch_add(1, Ordering::Relaxed);
                            None
                        }
                    }
                };
                if let Some(result) = result {
                    if result.matched_lines > 0 {
                        matched.fetch_add(1, Ordering::Relaxed);
                        hits.fetch_add(result.matched_lines as u64, Ordering::Relaxed);
                        let elapsed = started.elapsed().as_micros() as u64;
                        let _ = first.compare_exchange(
                            NONE_FIRST,
                            elapsed,
                            Ordering::Relaxed,
                            Ordering::Relaxed,
                        );
                    }
                }
                ignore::WalkState::Continue
            })
        });
        let wall_ms = start.elapsed().as_secs_f64() * 1000.0;
        let cpu_ms = process_cpu_ms() - cpu_start;
        let first = first_us.load(Ordering::Relaxed);
        let cache = cache_snapshot(cache.as_deref());
        println!(
            "{}{}",
            trial_fields(
                trial,
                wall_ms,
                0.0,
                (first != NONE_FIRST).then(|| first as f64 / 1000.0),
                scanned.load(Ordering::Relaxed),
                matched.load(Ordering::Relaxed),
                hits.load(Ordering::Relaxed),
                errors.load(Ordering::Relaxed),
                false,
                bytes.load(Ordering::Relaxed),
                Payload::default(),
                cache,
                0,
                cpu_ms,
            ),
            if trial + 1 == trials { "" } else { "," }
        );
    }
    print_common_end();
    Ok(())
}

fn run_key(args: &Args) -> Result<(), String> {
    let root = PathBuf::from(args.str("root", "."));
    let pattern = args.str("pattern", "");
    let context = args.usize("context", 0);
    let cache = FileCache::new(args.usize("cache", 50_000));
    let spec = FileSearchSpec {
        content: content_options(args, &pattern),
        context_before: context,
        context_after: context,
        stop_after_first: false,
        revision: 0,
    };
    let mut units: Vec<(PathBuf, Metadata)> = Vec::new();
    for entry in base_walker(&root, args, true).build() {
        let Ok(entry) = entry else { continue };
        if entry.file_type().is_some_and(|ft| ft.is_file()) {
            if let Ok(metadata) = entry.metadata() {
                units.push((entry.path().to_path_buf(), metadata));
            }
        }
    }
    // Fill the cache with a lightweight placeholder for each key (untimed).
    for (path, metadata) in &units {
        let key = FileCacheKey::new(path, metadata, &spec);
        cache.insert(key, Arc::new(rg_search_core::FileSearchResult::default()));
    }
    let extra = format!("\"file_list\": {}", units.len());
    print_common_start("key", args, &extra);
    let trials = args.usize("trials", 1);
    for trial in 0..trials {
        let start = Instant::now();
        let cpu_start = process_cpu_ms();
        let mut built = 0u64;
        for (path, metadata) in &units {
            let key = FileCacheKey::new(path, metadata, &spec);
            std::hint::black_box(&key);
            built += 1;
        }
        let key_ms = start.elapsed().as_secs_f64() * 1000.0;
        let start = Instant::now();
        let mut hits = 0u64;
        for (path, metadata) in &units {
            let key = FileCacheKey::new(path, metadata, &spec);
            if cache.get(&key).is_some() {
                hits += 1;
            }
        }
        let get_ms = start.elapsed().as_secs_f64() * 1000.0;
        let cpu_ms = process_cpu_ms() - cpu_start;
        let cache_stats = cache_snapshot(Some(&cache));
        let (ws, peak) = memory_counters();
        println!(
            "    {{\"trial\": {trial}, \"key_construct_ms\": {key_ms:.3}, \
\"key_get_ms\": {get_ms:.3}, \"keys\": {}, \"keys_constructed\": {built}, \
\"cache_hits\": {hits}, \"cache_len\": {}, \"cpu_ms\": {cpu_ms:.3}, \
\"ws_bytes\": {ws}, \"peak_ws_bytes\": {peak}}}{}",
            units.len(),
            cache_stats.len,
            if trial + 1 == trials { "" } else { "," }
        );
    }
    print_common_end();
    Ok(())
}

fn run_multi(args: &Args) -> Result<(), String> {
    let root = PathBuf::from(args.str("root", "."));
    let patterns: Vec<String> = args
        .str("patterns", "")
        .split('|')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if patterns.is_empty() {
        return Err("--patterns must contain at least one pattern separated by |".to_string());
    }
    let context = args.usize("context", 0);
    let cache = FileCache::new(args.usize("cache", 50_000));
    let extra = format!("\"patterns\": {}", jstr(&args.str("patterns", "")));
    print_common_start("multi", args, &extra);
    for (index, pattern) in patterns.iter().enumerate() {
        let options = SearchOptions {
            root: root.clone(),
            content: content_options(args, pattern),
            file_name: String::new(),
            fuzzy_file_names: false,
            include_globs: String::new(),
            exclude_globs: String::new(),
            search_hidden: args.bool("hidden", false),
            respect_gitignore: args.bool("gitignore", true),
            exclude_binary: args.bool("exclude-binary", false),
            context_before: context,
            context_after: context,
        };
        let plan = SearchPlan::new(options)
            .map_err(|err| format!("SearchPlan::new failed for {pattern}: {err}"))?;
        reset_cache(Some(&cache));
        let control = SearchControl::new();
        let start = Instant::now();
        let summary = plan.run(Some(&cache), &control, 0, |_| true);
        let wall_ms = start.elapsed().as_secs_f64() * 1000.0;
        let stats = cache_snapshot(Some(&cache));
        let (ws, peak) = memory_counters();
        let cache_only = stats.hits == 0;
        println!(
            "    {{\"query\": {index}, \"pattern\": {}, \"wall_ms\": {wall_ms:.3}, \
\"files_scanned\": {}, \"files_matched\": {}, \"hits\": {}, \
\"cache_hits\": {}, \"cache_misses\": {}, \"cache_inserts\": {}, \
\"cache_clears\": {}, \"cache_len\": {}, \"ws_bytes\": {ws}, \
\"peak_ws_bytes\": {peak}, \"cold_cache\": {cache_only}}}{}",
            jstr(pattern),
            summary.files_scanned,
            summary.files_matched,
            summary.hits,
            stats.hits,
            stats.misses,
            stats.inserts,
            stats.clears,
            stats.len,
            if index + 1 == patterns.len() { "" } else { "," }
        );
    }
    print_common_end();
    Ok(())
}

fn main() {
    let args = match Args::parse() {
        Ok(args) => args,
        Err(err) => {
            eprintln!("argument error: {err}");
            std::process::exit(2);
        }
    };
    let result = match args.command.as_str() {
        "search" => run_search(&args),
        "walk" => run_walk(&args),
        "files" => run_files(&args),
        "parallel" => run_parallel(&args),
        "key" => run_key(&args),
        "multi" => run_multi(&args),
        other => Err(format!("unknown command {other}")),
    };
    if let Err(err) = result {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}
