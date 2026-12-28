// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Optional Kuna decompiler backend (spike).
//!
//! This crate links the vendored Kuna decompiler library (`vendor/kuna-decompiler`)
//! and exposes one function-level entry point for ReCraft's CLI. It is deliberately
//! outside the product workspace and only compiled when `recraft-cli` is built with
//! `--features kuna`; the default ReCraft decompiler is unchanged.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use recraft_common::AddressRange;
use recraft_core::{CommentKind, Session, StructDef};

include!(concat!(env!("OUT_DIR"), "/embedded_specs.rs"));

const KUNA_SPECS_DIR_NAME: &str = "recraft-kuna-specs-v1.1025";
/// Kuna's recursive decompiler passes overflow the default Windows main-thread
/// stack (1 MiB); its CLI runs on worker threads with a larger stack.
const KUNA_STACK_BYTES: usize = 64 * 1024 * 1024;

/// One line of Kuna's rendered pseudo-C mapped back to instruction addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KunaLineMapping {
    /// 1-based line number in [`KunaDecompiledFunction::code`].
    pub line: usize,
    pub addresses: Vec<u64>,
}

/// A token from Kuna's token source map. `address` is the instruction address
/// for tokens that carry one; `tokens_error` on the result says whether the
/// token stream still reconstructs the rendered text exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KunaToken {
    pub text: String,
    pub kind: String,
    pub line: usize,
    pub column: usize,
    pub length: usize,
    pub address: Option<u64>,
    pub callee: Option<u64>,
    pub variable: Option<usize>,
    pub decl: Option<String>,
    pub type_text: Option<String>,
}

/// How ReCraft's project hints were accepted by Kuna's assertion plane.
#[derive(Debug, Clone, Default)]
pub struct KunaInjectionReport {
    pub requested: usize,
    pub applied: usize,
    pub rejected: Vec<String>,
}

/// Result of decompiling one function through the Kuna library.
#[derive(Debug, Clone)]
pub struct KunaDecompiledFunction {
    pub name: String,
    pub address: u64,
    pub code: Option<String>,
    pub error: Option<String>,
    pub proto: Option<String>,
    pub warnings: Vec<String>,
    /// Number of unstructured `goto` statements reported by Kuna.
    pub unstructured_gotos: usize,
    pub line_mappings: Vec<KunaLineMapping>,
    pub tokens: Vec<KunaToken>,
    pub tokens_error: Option<String>,
    pub variables: usize,
    pub injection: KunaInjectionReport,
}

/// Turn the current ReCraft project's names, function boundaries, user
/// prototypes, user structs and comments for `function` into Kuna assertion
/// directives. The adapter applies them program-scoped before selecting the
/// target; comments are qualified to the function being decompiled.
pub fn session_directives(session: &Session, function: u64) -> Vec<String> {
    fn c_identifier(name: &str) -> bool {
        let mut chars = name.chars();
        matches!(chars.next(), Some(first) if first == '_' || first.is_ascii_alphabetic())
            && chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
    }

    let mut directives = Vec::new();
    let functions = session.functions_named().unwrap_or_default();
    for (range, name) in &functions {
        let start = range.start.get();
        let end = range.end.get();
        match name.as_deref().filter(|name| !name.is_empty()) {
            Some(name) => {
                directives.push(format!("function {start:#x}-{end:#x}={name}"));
            }
            None => directives.push(format!("function {start:#x}-{end:#x}")),
        }
        if let Ok(Some(prototype)) = session.prototype_at(range.start) {
            let prototype = prototype.replace(['\r', '\n'], " ");
            if !prototype.trim().is_empty() {
                directives.push(format!("prototype {start:#x} {prototype}"));
            }
        }
        if start == function {
            let span = AddressRange::new(range.start, range.end);
            for kind in [
                CommentKind::Regular,
                CommentKind::Repeatable,
                CommentKind::Anterior,
                CommentKind::Pseudo,
            ] {
                for (addr, text) in session.comments_in(span, kind).unwrap_or_default() {
                    let text = text.replace(['\r', '\n'], " ");
                    if !text.trim().is_empty() {
                        // The adapter decompiles exactly one function, so an
                        // unqualified directive binds to it (Kuna's documented
                        // single-target rule).
                        directives.push(format!("comment {:#x} {text}", addr.get()));
                    }
                }
            }
        }
    }

    // Names that are not function entries (globals, strings, IAT slots) are
    // data symbols to Kuna. Names inside a function body are labels/locals and
    // are left to Kuna's own naming; the current adapter does not map them.
    for (addr, name) in session.names().unwrap_or_default() {
        let is_function_entry = functions.iter().any(|(range, _)| range.start == addr);
        let inside_function = functions
            .iter()
            .any(|(range, _)| addr >= range.start && addr < range.end);
        let name = name.replace(['\r', '\n'], " ");
        if is_function_entry || inside_function || name.is_empty() {
            continue;
        }
        // ReCraft spells IAT slots as `KERNEL32.dll!CreateFileW`; Kuna wants a C
        // identifier and has a dedicated `import` directive for the slot itself.
        if let Some((_, api)) = name.rsplit_once('!') {
            if c_identifier(api) {
                directives.push(format!("import {:#x} {api}", addr.get()));
            }
        } else if c_identifier(&name) {
            directives.push(format!("data-name {:#x} {name}", addr.get()));
        }
    }

    for definition in session.structs().unwrap_or_default() {
        directives.push(struct_typedef(&definition));
    }
    directives
}

