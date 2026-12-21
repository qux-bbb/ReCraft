// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Local variable recovery for the typed (L2) rendering.
//!
//! The emitter works on machine state, so its statements name registers (`eax = r8d`,
//! `*(u64*)(rcx)`). Source code names variables instead. This pass rewrites the finished
//! statement text: it recovers the value flow of every register over the function's
//! control-flow graph (including `goto`/labels, loops and calls), groups the definitions
//! that can observe one another into one local, and prints those locals with a recovered
//! width. A local is declared at the top of the body, so the reader follows `v3` rather
//! than `r8d` across a block boundary.
//!
//! The pass is deliberately conservative:
//!
//! * widths are tracked in bytes; a value read wider than it was written is widened, and a
//!   narrow read becomes an explicit cast, so `(uint32)v3` still says "low 32 bits";
//! * a declaration carries the register the value lives in (`uint64 v3; // rax`), the way
//!   IDA labels a local's storage, so the reader can map a local back to the machine state;
//! * 8/16-bit writes (and the high-byte registers) preserve the rest of the register, so
//!   they are modelled as a read-modify-write of the previous value;
//! * calls return in `rax`; a call whose result is actually read becomes an assignment
//!   (`v4 = GetLastError();`), while a dead call stays a statement;
//! * an `__asm` statement has effects the lifter did not model. The values such an
//!   instruction writes keep their register names until a normal assignment overwrites them
//!   (the printed assembly and the following statements then agree); every other value in
//!   that function is still recovered;
//! * when the emitted text is not valid C (the structurer has known shapes that drop a
//!   brace), a straight-line fallback renames only definitions and uses that sit in the same
//!   basic run; it never carries a value across a branch, loop edge or label.
//!
//! Anything the analysis cannot prove is left byte-for-byte as the emitter wrote it, so the
//! pass can never make the output worse than the emitter's.

use std::collections::{HashMap, HashSet};

use recraft_ir::Reg;

use crate::PseudoLine;

/// One entry per `Reg` value (16 GPRs followed by 16 XMM registers).
const REGS: usize = 32;
const NONE: usize = usize::MAX;

/// Recover locals in the L2 body of `lines` (signature included).
///
/// Returns `true` when the body was rewritten. When the control-flow graph cannot be
/// recovered exactly (the emitter printed a shape the parser does not prove, or the text is
/// not valid C), a straight-line fallback still names values whose definition and use sit in
/// the same basic run; the text is never left worse than the emitter's.
pub(crate) fn recover_variables(lines: &mut Vec<PseudoLine>, is_64: bool, sysv: bool) -> bool {
    normalize_inline_cases(lines);
    let original = lines.clone();
    if !recover_structured(lines, is_64, sysv) {
        *lines = original;
        let recovered = recover_linear(lines, is_64);
        if recovered {
            strip_parameter_registers(lines);
            // A literal is a constant across blocks too, so the linear fallback can inline it
            // even though it never carries a value across a branch.
            inline_literal_locals(lines);
        }
        return recovered;
    }
    let before = register_line_count(lines);
    let mut candidate = original;
    materialize_asm_outputs(&mut candidate);
    if recover_structured(&mut candidate, is_64, sysv) && register_line_count(&candidate) < before {
        *lines = candidate;
    }
    strip_parameter_registers(lines);
    fold_copy_then_update(lines);
    inline_single_use_parameter_copies(lines);
    drop_write_only_locals(lines);
    inline_literal_locals(lines);
    drop_redundant_signed_notes(lines);

    /// Drop the `/* signed */` note when the comparison already carries a signed cast.
    ///
    /// The printer writes `(a < b /* signed */)` because it cannot retype the operands. Once the
    /// value flow has put a signed cast on the first operand (`(int32)v1 < 3`), the note only
    /// repeats what the cast says.
    fn drop_redundant_signed_notes(lines: &mut [PseudoLine]) {
        const NOTE: &str = "/* signed */";
        const SIGNED: [&str; 4] = ["(int8)", "(int16)", "(int32)", "(int64)"];
        for line in lines.iter_mut() {
            while let Some(position) = line.text.find(NOTE) {
                let Some(start) = enclosing_group_start(&line.text, position) else {
                    break;
                };
                if !SIGNED
                    .iter()
                    .any(|cast| line.text[start + 1..].starts_with(cast))
                {
                    break;
                }
                let mut end = position + NOTE.len();
                if line.text[..position].ends_with(' ') {
                    end = position;
                    while line.text[..end].ends_with(' ') {
                        end -= 1;
                    }
                }
                line.text.replace_range(end..position + NOTE.len(), "");
            }
        }
    }

    /// The `(` that opens the group containing `position`.
    fn enclosing_group_start(text: &str, position: usize) -> Option<usize> {
        let bytes = text.as_bytes();
        let mut depth = 0i32;
        let mut index = position;
        while index > 0 {
            index -= 1;
            match bytes[index] {
                b')' => depth += 1,
                b'(' => {
                    if depth == 0 {
                        return Some(index);
                    }
                    depth -= 1;
                }
                _ => {}
            }
        }
        None
    }

    true
}

/// Fold `v = x;` followed by a self-update of `v` into a single definition.
///
/// The emitter prints `rcx = rax; ecx = (ecx & 0xf)` for a copy followed by a 32-bit mask,
/// which the value flow names as two definitions of one local. The two statements are
/// adjacent, so nothing can observe the intermediate value and substituting the copy into the
/// update is exact: `v = (uint32)((uint32)x & 0xf);`.
fn fold_copy_then_update(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index + 1 < lines.len() {
        let indent = crate::structuring::leading_spaces(&lines[index].text);
        if crate::structuring::leading_spaces(&lines[index + 1].text) != indent {
            index += 1;
            continue;
        }
        let (Some((name, value)), Some((next_name, next_value))) = (
            plain_definition(&lines[index].text),
            plain_definition(&lines[index + 1].text),
        ) else {
            index += 1;
            continue;
        };
        if name != next_name || !mentions_name(next_value, name) {
            index += 1;
            continue;
        }
        // A compound value needs parentheses once it sits inside the update expression.
        let value = if is_primary_expression(value) {
            value.to_owned()
        } else {
            format!("({value})")
        };
        let substituted = crate::structuring::replace_token(next_value, name, &value);
        let substituted = collapse_repeated_cast(&substituted);

        /// Collapse a cast of a cast to the same type: `(uint32)(uint32)(x)` is `(uint32)(x)`.
        fn collapse_repeated_cast(text: &str) -> String {
            let mut text = text.to_owned();
            for ty in [
                "uint8", "uint16", "uint32", "uint64", "int8", "int16", "int32", "int64",
            ] {
                let repeated = format!("({ty})({ty})");
                let single = format!("({ty})");
                while text.contains(&repeated) {
                    text = text.replace(&repeated, &single);
                }
            }
            text
        }

        lines[index].text = format!("{}{name} = {substituted};", " ".repeat(indent));
        lines.remove(index + 1);
    }
}

/// `name = value;` at statement level, with no compound operator.
fn plain_definition(text: &str) -> Option<(&str, &str)> {
    let inner = text.trim().strip_suffix(';')?;
    let (lhs, rhs) = inner.split_once(" = ")?;
    let lhs = lhs.trim();
    if lhs.is_empty()
        || !lhs
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    {
        return None;
    }
    Some((lhs, rhs.trim()))
}

/// Whether `text` is a primary expression, so it can be substituted without parentheses.
fn is_primary_expression(text: &str) -> bool {
    const OPERATORS: [&str; 13] = [
        " + ", " - ", " * ", " / ", " % ", " & ", " | ", " ^ ", " << ", " >> ", " == ", " != ",
        " < ",
    ];
    !OPERATORS.iter().any(|operator| text.contains(operator))
}

/// Drop a local whose only definition is a constant the very next call already spells.
///
/// The register value flow names every definition, so the constant argument setup in front of
/// a call (`ecx = 0; call(0)`) leaves a write-only local behind when the register is reused
/// later in the function. Only that shape is removed: the value must be a constant, nothing
/// may read the local, and the next statement must be a call carrying the same constant — a
/// definition that merely looks unread can still reach a join the value flow could not name.
fn drop_write_only_locals(lines: &mut Vec<PseudoLine>) {
    let Some(signature) = lines.iter().position(|line| signature_line(&line.text)) else {
        return;
    };
    let mut declared: Vec<(usize, String)> = Vec::new();
    for (index, line) in lines.iter().enumerate().skip(signature + 1) {
        let text = line.text.trim();
        if text == "}" || text.is_empty() {
            break;
        }
        if text.starts_with("//") {
            continue;
        }
        match declaration_name(text) {
            Some(name) => declared.push((index, name)),
            None => break,
        }
    }
    if declared.is_empty() {
        return;
    }
    // One pass over the body collects every declaration's only definition and whether any
    // other statement mentions it. Per-declaration rescans made this quadratic in the
    // number of locals times the function size (3445 locals in the 45 KB reference).
    struct Scan {
        definition: Option<(usize, String)>,
        read: bool,
    }
    let mut scans: Vec<Scan> = (0..declared.len())
        .map(|_| Scan {
            definition: None,
            read: false,
        })
        .collect();
    let by_name = candidate_index(&declared);
    let mut mentioned = Vec::new();
    for (position, line) in lines.iter().enumerate() {
        let text = line.text.trim();
        if text.is_empty() {
            continue;
        }
        collect_mentions(text, &by_name, &mut mentioned);
        if mentioned.is_empty() {
            continue;
        }
        let assignment = text.split_once(" = ");
        for &id in &mentioned {
            if declared[id].0 == position || scans[id].read {
                continue;
            }
            let name = declared[id].1.as_str();
            if let Some((lhs, rhs)) = assignment
                && lhs.trim() == name
            {
                if scans[id].definition.is_some() {
                    scans[id].read = true;
                } else {
                    scans[id].definition =
                        Some((position, rhs.trim().trim_end_matches(';').trim().to_owned()));
                }
            } else {
                scans[id].read = true;
            }
        }
    }
    // Removing a definition shifts every later line; keep the original → current mapping so
    // each declaration still finds its own definition while the adjacency checks see the
    // text that is actually there at that point (same order as the old reverse loop).
    let mut origin: Vec<usize> = (0..lines.len()).collect();
    for id in (0..declared.len()).rev() {
        if scans[id].read {
            continue;
        }
        let Some((definition, value)) = &scans[id].definition else {
            continue;
        };
        if !is_constant_text(value) {
            continue;
        }
        let Ok(position) = origin.binary_search(definition) else {
            continue;
        };
        // The call that consumed the setup must already carry the constant, and the
        // statement must not be the only body of an unbraced `if`/`while`.
        let carries = lines
            .get(position + 1)
            .is_some_and(|line| line.text.contains('(') && mentions_name(&line.text, value));
        let safe = lines.get(position.wrapping_sub(1)).is_some_and(|line| {
            let text = declaration_code(&line.text);
            text.ends_with('{') || text.ends_with(';') || text.ends_with('}') || text.ends_with(':')
        });
        if !carries || !safe {
            continue;
        }
        let declaration_orig = declared[id].0;
        let Ok(declaration) = origin.binary_search(&declaration_orig) else {
            continue;
        };
        lines.remove(position);
        origin.remove(position);
        let declaration = if declaration > position {
            declaration - 1
        } else {
            declaration
        };
        lines.remove(declaration);
        origin.remove(declaration);
    }
}
/// Inline a local whose only definition is a copy of a parameter and which is used once.
///
/// Optimised code spills a parameter to a slot and reloads it (`v1 = arg1; v2 = strlen(v1)`).
/// The value flow turns the slot into a local, but a single-use copy of a parameter adds
/// nothing: spelling the parameter at the use site reads better and removes both the
/// declaration and the assignment.
fn inline_single_use_parameter_copies(lines: &mut Vec<PseudoLine>) {
    let Some(signature) = lines.iter().position(|line| signature_line(&line.text)) else {
        return;
    };
    let params = parameter_names(&lines[signature].text);
    if params.is_empty() {
        return;
    }
    let param_set: HashSet<&str> = params.iter().map(String::as_str).collect();
    loop {
        // Collect every declaration once and score them together in a single pass over the
        // body; the old planner re-tokenized every line once per declaration.
        let declarations: Vec<(usize, String)> = lines
            .iter()
            .enumerate()
            .skip(signature + 1)
            .filter_map(|(index, line)| {
                declaration_name(line.text.trim()).map(|name| (index, name))
            })
            .filter(|(_, name)| !param_set.contains(name.as_str()))
            .collect();
        if declarations.is_empty() {
            return;
        }
        struct Scan {
            definition: Option<(usize, String)>,
            uses: usize,
            use_site: Option<usize>,
            address_taken: bool,
        }
        let mut scans: Vec<Scan> = (0..declarations.len())
            .map(|_| Scan {
                definition: None,
                uses: 0,
                use_site: None,
                address_taken: false,
            })
            .collect();
        let by_name = candidate_index(&declarations);
        let mut mentioned = Vec::new();
        for (index, line) in lines.iter().enumerate().skip(signature + 1) {
            let text = line.text.as_str();
            collect_mentions(text, &by_name, &mut mentioned);
            if mentioned.is_empty() {
                continue;
            }
            let has_address = text.contains('&');
            let definition = plain_definition(text);
            for &id in &mentioned {
                if declarations[id].0 == index || scans[id].address_taken {
                    continue;
                }
                if has_address {
                    scans[id].address_taken = true;
                    continue;
                }
                let name = declarations[id].1.as_str();
                if let Some((lhs, rhs)) = definition
                    && lhs == name
                {
                    scans[id].definition = Some((index, rhs.trim().to_owned()));
                } else {
                    scans[id].uses += 1;
                    scans[id].use_site = Some(index);
                }
            }
        }
        let mut eligible: Vec<(usize, usize, usize, String, String)> = Vec::new();
        let mut seen = HashSet::new();
        for (id, (declaration, name)) in declarations.iter().enumerate() {
            let scan = &scans[id];
            if scan.address_taken || scan.uses != 1 {
                continue;
            }
            // The old planner returned `None` from `definition?` for a one-use candidate
            // with no definition, which stopped it from looking at any later declaration.
            // Keep that early exit so the recovered text stays byte-for-byte identical.
            let Some((definition, value)) = &scan.definition else {
                break;
            };
            let Some(use_site) = scan.use_site else {
                break;
            };
            if !param_set.contains(value.as_str()) || !seen.insert(name.as_str()) {
                continue;
            }
            eligible.push((
                use_site,
                *definition,
                *declaration,
                name.clone(),
                value.clone(),
            ));
        }
        if eligible.is_empty() {
            return;
        }
        // Inlining one copy only touches its own declaration, its own definition and its
        // single use site, so all copies that are eligible together can be applied in one
        // batch; copies exposed by this batch are picked up by the next round.
        for (use_site, _, _, name, value) in &eligible {
            lines[*use_site].text = replace_word(&lines[*use_site].text, name, value);
        }
        let mut remove: Vec<usize> = Vec::with_capacity(eligible.len() * 2);
        for (_, definition, declaration, _, _) in &eligible {
            remove.push(*definition);
            remove.push(*declaration);
        }
        remove.sort_unstable();
        remove.dedup();
        for index in remove.into_iter().rev() {
            lines.remove(index);
        }
    }
}

/// Parameter names from a signature line: `int32 verify(int64 arg1, char* arg2)`.
fn parameter_names(signature: &str) -> Vec<String> {
    let Some(open) = signature.find('(') else {
        return Vec::new();
    };
    let Some(close) = signature.rfind(')') else {
        return Vec::new();
    };
    let list = &signature[open + 1..close];
    if list.trim().is_empty() || list.trim() == "void" {
        return Vec::new();
    }
    list.split(',')
        .filter_map(|param| {
            let name = param.split_whitespace().next_back()?;
            let name = name.trim_matches(|ch: char| ch == '*' || ch == '&').trim();
            (!name.is_empty()).then(|| name.to_owned())
        })
        .collect()
}

/// Replace `name` as a whole word in `text`.
fn replace_word(text: &str, name: &str, replacement: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut token = String::new();
    let flush = |token: &mut String, out: &mut String| {
        if token.is_empty() {
            return;
        }
        if token == name {
            out.push_str(replacement);
        } else {
            out.push_str(token);
        }
        token.clear();
    };
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            token.push(ch);
        } else {
            flush(&mut token, &mut out);
            out.push(ch);
        }
    }
    flush(&mut token, &mut out);
    out
}

