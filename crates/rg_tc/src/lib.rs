//! rg_tc: a 64-bit Total Commander content plugin (WDX).
//!
//! The plugin exposes two fields:
//!   0. FirstMatch (ft_stringw) - first matching line, trimmed
//!   1. Matches    (ft_boolean) - whether the file contains a match
//!
//! The pattern is read from `rg_tc.ini` next to the DLL and reloaded whenever
//! the INI file's modification time or size changes.

use std::ffi::{c_void, OsString};
use std::fs;
use std::os::windows::ffi::OsStringExt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use once_cell::sync::Lazy;
use rg_search_core::{
    read_ini, search_file, CaseMode, ContentMatcher, ContentOptions, FileCache, FileCacheKey,
    FileSearchSpec, Ini, MatchMode,
};
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};

// Values from contplug.h (plugin interface 2.10). Note that the original
// request's "-1 for ft_fieldempty" is actually ft_nosuchfield in the SDK:
// ft_fieldempty is -3.
const FT_NOMOREFIELDS: i32 = 0;
const FT_BOOLEAN: i32 = 6;
const FT_STRINGW: i32 = 11;
const FT_NOSUCHFIELD: i32 = -1;
const FT_FILEERROR: i32 = -2;
const FT_FIELDEMPTY: i32 = -3;

const FIELD_FIRST_MATCH: i32 = 0;
const FIELD_MATCHES: i32 = 1;
const INI_FILE_NAME: &str = "rg_tc.ini";

static PLUGIN_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
static FILE_CACHE: Lazy<FileCache> = Lazy::new(|| FileCache::new(4096));
static PATTERN_CACHE: Lazy<Mutex<PatternCache>> = Lazy::new(|| Mutex::new(PatternCache::new()));

#[derive(Clone)]
struct SearchSnapshot {
    matcher: Arc<ContentMatcher>,
    options: ContentOptions,
    revision: u64,
}

struct PatternCache {
    initialized: bool,
    ini_path: Option<PathBuf>,
    seen_modified: Option<SystemTime>,
    seen_len: u64,
    snapshot: Option<SearchSnapshot>,
}

impl PatternCache {
    fn new() -> PatternCache {
        PatternCache {
            initialized: false,
            ini_path: None,
            seen_modified: None,
            seen_len: 0,
            snapshot: None,
        }
    }
}

fn plugin_anchor() {}

fn plugin_dir() -> Option<&'static Path> {
    PLUGIN_DIR
        .get_or_init(|| {
            let mut module: HMODULE = std::ptr::null_mut();
            let address = plugin_anchor as *const () as *const u16;
            let ok = unsafe {
                GetModuleHandleExW(
                    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                        | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                    address,
                    &mut module,
                )
            };
            if ok == 0 {
                return None;
            }

            let mut buffer = vec![0u16; 32768];
            let len =
                unsafe { GetModuleFileNameW(module, buffer.as_mut_ptr(), buffer.len() as u32) };
            let len = usize::try_from(len).ok()?;
            if len == 0 || len >= buffer.len() {
                return None;
            }
            let path = PathBuf::from(OsString::from_wide(&buffer[..len]));
            path.parent().map(Path::to_path_buf)
        })
        .as_deref()
}

fn revision_from_metadata(metadata: &fs::Metadata) -> u64 {
    let nanos = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    nanos ^ metadata.len().rotate_left(17)
}

fn snapshot_from_ini(ini: &Ini, revision: u64) -> Option<SearchSnapshot> {
    let pattern = ini.get_nonempty("Search", "Pattern")?;
    let options = ContentOptions {
        pattern: pattern.to_string(),
        mode: MatchMode::Regex,
        case_mode: CaseMode::Sensitive,
        whole_word: false,
    };
    let matcher = ContentMatcher::compile(options.clone()).ok()?;
    Some(SearchSnapshot {
        matcher: Arc::new(matcher),
        options,
        revision,
    })
}

