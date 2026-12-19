//! Dev-only harness that loads the real rg_tc WDX DLL and calls
//! `ContentGetValueW` through its exported ABI.
//!
//! Build (release):
//!   cargo build --release -p rg_search_core --example wdx_bench
//!
//! The DLL is always loaded from the path passed with `--dll`; point it at a
//! temporary copy. The plugin resolves rg_tc.ini next to that copy.

use std::collections::HashMap;
use std::env;
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};
use std::time::Instant;

use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

type ContentGetValueWFn = unsafe extern "system" fn(
    file_name: *const u16,
    field_index: i32,
    unit_index: i32,
    field_value: *mut c_void,
    maxlen: i32,
    flags: i32,
) -> i32;

struct Dll {
    module: HMODULE,
    func: ContentGetValueWFn,
}

impl Dll {
    fn load(path: &Path) -> Result<Dll, String> {
        let wide = wide(path);
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            return Err(format!("LoadLibraryW failed for {}", path.display()));
        }
        let proc = unsafe { GetProcAddress(module, b"ContentGetValueW\0".as_ptr()) };
        let Some(proc) = proc else {
            unsafe {
                FreeLibrary(module);
            }
            return Err("ContentGetValueW export not found".to_string());
        };
        let func: ContentGetValueWFn = unsafe { std::mem::transmute(proc) };
        Ok(Dll { module, func })
    }
}

impl Drop for Dll {
    fn drop(&mut self) {
        unsafe {
            FreeLibrary(self.module);
        }
    }
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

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

    fn usize(&self, key: &str, default: usize) -> usize {
        self.values
            .get(key)
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }

    fn i32(&self, key: &str, default: i32) -> i32 {
        self.values
            .get(key)
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }
}

fn jstr(value: &str) -> String {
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
    format!("\"{out}\"")
}

fn memory() -> (u64, u64) {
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

fn read_files(path: &Path) -> Result<Vec<PathBuf>, String> {
    let text = fs::read_to_string(path).map_err(|err| format!("read {}: {err}", path.display()))?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect())
}

struct Samples {
    first_match_us: Vec<f64>,
    matches_us: Vec<f64>,
    rc_counts: HashMap<i32, u64>,
    first_call_us: Option<f64>,
    first_call_rc: Option<i32>,
}

impl Samples {
    fn new() -> Samples {
        Samples {
            first_match_us: Vec::new(),
            matches_us: Vec::new(),
            rc_counts: HashMap::new(),
            first_call_us: None,
            first_call_rc: None,
        }
    }

    fn record(&mut self, field: i32, rc: i32, us: f64) {
        if self.first_call_us.is_none() {
            self.first_call_us = Some(us);
            self.first_call_rc = Some(rc);
        }
        *self.rc_counts.entry(rc).or_insert(0) += 1;
        if field == 0 {
            self.first_match_us.push(us);
        } else {
            self.matches_us.push(us);
        }
    }

    fn merge(&mut self, other: Samples) {
        self.first_match_us.extend(other.first_match_us);
        self.matches_us.extend(other.matches_us);
        for (rc, count) in other.rc_counts {
            *self.rc_counts.entry(rc).or_insert(0) += count;
        }
        if self.first_call_us.is_none() {
            self.first_call_us = other.first_call_us;
            self.first_call_rc = other.first_call_rc;
        }
    }
}

struct Stats {
    n: usize,
    mean: f64,
    median: f64,
    p95: f64,
    p99: f64,
    min: f64,
    max: f64,
}