/// Inline a local whose only definition is a string literal.
///
/// GCC keeps one address in a register and reuses it across calls (`rbx = "===="` … `puts(rbx)`),
/// which the value flow renders as `v5 = "===="; v6 = v5; puts(v6);`. A literal is a pure
/// constant, so spelling it at every use is valid and readable, and both the value and its
/// declaration disappear. A second assignment, `&v5`, or `v5++` keeps the local: those observe
/// the object rather than the value.
fn inline_literal_locals(lines: &mut Vec<PseudoLine>) {
    // One literal is inlined per sweep, and inlining a copy (`v6 = v5`) exposes the next
    // one, so keep sweeping until a pass finds nothing.
    for _ in 0..64 {
        if !inline_literal_locals_once(lines) {
            break;
        }
    }
}

fn inline_literal_locals_once(lines: &mut Vec<PseudoLine>) -> bool {
    let Some(signature) = lines.iter().position(|line| signature_line(&line.text)) else {
        return false;
    };
    let mut declarations: Vec<(usize, String)> = Vec::new();
    for (index, line) in lines.iter().enumerate().skip(signature + 1) {
        let text = line.text.trim();
        if text == "}" || text.is_empty() {
            break;
        }
        if text.starts_with("//") {
            continue;
        }
        match declaration_name(text) {
            Some(name) => declarations.push((index, name)),
            None => break,
        }
    }
    if declarations.is_empty() {
        return false;
    }
    // One tokenization pass feeds every declaration: candidates are identified by their
    // declared name, and each mention only inspects that candidate's own shape.
    struct Scan {
        definition: Option<(usize, String)>,
        blocked: bool,
    }
    let mut scans: Vec<Scan> = (0..declarations.len())
        .map(|_| Scan {
            definition: None,
            blocked: false,
        })
        .collect();
    let by_name = candidate_index(&declarations);
    let mut mentioned = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let text = line.text.trim();
        if text.is_empty() {
            continue;
        }
        collect_mentions(text, &by_name, &mut mentioned);
        for &id in &mentioned {
            if declarations[id].0 == index || scans[id].blocked {
                continue;
            }
            let name = declarations[id].1.as_str();
            if let Some(rest) = text.strip_prefix(&format!("{name} = ")) {
                let value = rest.trim_end_matches(';').trim();
                if scans[id].definition.is_some() || !is_literal_text(value) {
                    scans[id].blocked = true;
                } else {
                    scans[id].definition = Some((index, value.to_owned()));
                }
                continue;
            }
            // Any other assignment, address-of or update mutates the local.
            if text.starts_with(&format!("{name} "))
                || text.contains(&format!("&{name}"))
                || text.contains(&format!("{name}++"))
                || text.contains(&format!("{name}--"))
            {
                scans[id].blocked = true;
            }
        }
    }
    for (id, (decl_index, name)) in declarations.iter().enumerate().rev() {
        if scans[id].blocked {
            continue;
        }
        let Some((definition_index, value)) = &scans[id].definition else {
            continue;
        };
        let definition_index = *definition_index;
        // Removing the assignment must not leave a braceless body or a dangling `else`. A
        // comment above the definition is not part of the block structure.
        let previous_safe = definition_index == 0
            || declaration_code(&lines[definition_index - 1].text).ends_with(['{', ';', '}', ':'])
            || lines[definition_index - 1]
                .text
                .trim_start()
                .starts_with("//");
        let next_safe = lines
            .get(definition_index + 1)
            .is_none_or(|line| !line.text.trim_start().starts_with("else"));
        if !previous_safe || !next_safe {
            continue;
        }
        for (index, line) in lines.iter_mut().enumerate() {
            if index == *decl_index || index == definition_index {
                continue;
            }
            if mentions_name(&line.text, name) {
                line.text = crate::structuring::replace_token(&line.text, name, value);
            }
        }
        lines.remove(definition_index);
        lines.remove(*decl_index);
        return true;
    }
    false
}

/// A string literal, optionally behind a cast: `"…"`, `L"…"`, `(char*)"…"`.
fn is_literal_text(text: &str) -> bool {
    let text = text.trim();
    let text = text.strip_prefix("(char*)").unwrap_or(text).trim();
    (text.starts_with('"') || text.starts_with("L\"")) && text.ends_with('"') && text.len() > 2
}

/// The line without the location comment a declaration carries.
///
/// Passes that reason about statement boundaries must still see a declaration as a
/// statement that ends with `;`, although the view prints `// rax` behind it.
fn declaration_code(text: &str) -> &str {
    let text = text.trim_end();
    if declaration_name(text).is_none() {
        return text;
    }
    text.split_once("//")
        .map_or(text, |(code, _)| code.trim_end())
}

/// The name a declaration line introduces: uint32 v4; -> v4.
pub(crate) fn declaration_name(text: &str) -> Option<String> {
    // A declaration carries its IDA-style location comment (`uint32 v4;  // rax`); the
    // comment is not part of the declaration.
    let text = match text.split_once("//") {
        Some((code, _)) => code.trim_end(),
        None => text,
    };
    if !text.ends_with(';') || text.contains('=') || text.contains('(') {
        return None;
    }
    let inner = text.trim_end_matches(';').trim();
    let mut parts = inner.split_whitespace();
    let ty = parts.next()?;
    let name = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if !ty
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
    {
        return None;
    }
    if name.is_empty()
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    {
        return None;
    }
    if matches!(
        name,
        "return" | "break" | "continue" | "case" | "default" | "else"
    ) {
        return None;
    }
    Some(name.to_owned())
}

/// Declaration name → candidate indices, for the token-indexed text passes.
fn candidate_index(declarations: &[(usize, String)]) -> HashMap<&str, Vec<usize>> {
    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    for (id, (_, name)) in declarations.iter().enumerate() {
        by_name.entry(name.as_str()).or_default().push(id);
    }
    by_name
}

/// Collect the candidate indices whose names occur in `text` as whole tokens.
fn collect_mentions(text: &str, by_name: &HashMap<&str, Vec<usize>>, out: &mut Vec<usize>) {
    out.clear();
    for token in text.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_')) {
        if let Some(ids) = by_name.get(token) {
            out.extend(ids.iter().copied());
        }
    }
    out.sort_unstable();
    out.dedup();
}

/// Whether the text mentions the name as a whole token.
fn mentions_name(text: &str, name: &str) -> bool {
    text.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .any(|token| token == name)
}

/// Lines that still name a register outside an `__asm` string.
fn register_line_count(lines: &[PseudoLine]) -> usize {
    lines
        .iter()
        .filter(|line| {
            let text = line.text.trim_start();
            !text.starts_with("//") && !text.starts_with("__asm(") && !scan_tokens(text).is_empty()
        })
        .count()
}

/// An `__asm` statement leaves its result in a register; a self-assignment after the
/// statement gives the post-instruction value a normal definition (`rax = rax;` becomes
/// `v1 = rax;`): the single register mention stays at the assembly boundary, while the
/// following C statements use the local. Only registers read again before being
/// overwritten are materialized, and uses inside another `__asm` do not count.
fn materialize_asm_outputs(lines: &mut Vec<PseudoLine>) {
    let effects = asm_effects_of(lines, 0);
    let mut inserts: Vec<(usize, Vec<String>)> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let Some((_, writes)) = effects.get(&index) else {
            continue;
        };
        let indent = " ".repeat(line.text.len() - line.text.trim_start().len());
        let mut added = Vec::new();
        for reg in writes {
            // A self-assignment adds one register mention; worth it when at least one later
            // line reads the value (it turns a possibly very large tail into one mention).
            let mut read_lines = 0usize;
            for later in &lines[index + 1..] {
                let later_text = later.text.trim();
                // Another assembly statement consumes the register itself; it does not
                // read the C local, so it must not count as a use here.
                if later_text.starts_with("__asm(") {
                    continue;
                }
                if let Some(assignment) = split_assignment(later_text) {
                    let lhs = &later_text[assignment.lhs.0..assignment.lhs.1];
                    let writes_reg = scan_tokens(lhs)
                        .first()
                        .is_some_and(|token| token.reg == *reg && token.offset == 0);
                    if writes_reg {
                        // A compound assignment reads the old value first.
                        if assignment.compound.is_some() {
                            read_lines += 1;
                        }
                        break;
                    }
                    let rhs = &later_text[assignment.rhs.0..assignment.rhs.1];
                    if scan_tokens(rhs).iter().any(|token| token.reg == *reg) {
                        read_lines += 1;
                    }
                    continue;
                }
                if scan_tokens(later_text)
                    .iter()
                    .any(|token| token.reg == *reg)
                {
                    read_lines += 1;
                }
            }
            if read_lines == 0 {
                continue;
            }
            let spelling = reg.name64();
            let statement = format!("{indent}{spelling} = {spelling};");
            if !added.contains(&statement) {
                added.push(statement);
            }
        }
        if !added.is_empty() {
            inserts.push((index, added));
        }
    }
    for (index, added) in inserts.into_iter().rev() {
        let addr = lines[index].addr;
        for text in added.into_iter().rev() {
            lines.insert(index + 1, PseudoLine { addr, text });
        }
    }
}

/// The structurer prints some case arms as `case N: goto loc_X;` / `case N: return ...;`.
/// The variable parser (like C) expects a case to own a block, so give each single-line arm
/// braces first. This is textual and only touches L2; the result is valid either way.
fn normalize_inline_cases(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index < lines.len() {
        let text = lines[index].text.trim().to_owned();
        let is_case = text.starts_with("case ") || text.starts_with("default");
        if !is_case {
            index += 1;
            continue;
        }
        let Some((label, rest)) = text.split_once(':') else {
            index += 1;
            continue;
        };
        let rest = rest.trim();
        if rest.is_empty() || rest.starts_with('{') || !rest.ends_with(';') {
            index += 1;
            continue;
        }
        if rest.starts_with("case ") || rest.starts_with("default") {
            index += 1;
            continue;
        }
        let indent = " ".repeat(lines[index].text.len() - lines[index].text.trim_start().len());
        let addr = lines[index].addr;
        lines[index].text = format!("{indent}{label}: {{");
        lines.insert(
            index + 1,
            PseudoLine {
                addr,
                text: format!("{indent}    {rest}"),
            },
        );
        lines.insert(
            index + 2,
            PseudoLine {
                addr,
                text: format!("{indent}}}"),
            },
        );
        index += 3;
    }
}

/// The parameter comment names the argument registers; once the body has locals it is both
/// redundant and the last place a register name survives in the typed view.
fn strip_parameter_registers(lines: &mut [PseudoLine]) {
    for line in lines {
        let trimmed = line.text.trim_start();
        let Some(rest) = trimmed.strip_prefix("// L2 params:") else {
            continue;
        };
        let prefix = &line.text[..line.text.len() - trimmed.len()];
        let parts: Vec<String> = rest
            .trim_start()
            .split(", ")
            .map(|part| {
                if part.contains("+=") {
                    return part.to_owned();
                }
                match part.split_once('=') {
                    Some((name, value)) if contains_register_name(value) => name.to_owned(),
                    _ => part.to_owned(),
                }
            })
            .collect();
        line.text = format!("{prefix}// L2 params: {}", parts.join(", "));
    }
}

fn recover_structured(lines: &mut Vec<PseudoLine>, is_64: bool, sysv: bool) -> bool {
    let Some(signature) = lines.iter().position(|line| signature_line(&line.text)) else {
        return false;
    };
    if lines.last().map(|line| line.text.trim()) != Some("}") {
        return false;
    }
    let body_end = lines.len() - 1;
    if body_end <= signature + 1 {
        return false;
    }
    // Parsing borrows the text; it ends before anything is written back.
    let items = {
        let mut parser = Parser {
            lines,
            pos: signature + 1,
            end: body_end,
        };
        let Some(items) = parser.parse_block(Stop::Top) else {
            return false;
        };
        if parser.pos != body_end {
            return false;
        }
        items
    };
    let effects = asm_effects_of(&lines[signature + 1..body_end], signature + 1);
    let mut builder = Builder::new();
    let exit = builder.push(NONE, 0, 0, NodeKind::Exit);
    let entry = builder.flatten(&items, exit, &mut Vec::new());
    if builder.broken || !builder.resolve_gotos() {
        return false;
    }
    builder.scan(lines, is_64, &effects);
    if !builder
        .nodes
        .iter()
        .any(|node| !node.reads.is_empty() || node.write.is_some())
    {
        return false;
    }
    let Some(program) = Program::analyze(builder.nodes, entry, is_64, sysv, lines) else {
        return false;
    };
    let Some(body) = program.render(lines) else {
        return false;
    };
    let mut out: Vec<PseudoLine> = Vec::with_capacity(lines.len() + program.declarations.len());
    out.extend_from_slice(&lines[..=signature]);
    for declaration in &program.declarations {
        out.push(PseudoLine {
            addr: lines[signature].addr,
            text: declaration.clone(),
        });
    }
    out.extend_from_slice(&body[signature + 1..]);
    *lines = out;
    true
}

// ---------------------------------------------------------------------------
// Straight-line fallback
// ---------------------------------------------------------------------------

/// One line of the fallback plan.
enum LinearKind {
    /// A read-only line (an `if`/`switch` condition, a `return`, …); the environment is
    /// cleared afterwards because control leaves the straight-line run here.
    Control(Vec<LinearRead>),
    Scalar {
        reads: Vec<LinearRead>,
        write: Option<LinearWrite>,
        call: Option<LinearCall>,
    },
}

struct LinearRead {
    start: usize,
    end: usize,
    var: usize,
    width: u8,
    signed: bool,
}

struct LinearWrite {
    write: WriteOcc,
    var: usize,
    prev: Option<usize>,
}

struct LinearCall {
    span: (usize, usize),
    var: usize,
}

#[derive(Clone, Copy)]
struct LinearVar {
    width: u8,
    signed: u32,
    unsigned: u32,
    reads: u32,
    /// Register the value was defined in, for the declaration's location comment.
    reg: Reg,
}

