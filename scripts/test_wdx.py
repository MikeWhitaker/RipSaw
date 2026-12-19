#!/usr/bin/env python3
"""Load the built rg_tc WDX DLL outside Total Commander and exercise its ABI.

The DLL is copied to a temporary directory together with its rg_tc.ini, so this
also verifies that the plugin resolves its sidecar INI relative to the DLL.
"""

import ctypes
import shutil
import sys
import tempfile
import time
from ctypes import wintypes
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SHIPPED_DLL = REPO / "dist" / "rg_tc.wdx64"

FT_BOOLEAN = 6
FT_STRINGW = 11
FT_NOSUCHFIELD = -1
FT_FILEERROR = -2
FT_FIELDEMPTY = -3


def fail(message: str) -> None:
    print(f"FAIL: {message}")
    raise SystemExit(1)


def expect(condition: bool, message: str) -> None:
    if not condition:
        fail(message)


def main() -> None:
    if not SHIPPED_DLL.is_file():
        fail(f"{SHIPPED_DLL} does not exist; run the release build first")

    work = Path(tempfile.mkdtemp(prefix="rg_tc_test_"))
    dll = work / "rg_tc.wdx64"
    shutil.copy2(SHIPPED_DLL, dll)
    ini = work / "rg_tc.ini"

    def set_pattern(pattern: str) -> None:
        ini.write_text(f"[Search]\nPattern={pattern}\n", encoding="utf-8", newline="\n")
        time.sleep(0.05)

    set_pattern("needle")

    plain = work / "plain.txt"
    plain.write_bytes(b"alpha\r\nneedle here\r\nomega\r\nneedle second\r\n")
    nomatch = work / "nomatch.txt"
    nomatch.write_text("nothing to see\n", encoding="utf-8")
    binary = work / "binary.dat"
    binary.write_bytes(b"text\x00needle\n")
    utf16 = work / "utf16.txt"
    utf16.write_bytes(b"\xff\xfe" + "needle in utf16\r\n".encode("utf-16-le"))
    unicode_name = work / "café-文件.txt"
    unicode_name.write_text("préfixe needle suffixe\n", encoding="utf-8")
    long_line = work / "long.txt"
    long_line.write_text("needle " + "A" * 500 + "\n", encoding="utf-8")

    lib = ctypes.CDLL(str(dll))
    lib.ContentGetSupportedField.argtypes = [
        wintypes.INT,
        ctypes.c_void_p,
        ctypes.c_void_p,
        wintypes.INT,
    ]
    lib.ContentGetSupportedField.restype = wintypes.INT
    lib.ContentGetValueW.argtypes = [
        wintypes.LPCWSTR,
        wintypes.INT,
        wintypes.INT,
        ctypes.c_void_p,
        wintypes.INT,
        wintypes.INT,
    ]
    lib.ContentGetValueW.restype = wintypes.INT

    def supported(index: int):
        name = ctypes.create_string_buffer(64)
        units = ctypes.create_string_buffer(64)
        rc = lib.ContentGetSupportedField(
            index,
            ctypes.cast(name, ctypes.c_void_p),
            ctypes.cast(units, ctypes.c_void_p),
            name._length_,
        )
        return rc, name.value.decode("ascii", errors="replace"), units.value.decode(
            "ascii", errors="replace"
        )

    def first_match(path: Path, maxlen_bytes: int = 1024):
        capacity = maxlen_bytes // 2
        buffer = (ctypes.c_uint16 * capacity)()
        rc = lib.ContentGetValueW(
            str(path),
            0,
            0,
            ctypes.cast(buffer, ctypes.c_void_p),
            maxlen_bytes,
            0,
        )
        text = ctypes.wstring_at(ctypes.addressof(buffer)) if rc == FT_STRINGW else None
        return rc, text

    def matches(path: Path):
        value = wintypes.LONG(0)
        rc = lib.ContentGetValueW(
            str(path),
            1,
            0,
            ctypes.cast(ctypes.byref(value), ctypes.c_void_p),
            ctypes.sizeof(value),
            0,
        )
        return rc, value.value

    # Field enumeration.
    rc, name, units = supported(0)
    expect(rc == FT_STRINGW and name == "FirstMatch" and units == "", "field 0")
    rc, name, units = supported(1)
    expect(rc == FT_BOOLEAN and name == "Matches" and units == "", "field 1")
    expect(supported(2)[0] == 0, "field enumeration termination")

    # Basic file handling.
    expect(first_match(plain) == (FT_STRINGW, "needle here"), "plain file FirstMatch")
    expect(matches(plain) == (FT_BOOLEAN, 1), "plain file Matches")
    expect(first_match(nomatch)[0] == FT_FIELDEMPTY, "no-match FirstMatch")
    expect(matches(nomatch) == (FT_BOOLEAN, 0), "no-match Matches")
    expect(first_match(binary)[0] == FT_FIELDEMPTY, "binary file FirstMatch")
    expect(matches(binary) == (FT_BOOLEAN, 0), "binary file Matches")
    expect(first_match(utf16) == (FT_STRINGW, "needle in utf16"), "UTF-16 FirstMatch")
    expect(matches(utf16) == (FT_BOOLEAN, 1), "UTF-16 Matches")
    expect(
        first_match(unicode_name) == (FT_STRINGW, "préfixe needle suffixe"),
        "Unicode path/content FirstMatch",
    )

    # Error and null handling.
    expect(first_match(work / "missing.txt")[0] == FT_FILEERROR, "missing file")
    expect(first_match(work)[0] == FT_FIELDEMPTY, "directory")
    value = wintypes.LONG(0)
    expect(
        lib.ContentGetValueW(
            str(plain),
            99,
            0,
            ctypes.cast(ctypes.byref(value), ctypes.c_void_p),
            ctypes.sizeof(value),
            0,
        )
        == FT_NOSUCHFIELD,
        "invalid field index",
    )
    expect(
        lib.ContentGetValueW(str(plain), 0, 0, None, 1024, 0) == FT_FILEERROR,
        "null value pointer",
    )
    null_buffer = (ctypes.c_uint16 * 16)()
    expect(
        lib.ContentGetValueW(
            None,
            0,
            0,
            ctypes.cast(null_buffer, ctypes.c_void_p),
            32,
            0,
        )
        == FT_FILEERROR,
        "null filename",
    )

    # Bounds checking: pass maxlen values smaller than the underlying buffer.
    guard = (ctypes.c_uint16 * 64)()
    for index in range(len(guard)):
        guard[index] = 0xAAAA
    rc = lib.ContentGetValueW(
        str(long_line),
        0,
        0,
        ctypes.cast(guard, ctypes.c_void_p),
        21,
        0,
    )
    expect(rc == FT_STRINGW, "long line FirstMatch")
    text = ctypes.wstring_at(ctypes.addressof(guard))
    expect(text == "needle AA", f"long line truncation, got {text!r}")
    expect(guard[10] == 0xAAAA, "wrote past maxlen byte capacity")

    word = (ctypes.c_uint32 * 2)()
    word[0] = 0xAAAAAAAA
    word[1] = 0xBBBBBBBB
    rc = lib.ContentGetValueW(
        str(plain),
        1,
        0,
        ctypes.cast(word, ctypes.c_void_p),
        4,
        0,
    )
    expect(rc == FT_BOOLEAN and word[0] == 1 and word[1] == 0xBBBBBBBB, "boolean write")
    rc = lib.ContentGetValueW(
        str(plain),
        1,
        0,
        ctypes.cast(word, ctypes.c_void_p),
        3,
        0,
    )
    expect(rc == FT_FILEERROR and word[0] == 1, "undersized boolean buffer")

    # Pattern reloading and invalid/empty patterns.
    set_pattern("needle second")
    expect(first_match(plain) == (FT_STRINGW, "needle second"), "pattern reload")
    expect(matches(plain) == (FT_BOOLEAN, 1), "pattern reload boolean")
    set_pattern("")
    expect(first_match(plain)[0] == FT_FIELDEMPTY, "empty pattern FirstMatch")
    expect(matches(plain)[0] == FT_FIELDEMPTY, "empty pattern Matches")
    set_pattern("(")
    expect(first_match(plain)[0] == FT_FIELDEMPTY, "invalid regex FirstMatch")
    expect(matches(plain)[0] == FT_FIELDEMPTY, "invalid regex Matches")
    set_pattern("needle")

    print(f"PASS: rg_tc WDX ABI checks passed ({dll})")
    print(f"Test directory kept for inspection: {work}")


if __name__ == "__main__":
    main()
