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
/// Version of this adapter crate (used in pseudocode cache fingerprints).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The vendored Kuna tag this adapter is written against.
pub const KUNA_VERSION: &str = "v1.1025";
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

/// A ReCraft-side variable identity that a Kuna variable can be written back to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReCraftVarRef {
    /// `Command::RenameVar { func, offset, name }`.
    Stack { offset: i64 },
    /// `Command::RenameLocalVar { func, original, name }` (`v1`, `arg1`, …).
    Local { original: String },
}

/// One visible Kuna variable and, when it can be established conservatively, the
/// ReCraft variable it corresponds to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KunaSymbol {
    /// Index into [`KunaDecompiledFunction::variable_details`].
    pub variable: usize,
    /// The identifier the final Kuna code actually prints.
    pub display_name: String,
    pub is_param: bool,
    pub arg_index: Option<usize>,
    pub stack_offset: Option<i64>,
    pub addresses: Vec<u64>,
    pub recraft: Option<ReCraftVarRef>,
    /// Stable Kuna-native key used when there is no ReCraft identity to write to.
    pub native_key: Option<String>,
}

/// One variable ReCraft's built-in L2 renderer declares or renames, with the
/// addresses of the L2 lines that mention it. `session_local_hints` computes
/// these from the current project; Kuna uses them to bind its own variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KunaReCraftVar {
    pub identity: ReCraftVarRef,
    pub display_name: String,
    /// `Some(user alias)` when ReCraft has a user name for this variable.
    pub rename_to: Option<String>,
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
    /// All variables ReCraft's L2 output exposes, with their line addresses.
    /// Used to bind Kuna variables back to ReCraft and to apply stack renames
    /// without guessing from Kuna's frame-relative offset.
    pub recraft_vars: Vec<KunaReCraftVar>,
    /// User renames for Kuna variables that have no ReCraft identity.
    pub native_renames: Vec<KunaNativeRename>,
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

/// A rename authored in the Kuna view for a variable without a ReCraft binding.
/// `key` is a stable Kuna-native fingerprint stored in ReCraft's local alias table
/// under a `kuna:` prefix; the adapter resolves it back to a Kuna variable each run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KunaNativeRename {
    pub key: String,
    pub name: String,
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
    /// Visible Kuna variables with an optional ReCraft identity (S0 write-back
    /// binding table). Empty for a failed/empty decompile.
    pub symbols: Vec<KunaSymbol>,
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
    let stack_names = session.var_names(function).unwrap_or_default();
    hints.stack_renames = stack_names
        .iter()
        .map(|(offset, name)| (*offset, name.clone()))
        .collect();
    let all_local_names = session.local_var_names(function).unwrap_or_default();
    let mut local_names = std::collections::BTreeMap::new();
    for (original, name) in all_local_names {
        if original.starts_with("kuna:") {
            hints.native_renames.push(KunaNativeRename {
                key: original,
                name,
            });
        } else {
            local_names.insert(original, name);
        }
    }
    match recraft_decompile::pseudocode_l2(session, function) {
        Ok(code) => {
            hints.recraft_vars = recraft_variable_index(&code.lines, &stack_names, &local_names);
            for (original, name) in &local_names {
                let addresses = code
                    .lines
                    .iter()
                    .filter(|line| identifier_in_code(&line.text, name))
                    .map(|line| line.addr.get())
                    .collect();
                hints.local_aliases.push(KunaLocalAlias {
                    original: original.clone(),
                    name: name.clone(),
                    addresses,
                });
            }
        }
        Err(_) => {
            // Keep the argN/local aliases usable even when ReCraft's L2
            // renderer cannot produce a listing for this function.
            for (original, name) in &local_names {
                hints.local_aliases.push(KunaLocalAlias {
                    original: original.clone(),
                    name: name.clone(),
                    addresses: Vec::new(),
                });
            }
        }
    }
    hints
}