/// Recover locals for a function whose control flow could not be parsed exactly.
///
/// Only values whose definition and use sit in the same straight-line run are renamed; any
/// branch, loop header, label, `goto` or `return` ends the run and clears the environment.
/// That makes the rewrite exact without needing a correct CFG: no value crosses a join.
fn recover_linear(lines: &mut Vec<PseudoLine>, is_64: bool) -> bool {
    let Some(signature) = lines.iter().position(|line| signature_line(&line.text)) else {
        return false;
    };
    if lines.last().map(|line| line.text.trim()) != Some("}") {
        return false;
    }
    let body_end = lines.len() - 1;
    if body_end <= signature + 1 {
        return false;
    }
    let mut vars: Vec<LinearVar> = Vec::new();
    let mut names: Vec<Option<String>> = Vec::new();
    let mut pools: HashMap<(u8, bool), Vec<String>> = HashMap::new();
    let mut declarations: Vec<(usize, String, String)> = Vec::new();
    let mut next_name = 1usize;
    let mut env = [NONE; REGS];
    let mut run_start = 0usize;
    let mut plans: Vec<LinearKind> = Vec::with_capacity(body_end - signature - 1);
    let mut changed = false;

    for line in lines.iter().take(body_end).skip(signature + 1) {
        let text = line.text.as_str();
        let trimmed = text.trim();
        if trimmed.starts_with("//") {
            plans.push(LinearKind::Control(Vec::new()));
            continue;
        }
        if !is_control_line(trimmed) {
            if !trimmed.ends_with(';') {
                // An unknown line: end the run rather than guess.
                finish_linear_run(
                    &vars,
                    &mut names,
                    &mut pools,
                    &mut declarations,
                    run_start,
                    &mut next_name,
                    is_64,
                );
                run_start = vars.len();
                plans.push(LinearKind::Control(Vec::new()));
                env = [NONE; REGS];
                continue;
            }
            let mut reads = Vec::new();
            let mut write = None;
            let mut call = None;
            let tokens: Vec<Token> = scan_tokens(text);
            let signed = text.contains("/* signed */");
            if let Some(assignment) = split_assignment(text) {
                let lhs = assignment.lhs;
                let rhs = assignment.rhs;
                let lhs_tokens: Vec<Token> = tokens
                    .iter()
                    .copied()
                    .filter(|token| token.start >= lhs.0 && token.end <= lhs.1)
                    .collect();
                let lhs_is_register = lhs_tokens.len() == 1
                    && lhs_tokens[0].start == lhs.0
                    && lhs_tokens[0].end == lhs.1;
                if lhs_is_register {
                    let token = lhs_tokens[0];
                    let full = full_width(token.reg, is_64);
                    let partial = is_partial(token.width, full);
                    let previous = env[token.reg as usize];
                    let compound = assignment.compound;
                    // A compound assignment reads and writes the same value, so it keeps the
                    // name it had. A fresh name would print an uninitialised `v2 -= x`.
                    let var = if compound.is_some() {
                        previous
                    } else {
                        let var = vars.len();
                        vars.push(LinearVar {
                            width: token.width,
                            signed: 0,
                            unsigned: 0,
                            reads: 0,
                            reg: token.reg,
                        });
                        names.push(None);
                        var
                    };
                    if var != NONE {
                        if partial && previous != NONE {
                            let prev = &mut vars[previous];
                            prev.width = prev.width.max(full);
                            prev.unsigned += 1;
                            prev.reads += 1;
                        }
                        if compound.is_some() && previous != NONE {
                            reads.push(LinearRead {
                                start: token.start,
                                end: token.end,
                                var: previous,
                                width: token.width,
                                signed,
                            });
                            let var = &mut vars[previous];
                            var.width = var.width.max(token.width);
                            if signed {
                                var.signed += 1;
                            } else {
                                var.unsigned += 1;
                            }
                            var.reads += 1;
                        }
                        write = Some(LinearWrite {
                            write: WriteOcc {
                                start: token.start,
                                reg: token.reg,
                                width: token.width,
                                offset: token.offset,
                                partial,
                                compound,
                                lhs,
                                rhs,
                                signed,
                                prev: NONE,
                            },
                            var,
                            prev: if partial && previous != NONE {
                                Some(previous)
                            } else {
                                None
                            },
                        });
                        env[token.reg as usize] = var;
                    } else {
                        env[token.reg as usize] = NONE;
                    }
                }
                for token in tokens {
                    if lhs_is_register
                        && token.start == lhs_tokens[0].start
                        && token.end == lhs_tokens[0].end
                    {
                        continue;
                    }
                    if let Some(var) = read_var(&mut vars, &env, token, signed) {
                        reads.push(LinearRead {
                            start: token.start,
                            end: token.end,
                            var,
                            width: token.width,
                            signed,
                        });
                    }
                }
            } else {
                for token in tokens {
                    if let Some(var) = read_var(&mut vars, &env, token, signed) {
                        reads.push(LinearRead {
                            start: token.start,
                            end: token.end,
                            var,
                            width: token.width,
                            signed,
                        });
                    }
                }
                if let Some(span) = call_expression(text) {
                    let var = vars.len();
                    vars.push(LinearVar {
                        width: 0,
                        signed: 0,
                        unsigned: 0,
                        reads: 0,
                        reg: Reg::Rax,
                    });
                    names.push(None);
                    env[Reg::Rax as usize] = var;
                    call = Some(LinearCall { span, var });
                }
            }
            if !reads.is_empty() || write.is_some() || call.is_some() {
                changed = true;
            }
            plans.push(LinearKind::Scalar { reads, write, call });
            continue;
        }
        // A control line ends the run. Conditions that execute on the path into the run are
        // renamed with the current environment; loop conditions are left alone because they
        // run again after the body modified the registers.
        let mut reads = Vec::new();
        let renames_condition = (trimmed.starts_with("if (") && !trimmed.starts_with("} else"))
            || trimmed.starts_with("switch (")
            || trimmed.starts_with("return");
        if renames_condition {
            let signed = text.contains("/* signed */");
            for token in scan_tokens(text) {
                if let Some(var) = read_var(&mut vars, &env, token, signed) {
                    reads.push(LinearRead {
                        start: token.start,
                        end: token.end,
                        var,
                        width: token.width,
                        signed,
                    });
                }
            }
        }
        finish_linear_run(
            &vars,
            &mut names,
            &mut pools,
            &mut declarations,
            run_start,
            &mut next_name,
            is_64,
        );
        run_start = vars.len();
        env = [NONE; REGS];
        plans.push(LinearKind::Control(reads));
    }
    finish_linear_run(
        &vars,
        &mut names,
        &mut pools,
        &mut declarations,
        run_start,
        &mut next_name,
        is_64,
    );
    if !changed {
        return false;
    }
    declarations.sort_by_key(|(number, _, _)| *number);
    // The pool hands a name to a later run once its value died, so the same name can be
    // declared twice; one declaration per name, with the location the first one had.
    declarations.dedup_by(|left, right| left.1 == right.1);

    let mut out: Vec<PseudoLine> = Vec::with_capacity(lines.len() + declarations.len());
    out.extend_from_slice(&lines[..=signature]);
    for (_, _, declaration) in &declarations {
        out.push(PseudoLine {
            addr: lines[signature].addr,
            text: declaration.clone(),
        });
    }
    for (offset, plan) in plans.iter().enumerate() {
        let line_index = signature + 1 + offset;
        let text = lines[line_index].text.as_str();
        let rendered = match plan {
            LinearKind::Control(reads) => apply_linear_reads(text, reads, &vars, &names),
            LinearKind::Scalar { reads, write, call } => {
                let mut edits = linear_edits(text, reads, &vars, &names);
                let mut rendered = match write {
                    Some(write) => {
                        let name = names[write.var].clone();
                        match name {
                            Some(name) => {
                                let rhs = render_range(
                                    text,
                                    write.write.rhs.0,
                                    write.write.rhs.1,
                                    &mut edits,
                                );
                                let prev = write.prev.and_then(|prev| names[prev].clone());
                                render_write_line(
                                    text,
                                    &write.write,
                                    &name,
                                    vars[write.var].width,
                                    vars[write.var].signed > 0 && vars[write.var].unsigned == 0,
                                    prev.as_deref(),
                                    &rhs,
                                    is_64,
                                )
                            }
                            None => apply_edits(text, &mut edits),
                        }
                    }
                    None => apply_edits(text, &mut edits),
                };
                if let Some(call) = call
                    && let Some(name) = names[call.var].clone()
                {
                    let at = call.span.0.min(rendered.len());
                    rendered.insert_str(at, &format!("{name} = "));
                }
                rendered
            }
        };
        out.push(PseudoLine {
            addr: lines[line_index].addr,
            text: rendered,
        });
    }
    out.push(lines[body_end].clone());
    *lines = out;
    true
}

fn finish_linear_run(
    vars: &[LinearVar],
    names: &mut [Option<String>],
    pools: &mut HashMap<(u8, bool), Vec<String>>,
    declarations: &mut Vec<(usize, String, String)>,
    run_start: usize,
    next_name: &mut usize,
    is_64: bool,
) {
    let mut assigned: Vec<((u8, bool), String)> = Vec::new();
    for id in run_start..vars.len() {
        let var = vars[id];
        if var.reads == 0 {
            continue;
        }
        let signed = var.signed > 0 && var.unsigned == 0;
        let key = (var.width, signed);
        let name = match pools.get_mut(&key).and_then(|pool| pool.pop()) {
            Some(name) => name,
            None => {
                let name = format!("v{}", *next_name);
                *next_name += 1;
                name
            }
        };
        let number: usize = name[1..].parse().unwrap_or(0);
        declarations.push((
            number,
            name.clone(),
            local_declaration(
                type_name(var.width, signed),
                &name,
                &local_home(var.reg, is_64),
            ),
        ));
        names[id] = Some(name.clone());
        assigned.push((key, name));
    }
    // The run is over, so these names are free for a later run of the same type. Returning
    // them keeps the declaration list proportional to the live values, not to the whole
    // function.
    for (key, name) in assigned {
        pools.entry(key).or_default().push(name);
    }
}

fn is_control_line(trimmed: &str) -> bool {
    trimmed.starts_with("if (")
        || trimmed.starts_with("} else")
        || trimmed.starts_with("while (")
        || trimmed.starts_with("do {")
        || trimmed.starts_with("} while")
        || trimmed.starts_with("switch (")
        || trimmed.starts_with("case ")
        || trimmed.starts_with("default")
        || trimmed.starts_with("goto ")
        || trimmed == "break;"
        || trimmed == "continue;"
        || trimmed.starts_with("return")
        || trimmed.starts_with("__asm(")
        || trimmed.starts_with('}')
        || trimmed.ends_with(':')
}

/// Record a read of `token` if the register currently holds a named value.
fn read_var(
    vars: &mut [LinearVar],
    env: &[usize; REGS],
    token: Token,
    signed: bool,
) -> Option<usize> {
    let var = env[token.reg as usize];
    if var == NONE {
        return None;
    }
    let meta = &mut vars[var];
    meta.width = meta.width.max(token.width);
    if signed {
        meta.signed += 1;
    } else {
        meta.unsigned += 1;
    }
    meta.reads += 1;
    Some(var)
}

fn linear_edits(
    text: &str,
    reads: &[LinearRead],
    vars: &[LinearVar],
    names: &[Option<String>],
) -> Vec<Edit> {
    let mut edits = Vec::with_capacity(reads.len());
    for read in reads {
        let Some(name) = &names[read.var] else {
            continue;
        };
        let var = vars[read.var];
        let signed = var.signed > 0 && var.unsigned == 0;
        let replacement = if read.width >= var.width && (signed == read.signed || read.width == 16)
        {
            name.clone()
        } else {
            format!("({}){name}", type_name(read.width, read.signed))
        };
        let _ = text;
        edits.push(Edit {
            start: read.start,
            end: read.end,
            text: replacement,
            order: 1,
        });
    }
    edits
}

fn apply_linear_reads(
    text: &str,
    reads: &[LinearRead],
    vars: &[LinearVar],
    names: &[Option<String>],
) -> String {
    let mut edits = linear_edits(text, reads, vars, names);
    apply_edits(text, &mut edits)
}

/// The signature line of a rendered function (`… ) {`), ignoring comments.
fn signature_line(text: &str) -> bool {
    let trimmed = text.trim_start();
    !trimmed.starts_with("//") && text.trim_end().ends_with(") {")
}

fn is_xmm(reg: Reg) -> bool {
    (reg as usize) >= 16
}

fn contains_register_name(text: &str) -> bool {
    scan_tokens(text).iter().any(|token| !is_xmm(token.reg))
}

/// The register effects of every `__asm` statement, in source order.
///
/// The lifter prints an `__asm` when it cannot model an instruction, so the printed text is
/// the only description of what happened. A small table recovers the common cases; anything
/// it does not know is treated as clobbering every general-purpose register, which keeps the
/// following values register-named instead of inventing a stale local.
fn asm_effects_of(lines: &[PseudoLine], offset: usize) -> HashMap<usize, (Vec<Reg>, Vec<Reg>)> {
    let mut effects = HashMap::new();
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.text.trim_start();
        if trimmed.starts_with("__asm(") {
            effects.insert(offset + index, asm_effects(trimmed));
        }
    }
    effects
}

fn asm_effects(text: &str) -> (Vec<Reg>, Vec<Reg>) {
    let body = text
        .strip_prefix("__asm(")
        .and_then(|rest| rest.split('"').nth(1))
        .unwrap_or("");
    let mut reads: Vec<Reg> = Vec::new();
    for token in scan_tokens(body) {
        if !reads.contains(&token.reg) {
            reads.push(token.reg);
        }
    }
    // Prefixes such as `rep stosw` carry the actual mnemonic after the prefix. Treating
    // `rep` as the mnemonic fell into the unknown-instruction catch-all and clobbered all
    // GPRs, even though a string store only updates RDI (and RCX for a repeat count).
    let mut lower = body.trim_start();
    loop {
        let before = lower;
        for prefix in ["lock ", "rep ", "repe ", "repne ", "repz ", "repnz "] {
            if let Some(rest) = lower.strip_prefix(prefix) {
                lower = rest.trim_start();
            }
        }
        if lower == before {
            break;
        }
    }
    let mnemonic = lower
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .next()
        .unwrap_or("");
    let operands = lower
        .split_once(' ')
        .map(|(_, rest)| rest)
        .unwrap_or("")
        .trim();
    let mut writes: Vec<Reg> = Vec::new();
    let mut push = |reg: Reg| {
        if !writes.contains(&reg) {
            writes.push(reg);
        }
    };
    let mut read = |reg: Reg| {
        if !reads.contains(&reg) {
            reads.push(reg);
        }
    };
    match mnemonic {
        "cmpxchg" => {
            read(Reg::Rax);
            push(Reg::Rax);
        }
        // A memory destination only writes memory; its addressing registers are reads. A
        // register destination is the first operand when it is a bare register.
        "mov" | "movzx" | "movsx" | "movsxd" | "bswap" => {
            if let Some(reg) = asm_operands(operands)
                .first()
                .and_then(|operand| asm_register_operand(operand))
            {
                push(reg);
            }
        }
        // XADD/XCHG update both a bare register operand and the second one; a memory form
        // still writes its register source (e.g. `xchg [r15+...], r14` writes r14, not the
        // r15 base register the old first-token shortcut mistook for the destination).
        "xadd" | "xchg" => {
            for operand in asm_operands(operands) {
                if let Some(reg) = asm_register_operand(operand) {
                    push(reg);
                }
            }
        }
        "rdtsc" => {
            push(Reg::Rax);
            push(Reg::Rdx);
        }
        "rdtscp" => {
            push(Reg::Rax);
            push(Reg::Rdx);
            push(Reg::Rcx);
        }
        "cpuid" => {
            read(Reg::Rax);
            read(Reg::Rcx);
            push(Reg::Rax);
            push(Reg::Rbx);
            push(Reg::Rcx);
            push(Reg::Rdx);
        }
        "xgetbv" => {
            read(Reg::Rcx);
            push(Reg::Rax);
            push(Reg::Rdx);
        }
        // MXCSR save/restore touches only the addressed memory/control register, never a
        // general-purpose result register.
        "stmxcsr" | "ldmxcsr" => {}
        // One-operand multiply/divide consume implicit accumulator registers even though
        // they are absent from the mnemonic text. Recording those reads keeps the setup
        // assignments (`eax = …`, `edx = 0`) alive for both L1 and typed L2.
        "mul" => {
            read(Reg::Rax);
            push(Reg::Rax);
            push(Reg::Rdx);
        }
        "div" | "idiv" => {
            read(Reg::Rax);
            read(Reg::Rdx);
            push(Reg::Rax);
            push(Reg::Rdx);
        }
        "imul" => {
            if operands.contains(',') {
                if let Some(reg) = asm_operands(operands)
                    .first()
                    .and_then(|operand| asm_register_operand(operand))
                {
                    push(reg);
                }
            } else {
                read(Reg::Rax);
                push(Reg::Rax);
                push(Reg::Rdx);
            }
        }
        // SETcc writes only the low byte of its destination operand and defines no full
        // GPR; treating it as an unknown instruction used to clobber every register.
        m if m.starts_with("set") => {
            if let Some(reg) = asm_operands(operands)
                .first()
                .and_then(|operand| asm_register_operand(operand))
            {
                push(reg);
            }
        }
        m if m.starts_with("stos") => {
            push(Reg::Rdi);
            push(Reg::Rcx);
        }
        m if m.starts_with("movs") || m.starts_with("lods") => {
            push(Reg::Rsi);
            push(Reg::Rdi);
            push(Reg::Rcx);
        }
        m if m.starts_with("scas") => {
            push(Reg::Rdi);
            push(Reg::Rcx);
        }
        m if m.starts_with("cmps") => {
            push(Reg::Rsi);
            push(Reg::Rdi);
            push(Reg::Rcx);
        }
        "push" | "pop" => push(Reg::Rsp),
        "cmova" | "cmovae" | "cmovb" | "cmovbe" | "cmove" | "cmovg" | "cmovge" | "cmovl"
        | "cmovle" | "cmovne" | "cmovns" | "cmovs" => {
            // Conditional writes preserve the destination, which the merge model does not
            // express; keeping the destination register-named is exact.
            if let Some(reg) = asm_operands(operands)
                .first()
                .and_then(|operand| asm_register_operand(operand))
            {
                push(reg);
            }
        }
        // String-compare SIMD writes live state implicitly: PCMPISTRI/PCMPESTRI produce the
        // index in ECX and flags. The mask forms write XMM0, which the local recovery does
        // not model as a scalar local today, so only the GPR output is recorded.
        "pcmpistri" | "pcmpestri" => push(Reg::Rcx),
        "pcmpistrm" | "pcmpestrm" => {}
        // A vector instruction's GPR result (`pmovmskb eax, xmm…`, `movmskps`, …) is its
        // first operand; XMM destinations are not scalar locals yet. Crucially, vector asm
        // does not clobber the general-purpose registers it reads through addressing modes.
        // The old catch-all marked every GPR clobbered, which broke loop induction variables
        // around `vmovdqu`/`pcmpeqb`/`pmovmskb` asm and left them raw after recovery.
        mnemonic if is_vector_instruction(mnemonic) => {
            if let Some(token) = scan_tokens(operands).first()
                && token.start == 0
                && token.offset == 0
                && !is_xmm(token.reg)
            {
                push(token.reg);
            }
        }
        "if" | "jmp" | "call" | "ret" | "nop" | "int" | "int3" => {}
        "prefetchw" | "prefetch" | "prefetchnta" | "prefetcht0" | "prefetcht1" | "prefetcht2" => {}
        _ => {
            // Unknown instruction: assume every GPR changed.
            for reg in 0..16 {
                push(reg_from_index(reg));
            }
        }
    }
    (reads, writes)
}