fn stats(samples: &[f64]) -> Stats {
    if samples.is_empty() {
        return Stats {
            n: 0,
            mean: 0.0,
            median: 0.0,
            p95: 0.0,
            p99: 0.0,
            min: 0.0,
            max: 0.0,
        };
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = sorted.len();
    let percentile = |p: f64| -> f64 {
        if n == 1 {
            return sorted[0];
        }
        let rank = p * (n - 1) as f64;
        let lo = rank.floor() as usize;
        let hi = rank.ceil() as usize;
        let frac = rank - lo as f64;
        sorted[lo] + (sorted[hi] - sorted[lo]) * frac
    };
    Stats {
        n,
        mean: sorted.iter().sum::<f64>() / n as f64,
        median: percentile(0.5),
        p95: percentile(0.95),
        p99: percentile(0.99),
        min: sorted[0],
        max: sorted[n - 1],
    }
}

fn stats_json(stats: &Stats) -> String {
    format!(
        "{{\"n\":{},\"mean_us\":{:.3},\"median_us\":{:.3},\"p95_us\":{:.3},\"p99_us\":{:.3},\"min_us\":{:.3},\"max_us\":{:.3}}}",
        stats.n, stats.mean, stats.median, stats.p95, stats.p99, stats.min, stats.max
    )
}

fn call_fields(
    func: ContentGetValueWFn,
    wide_path: &[u16],
    field: i32,
    maxlen: i32,
    first_buffer: &mut [u16],
    bool_buffer: &mut i32,
) -> (i32, f64) {
    let start = Instant::now();
    let rc = match field {
        0 => unsafe {
            func(
                wide_path.as_ptr(),
                0,
                0,
                first_buffer.as_mut_ptr().cast::<c_void>(),
                maxlen,
                0,
            )
        },
        1 => unsafe {
            func(
                wide_path.as_ptr(),
                1,
                0,
                (bool_buffer as *mut i32).cast::<c_void>(),
                4,
                0,
            )
        },
        other => unsafe {
            func(
                wide_path.as_ptr(),
                other,
                0,
                first_buffer.as_mut_ptr().cast::<c_void>(),
                maxlen,
                0,
            )
        },
    };
    (rc, start.elapsed().as_secs_f64() * 1_000_000.0)
}

fn run_sequence(args: &Args) -> Result<(), String> {
    let dll_path = PathBuf::from(args.str("dll", ""));
    let files_path = PathBuf::from(args.str("files", ""));
    let files = read_files(&files_path)?;
    let wide_files: Vec<Vec<u16>> = files.iter().map(|path| wide(path)).collect();
    let field_arg = args.str("field", "both");
    let handles_first = field_arg == "0" || field_arg == "both" || field_arg == "first";
    let handles_matches = field_arg == "1" || field_arg == "both" || field_arg == "matches";
    let passes = args.usize("passes", 2);
    let repeat = args.usize("repeat", 1).max(1);
    let threads = args.usize("threads", 1).max(1);
    let maxlen = args.i32("maxlen", 1024);
    let dll = Dll::load(&dll_path)?;
    println!("{{");
    println!("  \"command\": \"sequence\",");
    println!("  \"dll\": {},", jstr(&dll_path.display().to_string()));
    println!("  \"files\": {},", files.len());
    println!("  \"passes\": {passes}, \"repeat\": {repeat}, \"threads\": {threads},");
    println!("  \"field\": {}, \"maxlen\": {maxlen},", jstr(&field_arg));
    println!("  \"process_peak_ws_start\": {},", memory().1);
    println!("  \"pass_results\": [");
    for pass in 0..passes {
        let func = dll.func;
        let (samples, wall_ms) = if threads == 1 {
            let mut samples = Samples::new();
            let mut first_buffer = vec![0u16; (maxlen as usize / 2).max(2)];
            let mut bool_buffer = 0i32;
            let wall_start = Instant::now();
            for file_index in 0..wide_files.len() {
                for _ in 0..repeat {
                    if handles_first {
                        let (rc, us) = call_fields(
                            func,
                            &wide_files[file_index],
                            0,
                            maxlen,
                            &mut first_buffer,
                            &mut bool_buffer,
                        );
                        samples.record(0, rc, us);
                    }
                    if handles_matches {
                        let (rc, us) = call_fields(
                            func,
                            &wide_files[file_index],
                            1,
                            maxlen,
                            &mut first_buffer,
                            &mut bool_buffer,
                        );
                        samples.record(1, rc, us);
                    }
                }
            }
            (samples, wall_start.elapsed().as_secs_f64() * 1000.0)
        } else {
            let wide_ref = &wide_files;
            let barrier = Arc::new(Barrier::new(threads));
            let (merged, earliest, latest) = std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for worker in 0..threads {
                    let barrier = barrier.clone();
                    handles.push(scope.spawn(move || {
                        let mut first_buffer = vec![0u16; (maxlen as usize / 2).max(2)];
                        let mut bool_buffer = 0i32;
                        barrier.wait();
                        let start = Instant::now();
                        let mut local = Samples::new();
                        for file_index in (worker..wide_ref.len()).step_by(threads) {
                            for _ in 0..repeat {
                                if handles_first {
                                    let (rc, us) = call_fields(
                                        func,
                                        &wide_ref[file_index],
                                        0,
                                        maxlen,
                                        &mut first_buffer,
                                        &mut bool_buffer,
                                    );
                                    local.record(0, rc, us);
                                }
                                if handles_matches {
                                    let (rc, us) = call_fields(
                                        func,
                                        &wide_ref[file_index],
                                        1,
                                        maxlen,
                                        &mut first_buffer,
                                        &mut bool_buffer,
                                    );
                                    local.record(1, rc, us);
                                }
                            }
                        }
                        (local, start, Instant::now())
                    }));
                }
                let mut merged = Samples::new();
                let mut earliest: Option<Instant> = None;
                let mut latest: Option<Instant> = None;
                for handle in handles {
                    let (local, start, end) = handle.join().expect("worker thread panicked");
                    merged.merge(local);
                    earliest = Some(earliest.map_or(start, |e| e.min(start)));
                    latest = Some(latest.map_or(end, |l| l.max(end)));
                }
                (merged, earliest, latest)
            });
            let wall_ms = match (earliest, latest) {
                (Some(start), Some(end)) => end.duration_since(start).as_secs_f64() * 1000.0,
                _ => 0.0,
            };
            (merged, wall_ms)
        };
        let first_stats = stats(&samples.first_match_us);
        let matches_stats = stats(&samples.matches_us);
        let rc_json = samples
            .rc_counts
            .iter()
            .map(|(rc, count)| format!("\"{rc}\":{count}"))
            .collect::<Vec<_>>()
            .join(",");
        let (ws, peak) = memory();
        println!(
            "    {{\"pass\": {pass}, \"wall_ms\": {wall_ms:.3}, \
\"calls\": {}, \"first_match\": {}, \"matches\": {}, \
\"first_call_us\": {}, \"first_call_rc\": {}, \
\"rc_counts\": {{{rc_json}}}, \"ws_bytes\": {ws}, \"peak_ws_bytes\": {peak}}}{}",
            first_stats.n + matches_stats.n,
            stats_json(&first_stats),
            stats_json(&matches_stats),
            samples
                .first_call_us
                .map_or("null".to_string(), |v| format!("{v:.3}")),
            samples
                .first_call_rc
                .map_or("null".to_string(), |v| v.to_string()),
            if pass + 1 == passes { "" } else { "," }
        );
        let _ = samples;
    }
    println!("  ],");
    println!("  \"process_peak_ws_end\": {}", memory().1);
    println!("}}");
    Ok(())
}