fn identifier_in_code(text: &str, identifier: &str) -> bool {
    let code = text.split("//").next().unwrap_or(text);
    contains_identifier(code, identifier)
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

/// ReCraft's stack-slot spellings: `var_20` (positive offset 0x20) and
/// `var_n20` (negative offset -0x20).
fn parse_stack_slot_name(name: &str) -> Option<i64> {
    if let Some(hex) = name.strip_prefix("var_n") {
        if !hex.is_empty() && hex.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return i64::from_str_radix(hex, 16).ok().map(|offset| -offset);
        }
        return None;
    }
    let hex = name.strip_prefix("var_")?;
    if hex.is_empty() || !hex.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    i64::from_str_radix(hex, 16).ok()
}

fn is_generated_local_name(name: &str) -> bool {
    ["v", "arg"].iter().any(|prefix| {
        name.strip_prefix(prefix).is_some_and(|digits| {
            !digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_digit())
        })
    })
}

fn push_recraft_var(
    vars: &mut Vec<KunaReCraftVar>,
    lines: &[recraft_decompile::PseudoLine],
    identity: ReCraftVarRef,
    display_name: &str,
    rename_to: Option<String>,
) {
    if vars.iter().any(|var| var.identity == identity) {
        return;
    }
    let addresses = lines
        .iter()
        .filter(|line| identifier_in_code(&line.text, display_name))
        .map(|line| line.addr.get())
        .collect();
    vars.push(KunaReCraftVar {
        identity,
        display_name: display_name.to_owned(),
        rename_to,
        addresses,
    });
}

/// ReCraft's visible variables from its L2 rendering, keyed by the identity a
/// `RenameVar`/`RenameLocalVar` command writes. Aliased variables carry the
/// user-facing name (the L2 text already shows it) and the addresses of the
/// lines that mention it.
fn recraft_variable_index(
    lines: &[recraft_decompile::PseudoLine],
    stack_names: &std::collections::BTreeMap<i64, String>,
    local_names: &std::collections::BTreeMap<String, String>,
) -> Vec<KunaReCraftVar> {
    let mut vars = Vec::new();
    for name in recraft_decompile::declared_locals(lines) {
        if let Some((offset, _)) = stack_names.iter().find(|(_, alias)| **alias == name) {
            push_recraft_var(
                &mut vars,
                lines,
                ReCraftVarRef::Stack { offset: *offset },
                &name,
                Some(name.clone()),
            );
        } else if let Some(offset) = parse_stack_slot_name(&name) {
            match stack_names.get(&offset) {
                Some(alias) => push_recraft_var(
                    &mut vars,
                    lines,
                    ReCraftVarRef::Stack { offset },
                    alias,
                    Some(alias.clone()),
                ),
                None => push_recraft_var(
                    &mut vars,
                    lines,
                    ReCraftVarRef::Stack { offset },
                    &name,
                    None,
                ),
            }
        } else if let Some((original, _)) = local_names.iter().find(|(_, alias)| **alias == name) {
            push_recraft_var(
                &mut vars,
                lines,
                ReCraftVarRef::Local {
                    original: original.clone(),
                },
                &name,
                Some(name.clone()),
            );
        } else if is_generated_local_name(&name) {
            push_recraft_var(
                &mut vars,
                lines,
                ReCraftVarRef::Local {
                    original: name.clone(),
                },
                &name,
                None,
            );
        }
        // Prototype parameter names that are neither generated identifiers nor
        // user aliases have no ReCraft variable identity to write back to.
    }
    // Aliases stay available even when the built-in declaration block does not
    // mention them (e.g. a Kuna-discovered argument the built-in renderer left
    // out); such entries simply have no addresses to bind by.
    for (offset, alias) in stack_names {
        push_recraft_var(
            &mut vars,
            lines,
            ReCraftVarRef::Stack { offset: *offset },
            alias,
            Some(alias.clone()),
        );
    }
    for (original, alias) in local_names {
        push_recraft_var(
            &mut vars,
            lines,
            ReCraftVarRef::Local {
                original: original.clone(),
            },
            alias,
            Some(alias.clone()),
        );
    }
    vars
}

/// The fields of a Kuna variable that binding needs, copied out of Kuna's
/// `VarInfo` so the matching rules can be tested without a decompilation.
#[derive(Debug, Clone, Default)]
struct KunaVarMeta {
    is_param: bool,
    arg_index: Option<usize>,
    stack_offset: Option<i64>,
    addresses: Vec<u64>,
}