/// Operand text split at top-level commas; brackets/parentheses and quoted strings are kept
/// together so memory address arithmetic is not mistaken for additional operands.
fn asm_operands(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;
    let mut quoted: Option<char> = None;
    let mut escaped = false;
    for (index, ch) in text.char_indices() {
        if let Some(quote) = quoted {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == quote {
                quoted = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quoted = Some(ch),
            '[' | '(' | '{' => depth += 1,
            ']' | ')' | '}' => depth -= 1,
            ',' if depth == 0 => {
                out.push(text[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    let tail = text[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

/// The register written by an operand that is exactly a register (not `[reg+…]`, a memory
/// operand, or a compound expression).
fn asm_register_operand(operand: &str) -> Option<Reg> {
    let token = scan_tokens(operand).into_iter().next()?;
    (token.start == 0 && operand[token.end..].trim().is_empty()).then_some(token.reg)
}

/// Legacy SSE/AVX/AVX-512 instruction mnemonics whose operands are vector registers or
/// memory (not GPR results). This is deliberately syntax-shaped: a destination register,
/// when present, is the first operand and `pcmp*` implicit outputs are handled separately.
fn is_vector_instruction(mnemonic: &str) -> bool {
    mnemonic.starts_with('v')
        || mnemonic.starts_with('p')
        || matches!(
            mnemonic,
            "movaps"
                | "movapd"
                | "movups"
                | "movupd"
                | "movdqa"
                | "movdqu"
                | "movss"
                | "movsd"
                | "movhlps"
                | "movlhps"
                | "movmskps"
                | "movmskpd"
                | "movntps"
                | "movntpd"
                | "movntdq"
                | "movntdqa"
                | "lddqu"
                | "addps"
                | "addpd"
                | "subps"
                | "subpd"
                | "mulps"
                | "mulpd"
                | "divps"
                | "divpd"
                | "sqrtps"
                | "sqrtpd"
                | "sqrtss"
                | "sqrtsd"
                | "minps"
                | "minpd"
                | "maxps"
                | "maxpd"
                | "andps"
                | "andpd"
                | "andnps"
                | "andnpd"
                | "orps"
                | "orpd"
                | "xorps"
                | "xorpd"
                | "cmpps"
                | "cmppd"
                | "comiss"
                | "comisd"
                | "ucomiss"
                | "ucomisd"
                | "unpcklps"
                | "unpckhps"
                | "unpcklpd"
                | "unpckhpd"
                | "shufps"
                | "shufpd"
                | "maskmovdqu"
        )
}

fn reg_from_index(index: usize) -> Reg {
    match index {
        0 => Reg::Rax,
        1 => Reg::Rcx,
        2 => Reg::Rdx,
        3 => Reg::Rbx,
        4 => Reg::Rsp,
        5 => Reg::Rbp,
        6 => Reg::Rsi,
        7 => Reg::Rdi,
        8 => Reg::R8,
        9 => Reg::R9,
        10 => Reg::R10,
        11 => Reg::R11,
        12 => Reg::R12,
        13 => Reg::R13,
        14 => Reg::R14,
        _ => Reg::R15,
    }
}

// ---------------------------------------------------------------------------
// Registers and tokens
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Token {
    start: usize,
    end: usize,
    reg: Reg,
    /// Width in bytes (1, 2, 4, 8 or 16).
    width: u8,
    /// Bit offset inside the register (8 for `ah`/`ch`/`dh`/`bh`).
    offset: u8,
}

fn is_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

fn is_ident_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Register tokens outside strings and comments.
fn scan_tokens(text: &str) -> Vec<Token> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => break,
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            byte if is_ident_start(byte) => {
                let start = i;
                i += 1;
                while i < bytes.len() && is_ident_char(bytes[i]) {
                    i += 1;
                }
                // A word after a dot is the suffix of a symbol name (`__x86.get_pc_thunk.bx`,
                // `main.Type.Method`), not a register spelling.
                if start > 0 && bytes[start - 1] == b'.' {
                    continue;
                }
                if let Some((reg, width, offset)) = register_token(&text[start..i]) {
                    out.push(Token {
                        start,
                        end: i,
                        reg,
                        width,
                        offset,
                    });
                }
            }
            _ => i += 1,
        }
    }
    out
}

/// Map a printed register spelling (`r8d`, `esi`, `xmm3`, …) to its base register and view.
fn register_token(token: &str) -> Option<(Reg, u8, u8)> {
    let named = match token {
        "rax" => (Reg::Rax, 8, 0),
        "eax" => (Reg::Rax, 4, 0),
        "ax" => (Reg::Rax, 2, 0),
        "al" => (Reg::Rax, 1, 0),
        "ah" => (Reg::Rax, 1, 8),
        "rbx" => (Reg::Rbx, 8, 0),
        "ebx" => (Reg::Rbx, 4, 0),
        "bx" => (Reg::Rbx, 2, 0),
        "bl" => (Reg::Rbx, 1, 0),
        "bh" => (Reg::Rbx, 1, 8),
        "rcx" => (Reg::Rcx, 8, 0),
        "ecx" => (Reg::Rcx, 4, 0),
        "cx" => (Reg::Rcx, 2, 0),
        "cl" => (Reg::Rcx, 1, 0),
        "ch" => (Reg::Rcx, 1, 8),
        "rdx" => (Reg::Rdx, 8, 0),
        "edx" => (Reg::Rdx, 4, 0),
        "dx" => (Reg::Rdx, 2, 0),
        "dl" => (Reg::Rdx, 1, 0),
        "dh" => (Reg::Rdx, 1, 8),
        "rsp" => (Reg::Rsp, 8, 0),
        "esp" => (Reg::Rsp, 4, 0),
        "sp" => (Reg::Rsp, 2, 0),
        "spl" => (Reg::Rsp, 1, 0),
        "rbp" => (Reg::Rbp, 8, 0),
        "ebp" => (Reg::Rbp, 4, 0),
        "bp" => (Reg::Rbp, 2, 0),
        "bpl" => (Reg::Rbp, 1, 0),
        "rsi" => (Reg::Rsi, 8, 0),
        "esi" => (Reg::Rsi, 4, 0),
        "si" => (Reg::Rsi, 2, 0),
        "sil" => (Reg::Rsi, 1, 0),
        "rdi" => (Reg::Rdi, 8, 0),
        "edi" => (Reg::Rdi, 4, 0),
        "di" => (Reg::Rdi, 2, 0),
        "dil" => (Reg::Rdi, 1, 0),
        _ => {
            if let Some(rest) = token
                .strip_prefix("xmm")
                .or_else(|| token.strip_prefix("ymm"))
                .or_else(|| token.strip_prefix("zmm"))
            {
                let number: u8 = rest.parse().ok()?;
                let reg = match number {
                    0 => Reg::Xmm0,
                    1 => Reg::Xmm1,
                    2 => Reg::Xmm2,
                    3 => Reg::Xmm3,
                    4 => Reg::Xmm4,
                    5 => Reg::Xmm5,
                    6 => Reg::Xmm6,
                    7 => Reg::Xmm7,
                    8 => Reg::Xmm8,
                    9 => Reg::Xmm9,
                    10 => Reg::Xmm10,
                    11 => Reg::Xmm11,
                    12 => Reg::Xmm12,
                    13 => Reg::Xmm13,
                    14 => Reg::Xmm14,
                    15 => Reg::Xmm15,
                    _ => return None,
                };
                return Some((reg, 16, 0));
            }
            let rest = token.strip_prefix('r')?;
            let at = rest.find(|ch: char| ch.is_ascii_alphabetic());
            let (digits, suffix) = match at {
                Some(at) => (&rest[..at], &rest[at..]),
                None => (rest, ""),
            };
            let number: u8 = digits.parse().ok()?;
            let reg = match number {
                8 => Reg::R8,
                9 => Reg::R9,
                10 => Reg::R10,
                11 => Reg::R11,
                12 => Reg::R12,
                13 => Reg::R13,
                14 => Reg::R14,
                15 => Reg::R15,
                _ => return None,
            };
            let width = match suffix {
                "" => 8,
                "d" => 4,
                "w" => 2,
                "b" => 1,
                _ => return None,
            };
            (reg, width, 0)
        }
    };
    Some(named)
}

fn full_width(reg: Reg, is_64: bool) -> u8 {
    if (reg as usize) >= 16 {
        16
    } else if is_64 {
        8
    } else {
        4
    }
}

/// A write that leaves the rest of the register in place. A 32-bit write on x64 is a full
/// definition because the CPU zero-extends it into the 64-bit parent.
fn is_partial(width: u8, full: u8) -> bool {
    width < full && !(full == 8 && width == 4)
}

fn type_name(width: u8, signed: bool) -> &'static str {
    match (width, signed) {
        (16, _) => "__m128",
        (8, true) => "int64",
        (8, false) => "uint64",
        (4, true) => "int32",
        (4, false) => "uint32",
        (2, true) => "int16",
        (2, false) => "uint16",
        (1, true) => "int8",
        (1, false) => "uint8",
        _ => "uint64",
    }
}

/// Column where the IDA-style location comment after a local declaration starts.
///
/// IDA prints the storage of a recovered local next to its declaration (`__int64 v1;
/// // rax`), and a fixed column keeps the comments aligned although the names differ in
/// length.
const LOCATION_COLUMN: usize = 50;

/// The register a recovered local lives in, spelled like the view spells registers.
///
/// 64-bit code always names the full register, the way IDA writes `// rbx` for a 4-byte
/// local too (`unsigned int v2; // rbx`); x86 uses the 32-bit view, which is the only one
/// there.
fn local_home(reg: Reg, is_64: bool) -> String {
    if is_64 {
        reg.name64().to_owned()
    } else {
        reg.name_width(4).to_owned()
    }
}

/// A declaration line followed by the location comment: `    uint64 v3;` → `… v3;  // rax`.
///
/// Shared with the stack-slot declarations, which use the same column and comment shape.
pub(crate) fn local_declaration(ty: &str, name: &str, home: &str) -> String {
    let head = format!("    {ty} {name};");
    let padding = LOCATION_COLUMN.saturating_sub(head.len()).max(1);
    format!("{head}{}// {home}", " ".repeat(padding))
}

// ---------------------------------------------------------------------------
// Line parsing
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Top,
    IfBody,
    DoBody,
}

enum Item {
    Simple {
        line: usize,
        asm: bool,
    },
    If {
        line: usize,
        then: Vec<Item>,
        els: Option<Vec<Item>>,
    },
    While {
        line: usize,
        body: Vec<Item>,
    },
    DoWhile {
        body: Vec<Item>,
        line: usize,
    },
    InlineIf {
        line: usize,
        cond: (usize, usize),
        body: InlineBody,
        body_span: (usize, usize),
    },
    Switch {
        line: usize,
        cases: Vec<Vec<Item>>,
        has_default: bool,
    },
    Label {
        line: usize,
        name: String,
    },
    Goto {
        line: usize,
        target: String,
    },
    Break {
        line: usize,
    },
    Continue {
        line: usize,
    },
    Return {
        line: usize,
    },
    Comment,
}

enum InlineBody {
    Goto(String),
    Break,
    Continue,
    Return,
}

struct Parser<'a> {
    lines: &'a [PseudoLine],
    pos: usize,
    end: usize,
}

impl Parser<'_> {
    fn parse_block(&mut self, stop: Stop) -> Option<Vec<Item>> {
        let mut items = Vec::new();
        loop {
            if self.pos >= self.end {
                return match stop {
                    Stop::Top => Some(items),
                    _ => None,
                };
            }
            let trimmed = self.lines[self.pos].text.trim().to_owned();
            match stop {
                Stop::Top if trimmed == "}" => return Some(items),
                Stop::IfBody if trimmed == "}" || trimmed.starts_with("} else") => {
                    return Some(items);
                }
                Stop::DoBody if trimmed.starts_with("} while") => return Some(items),
                _ => {}
            }
            if trimmed == "}" || trimmed.starts_with("} ") {
                return None;
            }
            items.push(self.parse_item()?);
        }
    }

    fn parse_item(&mut self) -> Option<Item> {
        let line = self.pos;
        let trimmed = self.lines[line].text.trim().to_owned();
        if trimmed.starts_with("//") || trimmed.starts_with("/*") {
            self.pos += 1;
            return Some(Item::Comment);
        }
        if trimmed.starts_with("do {") {
            return self.parse_do();
        }
        if trimmed.starts_with("if (") {
            if trimmed.ends_with('{') {
                return self.parse_if();
            }
            if trimmed.ends_with(';') {
                return self.parse_inline_if();
            }
            return None;
        }
        if trimmed.starts_with("while (") && trimmed.ends_with('{') {
            return self.parse_while();
        }
        if trimmed.starts_with("switch (") && trimmed.ends_with('{') {
            return self.parse_switch();
        }
        if trimmed.starts_with("for (")
            || trimmed.starts_with("case ")
            || trimmed.starts_with("default")
        {
            return None;
        }
        if trimmed == "{" {
            return None;
        }
        if trimmed.starts_with("__asm(") {
            if !trimmed.ends_with(");") {
                return None;
            }
            self.pos += 1;
            return Some(Item::Simple { line, asm: true });
        }
        if trimmed == "break;" {
            self.pos += 1;
            return Some(Item::Break { line });
        }
        if trimmed == "continue;" {
            self.pos += 1;
            return Some(Item::Continue { line });
        }
        if trimmed == "return;" || trimmed.starts_with("return ") {
            if !trimmed.ends_with(';') {
                return None;
            }
            self.pos += 1;
            return Some(Item::Return { line });
        }
        if let Some(rest) = trimmed.strip_prefix("goto ") {
            let target = rest.strip_suffix(';')?;
            if !is_identifier(target) {
                return None;
            }
            self.pos += 1;
            return Some(Item::Goto {
                line,
                target: target.to_owned(),
            });
        }
        if let Some(name) = trimmed.strip_suffix(':')
            && is_identifier(name)
        {
            self.pos += 1;
            return Some(Item::Label {
                line,
                name: name.to_owned(),
            });
        }
        if trimmed.ends_with(';') {
            self.pos += 1;
            return Some(Item::Simple { line, asm: false });
        }
        None
    }

    fn parse_if(&mut self) -> Option<Item> {
        let line = self.pos;
        parenthesized(&self.lines[line].text, "if")?;
        self.pos += 1;
        let then = self.parse_block(Stop::IfBody)?;
        if self.pos >= self.end {
            return None;
        }
        let trimmed = self.lines[self.pos].text.trim().to_owned();
        if trimmed == "}" {
            self.pos += 1;
            return Some(Item::If {
                line,
                then,
                els: None,
            });
        }
        if trimmed == "} else {" {
            self.pos += 1;
            let els = self.parse_block(Stop::IfBody)?;
            if self.pos >= self.end || self.lines[self.pos].text.trim() != "}" {
                return None;
            }
            self.pos += 1;
            return Some(Item::If {
                line,
                then,
                els: Some(els),
            });
        }
        if trimmed.starts_with("} else if") {
            let nested = self.parse_if()?;
            return Some(Item::If {
                line,
                then,
                els: Some(vec![nested]),
            });
        }
        None
    }

    fn parse_while(&mut self) -> Option<Item> {
        let line = self.pos;
        parenthesized(&self.lines[line].text, "while")?;
        self.pos += 1;
        let body = self.parse_block(Stop::IfBody)?;
        if self.pos >= self.end || self.lines[self.pos].text.trim() != "}" {
            return None;
        }
        self.pos += 1;
        Some(Item::While { line, body })
    }

    fn parse_switch(&mut self) -> Option<Item> {
        let line = self.pos;
        parenthesized(&self.lines[line].text, "switch")?;
        self.pos += 1;
        let mut cases = Vec::new();
        let mut has_default = false;
        loop {
            if self.pos >= self.end {
                return None;
            }
            let trimmed = self.lines[self.pos].text.trim().to_owned();
            if trimmed == "}" {
                self.pos += 1;
                break;
            }
            let is_case = trimmed.starts_with("case ");
            let is_default = trimmed.starts_with("default");
            if (!is_case && !is_default) || !trimmed.ends_with('{') {
                // Statements after the last case are dead when every arm transfers control;
                // they are skipped rather than making the whole function fall back. A
                // control line could open a block we cannot skip safely, so only simple
                // statements are ignored.
                if !is_case && !is_default && trimmed.ends_with(';') {
                    self.pos += 1;
                    continue;
                }
                return None;
            }
            has_default |= is_default;
            self.pos += 1;
            let body = self.parse_block(Stop::IfBody)?;
            if self.pos >= self.end || self.lines[self.pos].text.trim() != "}" {
                return None;
            }
            self.pos += 1;
            cases.push(body);
        }
        Some(Item::Switch {
            line,
            cases,
            has_default,
        })
    }

    fn parse_do(&mut self) -> Option<Item> {
        self.pos += 1;
        let body = self.parse_block(Stop::DoBody)?;
        if self.pos >= self.end {
            return None;
        }
        let text = &self.lines[self.pos].text;
        let trimmed = text.trim();
        if !trimmed.starts_with("} while (") || !trimmed.ends_with(");") {
            return None;
        }
        parenthesized(text, "while")?;
        let line = self.pos;
        self.pos += 1;
        Some(Item::DoWhile { body, line })
    }

    fn parse_inline_if(&mut self) -> Option<Item> {
        let line = self.pos;
        let text = &self.lines[line].text;
        let (open, close) = parenthesized(text, "if")?;
        let cond = (open + 1, close);
        let rest_start = close + 1;
        let rest = &text[rest_start..];
        let body_text = rest.trim_start();
        let body_start = rest_start + (rest.len() - body_text.len());
        let body = if body_text == "break;" {
            InlineBody::Break
        } else if body_text == "continue;" {
            InlineBody::Continue
        } else if body_text == "return;" || body_text.starts_with("return ") {
            InlineBody::Return
        } else {
            let target = body_text.strip_prefix("goto ")?.strip_suffix(';')?;
            if !is_identifier(target) {
                return None;
            }
            InlineBody::Goto(target.to_owned())
        };
        self.pos += 1;
        Some(Item::InlineIf {
            line,
            cond,
            body,
            body_span: (body_start, text.len()),
        })
    }
}

fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// The byte range between the `(` and `)` that follow `keyword`.
fn parenthesized(text: &str, keyword: &str) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut search = 0;
    let at = loop {
        let found = text[search..].find(keyword)? + search;
        let before = found == 0 || !is_ident_char(bytes[found - 1]);
        let after = found + keyword.len();
        let after_ok = after >= bytes.len() || !is_ident_char(bytes[after]);
        if before && after_ok {
            break found;
        }
        search = after;
    };
    let open = text[at..].find('(')? + at;
    let close = matching_paren(text, open)?;
    Some((open, close))
}

