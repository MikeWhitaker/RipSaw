//! Classification of files that should not be treated as text by default.
//!
//! The desktop filter combines a curated extension list with a NUL-byte sniff
//! of the file header. The extension check is fast and catches container
//! formats (PDF, Office, archives, media) whose first bytes can be plain text.
//! The sniff catches extensionless binaries and unknown formats without
//! reading whole files. UTF-16 files with a BOM are text, even though their
//! encoding contains NUL bytes.

use std::fs::File;
use std::io::Read;
use std::path::Path;

/// Number of bytes inspected for NUL when the extension is not conclusive.
const SNIFF_BYTES: usize = 8 * 1024;

/// Extensions that are binary or container formats by convention.
const BINARY_EXTENSIONS: &[&str] = &[
    "7z", "a", "accdb", "aiff", "amr", "ape", "apk", "arj", "arrow", "asf", "avi", "avif", "beam",
    "bin", "bmp", "bz2", "cab", "chm", "class", "com", "cpio", "cpl", "cur", "db", "db3", "dbf",
    "der", "dex", "dll", "dmg", "doc", "docm", "docx", "dot", "dotm", "dotx", "drv", "dta",
    "dylib", "ear", "efi", "eot", "epub", "esd", "exe", "exp", "feather", "flac", "flv", "gif",
    "gz", "h5", "hdf5", "heic", "heif", "hlp", "ico", "img", "iso", "jar", "jks", "jpeg", "jpg",
    "keystore", "lib", "lzh", "lz4", "lzma", "m2ts", "m4a", "m4v", "mat", "mdb", "mid", "midi",
    "mkv", "mov", "mp3", "mp4", "mpeg", "mpg", "msc", "msi", "msp", "nef", "npy", "npz", "o",
    "obj", "ocx", "odp", "ods", "odt", "ogg", "ogv", "opus", "orc", "otf", "p12", "p7b", "pak",
    "parquet", "pdb", "pdf", "pfx", "pif", "pickle", "pkl", "png", "ppt", "pptm", "pptx", "psd",
    "pub", "pyc", "pyd", "pyo", "rar", "raw", "rlib", "rmeta", "sav", "scr", "so", "sqlite",
    "sqlite3", "sys", "tar", "tga", "tif", "tiff", "ttc", "ttf", "vhd", "vhdx", "vmdk", "vob",
    "vsd", "wasm", "wav", "webm", "webp", "wim", "wma", "wmv", "woff", "woff2", "wps", "xls",
    "xlsb", "xlsm", "xlsx", "xltm", "xltx", "xpt", "xz", "z", "zip", "zst",
];

/// Whether `path` should be excluded by the desktop "Exclude binary files"
/// filter.
///
/// A known binary extension wins even if the file is empty. Otherwise the
/// first [`SNIFF_BYTES`] bytes are inspected for NUL. Read failures return
/// `false`, so the normal search reports the underlying error instead of
/// silently hiding the file.
pub fn is_binary_file(path: &Path) -> bool {
    if has_binary_extension(path) {
        return true;
    }
    has_nul_in_sniff(path)
}

fn has_binary_extension(path: &Path) -> bool {
    let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
        return false;
    };
    BINARY_EXTENSIONS
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(extension))
}

fn has_nul_in_sniff(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut buffer = [0u8; SNIFF_BYTES];
    let mut length = 0;
    while length < buffer.len() {
        match file.read(&mut buffer[length..]) {
            Ok(0) => break,
            Ok(read) => length += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
    let sample = &buffer[..length];
    // grep-searcher's BOM sniffing decodes these as text, so their NUL bytes
    // are not evidence of a binary file. UTF-32 BOMs start with the same
    // bytes as UTF-16LE and are conservatively treated as text too.
    if sample.starts_with(&[0xEF, 0xBB, 0xBF])
        || sample.starts_with(&[0xFF, 0xFE])
        || sample.starts_with(&[0xFE, 0xFF])
    {
        return false;
    }
    sample.contains(&0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn known_binary_extensions_are_excluded_case_insensitively() {
        let dir = tempdir().unwrap();
        for name in ["book.PDF", "photo.JpG", "archive.zip", "empty.exe"] {
            let path = dir.path().join(name);
            fs::write(&path, b"plain text with no NUL").unwrap();
            assert!(is_binary_file(&path), "{name} should be binary");
        }
    }

    #[test]
    fn text_files_are_not_binary() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("notes.md");
        fs::write(&path, "Root and chroot\n").unwrap();
        assert!(!is_binary_file(&path));
    }

    #[test]
    fn unknown_binary_formats_are_detected_by_nul_sniff() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("blob");
        fs::write(&path, b"PK\x03\x04\0binary payload").unwrap();
        assert!(is_binary_file(&path));

        let path = dir.path().join("plain");
        fs::write(&path, b"no NUL bytes here\n").unwrap();
        assert!(!is_binary_file(&path));
    }

    #[test]
    fn utf16_with_bom_is_text_despite_nul_bytes() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("utf16.txt");
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "needle".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(&path, bytes).unwrap();
        assert!(!is_binary_file(&path));
    }

    #[test]
    fn missing_paths_use_the_extension_rule_before_sniffing() {
        let dir = tempdir().unwrap();
        assert!(!is_binary_file(&dir.path().join("missing")));
        assert!(is_binary_file(&dir.path().join("missing.pdf")));
    }
}
