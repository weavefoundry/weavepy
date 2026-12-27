//! Force-link completeness guard (RFC 0047, wave 5).
//!
//! Every `#[no_mangle] extern "C" fn` this crate defines is part of the
//! CPython ABI surface a dlopen'd extension may bind against. On macOS
//! the linker dead-strips any such function that isn't rooted in
//! [`weavepy_capi::force_link_table`]; afterwards an extension that
//! calls the missing entry point jumps through an unbound PLT stub into
//! a NULL address and segfaults with no Rust frame on the stack.
//!
//! That is exactly how real numpy crashed: `numpy.random.SeedSequence`
//! runs `n //= 2**32`, Cython lowers it to `PyNumber_InPlaceFloorDivide`,
//! and that function — though defined here — had never been added to the
//! table, so it was stripped and the call faulted.
//!
//! Rather than trust a hand-maintained list, this test re-derives the
//! full set of defined entry points straight from the source tree and
//! asserts every one survives into the host binary's dynamic symbol
//! table. If anyone adds a `#[no_mangle]` C-API function without rooting
//! it, this fails the build with the precise list to fix.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Reference the force-link table so this very test binary links the
/// `#[used]` root array (and therefore every symbol it pins). Without
/// this, an integration test that touched no other crate symbol could
/// leave the table's object file out of the link entirely.
fn ensure_table_linked() -> usize {
    weavepy_capi::force_link_table::touch()
}

fn src_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn collect_rs(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read_dir src") {
        let path = entry.expect("dirent").path();
        if path.is_dir() {
            collect_rs(&path, files);
        } else if path.extension().and_then(|s| s.to_str()) == Some("rs") {
            files.push(path);
        }
    }
}

/// Extract `NAME` from a line containing `extern "C" fn NAME`. Returns
/// `None` for function-pointer *types* (`extern "C" fn(...)`, no space
/// before the paren) and for lines without the marker.
fn extern_c_fn_name(line: &str) -> Option<String> {
    let marker = "extern \"C\" fn ";
    let idx = line.find(marker)?;
    let rest = &line[idx + marker.len()..];
    let name: String = rest
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    (!name.is_empty()).then_some(name)
}

/// Names of all `#[no_mangle] extern "C" fn` defined under `src/`,
/// skipping `#[cfg(...)]`-gated definitions and modules (which may
/// legitimately be absent on this target).
fn defined_symbols() -> BTreeSet<String> {
    let mut files = Vec::new();
    collect_rs(&src_dir(), &mut files);
    files.sort();

    let mut out = BTreeSet::new();
    for file in files {
        let text = std::fs::read_to_string(&file).expect("read src file");
        let mut no_mangle_at: Option<usize> = None;
        let mut cfg_gated = false;
        // The last line was a `#[cfg(...)]`; the closing line of the gated
        // module we are in.
        let mut cfg_above = false;
        let mut module_end: Option<String> = None;
        for (i, raw) in text.lines().enumerate() {
            if let Some(end) = &module_end {
                if raw == end {
                    module_end = None;
                }
                continue;
            }
            let line = raw.trim_start();
            if cfg_above && line.ends_with('{') && line.split(' ').any(|w| w == "mod") {
                module_end = Some(format!("{}}}", &raw[..raw.len() - line.len()]));
                continue;
            }
            cfg_above = line.starts_with("#[cfg(");
            // A blank line ends an attribute run: `#[no_mangle]` and the
            // signature it decorates are always contiguous.
            if line.is_empty() {
                no_mangle_at = None;
                cfg_gated = false;
                continue;
            }
            if line.starts_with("//") {
                continue;
            }
            if line.contains("no_mangle") {
                no_mangle_at = Some(i);
                cfg_gated = false;
            }
            if no_mangle_at.is_some() && line.contains("#[cfg(") {
                cfg_gated = true;
            }
            if let Some(name) = extern_c_fn_name(raw) {
                if let Some(start) = no_mangle_at {
                    if i - start <= 8 && !cfg_gated {
                        out.insert(name);
                    }
                    no_mangle_at = None;
                    cfg_gated = false;
                }
            }
        }
    }
    out
}

