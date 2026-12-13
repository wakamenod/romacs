//! Link the helper against a stub `libcef.so`, built here from the
//! bindings, so that building it needs no CEF and no network.
//!
//! The stub defines every `cef_*` function the vendored bindings declare
//! (and the few the helper declares itself), each returning 0, and carries
//! the real library's SONAME. The binary records `libcef.so` as needed and
//! looks for it beside itself (`$ORIGIN`), where the session stages the
//! user's real one. `cef_api_hash` returning NULL is how the stub refuses
//! to be mistaken for a runtime. Only the binary links it: the library and
//! the tests name no libcef symbol. The binary names the library itself
//! (`ffi.rs`), so that it comes before libc among the binary's needed
//! libraries, which Chromium's interposed `close` relies on; this script
//! gives the linker the stub's directory and the binary its rpath. On
//! macOS the binary links trampolines instead, and loads the framework
//! itself ([`framework`]).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Functions the helper declares itself, which the bindings leave out.
const OWN: &[&str] = &["cef_version_info"];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?);
    let out = PathBuf::from(std::env::var("OUT_DIR")?);
    let macos = std::env::var("CARGO_CFG_TARGET_OS")? == "macos";
    let file = if macos { "macos_aarch64.rs" } else { "linux_gnu.rs" };
    let bindings = manifest.join("../vendor/cef-dll-sys/src/bindings").join(file);
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed={}", bindings.display());
    let text = std::fs::read_to_string(&bindings).map_err(|error| format!("reading {}: {error}", bindings.display()))?;
    let mut names = declared(&text);
    names.extend(OWN.iter().map(|name| (*name).to_owned()));
    names.sort();
    names.dedup();
    if macos {
        return framework(&names, &out);
    }
    let source = out.join("libcef-stub.c");
    std::fs::write(&source, stub(&names))?;
    let library = out.join("libcef.so");
    compile(&source, &library)?;
    println!("cargo::rustc-link-arg-bin=romacs-browser=-L{}", out.display());
    println!("cargo::rustc-link-arg-bin=romacs-browser=-Wl,-rpath,$ORIGIN");
    println!("cargo::rustc-env=ROMACS_BROWSER_STUB_LIBCEF={}", library.display());
    Ok(())
}

/// On macOS the helper links no framework: the macOS sandbox wants it
/// loaded after the sandbox starts, and the helper finds it in its bundle
/// as it runs. Each of NAMES is a trampoline here instead, a jump through
/// a pointer that `romacs_cef_load` fills from the framework it opens
/// (`loader.rs`); until then, and for a function the framework lacks, each
/// points at the stand-in, which returns zero in every register a result
/// comes back in (x0 and x1, d0 to d3: a NULL, a false, an empty rect), so
/// a helper that loaded nothing sees no runtime (`cef_api_hash` NULL).
fn framework(names: &[String], out: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let source = out.join("libcef-trampolines.c");
    std::fs::write(&source, trampolines(names))?;
    cc::Build::new().cargo_metadata(false).file(&source).warnings(false).compile("cef_trampolines");
    println!("cargo::rustc-link-arg-bin=romacs-browser={}", out.join("libcef_trampolines.a").display());
    Ok(())
}

/// C source with a trampoline for each of NAMES (aarch64: the jump leaves
/// every argument register as the caller set it, whatever the signature),
/// and the loader that points them at a library's exports.
fn trampolines(names: &[String]) -> String {
    let mut source = String::from("/* The helper's calls into the CEF framework, through pointers the loader fills. */\n");
    source.push_str("#include <dlfcn.h>\n#include <stddef.h>\n\n__attribute__((naked)) static void romacs_cef_missing(void) { __asm__ volatile(\"mov x0, #0\\n\\tmov x1, #0\\n\\tmovi d0, #0\\n\\tmovi d1, #0\\n\\tmovi d2, #0\\n\\tmovi d3, #0\\n\\tret\"); }\n\n");
    for name in names {
        let _ = writeln!(source, "__attribute__((used)) static void *romacs_cef_ptr_{name} = (void *)romacs_cef_missing;");
        let _ = writeln!(
            source,
            "__attribute__((naked)) void {name}(void) {{ __asm__ volatile(\"adrp x16, _romacs_cef_ptr_{name}@PAGE\\n\\tldr x16, [x16, _romacs_cef_ptr_{name}@PAGEOFF]\\n\\tbr x16\"); }}"
        );
    }
    source.push_str("\nstatic const char *const names[] = {\n");
    for name in names {
        let _ = writeln!(source, "    \"{name}\",");
    }
    source.push_str("};\nstatic void **const pointers[] = {\n");
    for name in names {
        let _ = writeln!(source, "    &romacs_cef_ptr_{name},");
    }
    source.push_str(
        "};\n\n/* Open the library at PATH and point each function it exports at it:\n   its handle, or NULL (dlerror says why). A function it lacks keeps its stand-in. */\n\
         void *romacs_cef_load(const char *path) {\n\
         \x20   void *handle = dlopen(path, RTLD_LAZY | RTLD_LOCAL | RTLD_FIRST);\n\
         \x20   if (!handle) return NULL;\n\
         \x20   for (size_t i = 0; i < sizeof names / sizeof names[0]; i++) {\n\
         \x20       void *export = dlsym(handle, names[i]);\n\
         \x20       if (export) *pointers[i] = export;\n\
         \x20   }\n\
         \x20   return handle;\n\
         }\n",
    );
    source
}

/// The `cef_*` functions an extern block of TEXT declares.
fn declared(text: &str) -> Vec<String> {
    text.split("pub fn ")
        .skip(1)
        .filter_map(|rest| rest.split_once('(').map(|(name, _)| name.trim()))
        .filter(|name| name.starts_with("cef_") && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .map(str::to_owned)
        .collect()
}

/// C source defining each of NAMES to return 0: a NULL pointer, a false,
/// an empty count.
fn stub(names: &[String]) -> String {
    let mut source = String::from("/* A stand-in for libcef.so that the helper links against. */\n");
    for name in names {
        let _ = writeln!(source, "long {name}(void) {{ return 0; }}");
    }
    source
}

fn compile(source: &Path, library: &Path) -> Result<(), String> {
    let compiler = cc::Build::new().cargo_metadata(false).get_compiler();
    let status = compiler
        .to_command()
        .args(["-shared", "-fPIC", "-Wl,-soname,libcef.so", "-o"])
        .arg(library)
        .arg(source)
        .status()
        .map_err(|error| format!("running the C compiler: {error}"))?;
    status.success().then_some(()).ok_or_else(|| format!("compiling the libcef stub failed: {status}"))
}