fn is_argument_original(original: &str) -> bool {
    original
        .strip_prefix("arg")
        .is_some_and(|digits| !digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_digit()))
}

/// Unique highest address-overlap candidate; a tie or no overlap returns
/// `None` instead of guessing which ReCraft variable a Kuna variable is.
fn unique_best_overlap<'a, I>(candidates: I, wanted: &[u64]) -> Option<usize>
where
    I: IntoIterator<Item = (usize, &'a [u64])>,
{
    let wanted: std::collections::BTreeSet<u64> = wanted.iter().copied().collect();
    let mut scores: Vec<(usize, usize)> = candidates
        .into_iter()
        .map(|(index, addresses)| {
            (
                index,
                addresses
                    .iter()
                    .filter(|address| wanted.contains(address))
                    .count(),
            )
        })
        .filter(|(_, score)| *score > 0)
        .collect();
    scores.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(&right.0)));
    match scores.as_slice() {
        [(index, _)] => Some(*index),
        [(index, best), (_, second), ..] if best > second => Some(*index),
        _ => None,
    }
}

/// Bind Kuna variables to ReCraft identities. Parameters bind by ABI slot;
/// stack and register locals bind only on a unique address-overlap winner.
fn bind_kuna_variables(
    variables: &[KunaVarMeta],
    recraft_vars: &[KunaReCraftVar],
) -> std::collections::BTreeMap<usize, ReCraftVarRef> {
    let mut bindings: std::collections::BTreeMap<usize, ReCraftVarRef> =
        std::collections::BTreeMap::new();
    for (index, variable) in variables.iter().enumerate() {
        if variable.is_param
            && let Some(slot) = variable.arg_index
        {
            bindings.insert(
                index,
                ReCraftVarRef::Local {
                    original: format!("arg{}", slot + 1),
                },
            );
        }
    }
    let mut proposals: std::collections::BTreeMap<usize, Vec<(ReCraftVarRef, usize)>> =
        std::collections::BTreeMap::new();
    for recraft in recraft_vars {
        if recraft.addresses.is_empty() || bindings.values().any(|bound| bound == &recraft.identity)
        {
            continue;
        }
        let index = match &recraft.identity {
            ReCraftVarRef::Stack { .. } => unique_best_overlap(
                variables
                    .iter()
                    .enumerate()
                    .filter(|(_, variable)| !variable.is_param && variable.stack_offset.is_some())
                    .map(|(index, variable)| (index, variable.addresses.as_slice())),
                &recraft.addresses,
            ),
            ReCraftVarRef::Local { original } => {
                if is_argument_original(original) {
                    continue;
                }
                unique_best_overlap(
                    variables
                        .iter()
                        .enumerate()
                        .filter(|(_, variable)| {
                            !variable.is_param
                                && variable.arg_index.is_none()
                                && variable.stack_offset.is_none()
                        })
                        .map(|(index, variable)| (index, variable.addresses.as_slice())),
                    &recraft.addresses,
                )
            }
        };
        if let Some(index) = index {
            let score = recraft
                .addresses
                .iter()
                .filter(|address| variables[index].addresses.contains(address))
                .count();
            proposals
                .entry(index)
                .or_default()
                .push((recraft.identity.clone(), score));
        }
    }
    for (index, mut claims) in proposals {
        // Several ReCraft identities can nominate the same Kuna variable (e.g.
        // a line mentions both v5 and v6). The identity with the strictly
        // higher overlap wins; an equal-score tie stays unbound.
        claims.sort_by_key(|claim| std::cmp::Reverse(claim.1));
        let clear_winner = claims
            .first()
            .is_some_and(|(_, best)| claims.get(1).is_none_or(|(_, second)| best > second));
        if clear_winner
            && !bindings.contains_key(&index)
            && let Some((identity, _)) = claims.first()
        {
            bindings.insert(index, identity.clone());
        }
    }
    bindings
}