/// Defined, external symbols exported by the running test executable —
/// i.e. the set a dlopen'd extension could actually resolve against it.
fn exported_symbols() -> Option<BTreeSet<String>> {
    let exe = std::env::current_exe().ok()?;
    let macos = cfg!(target_os = "macos");

    let mut cmd = Command::new("nm");
    if macos {
        // External (`-g`), defined (`-U` = suppress undefined) symbols;
        // macOS executables expose these to dlopen by default.
        cmd.arg("-gU");
    } else {
        // The ELF dynamic symbol table is the dlopen-visible export set
        // (`crates/weavepy-capi/build.rs` adds `--export-dynamic`).
        cmd.arg("-D").arg("--defined-only");
    }
    let output = cmd.arg(&exe).output().ok()?;
    if !output.status.success() {
        return None;
    }

    let mut set = BTreeSet::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        let (ty, name) = match cols.as_slice() {
            [ty, name] => (*ty, *name),        // undefined (no address)
            [_addr, ty, name] => (*ty, *name), // defined
            _ => continue,
        };
        if ty.eq_ignore_ascii_case("u") {
            continue;
        }
        // Mach-O prepends a single underscore to C symbol names.
        let name = if macos {
            name.strip_prefix('_').unwrap_or(name)
        } else {
            name
        };
        set.insert(name.to_string());
    }
    Some(set)
}

#[test]
fn every_no_mangle_export_survives_dead_strip() {
    // A PE executable exports nothing unless each symbol is explicitly
    // `dllexport`ed — there is no `--export-dynamic` equivalent — and the
    // Windows loader resolves an extension's imports through import
    // libraries, not the host executable's export table. The dead-strip
    // hazard this test guards against is an ELF/Mach-O dynamic-linker
    // behaviour, and checking the (empty) PE export table would report
    // every symbol as missing.
    // (Runtime check, not `#[cfg]`, so the helpers above stay compiled on
    // Windows and don't trip `-D warnings` dead-code errors.)
    if cfg!(windows) {
        eprintln!("skipping: PE executables have no dlopen-visible export table");
        return;
    }
    let table_len = ensure_table_linked();
    assert!(table_len > 0, "force-link table is empty");

    let defined = defined_symbols();
    assert!(
        defined.len() > 400,
        "source scan found only {} #[no_mangle] fns — the scanner is \
         probably broken, not the table",
        defined.len()
    );

    let Some(exported) = exported_symbols() else {
        eprintln!(
            "warning: `nm` unavailable or failed; skipping force-link \
             completeness check"
        );
        return;
    };

    let missing: Vec<&str> = defined
        .iter()
        .filter(|name| !exported.contains(*name))
        .map(String::as_str)
        .collect();

    assert!(
        missing.is_empty(),
        "\n{} C-API function(s) are defined `#[no_mangle]` but were \
         dead-stripped (absent from this binary's exports). Every one \
         will segfault a dlopen'd extension that calls it. Root each in \
         `src/force_link_table.rs`:\n  {}\n",
        missing.len(),
        missing.join("\n  ")
    );
}

/// The table names every function itself. (What survives in a binary with a
/// gap in the table depends on what else refers to the function there, so
/// this test's own exports can be whole while the release binary's aren't:
/// `PyNumber_MatrixMultiply` went missing that way, and scipy's `a @ b` in C
/// jumped to address zero on macOS.)
#[test]
fn the_table_names_every_no_mangle_function() {
    let table = std::fs::read_to_string(src_dir().join("force_link_table.rs"))
        .expect("read force_link_table.rs");
    let entries: BTreeSet<&str> = table
        .lines()
        .map(str::trim)
        .filter_map(|line| line.strip_prefix("addr!("))
        .filter_map(|rest| rest.split(')').next())
        .filter_map(|path| path.rsplit("::").next())
        .collect();
    let defined = defined_symbols();
    let missing: Vec<&str> = defined
        .iter()
        .map(String::as_str)
        .filter(|name| !entries.contains(name))
        .collect();
    assert!(
        missing.is_empty(),
        "\nnot in `src/force_link_table.rs`:\n  {}\n",
        missing.join("\n  ")
    );
}