fn run_reload(args: &Args) -> Result<(), String> {
    let dll_path = PathBuf::from(args.str("dll", ""));
    let ini_path = PathBuf::from(args.str("ini", ""));
    let file = PathBuf::from(args.str("file", ""));
    let wide_file = wide(&file);
    let pattern1 = args.str("pattern1", "needle");
    let pattern2 = args.str("pattern2", "needle second");
    let sleep_ms = args.usize("sleep-ms", 60) as u64;
    let dll = Dll::load(&dll_path)?;
    let mut first_buffer = vec![0u16; 512];
    let mut bool_buffer = 0i32;
    let mut samples = Vec::new();
    let mut rc_counts = HashMap::new();

    let (rc, us) = call_fields(
        dll.func,
        &wide_file,
        0,
        1024,
        &mut first_buffer,
        &mut bool_buffer,
    );
    samples.push(("initial", us));
    *rc_counts.entry(rc).or_insert(0) += 1;

    for (label, pattern) in [("pattern1", pattern1), ("pattern2", pattern2)] {
        fs::write(&ini_path, format!("[Search]\nPattern={pattern}\n"))
            .map_err(|err| format!("write ini: {err}"))?;
        std::thread::sleep(std::time::Duration::from_millis(sleep_ms));
        let (rc, us) = call_fields(
            dll.func,
            &wide_file,
            0,
            1024,
            &mut first_buffer,
            &mut bool_buffer,
        );
        samples.push((label, us));
        *rc_counts.entry(rc).or_insert(0) += 1;
        let (rc, us) = call_fields(
            dll.func,
            &wide_file,
            0,
            1024,
            &mut first_buffer,
            &mut bool_buffer,
        );
        samples.push((label, us));
        *rc_counts.entry(rc).or_insert(0) += 1;
        std::thread::sleep(std::time::Duration::from_millis(sleep_ms));
    }
    println!("{{");
    println!("  \"command\": \"reload\",");
    println!("  \"dll\": {},", jstr(&dll_path.display().to_string()));
    println!("  \"file\": {},", jstr(&file.display().to_string()));
    println!("  \"sleep_ms\": {sleep_ms},");
    println!("  \"calls\": [");
    for (i, (label, us)) in samples.iter().enumerate() {
        println!(
            "    {{\"label\": {}, \"us\": {us:.3}}}{}",
            jstr(label),
            if i + 1 == samples.len() { "" } else { "," }
        );
    }
    println!("  ],");
    println!("  \"process_peak_ws_end\": {}", memory().1);
    println!("}}");
    Ok(())
}