/// The persistent key for a Kuna variable that has no ReCraft binding. Stack
/// variables key by Kuna's frame offset; register locals by their sorted
/// reference addresses (stable across runs and independent of the printed name).
fn native_key_for(meta: &KunaVarMeta) -> Option<String> {
    if meta.is_param {
        return None;
    }
    if let Some(offset) = meta.stack_offset {
        return Some(format!("kuna:stack:{offset}"));
    }
    let mut addresses = meta.addresses.clone();
    addresses.sort_unstable();
    addresses.dedup();
    if addresses.is_empty() {
        return None;
    }
    let list = addresses
        .iter()
        .map(|address| format!("{address:x}"))
        .collect::<Vec<_>>()
        .join(",");
    Some(format!("kuna:reg:{list}"))
}

fn match_native_rename(key: &str, variables: &[KunaVarMeta]) -> Option<usize> {
    if let Some(offset) = key.strip_prefix("kuna:stack:") {
        let offset: i64 = offset.parse().ok()?;
        return variables
            .iter()
            .position(|variable| !variable.is_param && variable.stack_offset == Some(offset));
    }
    let list = key.strip_prefix("kuna:reg:")?;
    let mut wanted: Vec<u64> = list
        .split(',')
        .map(|part| u64::from_str_radix(part, 16).ok())
        .collect::<Option<Vec<_>>>()?;
    wanted.sort_unstable();
    wanted.dedup();
    if wanted.is_empty() {
        return None;
    }
    variables.iter().position(|variable| {
        if variable.is_param || variable.stack_offset.is_some() {
            return false;
        }
        let mut addresses = variable.addresses.clone();
        addresses.sort_unstable();
        addresses.dedup();
        addresses == wanted
    })
}

