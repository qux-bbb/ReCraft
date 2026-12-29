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

use recraft_common::{Address, AddressRange};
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

/// A variable Kuna reports for the decompiled function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KunaVariable {
    pub name: String,
    pub type_name: String,
    pub stack_offset: Option<i64>,
    pub size: i64,
    pub is_param: bool,
    pub arg_index: Option<usize>,
    pub line_numbers: Vec<usize>,
    pub addresses: Vec<u64>,
}

/// ReCraft locals/parameters that need the symbol-scoped second pass because
/// Kuna only knows their names after the first decompile.
#[derive(Debug, Clone, Default)]
pub struct KunaLocalHints {
    /// `(argument slot, user struct name)` from ReCraft `apply-type`.
    pub arg_structs: Vec<(usize, String)>,
    /// `(ReCraft stack offset, user name)` from ReCraft stack-variable renames.
    pub stack_renames: Vec<(i64, String)>,
    /// ReCraft-generated local name → user alias, plus the addresses at which
    /// the alias appears in ReCraft's L2 output (used to find the matching Kuna
    /// variable by address overlap).
    pub local_aliases: Vec<KunaLocalAlias>,
}

/// One renamed non-stack local (or argument) from ReCraft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KunaLocalAlias {
    /// ReCraft's generated identifier (`v1`, `arg1`, …).
    pub original: String,
    /// The user-facing alias.
    pub name: String,
    /// Addresses of ReCraft L2 lines that mention the alias.
    pub addresses: Vec<u64>,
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
    pub variable_details: Vec<KunaVariable>,
    pub injection: KunaInjectionReport,
}

/// Collect the ReCraft locals/parameter hints for one function. These are the
/// data that cannot be stated until Kuna has decompiled once and assigned its
/// own variable names.
pub fn session_local_hints(session: &Session, function: u64) -> KunaLocalHints {
    let function = Address::new(function);
    let mut hints = KunaLocalHints::default();
    for slot in 0..16u8 {
        match session.arg_type(function, slot) {
            Ok(Some(name)) => hints.arg_structs.push((slot as usize, name)),
            Ok(None) | Err(_) => break,
        }
    }
    if let Ok(names) = session.var_names(function) {
        hints.stack_renames = names.into_iter().collect();
    }
    if let Ok(aliases) = session.local_var_names(function) {
        if !aliases.is_empty() {
            if let Ok(code) = recraft_decompile::pseudocode_l2(session, function) {
                for (original, name) in aliases {
                    let addresses = code
                        .lines
                        .iter()
                        .filter(|line| contains_identifier(&line.text, &name))
                        .map(|line| line.addr.get())
                        .collect();
                    hints.local_aliases.push(KunaLocalAlias {
                        original,
                        name,
                        addresses,
                    });
                }
            }
        }
    }
    hints
}