fn struct_typedef(definition: &StructDef) -> String {
    fn field_type(kind: &str) -> &'static str {
        match kind {
            "u8" => "unsigned char",
            "i8" => "signed char",
            "u16" => "unsigned short",
            "i16" => "short",
            "u32" => "unsigned int",
            "i32" => "int",
            "u64" => "unsigned long long",
            "i64" => "long long",
            "f32" => "float",
            "f64" => "double",
            "ptr" => "void *",
            "char" => "char",
            "wchar" => "unsigned short",
            _ => "unsigned char",
        }
    }
    fn field_size(kind: &str) -> u64 {
        match kind {
            "u8" | "i8" | "char" => 1,
            "u16" | "i16" | "wchar" => 2,
            "u32" | "i32" | "f32" => 4,
            "u64" | "i64" | "f64" | "ptr" => 8,
            _ => 1,
        }
    }

    let mut fields = Vec::new();
    let mut cursor = 0u64;
    for field in &definition.fields {
        if field.offset > cursor {
            fields.push(format!(
                "unsigned char pad_{cursor:x}[{}];",
                field.offset - cursor
            ));
        }
        fields.push(format!("{} {};", field_type(&field.kind), field.name));
        cursor = field.offset.saturating_add(field_size(&field.kind));
    }
    if cursor < definition.size {
        fields.push(format!(
            "unsigned char pad_{cursor:x}[{}];",
            definition.size - cursor
        ));
    }
    format!(
        "typedef struct {} {{ {} }} {};",
        definition.name,
        fields.join(" "),
        definition.name
    )
}

/// The spec root used by the Kuna library.
///
/// `RECRAFT_KUNA_SPECS` / `KUNA_SPECS` override the embedded x86 + AArch64 spec
/// tree; otherwise the compiled-in files are materialised once per process under
/// the system temporary directory.
pub fn specs_root() -> Result<PathBuf, String> {
    for variable in ["RECRAFT_KUNA_SPECS", "KUNA_SPECS"] {
        if let Some(path) = std::env::var_os(variable).filter(|value| !value.is_empty()) {
            let path = PathBuf::from(path);
            if path.join("Ghidra").join("Processors").is_dir() {
                return Ok(path);
            }
            return Err(format!(
                "{variable} does not point at a SLEIGH specs tree (no Ghidra/Processors): {}",
                path.display()
            ));
        }
    }
    static EMBEDDED: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    EMBEDDED.get_or_init(materialize_embedded_specs).clone()
}