fn matching_paren(text: &str, open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut quoted = false;
    let mut escaped = false;
    for (index, byte) in bytes.iter().enumerate().skip(open) {
        let ch = *byte as char;
        if quoted {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                quoted = false;
            }
            continue;
        }
        match ch {
            '"' => quoted = true,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

struct Assignment {
    lhs: (usize, usize),
    rhs: (usize, usize),
    compound: Option<&'static str>,
}

/// Split a top-level assignment (`x = y;`, `x += y;`) into its spans.
fn split_assignment(text: &str) -> Option<Assignment> {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut quoted = false;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let ch = bytes[i] as char;
        if quoted {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                quoted = false;
            }
            i += 1;
            continue;
        }
        match ch {
            '"' => quoted = true,
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            '=' if depth == 0 => {
                if bytes.get(i + 1) == Some(&b'=') {
                    i += 2;
                    continue;
                }
                let previous = i.checked_sub(1).map(|at| bytes[at] as char);
                if matches!(previous, Some('=' | '!' | '<' | '>')) {
                    i += 1;
                    continue;
                }
                let compound = match previous {
                    Some('+') => Some("+"),
                    Some('-') => Some("-"),
                    Some('*') => Some("*"),
                    Some('/') => Some("/"),
                    Some('%') => Some("%"),
                    Some('&') => Some("&"),
                    Some('|') => Some("|"),
                    Some('^') => Some("^"),
                    Some('<') if i >= 2 && bytes[i - 2] == b'<' => Some("<<"),
                    Some('>') if i >= 2 && bytes[i - 2] == b'>' => Some(">>"),
                    _ => None,
                };
                let op_start = if compound.is_some() {
                    if matches!(compound, Some("<<" | ">>")) {
                        i - 2
                    } else {
                        i - 1
                    }
                } else {
                    i
                };
                let lhs = trim_span(text, 0, op_start);
                let mut rhs_end = text.len();
                while rhs_end > i + 1 && bytes[rhs_end - 1].is_ascii_whitespace() {
                    rhs_end -= 1;
                }
                if rhs_end > i + 1 && bytes[rhs_end - 1] == b';' {
                    rhs_end -= 1;
                }
                let rhs = trim_span(text, i + 1, rhs_end);
                if lhs.0 >= lhs.1 || rhs.0 >= rhs.1 {
                    return None;
                }
                return Some(Assignment { lhs, rhs, compound });
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn trim_span(text: &str, start: usize, end: usize) -> (usize, usize) {
    let bytes = text.as_bytes();
    let mut start = start.min(bytes.len());
    let mut end = end.min(bytes.len());
    while start < end && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    while end > start && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    (start, end)
}

// ---------------------------------------------------------------------------
// Control-flow graph
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeKind {
    Simple,
    Cond,
    Return,
    Goto,
    Label,
    Break,
    Continue,
    Exit,
}

#[derive(Clone, Copy)]
struct ReadOcc {
    start: usize,
    end: usize,
    reg: Reg,
    width: u8,
    signed: bool,
    var: usize,
}

struct WriteOcc {
    start: usize,
    reg: Reg,
    width: u8,
    offset: u8,
    partial: bool,
    compound: Option<&'static str>,
    lhs: (usize, usize),
    rhs: (usize, usize),
    signed: bool,
    prev: usize,
}

struct Node {
    line: usize,
    range: (usize, usize),
    kind: NodeKind,
    succ: Vec<usize>,
    asm: bool,
    reads: Vec<ReadOcc>,
    write: Option<WriteOcc>,
    call: bool,
    call_span: (usize, usize),
    write_var: usize,
    call_var: usize,
    call_used: bool,
    asm_reads: Vec<Reg>,
    asm_writes: Vec<Reg>,
    asm_write_vars: Vec<(Reg, usize)>,
}

struct LoopCtx {
    break_to: usize,
    continue_to: Option<usize>,
}

struct Builder {
    nodes: Vec<Node>,
    labels: HashMap<String, usize>,
    gotos: Vec<(usize, String)>,
    broken: bool,
}

impl Builder {
    fn new() -> Self {
        Builder {
            nodes: Vec::new(),
            labels: HashMap::new(),
            gotos: Vec::new(),
            broken: false,
        }
    }

    fn push(&mut self, line: usize, start: usize, end: usize, kind: NodeKind) -> usize {
        self.nodes.push(Node {
            line,
            range: (start, end),
            kind,
            succ: Vec::new(),
            asm: false,
            reads: Vec::new(),
            write: None,
            call: false,
            call_span: (0, 0),
            write_var: NONE,
            call_var: NONE,
            call_used: false,
            asm_reads: Vec::new(),
            asm_writes: Vec::new(),
            asm_write_vars: Vec::new(),
        });
        self.nodes.len() - 1
    }

    fn flatten(&mut self, items: &[Item], after: usize, loops: &mut Vec<LoopCtx>) -> usize {
        let mut next = after;
        for item in items.iter().rev() {
            next = self.flatten_item(item, next, loops);
        }
        next
    }

    fn flatten_item(&mut self, item: &Item, after: usize, loops: &mut Vec<LoopCtx>) -> usize {
        match item {
            Item::Comment => after,
            Item::Simple { line, asm } => {
                let text_len = 0;
                let id = self.push(*line, text_len, text_len, NodeKind::Simple);
                self.nodes[id].asm = *asm;
                self.nodes[id].succ = vec![after];
                id
            }
            Item::Return { line } => self.push(*line, 0, 0, NodeKind::Return),
            Item::Break { line } => {
                let id = self.push(*line, 0, 0, NodeKind::Break);
                match loops.last() {
                    Some(ctx) => self.nodes[id].succ = vec![ctx.break_to],
                    None => self.broken = true,
                }
                id
            }
            Item::Continue { line } => {
                let id = self.push(*line, 0, 0, NodeKind::Continue);
                match loops.iter().rev().find_map(|ctx| ctx.continue_to) {
                    Some(target) => self.nodes[id].succ = vec![target],
                    None => self.broken = true,
                }
                id
            }
            Item::Label { line, name } => {
                let id = self.push(*line, 0, 0, NodeKind::Label);
                self.nodes[id].succ = vec![after];
                if self.labels.insert(name.clone(), id).is_some() {
                    self.broken = true;
                }
                id
            }
            Item::Goto { line, target } => {
                let id = self.push(*line, 0, 0, NodeKind::Goto);
                self.gotos.push((id, target.clone()));
                id
            }
            Item::If { line, then, els } => {
                let id = self.push(*line, 0, 0, NodeKind::Cond);
                let then_entry = self.flatten(then, after, loops);
                let else_entry = match els {
                    Some(els) => self.flatten(els, after, loops),
                    None => after,
                };
                self.nodes[id].succ = vec![then_entry, else_entry];
                id
            }
            Item::While { line, body } => {
                let id = self.push(*line, 0, 0, NodeKind::Cond);
                loops.push(LoopCtx {
                    break_to: after,
                    continue_to: Some(id),
                });
                let body_entry = self.flatten(body, id, loops);
                loops.pop();
                self.nodes[id].succ = vec![body_entry, after];
                id
            }
            Item::DoWhile { body, line } => {
                let id = self.push(*line, 0, 0, NodeKind::Cond);
                loops.push(LoopCtx {
                    break_to: after,
                    continue_to: Some(id),
                });
                let body_entry = self.flatten(body, id, loops);
                loops.pop();
                self.nodes[id].succ = vec![body_entry, after];
                body_entry
            }
            Item::Switch {
                line,
                cases,
                has_default,
            } => {
                let id = self.push(*line, 0, 0, NodeKind::Cond);
                loops.push(LoopCtx {
                    break_to: after,
                    continue_to: None,
                });
                let mut entries = Vec::with_capacity(cases.len() + 1);
                for case in cases {
                    entries.push(self.flatten(case, after, loops));
                }
                loops.pop();
                if !has_default {
                    entries.push(after);
                }
                self.nodes[id].succ = entries;
                id
            }
            Item::InlineIf {
                line,
                cond,
                body,
                body_span,
            } => {
                let cond_id = self.push(*line, cond.0, cond.1, NodeKind::Cond);
                let (kind, target) = match body {
                    InlineBody::Goto(target) => (NodeKind::Goto, Some(target.clone())),
                    InlineBody::Break => (NodeKind::Break, None),
                    InlineBody::Continue => (NodeKind::Continue, None),
                    InlineBody::Return => (NodeKind::Return, None),
                };
                let body_id = self.push(*line, body_span.0, body_span.1, kind);
                match kind {
                    NodeKind::Goto => {
                        if let Some(target) = target {
                            self.gotos.push((body_id, target));
                        }
                    }
                    NodeKind::Break => match loops.last() {
                        Some(ctx) => self.nodes[body_id].succ = vec![ctx.break_to],
                        None => self.broken = true,
                    },
                    NodeKind::Continue => {
                        match loops.iter().rev().find_map(|ctx| ctx.continue_to) {
                            Some(target) => self.nodes[body_id].succ = vec![target],
                            None => self.broken = true,
                        }
                    }
                    _ => {}
                }
                self.nodes[cond_id].succ = vec![body_id, after];
                cond_id
            }
        }
    }

    fn resolve_gotos(&mut self) -> bool {
        for (node, target) in self.gotos.drain(..) {
            let Some(&label) = self.labels.get(&target) else {
                return false;
            };
            self.nodes[node].succ = vec![label];
        }
        true
    }

    fn scan(
        &mut self,
        lines: &[PseudoLine],
        is_64: bool,
        effects: &HashMap<usize, (Vec<Reg>, Vec<Reg>)>,
    ) {
        for index in 0..self.nodes.len() {
            let (line, kind, asm, (start, end)) = {
                let node = &self.nodes[index];
                (node.line, node.kind, node.asm, node.range)
            };
            if kind == NodeKind::Exit {
                continue;
            }
            if asm {
                if let Some((reads, writes)) = effects.get(&line) {
                    let node = &mut self.nodes[index];
                    node.asm_reads = reads.clone();
                    node.asm_writes = writes.clone();
                }
                continue;
            }
            let (start, end) = if start == end {
                (0, lines[line].text.len())
            } else {
                (start, end)
            };
            let text = &lines[line].text;
            if start >= end || end > text.len() {
                continue;
            }
            if matches!(
                kind,
                NodeKind::Label | NodeKind::Goto | NodeKind::Break | NodeKind::Continue
            ) {
                continue;
            }
            let signed = text.contains("/* signed */");
            let tokens: Vec<Token> = scan_tokens(&text[start..end])
                .into_iter()
                .map(|mut token| {
                    token.start += start;
                    token.end += start;
                    token
                })
                .collect();
            let mut reads = Vec::new();
            let mut write = None;
            let mut call = false;
            let mut call_span = (0, 0);
            if kind == NodeKind::Simple {
                if let Some(assignment) = split_assignment(&text[start..end]) {
                    let lhs = (start + assignment.lhs.0, start + assignment.lhs.1);
                    let rhs = (start + assignment.rhs.0, start + assignment.rhs.1);
                    let lhs_tokens: Vec<Token> = tokens
                        .iter()
                        .copied()
                        .filter(|token| token.start >= lhs.0 && token.end <= lhs.1)
                        .collect();
                    let lhs_is_register = lhs_tokens.len() == 1
                        && lhs_tokens[0].start == lhs.0
                        && lhs_tokens[0].end == lhs.1;
                    if lhs_is_register {
                        let token = lhs_tokens[0];
                        let full = full_width(token.reg, is_64);
                        write = Some(WriteOcc {
                            start: token.start,
                            reg: token.reg,
                            width: token.width,
                            offset: token.offset,
                            partial: is_partial(token.width, full),
                            compound: assignment.compound,
                            lhs,
                            rhs,
                            signed,
                            prev: NONE,
                        });
                        if assignment.compound.is_some() {
                            reads.push(ReadOcc {
                                start: token.start,
                                end: token.end,
                                reg: token.reg,
                                width: token.width,
                                signed,
                                var: NONE,
                            });
                        }
                    }
                    for token in tokens {
                        if lhs_is_register
                            && token.start == lhs_tokens[0].start
                            && token.end == lhs_tokens[0].end
                        {
                            continue;
                        }
                        reads.push(ReadOcc {
                            start: token.start,
                            end: token.end,
                            reg: token.reg,
                            width: token.width,
                            signed,
                            var: NONE,
                        });
                    }
                } else {
                    for token in tokens {
                        reads.push(ReadOcc {
                            start: token.start,
                            end: token.end,
                            reg: token.reg,
                            width: token.width,
                            signed,
                            var: NONE,
                        });
                    }
                    if let Some(span) = call_expression(&text[start..end]) {
                        call = true;
                        call_span = (start + span.0, start + span.1);
                    }
                }
            } else {
                for token in tokens {
                    reads.push(ReadOcc {
                        start: token.start,
                        end: token.end,
                        reg: token.reg,
                        width: token.width,
                        signed,
                        var: NONE,
                    });
                }
            }
            let node = &mut self.nodes[index];
            node.reads = reads;
            node.write = write;
            node.call = call;
            node.call_span = call_span;
        }
    }
}

/// The span of a call expression that makes up a whole statement (`f(a);`, `(*p)();`).
fn call_expression(text: &str) -> Option<(usize, usize)> {
    let start = text.len() - text.trim_start().len();
    let trimmed = text.trim();
    if !trimmed.ends_with(");") {
        return None;
    }
    let body = &text[start..start + trimmed.len()];
    let mut found = body.starts_with("(*");
    if !found {
        let bytes = body.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if is_ident_start(bytes[i]) {
                let ident_start = i;
                i += 1;
                while i < bytes.len() && is_ident_char(bytes[i]) {
                    i += 1;
                }
                let ident = &body[ident_start..i];
                let mut after = i;
                while after < bytes.len() && bytes[after] == b' ' {
                    after += 1;
                }
                if bytes.get(after) == Some(&b'(') && !is_non_call_identifier(ident) {
                    found = true;
                    break;
                }
            } else {
                i += 1;
            }
        }
    }
    if !found {
        return None;
    }
    Some((start, start + trimmed.len() - 1))
}

fn is_non_call_identifier(ident: &str) -> bool {
    matches!(
        ident,
        "if" | "while"
            | "switch"
            | "for"
            | "return"
            | "sizeof"
            | "__asm"
            | "ror"
            | "rol"
            | "rcl"
            | "rcr"
            | "ctz"
            | "clz"
            | "popcnt"
            | "bswap"
            | "int8"
            | "int16"
            | "int32"
            | "int64"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "void"
            | "char"
            | "short"
            | "int"
            | "long"
            | "unsigned"
            | "signed"
            | "float"
            | "double"
            | "__m128"
    )
}

// ---------------------------------------------------------------------------
// Value flow
// ---------------------------------------------------------------------------

struct Vars {
    parent: Vec<usize>,
    width: Vec<u8>,
    /// Widest width at which the value is *read*. A definition can be wider than any read
    /// (the compiler works in a 32- or 64-bit register); declaring the local at the observed
    /// width truncates exactly as the register write did.
    observed: Vec<u8>,
    signed: Vec<u32>,
    unsigned: Vec<u32>,
    /// A value produced by a machine instruction the lifter could not model. It has no C
    /// variable behind it, so it is printed with its register name until overwritten.
    raw: Vec<bool>,
    entry: [usize; REGS],
}

impl Vars {
    fn new() -> Self {
        Vars {
            parent: Vec::new(),
            width: Vec::new(),
            observed: Vec::new(),
            signed: Vec::new(),
            unsigned: Vec::new(),
            raw: Vec::new(),
            entry: [NONE; REGS],
        }
    }

    fn new_var(&mut self, width: u8) -> usize {
        let id = self.parent.len();
        self.parent.push(id);
        self.width.push(width);
        self.observed.push(0);
        self.signed.push(0);
        self.unsigned.push(0);
        self.raw.push(false);
        id
    }

    fn new_raw_var(&mut self, width: u8) -> usize {
        let id = self.new_var(width);
        self.raw[id] = true;
        id
    }

    fn find(&mut self, value: usize) -> usize {
        let mut root = value;
        while self.parent[root] != root {
            root = self.parent[root];
        }
        let mut current = value;
        while self.parent[current] != root {
            let next = self.parent[current];
            self.parent[current] = root;
            current = next;
        }
        root
    }

    fn union(&mut self, left: usize, right: usize) -> usize {
        let left = self.find(left);
        let right = self.find(right);
        if left == right {
            return left;
        }
        self.parent[right] = left;
        left
    }

    fn add_use(&mut self, var: usize, width: u8, signed: bool) {
        self.width[var] = self.width[var].max(width);
        self.observed[var] = self.observed[var].max(width);
        if signed {
            self.signed[var] += 1;
        } else {
            self.unsigned[var] += 1;
        }
    }

    /// A definition widens the value but must not affect its inferred signedness.
    fn add_def(&mut self, var: usize, width: u8) {
        self.width[var] = self.width[var].max(width);
    }
}

/// Remember `reg` as the register the local `root` was born in, unless an earlier
/// definition already named one. `key` is the occurrence's `(line, column)` in the text.
fn record_home(
    homes: &mut [Option<(usize, usize, Reg)>],
    root: usize,
    key: (usize, usize),
    reg: Reg,
) {
    if homes[root].is_none_or(|(line, start, _)| key < (line, start)) {
        homes[root] = Some((key.0, key.1, reg));
    }
}

struct Program {
    nodes: Vec<Node>,
    /// Final union-find root of every original variable id.
    roots: Vec<usize>,
    widths: Vec<u8>,
    signed: Vec<bool>,
    raw: Vec<bool>,
    names: Vec<Option<String>>,
    declarations: Vec<String>,
    is_64: bool,
}

impl Program {
    fn analyze(
        nodes: Vec<Node>,
        _entry: usize,
        is_64: bool,
        sysv: bool,
        lines: &[PseudoLine],
    ) -> Option<Self> {
        let count = nodes.len();
        if count == 0 {
            return None;
        }
        let mut preds = vec![Vec::new(); count];
        for (index, node) in nodes.iter().enumerate() {
            for &succ in &node.succ {
                if succ < count {
                    preds[succ].push(index);
                }
            }
        }
        // Liveness over register families (a u64 bit per family).
        let mut uses = vec![0u64; count];
        let mut kill = vec![0u64; count];
        for (index, node) in nodes.iter().enumerate() {
            for read in &node.reads {
                uses[index] |= 1u64 << (read.reg as usize);
            }
            for read in &node.asm_reads {
                uses[index] |= 1u64 << (*read as usize);
            }
            if let Some(write) = &node.write {
                if write.partial {
                    uses[index] |= 1u64 << (write.reg as usize);
                } else {
                    kill[index] |= 1u64 << (write.reg as usize);
                }
            }
            for write in &node.asm_writes {
                kill[index] |= 1u64 << (*write as usize);
            }
            if node.call {
                kill[index] |= 1u64 << (Reg::Rax as usize);
            }
        }
        let mut live_in = vec![0u64; count];
        let mut queued = vec![true; count];
        let mut queue: std::collections::VecDeque<usize> = (0..count).rev().collect();
        let mut steps = 0usize;
        while let Some(index) = queue.pop_front() {
            queued[index] = false;
            steps += 1;
            if steps > 20_000_000 {
                return None;
            }
            let mut out = 0u64;
            for &succ in &nodes[index].succ {
                out |= live_in[succ];
            }
            let inn = uses[index] | (out & !kill[index]);
            if inn == live_in[index] {
                continue;
            }
            live_in[index] = inn;
            for &pred in &preds[index] {
                if !queued[pred] {
                    queued[pred] = true;
                    queue.push_back(pred);
                }
            }
        }
        let mut live_out = vec![0u64; count];
        for index in 0..count {
            for &succ in &nodes[index].succ {
                live_out[index] |= live_in[succ];
            }
        }
        let mut vars = Vars::new();
        let mut nodes = nodes;
        for node in &mut nodes {
            if let Some(write) = &node.write
                && write.compound.is_none()
            {
                // `rsp` is bookkeeping, not a source variable: its writes are often
                // hidden by the printer, so naming it would leave a read without a
                // definition.
                node.write_var = if sysv && write.reg == Reg::Rsp {
                    vars.new_raw_var(write.width)
                } else {
                    vars.new_var(write.width)
                };
            }
            if node.call {
                node.call_var = vars.new_var(0);
            }
            let mut asm_vars = Vec::with_capacity(node.asm_writes.len());
            for reg in &node.asm_writes {
                let width = full_width(*reg, is_64);
                asm_vars.push((*reg, vars.new_raw_var(width)));
            }
            node.asm_write_vars = asm_vars;
        }
        for index in 0..nodes.len() {
            if nodes[index].call_var != NONE {
                nodes[index].call_used = live_out[index] & (1u64 << (Reg::Rax as usize)) != 0;
            }
        }

        let mut entry_map = [NONE; REGS];
        // A register the body never writes still holds the value it had on entry. That is a
        // machine value, not a local: naming it `vN` would print a read of an undefined
        // variable. Keep its register spelling instead (argument registers are already
        // replaced by `argN` in the text, so they do not reach this path).
        let mut defined = [false; REGS];
        for node in &nodes {
            if let Some(write) = &node.write
                && !write.partial
            {
                defined[write.reg as usize] = true;
            }
            for reg in &node.asm_writes {
                defined[*reg as usize] = true;
            }
        }
        for (reg, slot) in entry_map.iter_mut().enumerate() {
            *slot = if !sysv || (defined[reg] && reg != Reg::Rsp as usize) {
                vars.new_var(0)
            } else {
                vars.new_raw_var(full_width(reg_from_index(reg), is_64))
            };
            vars.entry[reg] = *slot;
        }
        let mut ins = vec![[NONE; REGS]; count];
        let mut outs = vec![[NONE; REGS]; count];
        let mut computed = vec![false; count];
        let mut queued = vec![true; count];
        let mut queue: std::collections::VecDeque<usize> = (0..count).collect();
        let mut steps = 0usize;
        while let Some(index) = queue.pop_front() {
            queued[index] = false;
            steps += 1;
            if steps > 20_000_000 {
                return None;
            }
            let new_in = if preds[index].is_empty() {
                entry_map
            } else {
                let mut map = [NONE; REGS];
                for reg in 0..REGS {
                    if live_in[index] & (1u64 << reg) == 0 {
                        continue;
                    }
                    let mut values = Vec::new();
                    let mut merged_raw = false;
                    let mut merged_named = false;
                    for &pred in &preds[index] {
                        let value = outs[pred][reg];
                        if value == NONE {
                            continue;
                        }
                        let root = vars.find(value);
                        if vars.raw[root] {
                            merged_raw = true;
                        } else {
                            merged_named = true;
                        }
                        values.push(root);
                    }
                    if values.is_empty() {
                        map[reg] = NONE;
                    } else if merged_raw && merged_named {
                        // One path's value came out of an unmodelled instruction. The join
                        // itself is unknown (reads here stay register-shaped), but the named
                        // definitions before it must not be tainted: do not union the two
                        // kinds, or the whole web turns raw.
                        map[reg] = vars.new_raw_var(0);
                    } else {
                        let mut merged = values[0];
                        for value in &values[1..] {
                            merged = vars.union(merged, *value);
                        }
                        let root = vars.find(merged);
                        if merged_raw {
                            vars.raw[root] = true;
                        }
                        map[reg] = root;
                    }
                }
                map
            };
            if computed[index] && same_map(&new_in, &ins[index], &mut vars) {
                continue;
            }
            computed[index] = true;
            ins[index] = new_in;
            let mut out = new_in;
            if let Some(write) = &nodes[index].write {
                if write.compound.is_some() {
                    // A compound assignment updates the value it read, so it keeps that
                    // variable instead of introducing a second one.
                    let previous = new_in[write.reg as usize];
                    if previous != NONE {
                        out[write.reg as usize] = vars.find(previous);
                    }
                } else {
                    out[write.reg as usize] = vars.find(nodes[index].write_var);
                }
            }
            if nodes[index].call_var != NONE {
                out[Reg::Rax as usize] = vars.find(nodes[index].call_var);
            }
            for (reg, var) in &nodes[index].asm_write_vars {
                out[*reg as usize] = vars.find(*var);
            }
            outs[index] = out;
            for &succ in &nodes[index].succ {
                if !queued[succ] {
                    queued[succ] = true;
                    queue.push_back(succ);
                }
            }
        }
        // Resolve every read to the variable live at that point.
        for index in 0..count {
            let reads = std::mem::take(&mut nodes[index].reads);
            let mut resolved = Vec::with_capacity(reads.len());
            for mut read in reads {
                let var = ins[index][read.reg as usize];
                if var == NONE {
                    continue;
                }
                read.var = var;
                vars.add_use(var, read.width, read.signed);
                resolved.push(read);
            }
            nodes[index].reads = resolved;
            if let Some(write) = nodes[index].write.take() {
                let mut write = write;
                let prev = ins[index][write.reg as usize];
                if write.compound.is_some() {
                    match prev {
                        NONE => {
                            // No previous value to read: keep the line register-shaped.
                            nodes[index].write_var = vars.new_raw_var(write.width);
                        }
                        previous => {
                            write.prev = previous;
                            nodes[index].write_var = previous;
                            vars.add_def(previous, write.width);
                            // A partial write only *preserves* the upper bits, it does not
                            // observe them: counting that as a full-width read would declare
                            // every partially written register 64-bit even when nothing ever
                            // reads above the byte.
                        }
                    }
                } else if write.partial && prev != NONE {
                    write.prev = prev;
                    // See above: preserving the upper bits is not observing them.
                }
                nodes[index].write = Some(write);
            }
            if nodes[index].call_used {
                vars.add_use(nodes[index].call_var, 0, false);
            }
        }

        // Aggregate widths and signedness onto the final roots.
        let total = vars.parent.len();
        let roots: Vec<usize> = (0..total).map(|id| vars.find(id)).collect();
        let mut widths = vec![0u8; total];
        let mut signed_uses = vec![0u32; total];
        let mut unsigned_uses = vec![0u32; total];
        let mut raw = vec![false; total];
        let mut extents = vec![0u8; total];
        for node in &nodes {
            if let Some(write) = &node.write
                && write.partial
            {
                let root = roots[node.write_var];
                extents[root] = extents[root].max(write.offset + write.width);
            }
        }
        for (id, root) in roots.iter().enumerate() {
            let root = *root;
            // Only reads observe value bits. A wide definition of a variable that is always
            // read byte-wise is an unsigned char in the source that the compiler widened for
            // convenience; narrowing the declaration truncates just like the register write.
            // A variable nothing reads keeps its definition width. A partial write still needs
            // the declaration to cover the bit range it writes.
            let observed = vars.observed[id];
            let width = if observed > 0 {
                observed.max(extents[root])
            } else {
                vars.width[id]
            };
            widths[root] = widths[root].max(width);
            signed_uses[root] += vars.signed[id];
            unsigned_uses[root] += vars.unsigned[id];
            raw[root] |= vars.raw[id];
        }
        let signed: Vec<bool> = (0..total)
            .map(|root| signed_uses[root] > 0 && unsigned_uses[root] == 0)
            .collect();
        // Where each local lives, for the declaration comment. A definition is the value's
        // home; a value the body only reads keeps the register it was read from. The first
        // definition in source order wins, so a value copied between registers is reported
        // where it was born.
        let mut homes: Vec<Option<(usize, usize, Reg)>> = vec![None; total];
        for node in &nodes {
            if let Some(write) = &node.write {
                let key = (node.line, write.start);
                let root = roots[node.write_var];
                if !raw[root] {
                    record_home(&mut homes, root, key, write.reg);
                }
                // A partial write also observes the value it keeps the upper bits of.
                if write.partial && write.prev != NONE {
                    let prev = roots[write.prev];
                    if !raw[prev] {
                        record_home(&mut homes, prev, key, write.reg);
                    }
                }
            }
            if node.call_used {
                let root = roots[node.call_var];
                if !raw[root] {
                    record_home(&mut homes, root, (node.line, node.call_span.0), Reg::Rax);
                }
            }
        }
        // A value the body only reads has no definition to name: report the register the
        // first read named it in.
        let mut read_homes: Vec<Option<(usize, usize, Reg)>> = vec![None; total];
        for node in &nodes {
            for read in &node.reads {
                let root = roots[read.var];
                if raw[root] {
                    continue;
                }
                record_home(&mut read_homes, root, (node.line, read.start), read.reg);
            }
        }
        for root in 0..total {
            if homes[root].is_none() {
                homes[root] = read_homes[root];
            }
        }

        // Name the locals in source order.
        let mut occurrences: Vec<(usize, usize, usize)> = Vec::new();
        for node in &nodes {
            for read in &node.reads {
                let root = roots[read.var];
                if !raw[root] {
                    occurrences.push((node.line, read.start, root));
                }
            }
            if let Some(write) = &node.write {
                let root = roots[node.write_var];
                if !raw[root] {
                    occurrences.push((node.line, write.start, root));
                }
                if write.partial
                    && widths[root] > write.width
                    && write.prev != NONE
                    && !raw[roots[write.prev]]
                {
                    occurrences.push((node.line, write.start, roots[write.prev]));
                }
            }
            if node.call_used {
                occurrences.push((node.line, node.call_span.0, roots[node.call_var]));
            }
        }
        occurrences.sort_by_key(|(line, start, _)| (*line, *start));
        let mut reserved = HashSet::new();
        for line in lines {
            collect_identifiers(&line.text, &mut reserved);
        }
        let mut names = vec![None; total];
        let mut next = 1usize;
        for (_, _, root) in occurrences {
            if names[root].is_some() || raw[root] {
                continue;
            }
            loop {
                let candidate = format!("v{next}");
                next += 1;
                if !reserved.contains(&candidate) {
                    names[root] = Some(candidate);
                    break;
                }
            }
        }

        let mut declarations: Vec<(usize, String)> = Vec::new();
        for root in 0..total {
            if raw[root] {
                continue;
            }
            if let Some(name) = &names[root] {
                let number: usize = name[1..].parse().unwrap_or(0);
                let ty = type_name(widths[root], signed[root]);
                let text = match homes[root] {
                    Some((_, _, reg)) => local_declaration(ty, name, &local_home(reg, is_64)),
                    None => format!("    {ty} {name};"),
                };
                declarations.push((number, text));
            }
        }
        declarations.sort_by_key(|(number, _)| *number);
        Some(Program {
            nodes,
            roots,
            widths,
            signed,
            raw,
            names,
            declarations: declarations.into_iter().map(|(_, text)| text).collect(),
            is_64,
        })
    }

    fn render(&self, lines: &[PseudoLine]) -> Option<Vec<PseudoLine>> {
        let mut line_nodes: Vec<Vec<usize>> = vec![Vec::new(); lines.len()];
        for (index, node) in self.nodes.iter().enumerate() {
            if node.kind == NodeKind::Exit || node.line == NONE {
                continue;
            }
            line_nodes[node.line].push(index);
        }
        let mut out = Vec::with_capacity(lines.len());
        for (line_index, line) in lines.iter().enumerate() {
            if line_nodes[line_index].is_empty() {
                out.push(line.clone());
                continue;
            }
            let text = line.text.as_str();
            let mut edits: Vec<Edit> = Vec::new();
            let mut write: Option<(usize, &WriteOcc)> = None;
            let mut call_var = NONE;
            for &index in &line_nodes[line_index] {
                let node = &self.nodes[index];
                for read in &node.reads {
                    let replacement = self.read_expression(read);
                    edits.push(Edit {
                        start: read.start,
                        end: read.end,
                        text: replacement,
                        order: 1,
                    });
                }
                if let Some(occurrence) = &node.write {
                    write = Some((index, occurrence));
                }
                if node.call_used {
                    call_var = node.call_var;
                }
            }
            let mut rendered = if let Some((node_index, write)) = write {
                let root = self.roots[self.nodes[node_index].write_var];
                if self.raw[root] {
                    // The value came out of an unmodelled instruction; keeping the register
                    // spelling is exact.
                    apply_edits(text, &mut edits)
                } else {
                    let name = self.names[root].clone()?;
                    let width = self.widths[root];
                    let rhs = render_range(text, write.rhs.0, write.rhs.1, &mut edits);
                    let prev = if write.partial && width > write.width && write.prev != NONE {
                        let prev_root = self.roots[write.prev];
                        if self.raw[prev_root] {
                            None
                        } else {
                            self.names[prev_root].clone()
                        }
                    } else {
                        None
                    };
                    render_write_line(
                        text,
                        write,
                        &name,
                        width,
                        self.signed[root],
                        prev.as_deref(),
                        &rhs,
                        self.is_64,
                    )
                }
            } else {
                apply_edits(text, &mut edits)
            };
            if call_var != NONE {
                let root = self.roots[call_var];
                if let Some(name) = &self.names[root] {
                    let at = line_nodes[line_index]
                        .iter()
                        .map(|&index| self.nodes[index].call_span.0)
                        .min()
                        .unwrap_or(0);
                    let at = at.min(rendered.len());
                    rendered.insert_str(at, &format!("{name} = "));
                }
            }
            out.push(PseudoLine {
                addr: line.addr,
                text: rendered,
            });
        }
        Some(out)
    }

    fn read_expression(&self, read: &ReadOcc) -> String {
        self.read_expression_of(self.roots[read.var], read.reg, read.width, read.signed)
    }

    fn read_expression_of(&self, root: usize, reg: Reg, width: u8, signed: bool) -> String {
        if self.raw[root] {
            return view_name(reg, width);
        }
        let name = self.names[root].clone().unwrap_or_default();
        let var_width = self.widths[root];
        if width >= var_width && (signed == self.signed[root] || width == 16) {
            return name;
        }
        let ty = type_name(width, signed);
        format!("({ty}){name}")
    }
}

impl WriteOcc {
    fn _unused(&self) {}
}

fn view_name(reg: Reg, width: u8) -> String {
    reg.name_width(width).to_owned()
}

/// Print one definition of a recovered local.
///
/// `prev` is the local that held the register before a read-modify-write; `None` means the
/// previous value came from an unmodelled instruction and is printed with its register name.
#[allow(clippy::too_many_arguments)]
fn render_write_line(
    text: &str,
    write: &WriteOcc,
    name: &str,
    width: u8,
    var_signed: bool,
    prev: Option<&str>,
    rhs: &str,
    is_64: bool,
) -> String {
    let indent = &text[..write.lhs.0.min(text.len())];
    if write.partial && width > write.width {
        let prev = prev
            .map(str::to_owned)
            .unwrap_or_else(|| view_name(write.reg, full_width(write.reg, is_64)));
        let unit = (1u64 << (write.width as u32 * 8)) - 1;
        let mask = !(unit << write.offset) & width_mask(width);
        let low_type = type_name(write.width, write.signed);
        let operand = if write.offset == 0 {
            format!("({low_type}){prev}")
        } else {
            format!("({low_type})({prev} >> {})", write.offset)
        };
        let low = match write.compound {
            Some(op) => format!("({low_type})({operand} {op} {rhs})"),
            None => format!("({low_type})({rhs})"),
        };
        let low = if write.offset == 0 {
            low
        } else {
            format!("(({low}) << {})", write.offset)
        };
        return format!("{indent}{name} = ({prev} & {mask:#x}) | {low};");
    }
    if let Some(op) = write.compound {
        let ty = type_name(write.width, write.signed);
        let operand = if width == write.width && var_signed == write.signed {
            name.to_owned()
        } else {
            format!("({ty}){name}")
        };
        if width > write.width || var_signed != write.signed {
            return format!("{indent}{name} = ({ty})({operand} {op} {rhs});");
        }
        return format!("{indent}{name} {op}= {rhs};");
    }
    if width > write.width {
        let ty = type_name(write.width, false);
        if let Some(rest) = rhs.trim().strip_prefix(&format!("({ty})")) {
            // `v = (uint32)(0)` into a wider local: the constant already has its final value.
            let rest = rest.trim();
            let inner = rest
                .strip_prefix('(')
                .and_then(|inner| inner.strip_suffix(')'))
                .filter(|inner| {
                    inner
                        .strip_prefix("0x")
                        .map(|digits| digits.chars().all(|ch| ch.is_ascii_hexdigit()))
                        .unwrap_or_else(|| {
                            !inner.is_empty() && inner.chars().all(|ch| ch.is_ascii_digit())
                        })
                });
            if let Some(inner) = inner {
                return format!("{indent}{name} = {inner};");
            }
            return format!("{indent}{name} = {rhs};");
        }
        // A constant already has its final value; wrapping it in the register-width cast only
        // prints the compiler's register choice ( = (uint32)(0) for  = 0).
        let constant = rhs.trim();
        if is_constant_text(constant) {
            return format!("{indent}{name} = {constant};");
        }
        return format!("{indent}{name} = ({ty})({rhs});");
    }
    // The L1 statement spells the register width as a cast (`v = (uint32)(x)`); assigning to
    // a variable of that type — or of a narrower one, which truncates the same way — makes
    // the cast noise.
    let declared = type_name(width, var_signed);
    let written = type_name(write.width, write.signed);
    let mut rhs = strip_redundant_cast(rhs, declared);
    if written != declared {
        rhs = strip_redundant_cast(rhs, written);
    }
    // `v = (uint32)((uint32)v & 0xf)` is the register-shaped spelling of `v &= 0xf`.
    if let Some((operator, operand)) = same_variable_update(rhs, name) {
        return format!("{indent}{name} {operator}= {operand};");
    }
    format!("{indent}{name} = {rhs};")
}

/// A decimal, `0x`-hex or negated literal, as the printer spells constants.
fn is_constant_text(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    if let Some(hex) = digits.strip_prefix("0x") {
        return !hex.is_empty() && hex.chars().all(|ch| ch.is_ascii_hexdigit());
    }
    !digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_digit())
}

/// Drop a leading cast to `declared` from an expression: `(uint32)(x)` assigned to a
/// `uint32` local means the same as `x`. Any other cast is kept (it narrows the value).
fn strip_redundant_cast<'a>(rhs: &'a str, declared: &str) -> &'a str {
    let trimmed = rhs.trim();
    let head = format!("({declared})");
    let Some(rest) = trimmed.strip_prefix(&head) else {
        return rhs;
    };
    let rest = rest.trim();
    // The cast's own parentheses wrap a single term: `(uint32)(x)` → `x`.
    match matching_close_index(rest) {
        Some(close) if close + 1 == rest.len() && rest.starts_with('(') => &rest[1..close],
        _ => rest,
    }
}

