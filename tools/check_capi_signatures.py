#!/usr/bin/env python3
"""Compare the C API functions that WeavePy exports with CPython's headers.

An extension is compiled against CPython's headers, so a function that takes
or returns something else than they say goes wrong only at run time, and only
for the extensions that call it. This reads the prototypes in a CPython 3.14
include directory (this interpreter's by default) and the `extern "C"`
functions in crates/weavepy-capi, and reports the ones whose parameters or
result differ in number, width, or signedness.

    python3.14 tools/check_capi_signatures.py [INCLUDE_DIR]

It needs a C compiler (`cc`, or the one in $CC). Functions that aren't in the
public headers aren't checked.
"""

import os
import re
import subprocess
import sys
import sysconfig
from pathlib import Path

SOURCES = Path(__file__).resolve().parent.parent / "crates/weavepy-capi/src"
HEADERS = "Python.h", "datetime.h", "structmember.h", "frameobject.h"
WORDS = {"const", "register", "struct", "volatile", "restrict", "extern", "static", "inline"}

RUST_TYPES = {
    "c_char": "i8", "c_uchar": "u8", "u8": "u8", "c_short": "i16", "c_ushort": "u16",
    "c_int": "i32", "i32": "i32", "c_uint": "u32", "u32": "u32", "c_long": "i64",
    "c_ulong": "u64", "c_longlong": "i64", "c_ulonglong": "u64", "i64": "i64", "u64": "u64",
    "isize": "i64", "usize": "u64", "PySsizeT": "i64", "PyHashT": "i64", "PyTime": "i64",
    "PyThreadIdentT": "u64", "PyUCS4": "u32", "PyLockStatus": "i32", "PyGILStateSTATE": "i32",
    "c_double": "f64", "f64": "f64", "bool": "bool", "()": "void", "!": "void",
    "sighandler_t": "pointer",
}
# Results whose sign no caller can see.
KNOWN = {"_PyLong_NumBits"}


def split(parameters):
    """The parameters of a list, at its commas that aren't in brackets."""
    out, depth, one = [], 0, ""
    for ch in parameters.replace("->", ""):
        depth += (ch in "([<{") - (ch in ")]>}")
        if ch == "," and depth == 0:
            out.append(one)
            one = ""
        else:
            one += ch
    return out + [one] if one.strip() else out


class Headers:
    """The prototypes and the types that the headers have."""

    def __init__(self, include):
        source = "".join(f"#include <{h}>\n" for h in HEADERS)
        command = [os.environ.get("CC", "cc"), "-E", "-P", f"-I{include}", "-x", "c", "-"]
        text = subprocess.run(
            command, input=source, capture_output=True, text=True, check=True
        ).stdout
        inner = r"\((?:[^()]|\((?:[^()]|\([^()]*\))*\))*\)"
        text = re.sub(rf"__attribute__\s*{inner}", "", text)
        self.types = {
            m[3]: (m[1] + m[2]).strip()
            for m in re.finditer(r"typedef\s+([^;{}()]+?)\s*(\**)\s*(\w+)\s*;", text)
        }
        self.functions = set(re.findall(r"typedef\s+[^;{}]*?\(\s*\*\s*(\w+)\s*\)\s*\(", text))
        self.enums = set(re.findall(r"typedef\s+enum\s*\w*\s*\{[^}]*\}\s*(\w+)\s*;", text))
        self.prototypes = {}
        prototype = rf"(?:^|[;}}\n])\s*([\w\s\*]+?)\b(_?Py\w+)\s*({inner})\s*;"
        for m in re.finditer(prototype, text):
            result, name, parameters = m[1], m[2], m[3][1:-1]
            if not result.strip() or re.search(r"\b(typedef|return)\b", result):
                continue
            taken = [self.kind(p) for p in split(parameters)]
            self.prototypes[name] = self.kind(result), [] if taken == ["void"] else taken

    def kind(self, text):
        """What a C type is passed as: a pointer, an integer of a width, ..."""
        if "*" in text or "[" in text:
            return "pointer"
        words = [w for w in text.split() if w not in WORDS]
        while words and words[0] in self.types:
            text = self.types[words[0]]
            if "*" in text:
                return "pointer"
            words = [w for w in text.split() if w not in WORDS]
        if words and words[0] in self.functions:
            return "pointer"
        if words and (words[0] in self.enums or words[0] == "enum"):
            return "i32"
        sign = "u" if "unsigned" in words else "i"
        for word, kind in (
            ("void", "void"), ("double", "f64"), ("float", "f32"), ("_Bool", "bool"),
            ("char", sign + "8"), ("short", sign + "16"), ("long", sign + "64"),
            ("int", sign + "32"), ("unsigned", "u32"),
        ):
            if word in words:
                return kind
        return "struct"


def rust_kind(text):
    text = text.strip()
    if text.startswith(("*", "&", "Option<", "unsafe extern", "extern")):
        return "pointer"
    return RUST_TYPES.get(text.split("::")[-1], "struct")


def exported():
    """Each exported function, with its file, its result, and its parameters."""
    for path in sorted(SOURCES.glob("*.rs")):
        text = re.sub(r"//[^\n]*", "", path.read_text(encoding="utf-8"))
        for m in re.finditer(r'extern "C" fn (_?Py\w+)\s*\(', text):
            end, depth = m.end(), 1
            while depth:
                depth += (text[end] == "(") - (text[end] == ")")
                end += 1
            taken = [p.split(":", 1)[1] for p in split(text[m.end() : end - 1]) if ":" in p]
            result = re.match(r"\s*->\s*([^{;]+?)\s*(?:where|\{)", text[end:])
            yield path.name, m[1], rust_kind(result[1]) if result else "void", [
                rust_kind(p) for p in taken
            ]


def main():
    include = sys.argv[1] if len(sys.argv) > 1 else sysconfig.get_path("include")
    headers = Headers(include)
    checked = wrong = 0
    for file, name, *ours in exported():
        theirs = headers.prototypes.get(name)
        if theirs is None:
            continue
        checked += 1
        if name not in KNOWN and tuple(ours) != theirs:
            wrong += 1
            print(f"{file}: {name}")
            for whose, (result, taken) in ("CPython", theirs), ("WeavePy", ours):
                print(f"    {whose}: ({', '.join(taken)}) -> {result}")
    print(f"{checked} functions checked, {wrong} of which differ")
    return wrong != 0


if __name__ == "__main__":
    sys.exit(main())