fn materialize_embedded_specs() -> Result<PathBuf, String> {
    let root = std::env::temp_dir().join(KUNA_SPECS_DIR_NAME);
    for (relative, bytes) in EMBEDDED_SPECS {
        let path = root.join(relative);
        if std::fs::metadata(&path).is_ok_and(|meta| meta.len() == bytes.len() as u64) {
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        std::fs::write(&path, bytes).map_err(|error| {
            format!(
                "cannot write embedded SLEIGH spec {}: {error}",
                path.display()
            )
        })?;
    }
    Ok(root)
}

/// Decompile one function through Kuna's in-process library.
///
/// `binary` is the original PE/ELF file, not the ReCraft `.rcraft` project;
/// `address` is the function entry virtual address. Kuna always loads the whole
/// image and runs its own analysis — this is a comparison/side-path backend, not
/// a replacement for the project session's analysis.
pub fn decompile_function(binary: &Path, address: u64) -> Result<KunaDecompiledFunction, String> {
    decompile_function_with_bounds(binary, address, None, None)
}

/// Like [`decompile_function`], but falls back to declaring the function from
/// ReCraft's recovered name/boundary when Kuna's own inventory does not have the
/// entry. Kuna's function discovery is independent and can differ from ReCraft's.
pub fn decompile_function_with_bounds(
    binary: &Path,
    address: u64,
    end: Option<u64>,
    name: Option<&str>,
) -> Result<KunaDecompiledFunction, String> {
    decompile_function_with_bounds_and_directives(binary, address, end, name, &[])
}

/// Like [`decompile_function_with_bounds`], and additionally applies Kuna
/// assertion directives (see [`session_directives`]) to the loaded program.
pub fn decompile_function_with_bounds_and_directives(
    binary: &Path,
    address: u64,
    end: Option<u64>,
    name: Option<&str>,
    directives: &[String],
) -> Result<KunaDecompiledFunction, String> {
    let name = name.map(str::to_owned);
    let directives = directives.to_vec();
    let binary = binary
        .canonicalize()
        .map_err(|error| format!("cannot resolve {}: {error}", binary.display()))?;
    let binary = binary.to_string_lossy().into_owned();
    let specs = specs_root()?;
    let specs = specs.to_string_lossy().into_owned();

    let handle = std::thread::Builder::new()
        .name("recraft-kuna-decompiler".into())
        .stack_size(KUNA_STACK_BYTES)
        .spawn(move || {
            decompile_on_thread(&binary, address, end, name.as_deref(), &specs, &directives)
        })
        .map_err(|error| format!("cannot start Kuna decompiler thread: {error}"))?;
    handle
        .join()
        .map_err(|_| "Kuna decompiler panicked".to_owned())?
}

/// Stage raw executable-image bytes in a temporary file and decompile through
/// Kuna's library. ReCraft projects store the original image bytes, not a path.
pub fn decompile_image_bytes(
    image: &[u8],
    address: u64,
    end: Option<u64>,
    name: Option<&str>,
) -> Result<KunaDecompiledFunction, String> {
    decompile_image_bytes_with_directives(image, address, end, name, &[])
}

/// Like [`decompile_image_bytes`], and additionally applies Kuna assertion
/// directives (see [`session_directives`]).
pub fn decompile_image_bytes_with_directives(
    image: &[u8],
    address: u64,
    end: Option<u64>,
    name: Option<&str>,
    directives: &[String],
) -> Result<KunaDecompiledFunction, String> {
    use std::io::Write as _;

    let mut file = tempfile::Builder::new()
        .prefix("recraft-kuna-image-")
        .suffix(".bin")
        .tempfile()
        .map_err(|error| format!("cannot create a temporary image: {error}"))?;
    file.write_all(image)
        .map_err(|error| format!("cannot stage the image: {error}"))?;
    file.flush()
        .map_err(|error| format!("cannot stage the image: {error}"))?;
    decompile_function_with_bounds_and_directives(file.path(), address, end, name, directives)
}

fn decompile_on_thread(
    binary: &str,
    address: u64,
    end: Option<u64>,
    name: Option<&str>,
    specs: &str,
    directives: &[String],
) -> Result<KunaDecompiledFunction, String> {
    use kuna_console::engine::{EntrySelector, bootstrap_from_object};
    use kuna_console::project::{DecompileOptions, decompile_targets_with};

    let mut program = bootstrap_from_object(binary, "", &[specs.to_owned()])
        .map_err(|error| format!("Kuna bootstrap failed: {error}"))?;

    // The same driver defaults `kuna decompile-all` injects for a decompiling
    // surface (see kuna-cli `driver_default_options_for_arch`).
    let non_x86_64 = !program.arch().archid.starts_with("x86:LE:64:");
    // `errortoomanyinstructions` is an upstream-option-database entry, not a
    // named Kuna option; leave it at its upstream default in this spike.
    let mut defaults = vec![("listing", "on")];
    if non_x86_64 {
        defaults.extend([("funcstart_patterns", "on"), ("aif", "on")]);
    }
    for (name, value) in defaults {
        program
            .arch_mut()
            .set_kuna_option(name, value)
            .map_err(|error| format!("Kuna option {name}: {error}"))?;
    }
    program
        .commit_pending_analysis()
        .map_err(|error| format!("Kuna analysis failed: {error}"))?;

    let requested = directives.len();
    let mut rejected = Vec::new();
    let mut parsed = Vec::new();
    for raw in directives {
        match kuna_console::assertsyntax::parse_directive(raw) {
            Ok(directive) => parsed.push(directive),
            Err(error) => rejected.push(format!("{raw} => {error}")),
        }
    }
    if !parsed.is_empty() {
        program.set_assertions(parsed);
        kuna_console::assertions::apply_program_scoped(&mut program);
    }

    let entry = match program.resolve_body_entry(&EntrySelector::Numeric(address)) {
        Ok(entry) => entry,
        Err(resolve_error) => {
            // ReCraft's function table and Kuna's discovery are independent. If
            // ReCraft has a function the Kuna inventory lacks, state its boundary
            // explicitly (the library analogue of `--define-function`).
            use kuna_base::address::Address;
            use kuna_console::engine::NameSource;

            let Some(space) = program.arch().manage().get_default_code_space().cloned() else {
                return Err(format!(
                    "Kuna has no function at {address:#x} ({resolve_error}) and no default code space"
                ));
            };
            let start = program
                .input_code_offset(address)
                .map_err(|error| format!("cannot map ReCraft address {address:#x}: {error}"))?;
            let size = match end {
                Some(end) => {
                    let end = program
                        .input_code_offset(end)
                        .map_err(|error| format!("cannot map ReCraft end {end:#x}: {error}"))?;
                    let size =
                        end.checked_sub(start)
                            .filter(|size| *size > 0)
                            .ok_or_else(|| {
                                format!("function end {end:#x} is not above its start {address:#x}")
                            })?;
                    i32::try_from(size)
                        .map_err(|_| format!("function extent {size:#x} exceeds i32"))?
                }
                None => 0,
            };
            program
                .declare_function(
                    Address::new(std::rc::Rc::clone(&space), start),
                    name,
                    size,
                    NameSource::Declared,
                )
                .map_err(|error| {
                    format!(
                        "Kuna has no function at {address:#x} ({resolve_error}); declaring the ReCraft boundary failed: {error}"
                    )
                })?;
            program
                .resolve_body_entry(&EntrySelector::Numeric(address))
                .map_err(|error| {
                    format!("Kuna has no function at {address:#x} even after declaring it: {error}")
                })?
        }
    };
    let options = DecompileOptions {
        want_proto: true,
        want_provenance: true,
        want_tokens: true,
        single_target: true,
        ..DecompileOptions::default()
    };
    let mut results = decompile_targets_with(&mut program, vec![entry], &options);
    let result = results
        .pop()
        .ok_or_else(|| "Kuna returned no result".to_owned())?;
    let mut applied = 0usize;
    for outcome in program.assertion_outcomes() {
        if outcome.status == "applied" {
            applied += 1;
        } else {
            rejected.push(format!(
                "{} => {}",
                outcome.directive,
                outcome.detail.unwrap_or_else(|| outcome.status.to_owned())
            ));
        }
    }

    Ok(KunaDecompiledFunction {
        name: result.name.clone(),
        address: result.address,
        code: result.code.clone(),
        error: result.error.clone(),
        proto: result.proto.clone(),
        warnings: result
            .warnings
            .iter()
            .map(|warning| warning.message())
            .collect(),
        unstructured_gotos: result.unstructured_gotos(),
        line_mappings: result
            .line_mappings
            .iter()
            .map(|mapping| KunaLineMapping {
                line: mapping.line_number,
                addresses: mapping.addresses.clone(),
            })
            .collect(),
        tokens: result
            .detail
            .as_ref()
            .map(|detail| {
                detail
                    .tokens
                    .iter()
                    .map(|token| KunaToken {
                        text: token.text.clone(),
                        kind: format!("{:?}", token.kind),
                        line: token.line,
                        column: token.col,
                        length: token.len,
                        address: token.address,
                        callee: token.callee,
                        variable: token.var,
                        decl: token.decl.map(str::to_owned),
                        type_text: token.type_text.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        tokens_error: result
            .detail
            .as_ref()
            .and_then(|detail| detail.tokens_error.clone()),
        variables: result.variables.len(),
        injection: KunaInjectionReport {
            requested,
            applied,
            rejected,
        },
    })
}