/// `v & 0xf`, `(uint32)v + 1`, `(uint32)((uint32)v >> 3)`: an update of the variable being
/// assigned, with the operator and the other operand.
fn same_variable_update<'a>(rhs: &'a str, name: &str) -> Option<(&'a str, &'a str)> {
    let text = unwrap_value_text(rhs).strip_prefix(name)?;
    for operator in [" + ", " - ", " * ", " & ", " | ", " ^ ", " << ", " >> "] {
        if let Some(rest) = text.strip_prefix(operator) {
            let operand = rest.trim();
            if !operand.is_empty() {
                return Some((operator.trim(), operand));
            }
        }
    }
    None
}

/// Peel casts and wrapping parentheses: `(uint32)((uint32)v & 0xf)` → `(uint32)v & 0xf` →
/// `v & 0xf`. Only a known scalar type counts as a cast; anything else is left alone.
fn unwrap_value_text(text: &str) -> &str {
    let mut text = text.trim();
    loop {
        let Some(rest) = text.strip_prefix('(') else {
            return text;
        };
        if let Some(close) = rest.find(')')
            && is_scalar_type(&rest[..close])
        {
            text = rest[close + 1..].trim_start();
            continue;
        }
        match matching_close_index(text) {
            Some(close) if close + 1 == text.len() => text = &text[1..close],
            _ => return text,
        }
    }
}

