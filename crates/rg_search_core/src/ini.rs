use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

/// A small, forgiving INI reader.
///
/// Section and key names are matched case-insensitively. Values are trimmed
/// but otherwise preserved verbatim, including quotes. Inline comments are not
/// stripped because values such as regex patterns and editor commands may
/// contain `;` or `#`.
#[derive(Clone, Debug, Default)]
pub struct Ini {
    entries: HashMap<(String, String), String>,
}

impl Ini {
    pub fn parse(text: &str) -> Ini {
        let mut entries = HashMap::new();
        let mut section = String::new();
        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') {
                if let Some(end) = line.find(']') {
                    section = line[1..end].trim().to_lowercase();
                }
                continue;
            }
            if let Some(eq) = line.find('=') {
                let key = line[..eq].trim().to_lowercase();
                if key.is_empty() {
                    continue;
                }
                let value = line[eq + 1..].trim();
                entries.insert((section.clone(), key), value.to_string());
            }
        }
        Ini { entries }
    }

    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        self.entries
            .get(&(section.trim().to_lowercase(), key.trim().to_lowercase()))
            .map(String::as_str)
    }

    pub fn get_nonempty(&self, section: &str, key: &str) -> Option<&str> {
        self.get(section, key).filter(|value| !value.is_empty())
    }
}

/// Read a text file, handling UTF-8/UTF-16 BOMs and falling back to
/// Windows-1252 when no BOM is present and the bytes are not valid UTF-8.
pub fn read_text_auto(path: &Path) -> io::Result<String> {
    let bytes = fs::read(path)?;
    Ok(decode_text(&bytes))
}

pub fn decode_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return decode_utf16(&bytes[2..], true);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16(&bytes[2..], false);
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => {
            let (decoded, _, _) = encoding_rs::WINDOWS_1252.decode(bytes);
            decoded.into_owned()
        }
    }
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> String {
    let units = bytes.chunks_exact(2).map(|chunk| {
        if little_endian {
            u16::from_le_bytes([chunk[0], chunk[1]])
        } else {
            u16::from_be_bytes([chunk[0], chunk[1]])
        }
    });
    char::decode_utf16(units)
        .map(|result| result.unwrap_or('\u{FFFD}'))
        .collect()
}

pub fn read_ini(path: &Path) -> io::Result<Ini> {
    let text = read_text_auto(path)?;
    Ok(Ini::parse(&text))
}

/// Read an INI file if it exists. A missing file is not an error.
pub fn read_ini_if_exists(path: &Path) -> io::Result<Option<Ini>> {
    match read_text_auto(path) {
        Ok(text) => Ok(Some(Ini::parse(&text))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sections_and_trims_names() {
        let ini = Ini::parse(
            "; comment\n[ Search ]\n Pattern = TODO|FIXME \nPattern2=a=b\n\n[Editor]\nCommand=code -g \"{path}:{line}\"\n",
        );
        assert_eq!(ini.get("search", "pattern"), Some("TODO|FIXME"));
        assert_eq!(ini.get("SEARCH", "PATTERN2"), Some("a=b"));
        assert_eq!(
            ini.get("editor", "command"),
            Some("code -g \"{path}:{line}\"")
        );
        assert_eq!(ini.get("search", "missing"), None);
    }

    #[test]
    fn decodes_utf16_and_ansi() {
        let mut utf16 = vec![0xFF, 0xFE];
        for unit in "Pattern=café".encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(decode_text(&utf16), "Pattern=café");
        let cp1252 = b"Pattern=caf\xE9";
        assert_eq!(decode_text(cp1252), "Pattern=café");
    }
}
