//! Dev-only performance instrumentation, compiled only with the
//! `perf-instrument` feature. Production builds do not include this module.
//!
//! Enabled by setting `ULTIMATESEARCH_PERF_LOG` to a file path. Events are
//! emitted as JSON Lines with an epoch timestamp (`t_ms`) and milliseconds since
//! `init()` (`elapsed_ms`).

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

struct Logger {
    file: File,
    started: Instant,
}

static LOGGER: OnceLock<Mutex<Logger>> = OnceLock::new();

pub fn init() {
    let started = Instant::now();
    let Ok(path) = std::env::var("ULTIMATESEARCH_PERF_LOG") else {
        return;
    };
    let Ok(file) = OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    let _ = LOGGER.set(Mutex::new(Logger { file, started }));
    log("process_main", "");
}

pub fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.parse().ok()
}

pub fn env_flag(name: &str) -> bool {
    env_u64(name).is_some_and(|value| value != 0)
}

pub fn log(event: &str, fields: &str) {
    let Some(logger) = LOGGER.get() else {
        return;
    };
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    let mut guard = logger
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let elapsed_ms = guard.started.elapsed().as_secs_f64() * 1000.0;
    let suffix = if fields.is_empty() {
        String::new()
    } else {
        format!(",{fields}")
    };
    let _ = writeln!(
        guard.file,
        "{{\"event\":\"{}\",\"t_ms\":{now_ms:.3},\"elapsed_ms\":{elapsed_ms:.3}{suffix}}}",
        event
    );
}

pub fn jstr(value: &str) -> String {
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