fn contains_identifier(text: &str, identifier: &str) -> bool {
    if identifier.is_empty() {
        return false;
    }
    text.match_indices(identifier).any(|(offset, _)| {
        let before = text[..offset].chars().next_back();
        let after = text[offset + identifier.len()..].chars().next();
        let boundary = |ch: char| ch == '_' || ch.is_alphanumeric();
        !before.is_some_and(boundary) && !after.is_some_and(boundary)
    })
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

/// Apply a named Kuna option, falling back to the upstream option database for
/// options such as `errortoomanyinstructions` (the same split `kuna-cli` uses).
fn apply_kuna_option(
    program: &mut kuna_console::engine::ConsoleProgram,
    name: &str,
    value: &str,
) -> Result<(), String> {
    use kuna_decomp::options::{KUNA_OPTION_NAMES, OptionDatabase};

    if KUNA_OPTION_NAMES.contains(&name) {
        return program
            .arch_mut()
            .set_kuna_option(name, value)
            .map(|_| ())
            .map_err(|error| format!("Kuna option {name}: {error}"));
    }
    let id = program.registry().find_element(name, 0);
    if id == 0 {
        return Err(format!("unknown Kuna option: {name}"));
    }
    OptionDatabase::new()
        .set(program.arch_mut(), id, value, "", "")
        .map(|_| ())
        .map_err(|error| format!("Kuna option {name}: {error}"))
}

/// Parameter identifiers from Kuna's printed signature line
/// (`int4 f(void *a0, char **name)` → `["a0", "name"]`). Kuna's `VarInfo.name`
/// is the internal `param_N` spelling, while symbol-scoped directives must use
/// the printed identifier.
fn signature_parameter_names(code: &str) -> Vec<String> {
    let Some(first_line) = code.lines().next() else {
        return Vec::new();
    };
    let Some(open) = first_line.find('(') else {
        return Vec::new();
    };
    let Some(close) = first_line.rfind(')') else {
        return Vec::new();
    };
    let inside = first_line.get(open + 1..close).unwrap_or("").trim();
    if inside.is_empty() || inside == "void" {
        return Vec::new();
    }
    let mut params = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut pieces = Vec::new();
    for (index, ch) in inside.char_indices() {
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                pieces.push(&inside[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    pieces.push(&inside[start..]);
    for piece in pieces {
        let piece = piece.trim();
        if piece.is_empty() || piece == "..." || piece == "void" {
            continue;
        }
        let identifier: String = piece
            .chars()
            .rev()
            .take_while(|ch| *ch == '_' || ch.is_ascii_alphanumeric())
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        if !identifier.is_empty()
            && identifier
                .chars()
                .next()
                .is_some_and(|ch| ch == '_' || ch.is_ascii_alphabetic())
        {
            params.push(identifier);
        }
    }
    params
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
    decompile_function_with_bounds_and_hints(
        binary,
        address,
        end,
        name,
        directives,
        &KunaLocalHints::default(),
    )
}

/// Like [`decompile_function_with_bounds_and_directives`], and also passes
/// ReCraft locals/parameter bindings through Kuna's symbol-scoped second pass.
pub fn decompile_function_with_bounds_and_hints(
    binary: &Path,
    address: u64,
    end: Option<u64>,
    name: Option<&str>,
    directives: &[String],
    local_hints: &KunaLocalHints,
) -> Result<KunaDecompiledFunction, String> {
    let name = name.map(str::to_owned);
    let directives = directives.to_vec();
    let local_hints = local_hints.clone();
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
            decompile_on_thread(
                &binary,
                address,
                end,
                name.as_deref(),
                &specs,
                &directives,
                &local_hints,
            )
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
    decompile_image_bytes_with_hints(
        image,
        address,
        end,
        name,
        directives,
        &KunaLocalHints::default(),
    )
}

/// Like [`decompile_image_bytes_with_directives`], with ReCraft local hints.
pub fn decompile_image_bytes_with_hints(
    image: &[u8],
    address: u64,
    end: Option<u64>,
    name: Option<&str>,
    directives: &[String],
    local_hints: &KunaLocalHints,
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
    decompile_function_with_bounds_and_hints(
        file.path(),
        address,
        end,
        name,
        directives,
        local_hints,
    )
}

fn decompile_on_thread(
    binary: &str,
    address: u64,
    end: Option<u64>,
    name: Option<&str>,
    specs: &str,
    directives: &[String],
    local_hints: &KunaLocalHints,
) -> Result<KunaDecompiledFunction, String> {
    use kuna_console::engine::{EntrySelector, bootstrap_from_object};
    use kuna_console::project::{DecompileOptions, decompile_targets_with};

    let mut program = bootstrap_from_object(binary, "", &[specs.to_owned()])
        .map_err(|error| format!("Kuna bootstrap failed: {error}"))?;

    // The same driver defaults `kuna decompile-all` injects for a decompiling
    // surface (see kuna-cli `driver_default_options_for_arch`).
    let non_x86_64 = !program.arch().archid.starts_with("x86:LE:64:");
    // Mirror `kuna-cli`'s decompiling-surface driver defaults
    // (`driver_default_options_for_arch`).
    let mut defaults = vec![("errortoomanyinstructions", "off"), ("listing", "on")];
    if non_x86_64 {
        defaults.extend([("funcstart_patterns", "on"), ("aif", "on")]);
    }
    for (name, value) in defaults {
        apply_kuna_option(&mut program, name, value)?;
    }
    program
        .commit_pending_analysis()
        .map_err(|error| format!("Kuna analysis failed: {error}"))?;

    let mut requested = directives.len();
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
    kuna_console::kuna_callwide::prepare(&mut program);

    // The target function is always taken from ReCraft's name/boundary, even
    // when Kuna already discovered a function there under `sub_*` — e.g. a
    // rename made before ReCraft's analysis pass has no `func` row yet.
    if name.is_some() || end.is_some() {
        if let (Some(space), Ok(start)) = (
            program.arch().manage().get_default_code_space().cloned(),
            program.input_code_offset(address),
        ) {
            let size = end
                .and_then(|end| program.input_code_offset(end).ok())
                .and_then(|end| end.checked_sub(start))
                .and_then(|size| i32::try_from(size).ok())
                .unwrap_or(0);
            let _ = program.declare_function(
                kuna_base::address::Address::new(std::rc::Rc::clone(&space), start),
                name,
                size,
                kuna_console::engine::NameSource::Declared,
            );
        }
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
    let mut result = decompile_targets_with(&mut program, vec![entry.clone()], &options)
        .pop()
        .ok_or_else(|| "Kuna returned no result".to_owned())?;

    // Symbol-scoped directives can only be built after the first decompile has
    // assigned Kuna's own local/parameter names. The printed variable name can
    // differ from `VarInfo.name` (`param_1` → `a0`), so resolve it through the
    // token map emitted by `want_tokens`.
    let first_outcomes = program.assertion_outcomes();
    let signature_params = signature_parameter_names(result.code.as_deref().unwrap_or(""));
    let printed_names: Vec<Option<String>> = (0..result.variables.len())
        .map(|index| {
            let variable = &result.variables[index];
            if variable.is_param {
                return variable
                    .arg_index
                    .and_then(|slot| signature_params.get(slot).cloned());
            }
            result.detail.as_ref().and_then(|detail| {
                detail
                    .tokens
                    .iter()
                    .find(|token| token.var == Some(index))
                    .map(|token| token.text.clone())
            })
        })
        .collect();
    let printed_name = |index: usize| {
        printed_names
            .get(index)
            .and_then(|name| name.clone())
            .unwrap_or_else(|| result.variables[index].name.clone())
    };
    let mut extra_raw = Vec::new();
    let mut rename_targets: std::collections::BTreeMap<usize, String> =
        std::collections::BTreeMap::new();
    for (slot, struct_name) in &local_hints.arg_structs {
        if let Some(index) = result
            .variables
            .iter()
            .position(|variable| variable.arg_index == Some(*slot))
        {
            extra_raw.push(format!("type {} {} *", printed_name(index), struct_name));
        }
    }
    for (offset, name) in &local_hints.stack_renames {
        let index = result
            .variables
            .iter()
            .position(|variable| !variable.is_param && variable.stack_offset == Some(*offset))
            .or_else(|| {
                result.variables.iter().position(|variable| {
                    !variable.is_param && variable.stack_offset == Some(-*offset)
                })
            });
        if let Some(index) = index {
            rename_targets.insert(index, name.clone());
        }
    }
    for alias in &local_hints.local_aliases {
        let arg_slot = alias
            .original
            .strip_prefix("arg")
            .and_then(|rest| rest.parse::<usize>().ok())
            .and_then(|number| number.checked_sub(1));
        let index = if let Some(slot) = arg_slot {
            result
                .variables
                .iter()
                .position(|variable| variable.arg_index == Some(slot))
        } else {
            let mut scores: Vec<(usize, usize)> = result
                .variables
                .iter()
                .enumerate()
                .map(|(index, variable)| {
                    let score = alias
                        .addresses
                        .iter()
                        .filter(|address| variable.addresses.contains(address))
                        .count();
                    (index, score)
                })
                .filter(|(_, score)| *score > 0)
                .collect();
            scores.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(&right.0)));
            match scores.as_slice() {
                [(index, _)] => Some(*index),
                [(first, best), (_, second), ..] if best > second => Some(*first),
                _ => None,
            }
        };
        if let Some(index) = index {
            if alias.name != result.variables[index].name && alias.name != printed_name(index) {
                rename_targets
                    .entry(index)
                    .or_insert_with(|| alias.name.clone());
            }
        }
    }
    for (index, name) in rename_targets {
        extra_raw.push(format!("name {} {}", printed_name(index), name));
    }
    if !extra_raw.is_empty() {
        let mut extra_parsed = Vec::new();
        for raw in &extra_raw {
            requested += 1;
            match kuna_console::assertsyntax::parse_directive(raw) {
                Ok(directive) => extra_parsed.push(directive),
                Err(error) => rejected.push(format!("{raw} => {error}")),
            }
        }
        if !extra_parsed.is_empty() {
            // Program-scoped directives were already applied; re-running them
            // would reject e.g. a repeated typedef. Keep them in the list so the
            // decompile loop still seeds prototypes/comments, and append the new
            // symbol-scoped directives for its automatic second pass.
            let mut all = program.assertions().to_vec();
            all.extend(extra_parsed);
            program.set_assertions(all);
            if let Some(second) = decompile_targets_with(&mut program, vec![entry], &options).pop()
            {
                result = second;
            }
        }
    }
    let mut applied = 0usize;
    for (index, outcome) in program.assertion_outcomes().iter().enumerate() {
        let applied_first = first_outcomes
            .get(index)
            .is_some_and(|outcome| outcome.status == "applied");
        if outcome.status == "applied" || applied_first {
            applied += 1;
        } else {
            rejected.push(format!(
                "{} => {}",
                outcome.directive,
                outcome
                    .detail
                    .clone()
                    .unwrap_or_else(|| outcome.status.to_owned())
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
        variable_details: result
            .variables
            .iter()
            .map(|variable| KunaVariable {
                name: variable.name.clone(),
                type_name: variable.type_name.clone(),
                stack_offset: variable.stack_offset,
                size: variable.size,
                is_param: variable.is_param,
                arg_index: variable.arg_index,
                line_numbers: variable.line_numbers.clone(),
                addresses: variable.addresses.clone(),
            })
            .collect(),
        injection: KunaInjectionReport {
            requested,
            applied,
            rejected,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::signature_parameter_names;

    #[test]
    fn parameter_names_come_from_the_printed_signature() {
        assert_eq!(
            signature_parameter_names("int4 f(void *a0,char **name)"),
            ["a0", "name"]
        );
        assert!(signature_parameter_names("void f(void)").is_empty());
        assert!(signature_parameter_names("void f()").is_empty());
        assert_eq!(
            signature_parameter_names("int f(int count, ...)"),
            ["count"]
        );
    }
}