fn current_snapshot() -> Option<SearchSnapshot> {
    let ini_path = plugin_dir().map(|dir| dir.join(INI_FILE_NAME));
    let metadata = ini_path.as_ref().and_then(|path| fs::metadata(path).ok());
    let modified = metadata.as_ref().and_then(|m| m.modified().ok());
    let len = metadata.as_ref().map_or(0, fs::Metadata::len);
    let revision = metadata.as_ref().map(revision_from_metadata).unwrap_or(0);

    let mut cache = PATTERN_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let changed = !cache.initialized
        || cache.ini_path != ini_path
        || cache.seen_modified != modified
        || cache.seen_len != len;
    if changed {
        cache.initialized = true;
        cache.ini_path = ini_path.clone();
        cache.seen_modified = modified;
        cache.seen_len = len;
        cache.snapshot = ini_path.as_deref().and_then(|path| {
            read_ini(path)
                .ok()
                .and_then(|ini| snapshot_from_ini(&ini, revision))
        });
    }
    cache.snapshot.clone()
}

unsafe fn utf16_ptr_to_path(ptr: *const u16) -> Option<PathBuf> {
    if ptr.is_null() {
        return None;
    }
    // Windows paths are limited to 32767 UTF-16 code units including the NUL.
    // Cap the scan so a malformed pointer cannot make us walk forever.
    const MAX_UNITS: usize = 32768;
    let mut len = 0usize;
    loop {
        if len >= MAX_UNITS {
            return None;
        }
        if *ptr.add(len) == 0 {
            break;
        }
        len += 1;
    }
    let units = std::slice::from_raw_parts(ptr, len);
    Some(PathBuf::from(OsString::from_wide(units)))
}

unsafe fn write_cstr(buffer: *mut u8, maxlen: i32, value: &[u8]) {
    if buffer.is_null() || maxlen <= 0 {
        return;
    }
    let capacity = maxlen as usize;
    let copy_len = value.len().min(capacity.saturating_sub(1));
    if copy_len > 0 {
        std::ptr::copy_nonoverlapping(value.as_ptr(), buffer, copy_len);
    }
    *buffer.add(copy_len) = 0;
}

/// Write a UTF-16 string into a buffer whose capacity is `maxlen` BYTES.
///
/// The buffer always receives a NUL terminator, never more than `maxlen`
/// bytes are written, and truncation never leaves a dangling high surrogate.
unsafe fn write_utf16_buffer(buffer: *mut u16, maxlen: i32, value: &str) -> bool {
    if buffer.is_null() || maxlen <= 0 {
        return false;
    }
    let capacity_units = (maxlen as usize) / 2;
    if capacity_units == 0 {
        return false;
    }

    let mut units: Vec<u16> = value.encode_utf16().collect();
    if units.len() >= capacity_units {
        units.truncate(capacity_units - 1);
        if units
            .last()
            .is_some_and(|unit| (0xD800..=0xDBFF).contains(unit))
        {
            units.pop();
        }
    }
    for (index, unit) in units.iter().enumerate() {
        std::ptr::write_unaligned(buffer.add(index), *unit);
    }
    std::ptr::write_unaligned(buffer.add(units.len()), 0);
    true
}

unsafe fn write_boolean(field_value: *mut c_void, maxlen: i32, value: bool) -> bool {
    if field_value.is_null() || maxlen < 4 {
        return false;
    }
    std::ptr::write_unaligned(field_value.cast::<i32>(), i32::from(value));
    true
}

unsafe fn content_get_supported_field_impl(
    field_index: i32,
    field_name: *mut u8,
    units: *mut u8,
    maxlen: i32,
) -> i32 {
    if field_name.is_null() || maxlen <= 0 {
        return FT_NOMOREFIELDS;
    }
    let (name, field_type) = match field_index {
        FIELD_FIRST_MATCH => (b"FirstMatch".as_slice(), FT_STRINGW),
        FIELD_MATCHES => (b"Matches".as_slice(), FT_BOOLEAN),
        _ => return FT_NOMOREFIELDS,
    };
    write_cstr(field_name, maxlen, name);
    if !units.is_null() {
        write_cstr(units, maxlen, b"");
    }
    field_type
}