fn is_scalar_type(text: &str) -> bool {
    matches!(
        text,
        "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "int8"
            | "int16"
            | "int32"
            | "int64"
            | "__m128"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
    )
}

/// Index of the `)` that closes the `(` at the start of `text`.
fn matching_close_index(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (index, ch) in text.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

fn width_mask(width: u8) -> u64 {
    if width >= 8 {
        u64::MAX
    } else {
        (1u64 << (width as u32 * 8)) - 1
    }
}

fn same_map(left: &[usize; REGS], right: &[usize; REGS], vars: &mut Vars) -> bool {
    for index in 0..REGS {
        if left[index] == right[index] {
            continue;
        }
        if left[index] == NONE || right[index] == NONE {
            return false;
        }
        if vars.find(left[index]) != vars.find(right[index]) {
            return false;
        }
    }
    true
}

struct Edit {
    start: usize,
    end: usize,
    text: String,
    order: u8,
}

fn apply_edits(text: &str, edits: &mut [Edit]) -> String {
    edits.sort_by_key(|edit| (edit.start, edit.order));
    let mut out = String::with_capacity(text.len() + 16);
    let mut cursor = 0;
    for edit in edits.iter() {
        if edit.start < cursor || edit.end > text.len() {
            continue;
        }
        out.push_str(&text[cursor..edit.start]);
        out.push_str(&edit.text);
        cursor = edit.end;
    }
    out.push_str(&text[cursor..]);
    out
}

fn render_range(text: &str, start: usize, end: usize, edits: &mut [Edit]) -> String {
    let mut inside: Vec<Edit> = Vec::new();
    for edit in edits.iter() {
        if edit.start >= start && edit.end <= end {
            inside.push(Edit {
                start: edit.start,
                end: edit.end,
                text: edit.text.clone(),
                order: edit.order,
            });
        }
    }
    inside.sort_by_key(|edit| (edit.start, edit.order));
    let mut out = String::with_capacity(end - start);
    let mut cursor = start;
    for edit in &inside {
        if edit.start < cursor {
            continue;
        }
        out.push_str(&text[cursor..edit.start]);
        out.push_str(&edit.text);
        cursor = edit.end;
    }
    out.push_str(&text[cursor..end]);
    out
}

/// Identifiers the generated names must not collide with.
fn collect_identifiers(text: &str, out: &mut HashSet<String>) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if is_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_char(bytes[i]) {
                i += 1;
            }
            out.insert(text[start..i].to_owned());
        } else {
            i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use recraft_common::Address;

    fn line(addr: u64, text: &str) -> PseudoLine {
        PseudoLine {
            addr: Address::new(addr),
            text: text.to_owned(),
        }
    }

    fn run_opt(signature: &str, body: &[&str]) -> Option<String> {
        let mut lines = vec![line(0x1000, signature)];
        for (index, text) in body.iter().enumerate() {
            lines.push(line(0x1001 + index as u64, text));
        }
        lines.push(line(0x2000, "}"));
        if !recover_variables(&mut lines, true, false) {
            return None;
        }
        Some(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    fn run(body: &[&str]) -> String {
        run_opt("int64 foo(void) {", body).expect("function should be transformed")
    }

    fn assert_no_registers(text: &str) {
        if let Some(token) = scan_tokens(text).first() {
            panic!(
                "register {:?} survived in:\n{text}",
                token.reg.name_width(token.width)
            );
        }
    }

    #[test]
    fn a_literal_local_is_inlined_at_its_uses() {
        let mut lines = vec![
            line(0x1000, "int64 foo(void) {"),
            line(0x1001, "uint64 v1;"),
            line(0x1002, "v1 = \"\\r\\n\";"),
            line(0x1003, "strpbrk(&var_0, v1);"),
            line(0x2000, "}"),
        ];
        inline_literal_locals(&mut lines);
        let text: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        assert!(
            text.contains(&"strpbrk(&var_0, \"\\r\\n\");"),
            "{}",
            text.join("\n")
        );
        assert!(
            !text.iter().any(|line| line.contains("uint64 v1;")),
            "the declaration is gone:\n{}",
            text.join("\n")
        );
    }

    #[test]
    fn dotted_symbol_suffixes_are_not_registers() {
        // i386 PIC calls the thunk by its full symbol name; the trailing `bx` must not be
        // renamed to a 16-bit view of the register.
        assert!(scan_tokens("__x86.get_pc_thunk.bx();").is_empty());
        assert_eq!(scan_tokens("ebx = 4;").len(), 1);
    }

    #[test]
    fn call_result_feeds_a_local() {
        let text = run(&["    sub_1000();", "    ecx = eax;", "    return ecx;"]);
        assert!(text.contains("v1 = sub_1000();"), "{text}");
        assert!(text.contains("v2 = v1;"), "{text}");
        assert_no_registers(&text);
    }

    #[test]
    fn straight_line_definitions_get_distinct_locals() {
        let text = run(&["    rax = arg1;", "    rcx = rax;", "    return rcx;"]);
        assert!(text.contains("v1 = arg1;"), "{text}");
        assert!(text.contains("v2 = v1;"), "{text}");
        assert!(text.contains("return v2;"), "{text}");
        assert_no_registers(&text);
    }

    #[test]
    fn if_else_arms_share_one_local() {
        let text = run(&[
            "    if (arg1) {",
            "        rax = 1;",
            "    } else {",
            "        rax = 2;",
            "    }",
            "    return rax;",
        ]);
        assert!(text.contains("v1 = 1;"), "{text}");
        assert!(text.contains("v1 = 2;"), "{text}");
        assert!(text.contains("return v1;"), "{text}");
        assert_no_registers(&text);
    }

    #[test]
    fn loop_carried_value_is_one_local() {
        let text = run(&[
            "    rax = 0;",
            "    while (arg1) {",
            "        rax += 1;",
            "    }",
            "    return rax;",
        ]);
        assert!(text.contains("v1 = 0;"), "{text}");
        assert!(text.contains("v1 += 1;"), "{text}");
        assert!(text.contains("return v1;"), "{text}");
        assert_no_registers(&text);
    }

    #[test]
    fn compound_assignment_updates_the_local_it_read() {
        let text = run(&["    rax = 5;", "    rax -= arg1;", "    return rax;"]);
        assert!(text.contains("v1 = 5;"), "{text}");
        assert!(text.contains("v1 -= arg1;"), "{text}");
        assert!(!text.contains("v2"), "{text}");
        assert_no_registers(&text);
    }

    #[test]
    fn a_wide_compound_update_folds_the_copy_it_reads() {
        // `eax = arg1; eax += 1` copies into a 64-bit local and then updates the low 32 bits.
        // The copy folds into the update, and the truncation the update relies on stays.
        let text = run(&["    eax = arg1;", "    eax += 1;", "    return rax;"]);
        assert!(!text.contains("uint32 v1;"), "{text}");
        assert!(text.contains("uint64 v1;"), "{text}");
        assert!(
            text.contains("v1 = (uint32)((uint32)(arg1) + 1);"),
            "{text}"
        );
        assert_no_registers(&text);
    }

    #[test]
    fn partial_byte_write_keeps_the_upper_bits() {
        let text = run(&["    rax = 0;", "    al = 1;", "    return rax;"]);
        assert!(
            text.contains("v2 = (v1 & 0xffffffffffffff00) | (uint8)(1);"),
            "{text}"
        );
        assert_no_registers(&text);
    }

    #[test]
    fn a_register_width_cast_is_dropped_from_a_matching_local() {
        assert_eq!(
            strip_redundant_cast("(uint32)(byte_x[i])", "uint32"),
            "byte_x[i]"
        );
        assert_eq!(
            strip_redundant_cast("(uint32)((uint32)v3 & 0xf)", "uint64"),
            "(uint32)((uint32)v3 & 0xf)"
        );
    }

    #[test]
    fn a_self_update_keeps_the_compound_form() {
        assert_eq!(
            same_variable_update("(uint32)((uint32)v3 & 0xf)", "v3"),
            Some(("&", "0xf"))
        );
        assert_eq!(same_variable_update("(v3 + 1)", "v3"), Some(("+", "1")));
        assert_eq!(same_variable_update("v4 + 1", "v3"), None);
    }

    #[test]
    fn a_byte_read_narrows_the_local() {
        // The definition is a 32-bit `movzx`, but every read observes the low byte, so the
        // source local is an `unsigned char` and the partial writes are plain updates.
        let text = run(&[
            "    edx = (uint32)(*(u8*)(&var_20));",
            "    dl ^= (uint8)(1);",
            "    if (dl != 0) {",
            "    }",
            "    return;",
        ]);
        assert!(text.contains("uint8 v1;"), "{text}");
        assert!(text.contains("v1 ^= "), "{text}");
        assert_no_registers(&text);
    }

    #[test]
    fn wide_read_of_a_32_bit_write_zero_extends() {
        let text = run(&["    eax = arg1;", "    return rax;"]);
        assert!(text.contains("v1 = (uint32)(arg1);"), "{text}");
        assert!(text.contains("return v1;"), "{text}");
        assert!(text.contains("uint64 v1;"), "{text}");
        assert_no_registers(&text);
    }

    #[test]
    fn signed_context_selects_a_signed_local() {
        let text = run(&[
            "    eax = arg1;",
            "    if (eax < 0 /* signed */) {",
            "        return 1;",
            "    }",
            "    return 0;",
        ]);
        assert!(text.contains("int32 v1;"), "{text}");
        assert!(text.contains("if (v1 < 0 /* signed */)"), "{text}");
        assert_no_registers(&text);
    }

    #[test]
    fn mixed_sign_context_casts_the_signed_read() {
        let text = run(&[
            "    eax = arg1;",
            "    if (eax == 0) {",
            "        return 1;",
            "    }",
            "    if (eax < 0 /* signed */) {",
            "        return 2;",
            "    }",
            "    return eax;",
        ]);
        assert!(text.contains("uint32 v1;"), "{text}");
        assert!(text.contains("(int32)v1 < 0"), "{text}");
    }

    #[test]
    fn switch_cases_share_the_selector_and_local() {
        let text = run(&[
            "    switch (arg1) {",
            "        case 0x1: {",
            "            rax = 1;",
            "            break;",
            "        }",
            "        default: {",
            "            rax = 2;",
            "        }",
            "    }",
            "    return rax;",
        ]);
        assert!(text.contains("switch (arg1)"), "{text}");
        assert!(text.contains("v1 = 1;"), "{text}");
        assert!(text.contains("v1 = 2;"), "{text}");
        assert_no_registers(&text);
    }

    #[test]
    fn a_signed_note_goes_away_when_the_cast_says_it() {
        let text = run(&[
            "    if ((int32)ecx < 3 /* signed */) {",
            "    }",
            "    if (ecx < 3 /* signed */) {",
            "    }",
        ]);
        // The first comparison already carries the signed cast; the second has no cast.
        assert!(text.contains("if ((int32)v1 < 3) {"), "{text}");
        assert_eq!(text.matches("/* signed */").count(), 1, "{text}");
    }

    #[test]
    fn a_consumed_constant_setup_leaves_no_local() {
        let text = run(&[
            "    ecx = 0;",
            "    sub_140004580(0);",
            "    rcx = rax;",
            "    return;",
        ]);
        // The call already spells the constant; the setup local has no reader.
        assert!(!text.contains("= 0;"), "{text}");
    }

    #[test]
    fn asm_output_stays_a_register_until_overwritten() {
        let text = run(&[
            "    __asm(\"mov rax, gs:[0x30]\");",
            "    rcx = rax;",
            "    return rcx;",
        ]);
        assert!(text.contains("v1 = rax;"), "{text}");
        assert!(!text.contains("uint64 v2;"), "{text}");
    }

    #[test]
    fn vector_asm_does_not_clobber_general_purpose_loop_registers() {
        // AVX/SSE register-to-memory moves read GPR addressing bases but leave the GPRs
        // unchanged; treating them as clobber-all killed induction variables in the
        // following loop. Only a real GPR destination is written.
        let (reads, writes) = asm_effects("__asm(\"vmovdqu ymm0, [rdx]\");");
        assert!(reads.contains(&Reg::Xmm0), "{reads:?}");
        assert!(reads.contains(&Reg::Rdx), "{reads:?}");
        assert!(writes.is_empty(), "{writes:?}");
        let (_, writes) = asm_effects("__asm(\"pmovmskb eax, xmm1\");");
        assert_eq!(writes, vec![Reg::Rax]);
        let (_, writes) = asm_effects("__asm(\"pcmpistri xmm0, [r8], 0x40\");");
        assert_eq!(writes, vec![Reg::Rcx]);
        let (_, writes) = asm_effects("__asm(\"rep stosw [rdi]\");");
        assert_eq!(writes, vec![Reg::Rdi, Reg::Rcx]);
        let (_, writes) = asm_effects("__asm(\"rep movsq [rdi], [rsi]\");");
        assert_eq!(writes, vec![Reg::Rsi, Reg::Rdi, Reg::Rcx]);
        let (_, writes) = asm_effects("__asm(\"sete al\");");
        assert_eq!(writes, vec![Reg::Rax]);
        let (_, writes) = asm_effects("__asm(\"xchg [r15+rdi*8+0x23c78], r14\");");
        assert_eq!(writes, vec![Reg::R14], "memory base is only read");
        let (_, writes) = asm_effects("__asm(\"mov rdx, [r8+rcx*8]\");");
        assert_eq!(writes, vec![Reg::Rdx]);
        assert!(asm_effects("__asm(\"mov [rdi], eax\");").1.is_empty());
        let (reads, writes) = asm_effects("__asm(\"div ecx\");");
        assert!(
            [Reg::Rax, Reg::Rdx, Reg::Rcx]
                .into_iter()
                .all(|reg| reads.contains(&reg)),
            "{reads:?}"
        );
        assert_eq!(writes, vec![Reg::Rax, Reg::Rdx]);
        let (reads, _) = asm_effects("__asm(\"mul r9\");");
        assert!(
            reads.contains(&Reg::Rax) && reads.contains(&Reg::R9),
            "{reads:?}"
        );
        let (reads, _) = asm_effects("__asm(\"imul rcx\");");
        assert!(
            reads.contains(&Reg::Rax) && reads.contains(&Reg::Rcx),
            "{reads:?}"
        );
        let (reads, writes) = asm_effects("__asm(\"imul rax, rbx, 3\");");
        assert!(!reads.contains(&Reg::Rdx), "{reads:?}");
        assert_eq!(writes, vec![Reg::Rax]);
        let (reads, writes) = asm_effects("__asm(\"lock cmpxchg [r9], ecx\");");
        assert!(
            [Reg::Rax, Reg::Rcx, Reg::R9]
                .into_iter()
                .all(|reg| reads.contains(&reg)),
            "{reads:?}"
        );
        assert_eq!(writes, vec![Reg::Rax]);
        let (reads, writes) = asm_effects("__asm(\"cpuid\");");
        assert!(
            [Reg::Rax, Reg::Rcx]
                .into_iter()
                .all(|reg| reads.contains(&reg)),
            "{reads:?}"
        );
        assert_eq!(writes, vec![Reg::Rax, Reg::Rbx, Reg::Rcx, Reg::Rdx]);
        let (reads, writes) = asm_effects("__asm(\"xgetbv\");");
        assert_eq!(reads, vec![Reg::Rcx], "{reads:?}");
        assert_eq!(writes, vec![Reg::Rax, Reg::Rdx]);
        assert!(asm_effects("__asm(\"ldmxcsr [rsp+0x10]\");").1.is_empty());
        assert!(asm_effects("__asm(\"stmxcsr [rsp+0x10]\");").1.is_empty());
    }

    #[test]
    fn asm_value_join_does_not_taint_a_named_definition() {
        let text = run(&[
            "    __asm(\"cpuid\");",
            "    if (arg1) {",
            "        rax = 1;",
            "    }",
            "    return rax;",
        ]);
        // The join of the asm's raw rax and the clean `rax = 1` is unknown, so the return
        // stays a register; the definition before the join is still a named local.
        assert!(text.contains("v1 = 1;"), "{text}");
        assert!(text.contains("return rax;"), "{text}");
    }

    #[test]
    fn block_comment_line_is_skipped() {
        let text = run(&[
            "    /* jump table: 2 targets, selector=index */",
            "    rax = 1;",
            "    return rax;",
        ]);
        assert!(text.contains("/* jump table"), "{text}");
        assert!(text.contains("v1 = 1;"), "{text}");
        assert_no_registers(&text);
    }

    #[test]
    fn cmpxchg_accumulator_gets_a_local() {
        let text = run(&[
            "    __asm(\"lock cmpxchg [0x1000], ecx\");",
            "    if (eax == 0) {",
            "        rax = 2;",
            "    }",
            "    return rax;",
        ]);
        assert!(text.contains("v1 = rax;"), "{text}");
        assert!(text.contains("if ((uint32)v1 == 0)"), "{text}");
    }

    #[test]
    fn inline_case_gets_a_block() {
        let text = run(&[
            "    switch (arg1) {",
            "        case 0: return 1;",
            "        case 1: {",
            "            rax = 2;",
            "            break;",
            "        }",
            "    }",
            "    return 0;",
        ]);
        assert!(text.contains("case 0: {"), "{text}");
        assert!(text.contains("return 1;"), "{text}");
        assert!(text.contains("case 1: {"), "{text}");
    }

    #[test]
    fn goto_labels_are_flow_edges() {
        let text = run(&[
            "    loc_1001:",
            "    rax = 1;",
            "    if (arg1) goto loc_1001;",
            "    return rax;",
        ]);
        assert!(text.contains("v1 = 1;"), "{text}");
        assert!(text.contains("goto loc_1001;"), "{text}");
        assert!(text.contains("return v1;"), "{text}");
        assert_no_registers(&text);
    }

    #[test]
    fn functions_without_registers_are_left_alone() {
        let result = run_opt("int64 foo(int64 arg1) {", &["    return arg1;"]);
        assert!(result.is_none());
    }

    #[test]
    fn the_parameter_comment_loses_its_register_names() {
        let mut lines = vec![
            line(0x1000, "// L2 params: arg1=rcx, arg2=rdx"),
            line(0x1001, "int64 foo(int64 arg1, int64 arg2) {"),
            line(0x1002, "    rax = arg1;"),
            line(0x1003, "    return rax;"),
            line(0x1004, "}"),
        ];
        assert!(recover_variables(&mut lines, true, false));
        assert_eq!(lines[0].text, "// L2 params: arg1, arg2");
    }

    #[test]
    fn declarations_carry_the_register_the_local_lives_in() {
        // `v1` is born in rax and copied into rcx, so the copy reports its own register: the
        // comment names where a value is defined, not where it was read last.
        let text = run(&["    rax = arg1;", "    rcx = rax;", "    return rcx;"]);
        let declarations: Vec<&str> = text.lines().skip(1).take(2).collect();
        assert_eq!(declarations.len(), 2, "{text}");
        assert!(declarations[0].starts_with("    uint64 v1;"), "{text}");
        assert!(declarations[0].ends_with("// rax"), "{text}");
        assert!(declarations[1].ends_with("// rcx"), "{text}");
        // The comment sits at the IDA column, so the declarations line up.
        assert_eq!(declarations[0].find("//"), Some(LOCATION_COLUMN), "{text}");
    }

    #[test]
    fn a_call_result_reports_the_register_it_returns_in() {
        let text = run(&["    sub_1000();", "    return rax;"]);
        assert!(text.contains("// rax"), "{text}");
    }

    #[test]
    fn a_32_bit_function_names_32_bit_registers() {
        let mut lines = vec![
            line(0x1000, "int32 foo(void) {"),
            line(0x1001, "    eax = 1;"),
            line(0x1002, "    return eax;"),
            line(0x1003, "}"),
        ];
        assert!(recover_variables(&mut lines, false, false));
        assert!(
            lines.iter().any(|line| line.text.ends_with("// eax")),
            "{:?}",
            lines.iter().map(|line| &line.text).collect::<Vec<_>>()
        );
    }

    #[test]
    fn the_straight_line_fallback_reports_the_register_too() {
        let mut lines = vec![
            line(0x1000, "int64 foo(void) {"),
            line(0x1001, "    rax = 1;"),
            line(0x1002, "    return rax;"),
            line(0x1003, "}"),
        ];
        assert!(recover_linear(&mut lines, true));
        assert_eq!(
            declaration_name(lines[1].text.trim()).as_deref(),
            Some("v1")
        );
        assert!(lines[1].text.ends_with("// rax"), "{}", lines[1].text);
    }

    #[test]
    fn a_copied_literal_is_inlined_through_its_chain() {
        let mut lines = vec![
            line(0x1000, "int64 foo(void) {"),
            line(0x1001, "    uint64 v1;"),
            line(0x1002, "    uint64 v2;"),
            line(0x1003, "    v1 = \"abc\";"),
            line(0x1004, "    v2 = v1;"),
            line(0x1005, "    puts(v2);"),
            line(0x2000, "}"),
        ];
        inline_literal_locals(&mut lines);
        let text: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            text,
            vec!["int64 foo(void) {", "    puts(\"abc\");", "}"],
            "both copies of the literal are inlined across sweeps"
        );
    }

    #[test]
    fn parameter_copies_are_inlined_through_their_chain() {
        let mut lines = vec![
            line(0x1000, "int64 foo(int64 arg1) {"),
            line(0x1001, "    uint64 v1;"),
            line(0x1002, "    uint64 v2;"),
            line(0x1003, "    v1 = arg1;"),
            line(0x1004, "    v2 = v1;"),
            line(0x1005, "    return v2;"),
            line(0x2000, "}"),
        ];
        inline_single_use_parameter_copies(&mut lines);
        let text: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            text,
            vec!["int64 foo(int64 arg1) {", "    return arg1;", "}"]
        );
    }

    #[test]
    fn a_one_use_local_without_definition_stops_later_parameter_inlining() {
        let mut lines = vec![
            line(0x1000, "int64 foo(int64 arg1) {"),
            line(0x1001, "    uint64 v1;"),
            line(0x1002, "    uint64 v2;"),
            line(0x1003, "    puts(v1);"),
            line(0x1004, "    v2 = arg1;"),
            line(0x1005, "    return v2;"),
            line(0x2000, "}"),
        ];
        let before: Vec<String> = lines.iter().map(|line| line.text.clone()).collect();
        inline_single_use_parameter_copies(&mut lines);
        let after: Vec<String> = lines.iter().map(|line| line.text.clone()).collect();
        // The old planner's `definition?` returned None at v1, so v2 was never reached;
        // the indexed planner keeps that boundary so recovered text is unchanged.
        assert_eq!(after, before);
    }

    #[test]
    fn independent_write_only_constants_are_all_dropped() {
        let mut lines = vec![
            line(0x1000, "int64 foo(void) {"),
            line(0x1001, "    uint32 v1; // rcx"),
            line(0x1002, "    uint32 v2; // rdx"),
            line(0x1003, "    v1 = 0;"),
            line(0x1004, "    sub_a(0);"),
            line(0x1005, "    v2 = 1;"),
            line(0x1006, "    sub_b(1);"),
            line(0x1007, "    return 0;"),
            line(0x2000, "}"),
        ];
        drop_write_only_locals(&mut lines);
        let text: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            text,
            vec![
                "int64 foo(void) {",
                "    sub_a(0);",
                "    sub_b(1);",
                "    return 0;",
                "}"
            ]
        );
    }
}