fn run_baseline(args: &Args) -> Result<(), String> {
    let dll_path = PathBuf::from(args.str("dll", ""));
    let calls = args.usize("calls", 100_000);
    let field = args.i32("field", 99);
    let file = args.str("file", "");
    let dll = Dll::load(&dll_path)?;
    let wide_file = wide(&PathBuf::from(&file));
    let mut first_buffer = vec![0u16; 512];
    let mut bool_buffer = 0i32;
    let mut samples = Vec::with_capacity(calls);
    let mut rc_counts = HashMap::new();
    // Warm-up then measure.
    let _ = call_fields(
        dll.func,
        &wide_file,
        field,
        1024,
        &mut first_buffer,
        &mut bool_buffer,
    );
    for _ in 0..calls {
        let (rc, us) = call_fields(
            dll.func,
            &wide_file,
            field,
            1024,
            &mut first_buffer,
            &mut bool_buffer,
        );
        samples.push(us);
        *rc_counts.entry(rc).or_insert(0) += 1;
    }
    let stats = stats(&samples);
    let rc_json = rc_counts
        .iter()
        .map(|(rc, count)| format!("\"{rc}\":{count}"))
        .collect::<Vec<_>>()
        .join(",");
    println!("{{");
    println!("  \"command\": \"baseline\",");
    println!("  \"dll\": {},", jstr(&dll_path.display().to_string()));
    println!(
        "  \"field\": {field}, \"calls\": {calls}, \"file\": {},",
        jstr(&file)
    );
    println!("  \"latency\": {},", stats_json(&stats));
    println!("  \"rc_counts\": {{{rc_json}}},");
    println!("  \"process_peak_ws_end\": {}", memory().1);
    println!("}}");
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
        "sequence" => run_sequence(&args),
        "reload" => run_reload(&args),
        "baseline" => run_baseline(&args),
        other => Err(format!("unknown command {other}")),
    };
    if let Err(err) = result {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}