unsafe fn content_get_value_w_impl(
    file_name: *const u16,
    field_index: i32,
    _unit_index: i32,
    field_value: *mut c_void,
    maxlen: i32,
    _flags: i32,
) -> i32 {
    if field_index != FIELD_FIRST_MATCH && field_index != FIELD_MATCHES {
        return FT_NOSUCHFIELD;
    }
    if file_name.is_null() || field_value.is_null() {
        return FT_FILEERROR;
    }

    let Some(path) = utf16_ptr_to_path(file_name) else {
        return FT_FILEERROR;
    };
    let Some(snapshot) = current_snapshot() else {
        return FT_FIELDEMPTY;
    };

    let metadata = match fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(_) => return FT_FILEERROR,
    };
    if !metadata.is_file() {
        return FT_FIELDEMPTY;
    }

    let spec = FileSearchSpec {
        content: snapshot.options.clone(),
        context_before: 0,
        context_after: 0,
        stop_after_first: true,
        revision: snapshot.revision,
    };
    let key = FileCacheKey::new(&path, &metadata, &spec);
    let result = if let Some(hit) = FILE_CACHE.get(&key) {
        hit
    } else {
        match search_file(&path, &snapshot.matcher, 0, 0, true) {
            Ok(result) => {
                let result = Arc::new(result);
                FILE_CACHE.insert(key, result.clone());
                result
            }
            Err(_) => return FT_FILEERROR,
        }
    };

    // Matches found before binary data was detected are valid and are kept,
    // matching ripgrep. A file with no such matches still reports no match.
    let matched = result.matched_lines > 0;
    match field_index {
        FIELD_FIRST_MATCH => {
            if !matched {
                return FT_FIELDEMPTY;
            }
            let line = result.first_match_text().unwrap_or_default().trim();
            if !write_utf16_buffer(field_value.cast::<u16>(), maxlen, line) {
                return FT_FILEERROR;
            }
            FT_STRINGW
        }
        FIELD_MATCHES => {
            if !write_boolean(field_value, maxlen, matched) {
                return FT_FILEERROR;
            }
            FT_BOOLEAN
        }
        _ => FT_NOSUCHFIELD,
    }
}

/// Enumerate the plugin's fields: 0 = FirstMatch (string), 1 = Matches (bool).
#[no_mangle]
pub unsafe extern "system" fn ContentGetSupportedField(
    field_index: i32,
    field_name: *mut u8,
    units: *mut u8,
    maxlen: i32,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        content_get_supported_field_impl(field_index, field_name, units, maxlen)
    }))
    .unwrap_or(FT_NOMOREFIELDS)
}