/// A digest of the inputs ReCraft injects into Kuna besides the target
/// function's own name/prototype: every function boundary/name, every
/// data/import name, the target's comments, and the project's external-change
/// counter. Query caches fold it into the Kuna engine string.
pub fn session_cache_fingerprint(session: &Session, function: u64) -> String {
    fn feed(hash: &mut u64, text: &str) {
        for byte in text.bytes() {
            *hash ^= u64::from(byte);
            *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        *hash ^= 0xff;
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }

    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    feed(
        &mut hash,
        &format!("dv{}", session.data_version().unwrap_or(0)),
    );
    for (range, name) in session.functions_named().unwrap_or_default() {
        feed(
            &mut hash,
            &format!(
                "f{:#x}-{:#x}={}",
                range.start.get(),
                range.end.get(),
                name.as_deref().unwrap_or("")
            ),
        );
    }
    for (addr, name) in session.names().unwrap_or_default() {
        feed(&mut hash, &format!("n{:#x}={name}", addr.get()));
    }
    if let Ok(Some(end)) = session.func_at(Address::new(function)) {
        let span = AddressRange::new(Address::new(function), end);
        for kind in [
            CommentKind::Regular,
            CommentKind::Repeatable,
            CommentKind::Anterior,
            CommentKind::Pseudo,
        ] {
            for (addr, text) in session.comments_in(span, kind).unwrap_or_default() {
                feed(&mut hash, &format!("c{}={text}", addr.get()));
            }
        }
    }
    format!("{hash:016x}")
}

/// Turn the current ReCraft project's names, function boundaries, user
/// prototypes, user structs and comments for `function` into Kuna assertion
/// directives. The adapter applies them program-scoped before selecting the
/// target; comments are qualified to the function being decompiled.
pub fn session_directives(session: &Session, function: u64) -> Vec<String> {
    session_directives_inner(session, function, true)
}

/// Directives for a front end that renders ReCraft's `Pseudo` comments itself
/// (the GUI's trailing-comment overlay). Those comments are left out so editing
/// them does not need a new Kuna decompilation and they are not duplicated as
/// block comments above the row.
pub fn session_directives_for_view(session: &Session, function: u64) -> Vec<String> {
    session_directives_inner(session, function, false)
}

fn session_directives_inner(session: &Session, function: u64, include_pseudo: bool) -> Vec<String> {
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
            let kinds: &[CommentKind] = if include_pseudo {
                &[
                    CommentKind::Regular,
                    CommentKind::Repeatable,
                    CommentKind::Anterior,
                    CommentKind::Pseudo,
                ]
            } else {
                &[
                    CommentKind::Regular,
                    CommentKind::Repeatable,
                    CommentKind::Anterior,
                ]
            };
            for kind in kinds {
                for (addr, text) in session.comments_in(span, *kind).unwrap_or_default() {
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

/// Decompile the function containing `at` straight from a ReCraft project,
/// applying the same user-data directives and local hints as the GUI/CLI.
///
/// Callers that need asynchronous UI behavior still use the two-step
/// `session_directives`/`session_local_hints` + `decompile_image_bytes_with_hints`
/// path; this helper is for worker-thread consumers such as the MCP/AI query
/// layer.
pub fn decompile_session_function(
    session: &Session,
    at: u64,
) -> Result<KunaDecompiledFunction, String> {
    let at = Address::new(at);
    let function = session
        .functions()
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|function| at.0 >= function.start.0 && at.0 < function.end.0);
    let start = function
        .as_ref()
        .map(|function| function.start.get())
        .unwrap_or(at.0);
    let end = function.as_ref().map(|function| function.end.get());
    let name = session
        .name_at(Address::new(start))
        .map_err(|error| error.to_string())?;
    let image_len = session.image_len();
    let mut image = Vec::new();
    let mut offset = 0u64;
    while offset < image_len {
        let chunk_len = (image_len - offset).min(1 << 20) as usize;
        match session.project().read_image(offset, chunk_len) {
            Ok(bytes) if !bytes.is_empty() => {
                offset += bytes.len() as u64;
                image.extend_from_slice(&bytes);
            }
            Ok(_) => break,
            Err(error) => return Err(format!("cannot read the image: {error}")),
        }
    }
    let directives = session_directives(session, start);
    let local_hints = session_local_hints(session, start);
    decompile_image_bytes_with_hints(
        &image,
        start,
        end,
        name.as_deref(),
        &directives,
        &local_hints,
    )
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
    if (name.is_some() || end.is_some())
        && let (Some(space), Ok(start)) = (
            program.arch().manage().get_default_code_space().cloned(),
            program.input_code_offset(address),
        )
    {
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
        // ReCraft's stack offsets and Kuna's frame-relative `stack_offset` use
        // different bases (e.g. `var_20` vs Kuna `-0x108`), so match by the
        // addresses of the ReCraft L2 lines that mention the variable. The old
        // direct offset comparison stays as a fallback for hints without line
        // addresses (hand-built hints, or an L2 renderer failure).
        let addresses = local_hints
            .recraft_vars
            .iter()
            .find(|variable| variable.identity == ReCraftVarRef::Stack { offset: *offset })
            .map(|variable| variable.addresses.clone());
        let index = match addresses {
            Some(addresses) if !addresses.is_empty() => unique_best_overlap(
                result
                    .variables
                    .iter()
                    .enumerate()
                    .filter(|(_, variable)| !variable.is_param && variable.stack_offset.is_some())
                    .map(|(index, variable)| (index, variable.addresses.as_slice())),
                &addresses,
            ),
            _ => result
                .variables
                .iter()
                .position(|variable| !variable.is_param && variable.stack_offset == Some(*offset))
                .or_else(|| {
                    result.variables.iter().position(|variable| {
                        !variable.is_param && variable.stack_offset == Some(-*offset)
                    })
                }),
        };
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
        if let Some(index) = index
            && alias.name != result.variables[index].name
            && alias.name != printed_name(index)
        {
            rename_targets
                .entry(index)
                .or_insert_with(|| alias.name.clone());
        }
    }
    if !local_hints.native_renames.is_empty() {
        let first_meta: Vec<KunaVarMeta> = result
            .variables
            .iter()
            .map(|variable| KunaVarMeta {
                is_param: variable.is_param,
                arg_index: variable.arg_index,
                stack_offset: variable.stack_offset,
                addresses: variable.addresses.clone(),
            })
            .collect();
        for native in &local_hints.native_renames {
            if let Some(index) = match_native_rename(&native.key, &first_meta) {
                rename_targets
                    .entry(index)
                    .or_insert_with(|| native.name.clone());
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

    // Only variables that actually reach the rendered code are offered to the
    // UI as symbols; the frame may carry additional unused slots.
    let mut display_names: Vec<Option<String>> = vec![None; result.variables.len()];
    if let Some(detail) = result.detail.as_ref() {
        for token in &detail.tokens {
            if let Some(index) = token.var
                && index < display_names.len()
                && display_names[index].is_none()
                && !token.text.is_empty()
            {
                display_names[index] = Some(token.text.clone());
            }
        }
    }
    let signature_params = signature_parameter_names(result.code.as_deref().unwrap_or(""));
    for (index, variable) in result.variables.iter().enumerate() {
        if display_names[index].is_none() && variable.is_param {
            display_names[index] = variable
                .arg_index
                .and_then(|slot| signature_params.get(slot).cloned());
        }
        if display_names[index].is_none() && !variable.line_numbers.is_empty() {
            display_names[index] = Some(variable.name.clone());
        }
    }
    let var_meta: Vec<KunaVarMeta> = result
        .variables
        .iter()
        .map(|variable| KunaVarMeta {
            is_param: variable.is_param,
            arg_index: variable.arg_index,
            stack_offset: variable.stack_offset,
            addresses: variable.addresses.clone(),
        })
        .collect();
    let bindings = bind_kuna_variables(&var_meta, &local_hints.recraft_vars);
    let symbols: Vec<KunaSymbol> = var_meta
        .iter()
        .enumerate()
        .filter_map(|(index, meta)| {
            let display_name = display_names.get(index)?.clone()?;
            Some(KunaSymbol {
                variable: index,
                display_name,
                is_param: meta.is_param,
                arg_index: meta.arg_index,
                stack_offset: meta.stack_offset,
                addresses: meta.addresses.clone(),
                recraft: bindings.get(&index).cloned(),
                native_key: native_key_for(meta),
            })
        })
        .collect();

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
        symbols,
        injection: KunaInjectionReport {
            requested,
            applied,
            rejected,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::{
        KunaReCraftVar, KunaVarMeta, ReCraftVarRef, bind_kuna_variables, match_native_rename,
        native_key_for, recraft_variable_index, signature_parameter_names,
    };
    use recraft_common::Address;
    use std::collections::BTreeMap;

    fn l2(addr: u64, text: &str) -> recraft_decompile::PseudoLine {
        recraft_decompile::PseudoLine {
            addr: Address::new(addr),
            text: text.to_owned(),
        }
    }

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

    #[test]
    fn recraft_index_keeps_identity_and_alias_addresses() {
        let lines = vec![
            l2(0x1000, "int32 f(int32 arg1) {"),
            l2(0x1000, "    uint32 total; // eax"),
            l2(0x1000, "    uint8 buffer[0x10]; // [rsp+20h]"),
            l2(0x1010, "    total = arg1;"),
            l2(0x1020, "    buffer[0] = total;"),
        ];
        let stack_names = BTreeMap::from([(0x20i64, "buffer".to_owned())]);
        let local_names = BTreeMap::from([("v1".to_owned(), "total".to_owned())]);
        let vars = recraft_variable_index(&lines, &stack_names, &local_names);

        let stack = vars
            .iter()
            .find(|var| var.identity == ReCraftVarRef::Stack { offset: 0x20 })
            .expect("the aliased stack variable is indexed");
        assert_eq!(stack.display_name, "buffer");
        assert_eq!(stack.rename_to.as_deref(), Some("buffer"));
        assert_eq!(stack.addresses, [0x1000, 0x1020]);

        let local = vars
            .iter()
            .find(|var| {
                var.identity
                    == ReCraftVarRef::Local {
                        original: "v1".to_owned(),
                    }
            })
            .expect("the aliased recovered local is indexed");
        assert_eq!(local.display_name, "total");
        assert_eq!(local.rename_to.as_deref(), Some("total"));
        assert_eq!(local.addresses, [0x1000, 0x1010, 0x1020]);

        let argument = vars
            .iter()
            .find(|var| {
                var.identity
                    == ReCraftVarRef::Local {
                        original: "arg1".to_owned(),
                    }
            })
            .expect("the generated parameter identity is indexed");
        assert_eq!(argument.display_name, "arg1");
        assert_eq!(argument.rename_to, None);
        assert_eq!(argument.addresses, [0x1000, 0x1010]);
    }

    #[test]
    fn binding_prefers_unique_address_overlap_and_skips_ties() {
        let recraft_vars = vec![
            KunaReCraftVar {
                identity: ReCraftVarRef::Stack { offset: 0x20 },
                display_name: "buffer".to_owned(),
                rename_to: Some("buffer".to_owned()),
                addresses: vec![0x1010, 0x1020],
            },
            KunaReCraftVar {
                identity: ReCraftVarRef::Local {
                    original: "v1".to_owned(),
                },
                display_name: "total".to_owned(),
                rename_to: Some("total".to_owned()),
                addresses: vec![0x1020],
            },
            KunaReCraftVar {
                identity: ReCraftVarRef::Local {
                    original: "v2".to_owned(),
                },
                display_name: "v2".to_owned(),
                rename_to: None,
                addresses: vec![0x1030],
            },
            KunaReCraftVar {
                identity: ReCraftVarRef::Local {
                    original: "v3".to_owned(),
                },
                display_name: "other".to_owned(),
                rename_to: Some("other".to_owned()),
                addresses: vec![0x1020],
            },
        ];
        let variables = vec![
            KunaVarMeta {
                is_param: true,
                arg_index: Some(0),
                ..Default::default()
            },
            KunaVarMeta {
                stack_offset: Some(-8),
                addresses: vec![0x1010, 0x1020],
                ..Default::default()
            },
            // v1 and v3 both have a single winning overlap here: ambiguous.
            KunaVarMeta {
                addresses: vec![0x1020],
                ..Default::default()
            },
            KunaVarMeta {
                addresses: vec![0x1030],
                ..Default::default()
            },
            KunaVarMeta {
                addresses: vec![0x1040],
                ..Default::default()
            },
        ];
        let bindings = bind_kuna_variables(&variables, &recraft_vars);

        assert_eq!(
            bindings.get(&0),
            Some(&ReCraftVarRef::Local {
                original: "arg1".to_owned(),
            }),
            "a parameter binds by ABI slot"
        );
        assert_eq!(
            bindings.get(&1),
            Some(&ReCraftVarRef::Stack { offset: 0x20 }),
            "the stack variable binds by L2 line addresses, not by Kuna's frame offset"
        );
        assert_eq!(bindings.get(&2), None, "a tied overlap must stay unbound");
        assert_eq!(
            bindings.get(&3),
            Some(&ReCraftVarRef::Local {
                original: "v2".to_owned(),
            })
        );
        assert_eq!(bindings.get(&4), None, "no overlap means no binding");
    }

    #[test]
    fn native_keys_round_trip_stack_and_register_variables() {
        let register = KunaVarMeta {
            addresses: vec![0x2000, 0x1000, 0x2000],
            ..Default::default()
        };
        let key = native_key_for(&register).expect("register variables get a key");
        assert_eq!(key, "kuna:reg:1000,2000");

        let stack = KunaVarMeta {
            stack_offset: Some(-0x108),
            addresses: vec![0x3000],
            ..Default::default()
        };
        let stack_key = native_key_for(&stack).expect("stack variables get a key");
        assert_eq!(stack_key, "kuna:stack:-264");

        assert!(native_key_for(&KunaVarMeta::default()).is_none());
        assert!(
            native_key_for(&KunaVarMeta {
                is_param: true,
                arg_index: Some(0),
                ..Default::default()
            })
            .is_none()
        );

        let variables = vec![
            KunaVarMeta {
                stack_offset: Some(-0x108),
                addresses: vec![0x3000],
                ..Default::default()
            },
            register.clone(),
        ];
        assert_eq!(match_native_rename(&stack_key, &variables), Some(0));
        assert_eq!(match_native_rename(&key, &variables), Some(1));
        assert_eq!(match_native_rename("kuna:reg:dead", &variables), None);
        assert_eq!(match_native_rename("kuna:stack:12", &variables), None);
    }
}