/// Return a field value for a file.
///
/// Total Commander passes the buffer capacity in BYTES, including for Unicode
/// strings. We use that capacity directly and never write past it.
#[no_mangle]
pub unsafe extern "system" fn ContentGetValueW(
    file_name: *const u16,
    field_index: i32,
    unit_index: i32,
    field_value: *mut c_void,
    maxlen: i32,
    flags: i32,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        content_get_value_w_impl(
            file_name,
            field_index,
            unit_index,
            field_value,
            maxlen,
            flags,
        )
    }))
    .unwrap_or(FT_FILEERROR)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    fn call_supported(index: i32, name: &mut [u8], units: &mut [u8]) -> i32 {
        unsafe {
            ContentGetSupportedField(
                index,
                name.as_mut_ptr(),
                units.as_mut_ptr(),
                name.len() as i32,
            )
        }
    }

    #[test]
    fn fields_are_enumerated_with_sdk_types() {
        let mut name = [0u8; 64];
        let mut units = [0u8; 64];
        assert_eq!(call_supported(0, &mut name, &mut units), FT_STRINGW);
        assert_eq!(
            unsafe { CStr::from_ptr(name.as_ptr().cast()) }
                .to_str()
                .unwrap(),
            "FirstMatch"
        );
        assert_eq!(
            unsafe { CStr::from_ptr(units.as_ptr().cast()) }
                .to_str()
                .unwrap(),
            ""
        );
        assert_eq!(call_supported(1, &mut name, &mut units), FT_BOOLEAN);
        assert_eq!(
            unsafe { CStr::from_ptr(name.as_ptr().cast()) }
                .to_str()
                .unwrap(),
            "Matches"
        );
        assert_eq!(call_supported(2, &mut name, &mut units), FT_NOMOREFIELDS);
    }

    #[test]
    fn invalid_field_and_null_arguments_are_safe() {
        let mut value = [0u8; 64];
        let result = unsafe {
            ContentGetValueW(
                std::ptr::null(),
                99,
                0,
                value.as_mut_ptr().cast(),
                value.len() as i32,
                0,
            )
        };
        assert_eq!(result, FT_NOSUCHFIELD);

        let path: Vec<u16> = "C:\\nonexistent.txt"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let result = unsafe {
            ContentGetValueW(
                path.as_ptr(),
                0,
                0,
                std::ptr::null_mut(),
                value.len() as i32,
                0,
            )
        };
        assert_eq!(result, FT_FILEERROR);
    }

    #[test]
    fn utf16_truncation_respects_byte_capacity_and_surrogates() {
        let mut buffer = [0xAAAAu16; 8];
        let wrote = unsafe { write_utf16_buffer(buffer.as_mut_ptr(), 8, "abcdef") };
        assert!(wrote);
        assert_eq!(&buffer[..4], &[b'a' as u16, b'b' as u16, b'c' as u16, 0]);
        assert_eq!(buffer[4], 0xAAAA, "wrote past the byte capacity");

        let mut buffer = [0xAAAAu16; 8];
        let wrote = unsafe { write_utf16_buffer(buffer.as_mut_ptr(), 4, "😀x") };
        assert!(wrote);
        // Capacity is 2 UTF-16 code units, leaving room for one code unit and
        // the NUL. The only candidate first unit is a high surrogate, so we
        // drop it instead of returning a malformed UTF-16 string.
        assert_eq!(buffer[0], 0);
        assert_eq!(buffer[1], 0xAAAA);
        assert_eq!(buffer[2], 0xAAAA);
    }

    #[test]
    fn boolean_is_four_bytes() {
        let mut bytes = [0xAAu8; 8];
        let wrote = unsafe { write_boolean(bytes.as_mut_ptr().cast(), 4, true) };
        assert!(wrote);
        assert_eq!(&bytes[..4], &1i32.to_ne_bytes());
        assert_eq!(bytes[4], 0xAA);

        let wrote = unsafe { write_boolean(bytes.as_mut_ptr().cast(), 3, true) };
        assert!(!wrote);
    }

    #[test]
    fn snapshot_requires_a_nonempty_valid_pattern() {
        let ini = Ini::parse("[Search]\nPattern=foo\\s+bar\n");
        let snapshot = snapshot_from_ini(&ini, 42).expect("valid regex should compile");
        assert_eq!(snapshot.options.pattern, "foo\\s+bar");
        assert_eq!(snapshot.revision, 42);

        assert!(snapshot_from_ini(&Ini::parse("[Search]\n"), 1).is_none());
        assert!(snapshot_from_ini(&Ini::parse("[Search]\nPattern=\n"), 1).is_none());
        assert!(snapshot_from_ini(&Ini::parse("[Search]\nPattern=(\n"), 1).is_none());
    }

    #[test]
    fn module_path_can_be_resolved() {
        // Exercises GetModuleHandleExW/GetModuleFileNameW without asserting on
        // where the test binary happens to live.
        let dir = plugin_dir().expect("plugin module path should resolve");
        assert!(dir.is_absolute());
    }
}
