// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! L1 structure recovery: basic blocks 闁?`if`/`else` and `while` skeletons.
//!
//! Conservative by design. Dominators and post-dominators drive if/else diamonds and
//! natural loops; anything the structurer cannot prove (switch tables, irreducible
//! flow, indirect jumps) falls back to labelled `goto` output. Unvisited blocks are
//! appended as labelled regions so no code is silently dropped.
//!
//! Known approximation: statements executed by a loop header before its condition are
//! emitted once before the `while` (compilers normally put only a compare there).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use recraft_analysis::{Cfg, EdgeKind, build_cfg};
use recraft_common::{Address, Error, Result};
#[cfg(test)]
use recraft_core::Session;
use recraft_core::SessionView;
use recraft_decode::iced_x86;
use recraft_ir::{Flow, Reg, RegView};

use crate::l2::{ReturnKind, X64_ARG_REGS, parse_prototype};
use crate::{ArgNames, BlockLift, L2Info, PseudoLine, Pseudocode, lift_block};

/// Render structured pseudo-C (L1) for a function produced by automatic analysis.
pub fn pseudocode_l1(session: &dyn SessionView, start: Address) -> Result<Pseudocode> {
    if session.arch() == recraft_core::Arch::Aarch64 {
        return structure_aarch64(session, start, false);
    }
    structure(session, start, None)
}

/// Render structured pseudo-C with L2 signature, argument naming and stack slots.
pub fn pseudocode_l2(session: &dyn SessionView, start: Address) -> Result<Pseudocode> {
    if session.arch() == recraft_core::Arch::Aarch64 {
        return structure_aarch64(session, start, true);
    }
    let functions = session.functions()?;
    let Some(function) = functions.iter().find(|function| function.start == start) else {
        return pseudocode_l1(session, start);
    };
    let info = crate::l2::recover_l2(session, function.start, function.end)?;
    structure(session, start, Some(info))
}

/// L1/L2-lite structuring for an AArch64 function.
///
/// The CFG comes from the neutral decoder in `recraft-analysis`, each block is lifted by
/// [`crate::lift_block_aarch64`], and the shared [`Structurer`] does the if/else/loop
/// recovery. With `l2` set, [`crate::l2::recover_l2_aarch64`] supplies AAPCS64 parameter
/// names (`x0`–`x7` read before their first write) and a basic `x0`/`w0` return width;
/// stack locals, pointer types and struct layouts are not recovered yet.
fn structure_aarch64(session: &dyn SessionView, start: Address, l2: bool) -> Result<Pseudocode> {
    let functions = session.functions()?;
    let Some(function) = functions.iter().find(|function| function.start == start) else {
        return crate::pseudocode_l0(session, start, 4096);
    };
    let info = if l2 {
        Some(crate::l2::recover_l2_aarch64(
            session,
            function.start,
            function.end,
        )?)
    } else {
        None
    };
    let cfg = build_cfg(session, function.start, function.end)?;
    if cfg.blocks.is_empty() {
        return crate::pseudocode_l0(session, start, 4096);
    }
    let arg_seeds = if l2 {
        Some(aarch64_maybe_written_arg_seeds(session, &cfg)?)
    } else {
        None
    };
    let flag_seeds = aarch64_entry_flag_seeds(session, &cfg)?;
    let mut bodies = Vec::with_capacity(cfg.blocks.len());
    let args = info.as_ref().map(|info| &info.args);
    for (index, block) in cfg.blocks.iter().enumerate() {
        bodies.push(crate::lift_block_aarch64(
            session,
            block.start,
            block.end,
            args,
            arg_seeds.as_ref().map(|seeds| &seeds[index]),
            flag_seeds.get(index).and_then(Option::as_ref),
        )?);
    }
    let mut literals: Vec<(String, Address)> = bodies
        .iter()
        .flat_map(|body| body.literals.iter().cloned())
        .collect();
    literals.sort();
    literals.dedup();

    let mut structurer = Structurer::new(
        &cfg,
        bodies,
        info.as_ref().map(|info| info.args.clone()),
        function.end,
        HashMap::new(),
    );
    structurer.compute_rpo();
    structurer.compute_dominators();
    structurer.compute_post_dominators();
    structurer.compute_loops();

    let name = session
        .name_at(start)?
        .unwrap_or_else(|| format!("sub_{:x}", start.get()));
    let mut lines = Vec::new();
    match &info {
        Some(info) => {
            lines.push(PseudoLine {
                addr: start,
                text: format!("// L2 structure recovery ({} blocks)", cfg.blocks.len()),
            });
            if !info.args.is_empty() {
                lines.push(PseudoLine {
                    addr: start,
                    text: format!("// L2 params: {}", info.args.comment()),
                });
            }
            lines.push(PseudoLine {
                addr: start,
                text: format!("{} {}({}) {{", info.ret.c_name(), name, info.signature()),
            });
        }
        None => {
            lines.push(PseudoLine {
                addr: start,
                text: format!("// L1 structure recovery ({} blocks)", cfg.blocks.len()),
            });
            lines.push(PseudoLine {
                addr: start,
                text: format!("void {name}_l1(void) {{"),
            });
        }
    }
    structurer.emit_all(&mut lines);
    // Text-level cleanups shared with the x86 pipeline. They only look at the emitted C
    // text, so they are independent of the decoder; the x86-only register/frame/spill
    // passes are deliberately left out for A64.
    for _ in 0..4 {
        drop_unreachable_tails(&mut lines);
    }
    fold_jumps_over_braces(&mut lines);
    fold_sibling_tail_gotos(&mut lines);
    fold_return_labels(&mut lines);
    fold_return_tail_labels(&mut lines);
    fold_last_label_tails(&mut lines);
    merge_identical_if_arms(&mut lines);
    fold_compound_assignments(&mut lines);
    simplify_negated_conditions(&mut lines);
    strip_condition_parentheses(&mut lines);
    fold_single_use_temporaries(&mut lines);
    strip_condition_parentheses(&mut lines);
    merge_else_if(&mut lines);
    flatten_terminating_else(&mut lines);
    simplify_negated_conditions(&mut lines);
    strip_condition_parentheses(&mut lines);
    collapse_nested_if_wrappers(&mut lines);
    strip_inline_condition_parentheses(&mut lines);
    fold_literal_arithmetic(&mut lines);
    drop_unreachable_tails(&mut lines);
    tidy_labels(&mut lines);
    if let Some(info) = info.as_ref() {
        fold_return_values_aarch64(&mut lines, info.ret);
        fold_single_use_temporaries(&mut lines);
        tidy_labels(&mut lines);
    }
    lines.push(PseudoLine {
        addr: start,
        text: "}".to_owned(),
    });
    Ok(Pseudocode {
        func_start: start,
        lines,
        literals,
    })
}

fn a64_arg_bit(name: &str) -> Option<u16> {
    let number = name
        .strip_prefix('x')
        .or_else(|| name.strip_prefix('w'))?
        .parse::<u16>()
        .ok()?;
    if number < 8 {
        Some(1u16 << number)
    } else {
        None
    }
}

/// A `cmp`/`cmn`/`tst` from the immediate predecessor that a block's first `cset`/`b.cond`
/// can still observe. A flag-setting instruction directly followed by a branch leaves the
/// condition live on both successors; if the block has exactly one predecessor, replaying
/// that non-writing comparison at block entry is sound. Multi-predecessor joins and loops
/// are left unseeded (there the flags may come from different instructions).
fn aarch64_entry_flag_seeds(
    session: &dyn SessionView,
    cfg: &Cfg,
) -> Result<Vec<Option<recraft_decode::DecodedInsn>>> {
    let mut seeds = vec![None; cfg.blocks.len()];
    for (index, _) in cfg.blocks.iter().enumerate() {
        if index == cfg.entry {
            continue;
        }
        let mut predecessors = cfg
            .blocks
            .iter()
            .filter(|block| block.edges.iter().any(|(target, _)| *target == index));
        let Some(predecessor) = predecessors.next() else {
            continue;
        };
        if predecessors.next().is_some() || predecessor.insns.len() < 2 {
            continue;
        }
        let terminator = &predecessor.insns[predecessor.insns.len() - 1];
        let producer = &predecessor.insns[predecessor.insns.len() - 2];
        let Some(terminator) = session.decoded_at(terminator.addr)? else {
            continue;
        };
        if !matches!(
            terminator.flow,
            recraft_decode::FlowKind::ConditionalBranch
                | recraft_decode::FlowKind::UnconditionalBranch
        ) {
            continue;
        }
        let Some(producer) = session.decoded_at(producer.addr)? else {
            continue;
        };
        if matches!(producer.mnemonic.as_str(), "cmp" | "cmn" | "tst") {
            seeds[index] = Some(producer);
        }
    }
    Ok(seeds)
}

/// Registers `x0`–`x7` that may already have been overwritten when control reaches each
/// block. `argN` naming is only safe while the register still holds the incoming value;
/// a loop back edge or a join with a modified path must stop the substitution even on
/// the first iteration. This is a may-analysis (union over predecessors), deliberately
/// conservative.
fn aarch64_maybe_written_arg_seeds(
    session: &dyn SessionView,
    cfg: &Cfg,
) -> Result<Vec<BTreeSet<Reg>>> {
    let mut block_writes = Vec::with_capacity(cfg.blocks.len());
    for block in &cfg.blocks {
        let mut mask = 0u16;
        for instruction in &block.insns {
            let Some(insn) = session.decoded_at(instruction.addr)? else {
                continue;
            };
            for written in &insn.writes {
                if let Some(bit) = a64_arg_bit(written) {
                    mask |= bit;
                }
            }
            // A call may clobber every caller-saved integer argument register; a read
            // after it is a return value, not the incoming parameter.
            if matches!(
                insn.flow,
                recraft_decode::FlowKind::Call | recraft_decode::FlowKind::IndirectCall
            ) {
                mask |= 0xff;
            }
        }
        block_writes.push(mask);
    }
    let count = cfg.blocks.len();
    let mut incoming = vec![0u16; count];
    let mut outgoing = block_writes.clone();
    let mut changed = true;
    while changed {
        changed = false;
        for index in 0..count {
            let mut mask = 0u16;
            for (pred, block) in cfg.blocks.iter().enumerate() {
                if block.edges.iter().any(|(target, _)| *target == index) {
                    mask |= outgoing[pred];
                }
            }
            if mask != incoming[index] {
                incoming[index] = mask;
                changed = true;
            }
            let out = mask | block_writes[index];
            if out != outgoing[index] {
                outgoing[index] = out;
                changed = true;
            }
        }
    }
    Ok(incoming
        .into_iter()
        .map(|mask| {
            (0..8)
                .filter(|number| mask & (1u16 << number) != 0)
                .map(|number| Reg::aarch64(number, 8, false).base)
                .collect()
        })
        .collect())
}

/// Print the user's names for the function's stack variables instead of `var_<offset>`.
///
/// Runs on the L2 text only (L1 is the register-level golden form), after locals were
/// recovered: a renamed slot keeps its type/local promotion, only the identifier changes.
/// `var_20.field` and `&var_20` are whole-token replacements, so field suffixes survive.
fn apply_user_var_names(lines: &mut [PseudoLine], session: &dyn SessionView, func: Address) {
    let names = session.var_names(func);
    if names.is_empty() {
        return;
    }
    for line in lines.iter_mut() {
        for (offset, name) in &names {
            let slot = if *offset < 0 {
                format!("var_n{:x}", -offset)
            } else {
                format!("var_{offset:x}")
            };
            if line.text.contains(&slot) {
                line.text = replace_identifier_code(&line.text, &slot, name);
            }
        }
    }
}

/// Print the user's names for recovered locals and parameters (`v1`, `arg1`, …).
///
/// Runs last, after cloning plans and every structural pass, so the analysis keeps
/// seeing the generated names it reasons about and only the rendered L2 text changes.
/// The mapping is keyed by the generated identifier, which makes the alias survive a
/// re-analysis; a later rename edits the same row instead of stacking aliases.
fn apply_user_local_names(lines: &mut [PseudoLine], session: &dyn SessionView, func: Address) {
    let names = session.local_var_names(func);
    if names.is_empty() {
        return;
    }
    for line in lines.iter_mut() {
        for (original, name) in &names {
            if line.text.contains(original.as_str()) {
                line.text = replace_identifier_code(&line.text, original, name);
            }
        }
    }
}

/// Replace whole identifier tokens in rendered C, leaving comments, string literals
/// and character literals untouched. The decompiler prints `// rax` storage notes and
/// user comments on the same rows as code, so a variable rename must not rewrite them.
fn replace_identifier_code(text: &str, token: &str, replacement: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'/') {
            out.push_str(&text[index..]);
            break;
        }
        if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'*') {
            let end = text[index + 2..]
                .find("*/")
                .map_or(bytes.len(), |offset| index + 2 + offset + 2);
            out.push_str(&text[index..end]);
            index = end;
            continue;
        }
        if matches!(bytes[index], b'"' | b'\'') {
            let quote = bytes[index];
            let start = index;
            index += 1;
            while index < bytes.len() {
                match bytes[index] {
                    b'\\' => index = (index + 2).min(bytes.len()),
                    byte if byte == quote => {
                        index += 1;
                        break;
                    }
                    _ => index += 1,
                }
            }
            out.push_str(&text[start..index]);
            continue;
        }
        let ch = text[index..].chars().next().expect("index is in bounds");
        if ch.is_alphabetic() || ch == '_' {
            // Scan the whole identifier, including non-ASCII letters/digits: a
            // renamed variable such as `计v2` is one token and must never expose
            // its ASCII suffix to a later alias pass.
            let start = index;
            index += ch.len_utf8();
            while index < bytes.len() {
                let ch = text[index..].chars().next().expect("index is in bounds");
                if !(ch.is_alphanumeric() || ch == '_') {
                    break;
                }
                index += ch.len_utf8();
            }
            if &text[start..index] == token {
                out.push_str(replacement);
            } else {
                out.push_str(&text[start..index]);
            }
            continue;
        }
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

/// Frame size from the prologue: `push rbp; mov rbp, rsp; sub rsp, N` → `N`.
fn prologue_frame_size(session: &dyn SessionView, start: Address) -> Option<i64> {
    let mut saw_frame_pointer = false;
    let mut addr = start;
    for _ in 0..12 {
        let insn = session.insn_at(addr).ok().flatten()?;
        if insn.is_invalid() {
            return None;
        }
        let mnemonic = insn.mnemonic();
        if mnemonic == iced_x86::Mnemonic::Mov
            && insn.op_register(0) == iced_x86::Register::RBP
            && insn.op_register(1) == iced_x86::Register::RSP
        {
            saw_frame_pointer = true;
        }
        if saw_frame_pointer
            && mnemonic == iced_x86::Mnemonic::Sub
            && insn.op_register(0) == iced_x86::Register::RSP
        {
            let size = match insn.op_kind(1) {
                iced_x86::OpKind::Immediate8 => i64::from(insn.immediate8()),
                iced_x86::OpKind::Immediate32 => i64::from(insn.immediate32()),
                iced_x86::OpKind::Immediate8to32 => i64::from(insn.immediate8to32()),
                iced_x86::OpKind::Immediate8to64 => insn.immediate8to64(),
                iced_x86::OpKind::Immediate32to64 => insn.immediate32to64(),
                _ => return None,
            };
            return (size > 0).then_some(size);
        }
        let next = insn.next_addr();
        if next <= addr {
            return None;
        }
        addr = next;
    }
    None
}

/// Rename `var_<rsp offset>` to the frame-pointer depth IDA uses: `[rbp-0x18]` becomes
/// `var_18` and `[rbp-8]` becomes `var_8`. Only slots inside the frame are touched; x86
/// arguments above rbp keep their `[ebp+…]` spelling.
fn relabel_frame_slots(lines: &mut [PseudoLine], frame: i64) {
    fn replacement(token: &str, frame: i64) -> Option<String> {
        let hex = token.strip_prefix("var_")?;
        let offset = i64::from_str_radix(hex, 16).ok()?;
        if offset <= 0 || offset >= frame {
            return None;
        }
        Some(format!("var_{:x}", frame - offset))
    }
    // Two phases: `var_8` → `var_18` and `var_18` → `var_8` in one function would otherwise
    // feed each other.
    let mut names: Vec<String> = Vec::new();
    for line in lines.iter() {
        for token in line
            .text
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        {
            if let Some(new) = replacement(token, frame)
                && !names.contains(&new)
            {
                names.push(new);
            }
        }
    }
    if names.is_empty() {
        return;
    }
    for line in lines.iter_mut() {
        if !line.text.contains("var_") {
            continue;
        }
        let mut out = String::with_capacity(line.text.len());
        let mut token = String::new();
        for ch in line.text.chars() {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                token.push(ch);
                continue;
            }
            if !token.is_empty() {
                out.push_str(&replacement(&token, frame).unwrap_or_else(|| token.clone()));
                token.clear();
            }
            out.push(ch);
        }
        if !token.is_empty() {
            out.push_str(&replacement(&token, frame).unwrap_or(token));
        }
        line.text = out;
    }
}

/// Declare the function's stack slots above the body, the way IDA lists locals.
///
/// The body names frame slots `var_XX` (`fgets(&var_20, …)`), and IDA declares them with the
/// storage behind a comment: `_QWORD v4; // [rsp+20h] [rbp-108h]`. The type is the widest
/// access the printer recorded for the slot, and a slot the body treats as a memory object
/// (its address taken or a runtime index into it) becomes a byte array sized by the frame
/// layout. Slots the function never writes or addresses are the caller's stack arguments, and
/// a function whose prologue does not prove a local area keeps them all undeclared.
fn declare_stack_slots(
    lines: &mut Vec<PseudoLine>,
    slots: &BTreeMap<String, crate::SlotUse>,
    area: Option<LocalArea>,
    is_64: bool,
) {
    let Some(signature) = lines.iter().position(|line| line.text.ends_with(") {")) else {
        return;
    };
    // Without a measured area there is no way to tell a local from the caller's stack
    // argument at the same offset (a prologue that only pushes registers has neither).
    let Some(area) = area else {
        return;
    };
    // The body's slot tokens: the names the emitter gave the frame slots. Only the body names
    // them (the declaration block above it has no `var_` names yet).
    let mut used: BTreeMap<i64, (String, crate::SlotUse)> = BTreeMap::new();
    for line in lines.iter().skip(signature + 1) {
        for (token, addressed) in slot_tokens(&line.text) {
            let Some(offset) = slot_key(token) else {
                continue;
            };
            let mut use_ = slots.get(token).copied().unwrap_or_default();
            // `&var_XX + 8` is an address past the slot's first byte; the printer renders it
            // from the expression tree, not through the slot, so the text is the only signal.
            use_.addressed |= addressed;
            let slot = used
                .entry(offset)
                .or_insert_with(|| (token.to_owned(), use_));
            slot.1.read |= use_.read;
            slot.1.written |= use_.written;
            slot.1.addressed |= use_.addressed;
            slot.1.indexed |= use_.indexed;
            slot.1.width = slot.1.width.max(use_.width);
        }
    }
    // A slot the function never writes and never addresses is the caller's stack argument:
    // the signature already names it when it is recovered, so it is not a local.
    let mut locals: Vec<(i64, String, crate::SlotUse)> = used
        .iter()
        .filter(|(offset, (_, use_))| {
            let local = (use_.written || use_.addressed) && !use_.outgoing;
            local && **offset >= 0 && **offset < area.size
        })
        .map(|(offset, (name, use_))| (*offset, name.clone(), *use_))
        .collect();
    locals.sort_by_key(|(offset, _, _)| *offset);
    // The object extends to the next slot the body names, or to the top of the local area:
    // that is the only size the frame layout proves (IDA sizes stack variables the same way).
    let offsets: Vec<i64> = used
        .keys()
        .copied()
        .filter(|offset| *offset >= 0 && *offset < area.size)
        .collect();
    let word = if is_64 { 8u8 } else { 4 };
    let (sp, fp) = if is_64 {
        ("rsp", "rbp")
    } else {
        ("esp", "ebp")
    };
    let mut declarations: Vec<String> = Vec::with_capacity(locals.len());
    let mut arrays: Vec<String> = Vec::new();
    for (offset, name, use_) in &locals {
        let extent = offsets
            .iter()
            .find(|next| *next > offset)
            .map(|next| next - offset)
            .or_else(|| Some(area.size - offset))
            .filter(|extent| *extent > 0);
        // IDA spells the stack the way the architecture does: `[rsp+20h] [rbp-108h]` on x64,
        // `[esp+20h] [ebp-108h]` on x86.
        let home = match area.rbp {
            Some(rbp) if *offset < rbp => {
                format!("[{sp}+{offset:x}h] [{fp}-{:x}h]", rbp - offset)
            }
            _ => format!("[{sp}+{offset:x}h]"),
        };
        let aggregate = !use_.direct()
            && (use_.addressed || use_.indexed)
            && extent.is_some_and(|extent| extent > i64::from(word));
        let declaration = if aggregate {
            let size = extent.unwrap_or(0);
            arrays.push(name.clone());
            crate::variables::local_declaration("uint8", &format!("{name}[{size:#x}]"), &home)
        } else {
            // The printer records the width of every real access; a slot it only sees
            // addressed has none, and a machine word is the only width left to assume.
            let mut width = if use_.width > 0 { use_.width } else { word };
            width = width.next_power_of_two();
            if let Some(extent) = extent {
                width = width.min(u8::try_from(extent).unwrap_or(u8::MAX));
            }
            crate::variables::local_declaration(c_type(width), name, &home)
        };
        declarations.push(declaration);
    }
    if declarations.is_empty() {
        return;
    }
    // Declarations follow the signature, after the register locals the value flow declared.
    let mut at = signature + 1;
    while at < lines.len() && crate::variables::declaration_name(lines[at].text.trim()).is_some() {
        at += 1;
    }
    let addr = lines[signature].addr;
    let declaration_count = declarations.len();
    for (index, text) in declarations.into_iter().enumerate() {
        lines.insert(at + index, PseudoLine { addr, text });
    }
    // A byte access through an array slot is an ordinary subscript in source:
    // `*(u8*)(&var_20 + i)` becomes `var_20[i]` once the declaration above proved the slot
    // is a byte array. Only the exact printer shape is rewritten; more complex address
    // arithmetic keeps its explicit form rather than guessing an index expression.
    rewrite_array_subscripts(lines, &arrays, at + declaration_count);
}

/// Rewrite `*(u8*)(&name + index)` to `name[index]` for known local byte arrays.
fn rewrite_array_subscripts(lines: &mut [PseudoLine], arrays: &[String], body_start: usize) {
    if arrays.is_empty() {
        return;
    }
    for line in lines.iter_mut().skip(body_start) {
        let original = line.text.clone();
        let mut output = String::with_capacity(original.len());
        let mut rest = original.as_str();
        let mut changed = false;
        while let Some(position) = arrays
            .iter()
            .filter_map(|name| {
                rest.find(&format!("*(u8*)(&{name} + "))
                    .map(|position| (position, name))
            })
            .min_by_key(|(position, _)| *position)
        {
            let (position, name) = position;
            let needle = format!("*(u8*)(&{name} + ");
            output.push_str(&rest[..position]);
            let after = &rest[position + needle.len()..];
            let Some(close) = matching_paren(after) else {
                output.push_str(&needle);
                rest = after;
                continue;
            };
            let index = after[..close].trim();
            if index.is_empty() || index.contains(['"', '\'']) {
                output.push_str(&needle);
                output.push_str(&after[..close]);
                output.push(')');
                rest = &after[close + 1..];
                continue;
            }
            output.push_str(name);
            output.push('[');
            output.push_str(index);
            output.push(']');
            rest = &after[close + 1..];
            changed = true;
        }
        if !changed {
            continue;
        }
        output.push_str(rest);
        line.text = output;
    }
}

/// Offset of the `)` closing the outer cast parenthesis whose contents begin at `text`.
fn matching_paren(text: &str) -> Option<usize> {
    let mut depth = 1usize;
    let mut quoted: Option<char> = None;
    let mut escaped = false;
    for (offset, ch) in text.char_indices() {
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
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(offset);
                }
            }
            _ => {}
        }
    }
    None
}

/// The local part of a function's stack frame, measured from the bottom of the frame.
#[derive(Clone, Copy)]
struct LocalArea {
    /// Offset one past the last local byte (`sub rsp, N` with no saved registers is `N`).
    size: i64,
    /// Depth of `rbp` below the bottom of the frame, when the prologue established one. The
    /// saved registers live above it, so `[rbp-XXh]` stops short of `size`.
    rbp: Option<i64>,
}

/// Measure the function's local area from its prologue.
///
/// This is what the slot names are relative to (the printer normalises every slot by the
/// deepest `rsp`), so the last local extends to the bottom of the area: `push rdi; sub rsp,
/// 0x120` keeps 0x120 bytes of locals below the saved register, which is exactly the buffer
/// `fgets(&var_20, 0x100, …)` fills.
fn local_area(session: &dyn SessionView, cfg: &Cfg, is_64: bool) -> Option<LocalArea> {
    let word = if is_64 { 8i64 } else { 4 };
    let (stack_pointer, frame_pointer) = if is_64 {
        (iced_x86::Register::RSP, iced_x86::Register::RBP)
    } else {
        (iced_x86::Register::ESP, iced_x86::Register::EBP)
    };
    let mut depth = 0i64;
    let mut saved = 0i64;
    // Depth at which `mov rbp, rsp` established the frame pointer; pushes after it would put
    // the saved registers below the pointer, where its depth is no longer the frame top.
    let mut frame_pointer_depth: Option<i64> = None;
    let block = cfg.blocks.first()?;
    for (index, cfg_insn) in block.insns.iter().enumerate() {
        if index >= 24 {
            break;
        }
        let insn = session.insn_at(cfg_insn.addr).ok()??;
        if insn.is_invalid() {
            return None;
        }
        match insn.mnemonic() {
            iced_x86::Mnemonic::Push => {
                if frame_pointer_depth.is_some() {
                    frame_pointer_depth = None;
                }
                depth += word;
                saved += word;
            }
            iced_x86::Mnemonic::Sub
                if insn.op_register(0) == stack_pointer
                    && let Some(size) = immediate_operand(&insn) =>
            {
                depth += size;
            }
            iced_x86::Mnemonic::Mov
                if insn.op_register(0) == frame_pointer && insn.op_register(1) == stack_pointer =>
            {
                frame_pointer_depth = Some(depth);
            }
            iced_x86::Mnemonic::Nop | iced_x86::Mnemonic::Mov | iced_x86::Mnemonic::Lea => {}
            _ => break,
        }
    }
    if depth <= saved {
        return None;
    }
    let size = depth - saved;
    // The frame pointer sits at the top of that area (the saved registers are above it), so
    // the deepest slot is `[rbp - size]`.
    let rbp = frame_pointer_depth.map(|_| size);
    Some(LocalArea { size, rbp })
}

/// The immediate operand of an instruction whose first operand is a stack adjustment.
fn immediate_operand(insn: &recraft_decode::Insn) -> Option<i64> {
    Some(match insn.op_kind(1) {
        iced_x86::OpKind::Immediate8 => i64::from(insn.immediate8()),
        iced_x86::OpKind::Immediate8to32 => i64::from(insn.immediate8to32()),
        iced_x86::OpKind::Immediate8to64 => insn.immediate8to64(),
        iced_x86::OpKind::Immediate16 => i64::from(insn.immediate16()),
        iced_x86::OpKind::Immediate32 => i64::from(insn.immediate32()),
        iced_x86::OpKind::Immediate32to64 => insn.immediate32to64(),
        iced_x86::OpKind::Immediate64 => insn.immediate64() as i64,
        _ => return None,
    })
}

/// C spelling of a slot width in bytes (see `SlotUse::width`).
fn c_type(width: u8) -> &'static str {
    match width {
        0 | 1 => "uint8",
        2 => "uint16",
        3 | 4 => "uint32",
        5..=8 => "uint64",
        _ => "__m128",
    }
}

/// The `var_XX` / `var_nXX` tokens of a line, with whether the token is addressed (`&var_X`),
/// skipping string literals and comments.
fn slot_tokens(text: &str) -> Vec<(&str, bool)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => {
                index += 1;
                while index < bytes.len() {
                    if bytes[index] == b'\\' {
                        index += 2;
                    } else if bytes[index] == b'"' {
                        index += 1;
                        break;
                    } else {
                        index += 1;
                    }
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'/') => break,
            byte if byte.is_ascii_alphabetic() || byte == b'_' => {
                let start = index;
                index += 1;
                while index < bytes.len()
                    && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
                {
                    index += 1;
                }
                let token = &text[start..index];
                if token.starts_with("var_") && slot_key(token).is_some() {
                    let addressed = text[..start].trim_end().ends_with('&');
                    out.push((token, addressed));
                }
            }
            _ => index += 1,
        }
    }
    out
}

/// Byte offset of a slot name from the bottom of the frame (`var_n8` is -8).
fn slot_key(name: &str) -> Option<i64> {
    if let Some(hex) = name.strip_prefix("var_n") {
        return i64::from_str_radix(hex, 16).ok().map(|offset| -offset);
    }
    let hex = name.strip_prefix("var_")?;
    i64::from_str_radix(hex, 16).ok()
}

fn structure(
    session: &dyn SessionView,
    start: Address,
    info: Option<L2Info>,
) -> Result<Pseudocode> {
    // First render the function unchanged. Only when the final listing still contains
    // `goto loc_…` lines that fit the bounded local-clone plan do we render again with the
    // planned edges redirected to clones (Phase 1 of the 2026-12-17 CFG spike).
    let (baseline, plans) = structure_once(session, start, info.clone(), &[], true)?;
    let Some(plans) = plans else {
        return Ok(finalize_structure(baseline));
    };
    if plans.is_empty() {
        return Ok(finalize_structure(baseline));
    }
    if std::env::var_os("RECRAFT_DEBUG_CLONES").is_some() {
        for plan in &plans {
            eprintln!(
                "[clone] src={} target={} join={} region={:?}",
                plan.src, plan.target, plan.join, plan.region
            );
        }
    }
    let (cloned, _) = structure_once(session, start, info, &plans, false)?;
    if cloned_listing_is_better(&baseline, &cloned) {
        Ok(finalize_structure(cloned))
    } else {
        Ok(finalize_structure(baseline))
    }
}

/// Apply the final dead-tail cleanup after the structured/cloned variant has been chosen.
/// Keeping it outside `structure_once` avoids changing the baseline used to plan local
/// clones (removing a tail could otherwise make a poorer cloned layout look preferable).
fn finalize_structure(mut code: Pseudocode) -> Pseudocode {
    drop_trailing_dead_tail_after_top_level_return(&mut code.lines);
    refresh_recovery_header(&mut code.lines);
    code
}

fn refresh_recovery_header(lines: &mut Vec<PseudoLine>) {
    let gotos = lines
        .iter()
        .filter(|line| line.text.contains("goto loc_"))
        .count();
    if let Some(header) = lines
        .iter_mut()
        .find(|line| line.text.starts_with("// L2 structure recovery ("))
    {
        let mut base = header.text.trim_end_matches(')').to_owned();
        if let Some(marker) = base.rfind(", ")
            && base[marker + 2..].ends_with(" goto")
        {
            base.truncate(marker);
        }
        header.text = if gotos > 0 {
            format!("{base}, {gotos} goto)")
        } else {
            format!("{base})")
        };
    }
    if gotos == 0 {
        lines.retain(|line| {
            !line
                .text
                .starts_with("// some loops keep labels (an inner loop exits its parent)")
        });
    }
}

fn goto_count(lines: &[PseudoLine]) -> usize {
    lines
        .iter()
        .filter(|line| line.text.contains("goto loc_"))
        .count()
}

/// Keep a cloned render only when it removes every fallback jump, introduces no duplicate
/// `loc_…` label (a clone shares its instruction addresses with the original), and does not
/// blow the listing up. Partial rewrites are left on the baseline listing.
fn cloned_listing_is_better(baseline: &Pseudocode, cloned: &Pseudocode) -> bool {
    let mut labels: BTreeSet<&str> = BTreeSet::new();
    for line in &cloned.lines {
        let text = line.text.trim_start();
        if text.starts_with("loc_") && !labels.insert(text) {
            return false;
        }
    }
    goto_count(&cloned.lines) == 0
        && goto_count(&baseline.lines) > 0
        && cloned.lines.len() <= baseline.lines.len() * 2 + 16
}

fn structure_once(
    session: &dyn SessionView,
    start: Address,
    info: Option<L2Info>,
    plans: &[ClonePlan],
    plan_more: bool,
) -> Result<(Pseudocode, Option<Vec<ClonePlan>>)> {
    let mut info = info;
    let functions = session.functions()?;
    let Some(function) = functions.iter().find(|function| function.start == start) else {
        let mut fallback = crate::pseudocode_l0(session, start, 512)?;
        fallback.lines.insert(
            0,
            PseudoLine {
                addr: start,
                text: "// no function starts here: showing the flat instruction listing".to_owned(),
            },
        );
        return Ok((fallback, None));
    };
    let cfg = build_cfg(session, function.start, function.end)?;
    if cfg.blocks.is_empty() {
        return Err(Error::internal(format!(
            "no basic blocks at {:#x}",
            start.get()
        )));
    }

    // A user prototype overrides the inferred signature: return type, calling
    // convention and (on x64) the register arguments with their declared names/types.
    let prototype_text = session.prototype_at(start)?;
    let parsed_proto = prototype_text.as_deref().and_then(parse_prototype);
    if let Some(parsed) = parsed_proto.as_ref()
        && let Some(info) = info.as_mut()
    {
        info.ret = parsed.ret;
        if let Some(cc) = parsed.cc {
            info.abi = cc;
        }
        if session.image().is_64 {
            info.args = ArgNames::from_prototype(&parsed.params);
        } else {
            info.args.apply_prototype_x86(&parsed.params);
        }
    }

    let args = info.as_ref().map(|info| &info.args);
    // `apply_type`: struct layouts bound to argument registers for this function.
    let mut arg_structs: BTreeMap<Reg, recraft_core::StructDef> = BTreeMap::new();
    if let Some(args) = args {
        for reg in X64_ARG_REGS {
            if let Some(slot) = args.slot_of(reg)
                && let Some(def) = session.struct_for_arg(start, slot)?
            {
                arg_structs.insert(reg, def);
            }
        }
    }
    let mut bodies = Vec::with_capacity(cfg.blocks.len());
    let no_counts: HashMap<u64, usize> = HashMap::new();
    // A phase timer for performance work: `RECRAFT_PROFILE=1 recraft decompile …` prints how
    // long each stage of the pipeline took.
    let profile = std::env::var_os("RECRAFT_PROFILE").is_some();
    let mut phase = std::time::Instant::now();
    let mut mark = |name: &str| {
        if profile {
            eprintln!(
                "[{:>8.1} ms] {name}",
                phase.elapsed().as_secs_f64() * 1000.0
            );
        }
        phase = std::time::Instant::now();
    };
    mark("cfg");
    // The IAT slot map is the same for every block; build it once per function.
    let imports = crate::import_names(session);
    // PLT stubs are likewise function-wide: a direct call to one is an import call.
    let stubs = crate::import_stubs(session);
    for block in &cfg.blocks {
        bodies.push(lift_block(
            session,
            block.start,
            block.end,
            args,
            &arg_structs,
            None,
            &no_counts,
            None,
            None,
            &imports,
            &stubs,
            None,
            None,
            None,
            false,
        )?);
    }
    mark("first lift");
    // The prologue's frame pointer is the base for `[rbp + disp]` in every block. Blocks
    // that do not reload rbp otherwise name the same slot differently (or leave it raw).
    // The first pass has no stack displacement yet, so probe the entry block with the
    // displacement it always starts at.
    let mut frame_pointer = match cfg.blocks.first() {
        Some(block) => {
            let probe = lift_block(
                session,
                block.start,
                block.end,
                args,
                &arg_structs,
                None,
                &no_counts,
                Some((0, 0)),
                None,
                &imports,
                &stubs,
                None,
                None,
                None,
                false,
            )?;
            let pointers = &probe.stack_pointers;
            let rbp = pointers.iter().find(|(reg, _)| *reg == Reg::Rbp).copied();
            // SysV x64 builds omit the frame pointer: GCC/Clang keep the frame in `rsp` and
            // use a callee-saved register as its alias (`mov rbx, rsp`). Treat that alias
            // as the frame base too; PE keeps the historical rbp-only behaviour.
            if crate::sysv_frames(session) {
                rbp.or_else(|| pointers.iter().find(|(reg, _)| *reg != Reg::Rsp).copied())
            } else {
                rbp
            }
        }
        None => None,
    };
    // Delphi's inline main block starts after the startup call, so its prologue lives in
    // the caller (`start`). Its blocks still address locals through the already-established
    // EBP. When no block writes EBP, treat it as the inherited frame base instead of letting
    // variable recovery turn `[ebp-0x14]` into `dword_ffffffe8[ebp]`.
    if frame_pointer.is_none()
        && !session.image().is_64
        && bodies.iter().all(|body| !body.written.contains(&Reg::Rbp))
    {
        frame_pointer = Some((Reg::Rbp, 0));
    }
    mark("frame probe");
    // Argument copies survive a block split only where every path agrees, so the alias map
    // is a must-analysis over the CFG: a block starts with the intersection of its
    // predecessors' outgoing aliases and applies its own copies on top.
    let alias_effects: Vec<Vec<(Reg, Option<Reg>)>> = bodies
        .iter()
        .map(|body| body.alias_writes.clone())
        .collect();
    let entry_aliases = entry_alias_map(&cfg, &alias_effects, &|reg| {
        args.is_some_and(|args| args.name_for(reg).is_some())
    });
    // Argument-register values also survive a block split when every path agrees and no call
    // in between clobbered them, so a call in a later block still prints its arguments.
    let entry_arg_values = entry_arg_value_map(&cfg, &bodies);
    // Infer argument counts for direct call targets from the callee's prologue. This
    // lets unknown calls render `sub(a, b)` with the right arity instead of dropping
    // arguments or printing all four ABI registers.
    let mut call_arg_counts: HashMap<u64, usize> = HashMap::new();
    let ranges: HashMap<u64, (Address, Address)> = functions
        .iter()
        .map(|function| (function.start.get(), (function.start, function.end)))
        .collect();
    // Shared across every call target of this function, so a chain of wrappers is scanned
    // once instead of once per caller.
    let mut arity_memo: BTreeMap<u64, usize> = BTreeMap::new();
    for target in bodies.iter().flat_map(|body| body.calls.iter().copied()) {
        if target == start.get() {
            if let Some(info) = info.as_ref()
                && info.args.count() > 0
            {
                call_arg_counts.insert(target, info.args.count());
            }
            continue;
        }
        if let Some((target_start, target_end)) = ranges.get(&target) {
            let mut target_start = *target_start;
            let mut target_end = *target_end;
            // Import thunks begin with a single `jmp`; their argument registers are
            // consumed by the real body, so infer from the destination instead.
            for _ in 0..4 {
                let Some(insn) = session.insn_at(target_start).ok().flatten() else {
                    break;
                };
                if insn.mnemonic() != iced_x86::Mnemonic::Jmp {
                    break;
                }
                let Some(next) = insn.branch_target() else {
                    break;
                };
                let Some((next_start, next_end)) = ranges.get(&next.get()).copied() else {
                    break;
                };
                if next_start == target_start {
                    break;
                }
                target_start = next_start;
                target_end = next_end;
            }
            if let Ok(count) = crate::l2::recover_arg_count(
                session,
                target_start,
                target_end,
                &mut arity_memo,
                &ranges,
            ) && count > 0
            {
                call_arg_counts.insert(target, count);
            }
        }
    }
    // Names of callees whose arity is known to be non-empty; only those can receive recovered
    // cross-block arguments (see `fill_split_call_arguments`). A self-recursive call is not in
    // `call_arg_counts`, so the function's own signature (or a scan of its prologue in L1)
    // supplies it.
    let mut callers_with_arguments: BTreeSet<String> = BTreeSet::new();
    for target in call_arg_counts.keys() {
        callers_with_arguments.insert(crate::resolve_name(session, Address::new(*target))?);
    }
    let self_has_arguments = match info.as_ref() {
        Some(info) => info.args.count() > 0,
        None => crate::l2::recover_arg_count(
            session,
            function.start,
            function.end,
            &mut arity_memo,
            &ranges,
        )
        .is_ok_and(|count| count > 0),
    };
    if self_has_arguments {
        callers_with_arguments.insert(crate::resolve_name(session, start)?);
    }
    // SSA-lite: which registers are already overwritten on every path reaching a block.
    // Re-lifting with that seed keeps `argN` off clobbered values at join points.
    let seeds = if args.is_some() {
        let written: Vec<BTreeSet<Reg>> = bodies.iter().map(|body| body.written.clone()).collect();
        entry_written(&cfg, &written)
    } else {
        vec![BTreeSet::new(); cfg.blocks.len()]
    };
    // Stack-slot naming needs each block's entry displacement. The first lifting pass
    // recorded the block-local net/min, so propagate those over the CFG and name every slot
    // relative to the bottom of the frame: the prologue, body and epilogue then agree on
    // what `var_XX` means.
    let (entry_stack, frame_base) = entry_stack_deltas(&cfg, &bodies);
    let flag_sources = block_flag_sources(session, &cfg)?;
    let mut seeded = Vec::with_capacity(cfg.blocks.len());
    mark("alias/arg analysis");
    for (index, block) in cfg.blocks.iter().enumerate() {
        seeded.push(lift_block(
            session,
            block.start,
            block.end,
            args,
            &arg_structs,
            Some(&seeds[index]),
            &call_arg_counts,
            entry_stack[index].map(|entry| (entry, frame_base)),
            flag_sources[index],
            &imports,
            &stubs,
            frame_pointer,
            Some(&entry_aliases[index]),
            Some(&entry_arg_values[index]),
            true,
        )?);
    }
    bodies = seeded;
    // A stack-resolved indirect jump (`push continuation; ...; pop eax; jmp eax`) is now
    // an ordinary single-successor CFG edge. The instruction lifter still renders the
    // branch as `__asm("jmp eax")` because it does not know the resolved target; the CFG
    // does, so drop the redundant opaque statement and let the structure follow the edge.
    for (index, block) in cfg.blocks.iter().enumerate() {
        let stack_resolved = matches!(
            block.edges.as_slice(),
            [(_, recraft_analysis::EdgeKind::Unconditional)]
        );
        if stack_resolved
            && bodies[index].flow == Flow::Fallthrough
            && bodies[index]
                .statements
                .last()
                .is_some_and(|line| line.text.starts_with("__asm(\"jmp "))
        {
            bodies[index].statements.pop();
        }
    }

    mark("seeded lift");
    // Stack slots the body names, with the widths and uses the printer recorded while
    // rendering: a direct slot access prints as a bare name, so the declaration list above
    // the body could not tell a `_QWORD` slot from a byte.
    let mut slots: BTreeMap<String, crate::SlotUse> = BTreeMap::new();
    for body in &bodies {
        for (name, use_) in &body.slots {
            let slot = slots.entry(name.clone()).or_default();
            *slot = crate::SlotUse {
                width: slot.width.max(use_.width),
                read: slot.read || use_.read,
                written: slot.written || use_.written,
                addressed: slot.addressed || use_.addressed,
                indexed: slot.indexed || use_.indexed,
                outgoing: slot.outgoing || use_.outgoing,
            };
        }
    }
    // Callees that are variadic take their argument count from their format string; the
    // prologue is the only signal an unsymbolised binary gives (see `is_variadic_target`).
    let mut variadic: BTreeSet<String> = BTreeSet::new();
    let mut library_names: BTreeMap<String, String> = BTreeMap::new();
    for target in bodies.iter().flat_map(|body| body.calls.iter().copied()) {
        let Some((target_start, target_end)) = ranges.get(&target).copied() else {
            continue;
        };
        let name = crate::resolve_name(session, Address::new(target))?;
        if is_variadic_target(session, target_start, target_end) {
            variadic.insert(name);
        } else if let Some(role) = infer_library_role(session, target_start, target_end, &ranges)
            && name.starts_with("sub_")
        {
            library_names.insert(name, role.to_owned());
        }
    }
    let mut literals: Vec<(String, Address)> = bodies
        .iter()
        .flat_map(|body| body.literals.iter().cloned())
        .collect();
    literals.sort();
    literals.dedup();
    let literal_texts = literals.clone();
    let mut structurer = Structurer::new(
        &cfg,
        bodies,
        info.as_ref().map(|info| info.args.clone()),
        function.end,
        call_arg_counts.clone(),
    );
    structurer.compute_rpo();
    structurer.compute_dominators();
    structurer.compute_post_dominators();
    structurer.compute_loops();
    if !plans.is_empty() {
        structurer.apply_local_clones(plans);
        structurer.reset_emission();
        for index in cfg.blocks.len()..structurer.blocks.len() {
            structurer.labeled[index] = true;
        }
        structurer.compute_rpo();
        structurer.compute_dominators();
        structurer.compute_post_dominators();
        structurer.compute_loops();
    }

    let mut name = session
        .name_at(start)?
        .unwrap_or_else(|| format!("sub_{:x}", start.get()));
    if let Some(parsed_name) = parsed_proto.as_ref().and_then(|parsed| parsed.name.clone()) {
        name = parsed_name;
    }
    // A PLT stub is compiler glue: its incoming registers are forwarded unchanged to the
    // imported function, so rendering it as C would invent uninitialised locals. Show the
    // jump itself, like a disassembler does, and let call sites print the imported name.
    if let Some(stub) = crate::import_stubs(session).get(&start.get()) {
        let mut lines = Vec::with_capacity(4);
        lines.push(PseudoLine {
            addr: start,
            text: format!("// PLT stub for {}", stub.name),
        });
        lines.push(PseudoLine {
            addr: start,
            text: match &info {
                Some(info) => format!(
                    "{} {}{}({}) {{",
                    info.ret.c_name(),
                    info.abi.keyword(),
                    name,
                    info.signature()
                ),
                None => format!("void {name}_l1(void) {{"),
            },
        });
        lines.push(PseudoLine {
            addr: start,
            text: format!("    __asm(\"jmp qword ptr [{:#x}]\");", stub.slot),
        });
        lines.push(PseudoLine {
            addr: start,
            text: "}".to_owned(),
        });
        return Ok((
            Pseudocode {
                func_start: start,
                lines,
                literals: Vec::new(),
            },
            None,
        ));
    }
    let mut lines = Vec::with_capacity(64);
    lines.push(PseudoLine {
        addr: start,
        text: format!(
            "// {} structure recovery ({} blocks)",
            if info.is_some() { "L2" } else { "L1" },
            cfg.blocks.len()
        ),
    });
    match &info {
        Some(info) => {
            if !info.args.is_empty() {
                lines.push(PseudoLine {
                    addr: start,
                    text: format!("// L2 params: {}", info.args.comment()),
                });
            }
            lines.push(PseudoLine {
                addr: start,
                text: format!(
                    "{} {}{}({}) {{",
                    info.ret.c_name(),
                    info.abi.keyword(),
                    name,
                    info.signature()
                ),
            });
        }
        None => {
            lines.push(PseudoLine {
                addr: start,
                text: format!("void {name}_l1(void) {{"),
            });
        }
    }
    mark("pre-emit");
    structurer.emit_all(&mut lines);
    mark("emit");
    hide_stack_probes(session, &mut lines)?;
    // `/GS` canaries and block splits are pure compiler artifacts; removing them before the
    // structural fold passes exposes the real return paths and call arguments. The cookie
    // setup has to be identified before `hide_callee_saves` treats its store as a spill.
    hide_security_cookies(&mut lines);
    hide_stack_guard(&mut lines);
    hide_stack_guard_typed(&mut lines);
    hide_callee_saves(&mut lines);
    // x86 passes arguments on the stack, so the register-based recovery is x64-only.
    if session.image().is_64 {
        fill_split_call_arguments(&mut lines, &callers_with_arguments);
    }
    tidy_labels(&mut lines);
    for _ in 0..4 {
        drop_unreachable_tails(&mut lines);
    }
    mark("  tails");
    fold_jumps_over_braces(&mut lines);
    fold_sibling_tail_gotos(&mut lines);
    fold_return_labels(&mut lines);
    fold_return_tail_labels(&mut lines);
    fold_last_label_tails(&mut lines);
    mark("  gotos");
    merge_identical_if_arms(&mut lines);
    fold_compound_assignments(&mut lines);
    fold_load_modify_store(&mut lines);
    simplify_negated_conditions(&mut lines);
    fold_single_use_temporaries(&mut lines);
    fold_store_copies(&mut lines);
    fold_carry_masks(&mut lines);
    drop_dead_register_writes(&mut lines);
    drop_unused_register_writes(&mut lines);
    fold_store_value_temporaries(&mut lines);
    mark("  folds");
    strip_condition_parentheses(&mut lines);
    hoist_invariant_loop_setups(&mut lines);
    fold_constant_loops(&mut lines);
    merge_else_if(&mut lines);
    flatten_terminating_else(&mut lines);
    // The rewritten loop and `else if` conditions may now carry a negated comparison or the
    // generator's extra parentheses.
    simplify_negated_conditions(&mut lines);
    strip_condition_parentheses(&mut lines);
    collapse_nested_if_wrappers(&mut lines);
    strip_inline_condition_parentheses(&mut lines);
    // The stack-protector guard is bookkeeping like the epilogue restores: hiding it also
    hide_stack_guard(&mut lines);
    hide_stack_guard_typed(&mut lines);
    hide_stack_guard_typed(&mut lines);
    mark("  ifs");
    tidy_labels(&mut lines);
    drop_unreachable_tails(&mut lines);
    drop_overwritten_assignments(&mut lines);
    drop_dead_slot_stores(&mut lines);
    // Epilogue restores no longer pair with anything once spills are gone, so identifying
    // them as bookkeeping also makes the argument-copy propagation safe.
    hide_epilogue_restores(&mut lines);
    // Duplicate spills to one slot were just collapsed, so more save/restore pairs are
    // recognizable now.
    hide_callee_saves(&mut lines);
    propagate_argument_spills(&mut lines);
    propagate_argument_copies(&mut lines);
    mark("  spills");
    materialize_missing_labels(&mut lines);
    // Runs last: the return value is folded only once every rewrite that can move or drop
    // the producing statement has settled.
    if let Some(info) = info.as_ref() {
        fold_return_values(&mut lines, info.ret);
        // The folded `return` reads the value's temporary, so give that temporary the same
        // single-use inlining chance as a condition.
        fold_single_use_temporaries(&mut lines);
        fold_constant_byte_returns(&mut lines);
        fold_assigned_returns(&mut lines);
    }
    // Shared exit paths are now `return <value>;`; a jump to one is an early return.
    mark("  returns");
    fold_trivial_return_labels(&mut lines);
    // Recover loops and guards from the labelled fallback text. Each fold can expose
    // another one (a loop body with its own skips), so repeat until settled.
    // A temporary read by the very next statement is a local variable in the source; folding
    // it must run before the loop folds so the statement text is final there too.
    for _ in 0..4 {
        let before = lines.len();
        inline_adjacent_temporaries(&mut lines);
        if lines.len() == before {
            break;
        }
    }
    // Loop continuations that the early tail passes leave as labels. They are the loop's
    // `break` destination until the loop folds; only these deferred tails are copied after.
    let deferred_loop_exits: BTreeSet<u64> = if cfg.blocks.len() <= 512 {
        pending_loop_continuations(&lines)
            .into_iter()
            .map(|(_, _, continuation)| continuation)
            .collect()
    } else {
        BTreeSet::new()
    };
    for _ in 0..3 {
        let mut changed = fold_backward_gotos_into_loops(&mut lines);
        changed += split_shared_tail_into_branches(&mut lines);
        changed += fold_short_forward_gotos(&mut lines);
        changed += wrap_backward_jumps_in_loops(&mut lines);
        changed += fold_loop_exit_gotos_to_break(&mut lines);
        if changed == 0 {
            break;
        }
    }
    // Loop exits are resolved now (`break`, or a single jump after the loop). Copy only
    // the continuation tails the early passes deliberately left alone, then drop the
    // originals left unreachable behind the copied returns.
    if fold_return_tail_labels_filtered(&mut lines, Some(&deferred_loop_exits)) > 0 {
        drop_unreachable_tails(&mut lines);
    }
    fill_cross_block_arguments(&mut lines); // A function whose every exit is a bare `return;` returns nothing, so the signature says
    // `void` instead of keeping the register-width type the ABI would suggest. A body that
    // ends with a call is left alone: `f(); ret` may be `return f();` in the source.
    if let Some(signature) = lines.iter().position(|line| line.text.ends_with(") {")) {
        let returns_value = lines.iter().skip(signature + 1).any(|line| {
            let text = line.text.trim();
            text.starts_with("return ") && text != "return;"
        });
        let ends_with_call = lines
            .iter()
            .rev()
            .map(|line| line.text.trim())
            .find(|text| !text.is_empty() && *text != "}")
            .is_some_and(|text| {
                text.ends_with(");") && !text.starts_with("return") && !text.contains('=')
            });
        if !returns_value
            && !ends_with_call
            && let Some((ret, rest)) = lines[signature].text.split_once(' ')
            && matches!(
                ret,
                "int8" | "int16" | "int32" | "int64" | "uint8" | "uint16" | "uint32" | "uint64"
            )
        {
            lines[signature].text = format!("void {rest}");
        }
    }

    fold_constant_registers(&mut lines);
    merge_address_constants(&mut lines);
    fold_literal_arithmetic(&mut lines);
    // The constant fold just turned `rcx += rdx` into `rcx += 0x…`, so an accumulation can now
    // merge back into the assignment that produced its input.
    merge_accumulations(&mut lines);
    // Later passes move loads and copies around, which exposes more adjacent pairs.
    for _ in 0..2 {
        fold_constant_registers(&mut lines);
        merge_address_constants(&mut lines);
        fold_literal_arithmetic(&mut lines);
        merge_accumulations(&mut lines);
    }
    fold_compound_assignments(&mut lines);
    drop_noop_statements(&mut lines);
    // Folding a constant into a call argument (`ecx = 0; call(rcx)` → `call(0)`) can leave
    // the assignment that produced it dead; the write-drop pass above ran before that.
    drop_unused_register_writes(&mut lines);
    // The dispatch ladder is rebuilt from the final text: the constant folds above have
    // already settled the subtracted immediates, and nothing after this point rewrites the
    // arm bodies in a way that would break the `case` labels.
    fold_dispatch_ladders(&mut lines);
    fold_terminal_tail_jumps(&mut lines);
    if info.is_some() {
        // The typed view is the one people read; the raw L1 view keeps the explicit epilogue.
        drop_trailing_void_return(&mut lines);
    }
    mark("text passes");
    normalize_infinite_loops(&mut lines);
    mark("  norm loops");
    name_known_struct_fields(&mut lines);
    mark("  struct fields");
    name_structure_instances(&mut lines);
    mark("  struct inst");
    name_void_pointer_fields(&mut lines);
    mark("  void fields");
    name_global_data(&mut lines);
    mark("  globals");
    {
        let mut functions: HashMap<u64, String> = HashMap::new();
        for name in constants(&lines) {
            if ranges.contains_key(&name) {
                functions.insert(name, crate::resolve_name(session, Address::new(name))?);
            }
        }
        let data: Vec<(u64, u64)> = session
            .segments()
            .iter()
            .filter(|segment| {
                matches!(
                    segment.kind,
                    recraft_core::SegmentKind::Data | recraft_core::SegmentKind::Bss
                )
            })
            .map(|segment| (segment.range.start.get(), segment.range.end.get()))
            .collect();
        let literals: HashMap<u64, String> = literal_texts
            .iter()
            .map(|(text, address)| (address.get(), text.clone()))
            .collect();
        name_address_constants(&mut lines, &functions, &literals, &data);
    }
    mark("  constants");
    if info.is_some()
        && let Some(frame) = entry_frame_size(session, &cfg)
    {
        // Show the size of the stack frame in the header: it tells a reader how much local
        // state the function keeps without walking the prologue.
        if let Some(line) = lines
            .iter_mut()
            .find(|line| line.text.starts_with("// L2 structure recovery ("))
        {
            line.text = format!("{}, frame {frame:#x}", line.text.trim_end_matches(')')) + ")";
        }
        name_stack_arguments(&mut lines, frame, parsed_proto.is_some());
    }
    mark("  stack args");
    mark("post passes");
    name_handle_slots(&mut lines);
    tidy_labels(&mut lines);
    hide_seh_frames(&mut lines);
    hide_frame_pointer_setups(&mut lines);
    // Runs after every pass that can move a call: the arguments are final here, and the
    // trimmed call keeps the extra registers out of the L2 value flow (they would widen the
    // variables they come from).
    trim_variadic_calls(&mut lines, &variadic);
    // Names inferred from structure, not from a symbol table. They are display-only: nothing is
    // written back to the project, and the header lists what was inferred and why.
    let mut inferred = infer_library_names(&lines, &variadic);
    inferred.extend(library_names);
    if !inferred.is_empty() {
        apply_inferred_names(&mut lines, &inferred);
        let note = inferred
            .iter()
            .map(|(from, to)| format!("{from} = {to}"))
            .collect::<Vec<_>>()
            .join(", ");
        lines.insert(
            1,
            PseudoLine {
                addr: start,
                text: format!("// inferred: {note}"),
            },
        );
    }
    mark("naming");
    lines.push(PseudoLine {
        addr: start,
        text: "}".to_owned(),
    });
    if info.is_some() {
        // Typed L2 view: express the common register-only SSE operations as their C
        // intrinsics before value recovery names the XMM/GPR results. L1 keeps the raw
        // assembly it had emitted (golden form and structure metrics stay unchanged).
        lower_mxcsr_intrinsics(&mut lines);
        lower_cpuid_xgetbv_intrinsics(&mut lines);
        lower_atomic_intrinsic_asm(&mut lines);
        lower_wide_integer_asm(&mut lines);
        lower_vector_pseudo_intrinsics(&mut lines);
        capture_conditional_move_outputs(&mut lines);
        // The typed view is what a reader compares to source: replace machine registers by
        // recovered locals. L1 stays register-level (it is the golden snapshot form).
        crate::variables::recover_variables(
            &mut lines,
            session.image().is_64,
            crate::sysv_frames(session),
        );
        declare_intrinsic_temporary(&mut lines, "cpuid_regs", "uint32 cpuid_regs[4];");
        declare_intrinsic_temporary(&mut lines, "udiv128_rem", "uint64 udiv128_rem;");
        declare_intrinsic_temporary(&mut lines, "idiv128_rem", "int64 idiv128_rem;");
        // The frame slots the body names are locals too, and IDA declares them with their
        // storage behind a comment (`uint64 var_20; // [rsp+20h] [rbp-108h]`). Runs before
        // the user renames and the frame relabel so both reach the declaration lines.
        declare_stack_slots(
            &mut lines,
            &slots,
            local_area(session, &cfg, session.image().is_64),
            session.image().is_64,
        );
        lower_ldmxcsr_intrinsics(&mut lines);
        apply_user_var_names(&mut lines, session, start);
        render_variadic_home_area(&mut lines);
        // A single `return v;` after an if/else whose leaves each compute `v` is one CFG
        // join block more than the source-level returns need; keep the returns in the leaves.
        fold_shared_return_into_branches(&mut lines);
    }
    // A loop whose early failure exits past its normal-exit success tail is represented by
    // a flag + break instead of a cross-scope goto. Runs on both views before the fallback
    // count/header is refreshed; L1 is also what `metrics` uses for its structured rate.
    fold_loop_early_exit_to_flag(&mut lines);
    // A function that still has jumps says so in the header: a reader can tell at a glance that
    // this body could not be reduced to structured control flow.
    let fallbacks = lines
        .iter()
        .filter(|line| line.text.contains("goto loc_"))
        .count();
    if fallbacks > 0
        && let Some(header) = lines
            .iter_mut()
            .find(|line| line.text.starts_with("// L2 structure recovery ("))
    {
        header.text = format!("{}, {fallbacks} goto)", header.text.trim_end_matches(')'));
    } else if fallbacks == 0 {
        // The early-exit flag removed the last cross-scope goto; do not leave the emitter's
        // "some loops keep labels" note above an ordinary, label-free loop.
        lines.retain(|line| {
            !line
                .text
                .starts_with("// some loops keep labels (an inner loop exits its parent)")
        });
    }
    // IDA spells locals by their distance below the frame pointer. The printer names them by
    // rsp offset whenever `stack_layout` could not prove the frame (a `pop` mid-prologue, an
    // intrinsic that touches rsp …), so relabel with the frame size from the prologue.
    if let Some(frame) = prologue_frame_size(session, function.start) {
        relabel_frame_slots(&mut lines, frame);
    }
    // A user-set prototype is authoritative for naming/definitions; show it verbatim
    // above the generated signature (which already reflects its parsed types/names).
    if let Some(prototype) = session.prototype_at(start)? {
        lines.insert(
            0,
            PseudoLine {
                addr: start,
                text: format!("// prototype: {prototype}"),
            },
        );
    }
    let plans = if plan_more {
        let plans = structurer.plan_local_clones(&lines);
        (!plans.is_empty()).then_some(plans)
    } else {
        None
    };
    if info.is_some() {
        apply_user_local_names(&mut lines, session, start);
    }
    Ok((
        Pseudocode {
            func_start: start,
            lines,
            literals,
        },
        plans,
    ))
}

/// Collapse the five compiler-generated statements of an x86 SEH frame installation:
///
/// ```text
/// eax = 0;                              // scratch zero register
/// [esp-4] = ebp;                        // saved frame pointer (var_64)
/// [esp-8] = handler;                    // exception handler address (var_60)
/// [esp-c] = __readfsdword(eax);         // previous SEH chain (var_5c)
/// __writefsdword(eax, esp);             // install the new frame
/// ```
///
/// `__seh_push(handler)` keeps the only program-relevant fact (which handler is
/// registered) and hides three stack slots that are never read as program data. A frame is
/// only collapsed when none of its slots is mentioned anywhere else in the function: if the
/// compiler reuses a slot for a real local after leaving the `try` scope, the original
/// statements stay visible.
fn hide_seh_frames(lines: &mut Vec<PseudoLine>) {
    let mut index = 0usize;
    while index + 4 < lines.len() {
        let raw: Vec<&str> = lines[index..index + 5]
            .iter()
            .map(|line| line.text.trim())
            .collect();
        let Some((handler, slots)) = seh_frame_sequence(&raw) else {
            index += 1;
            continue;
        };
        let outside_mentions = lines
            .iter()
            .enumerate()
            .filter(|(other, _)| *other < index || *other >= index + 5)
            .any(|(_, line)| slots.iter().any(|slot| mentions_token(&line.text, slot)));
        if outside_mentions {
            index += 1;
            continue;
        }
        let indent = lines[index]
            .text
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .collect::<String>();
        let addr = lines[index].addr;
        let call = format!("{indent}__seh_push({handler});");
        lines.splice(index..index + 5, [PseudoLine { addr, text: call }]);
        index += 1;
    }
}

/// Match `reg=0; var=ebp; var=0x…; var=__readfsdword(reg); __writefsdword(reg, esp);`.
fn seh_frame_sequence(lines: &[&str]) -> Option<(String, [String; 3])> {
    let zero = lines[0].strip_suffix(" = 0;")?;
    if !is_x86_gpr(zero) {
        return None;
    }
    let (saved_frame, frame_base) = lines[1].strip_suffix(';')?.split_once(" = ")?;
    if frame_base != "ebp" || !is_stack_slot(saved_frame) {
        return None;
    }
    let (handler_slot, handler) = lines[2].strip_suffix(';')?.split_once(" = ")?;
    if !is_stack_slot(handler_slot)
        || !handler.starts_with("0x")
        || handler.len() <= 2
        || !handler[2..].chars().all(|ch| ch.is_ascii_hexdigit())
    {
        return None;
    }
    let (chain_slot, chain_read) = lines[3]
        .strip_suffix(';')?
        .split_once(" = __readfsdword(")?;
    if !is_stack_slot(chain_slot) || chain_read.strip_suffix(')')? != zero {
        return None;
    }
    let write = lines[4]
        .strip_prefix("__writefsdword(")?
        .strip_suffix(");")?;
    let (write_register, value) = write.split_once(", ")?;
    if write_register != zero || value != "esp" {
        return None;
    }
    Some((
        handler.to_owned(),
        [
            saved_frame.to_owned(),
            handler_slot.to_owned(),
            chain_slot.to_owned(),
        ],
    ))
}

fn is_x86_gpr(name: &str) -> bool {
    matches!(name, "eax" | "ebx" | "ecx" | "edx" | "esi" | "edi")
}

fn is_stack_slot(name: &str) -> bool {
    name.strip_prefix("var_")
        .is_some_and(|suffix| !suffix.is_empty() && suffix.chars().all(|ch| ch.is_ascii_hexdigit()))
}

/// Rendered argument-register values that hold on entry to each block.
///
/// Must-analysis over the four x64 argument slots: a value is inherited only when every
/// predecessor leaves the same text in that register. Calls clear the slots, so a call site
/// never inherits a value that an intervening call would have destroyed.
/// `rbp = &var_100;` only establishes the frame base used for slot naming; the variable is
/// an artifact of the machine frame, not of the program. When the register is never named
/// again the line tells the reader nothing, so it is dropped.
fn hide_frame_pointer_setups(lines: &mut Vec<PseudoLine>) {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for line in lines.iter() {
        for token in line
            .text
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .filter(|token| !token.is_empty())
        {
            *counts.entry(token.to_owned()).or_insert(0) += 1;
        }
    }
    lines.retain(|line| {
        let text = line.text.trim();
        let Some((lhs, rhs)) = text
            .strip_suffix(';')
            .and_then(|statement| statement.split_once(" = "))
        else {
            return true;
        };
        let frame_register = matches!(
            lhs,
            "rbx" | "rbp" | "rsi" | "rdi" | "r12" | "r13" | "r14" | "r15"
        );
        let slot = rhs.starts_with("&var_");
        !(frame_register && slot && counts.get(lhs).copied().unwrap_or(0) == 1)
    });
}

/// Consume up to `limit` argument setups immediately above a tail call, in ABI order
/// (`rcx`, `rdx`, `r8`, `r9`). A setup is only taken when it is the last remaining line and
/// assigns the next register, so the values are still live in those registers at the call.
fn take_adjacent_arguments(lines: &mut Vec<PseudoLine>, limit: usize) -> Vec<String> {
    const ABI: [&str; 4] = ["rcx", "rdx", "r8", "r9"];
    let mut arguments = Vec::new();
    for register in ABI.iter().take(limit.min(ABI.len())) {
        let Some(last) = lines.last() else {
            break;
        };
        let Some((lhs, rhs)) = plain_assignment(&last.text) else {
            break;
        };
        if lhs != *register || rhs.is_empty() {
            break;
        }
        arguments.push(rhs.to_owned());
        lines.pop();
    }
    arguments
}
/// A Win32 structure that an API fills through a pointer argument: the APIs that reveal it
/// (`&var_XX` in their argument list) and the fields as (byte offset, name).
struct KnownStruct {
    apis: &'static [&'static str],
    fields: &'static [(&'static str, &'static str)],
}

/// `RECT` is filled by the rectangle getters, `POINT` by the cursor/screen mappers and `MSG`\n/// by the message-loop calls. Field names
/// are applied to later member accesses only, so the address passed to the API and the wide
/// clear before it keep the plain slot name.
const KNOWN_STRUCTS: [KnownStruct; 3] = [
    KnownStruct {
        apis: &[
            "AdjustWindowRectEx",
            "CopyRect",
            "GetClientRect",
            "GetUpdateRect",
            "GetWindowRect",
            "InflateRect",
            "InvalidateRect",
            "OffsetRect",
            "PtInRect",
            "SetRect",
        ],
        fields: &[("0", "left"), ("4", "top"), ("8", "right"), ("c", "bottom")],
    },
    KnownStruct {
        apis: &["GetCursorPos", "ClientToScreen", "ScreenToClient"],
        fields: &[("0", "x"), ("4", "y")],
    },
    KnownStruct {
        apis: &[
            "GetMessageW",
            "PeekMessageW",
            "DispatchMessageW",
            "TranslateMessage",
        ],
        fields: &[
            ("0", "hwnd"),
            ("8", "message"),
            ("10", "wParam"),
            ("18", "lParam"),
            ("20", "time"),
            ("28", "pt.x"),
            ("2c", "pt.y"),
        ],
    },
];

/// A constant moved into a register for a single comparison reads better inline:
/// `eax = 0x111; … if (arg2 > eax) {` becomes `if (arg2 > 0x111) {`. The assignment is only
/// dropped when the register is written again before any other read, so the value cannot be
/// live afterwards.
fn fold_constant_registers(lines: &mut Vec<PseudoLine>) {
    let mut depths = line_depths(lines);
    // The last line that writes each register base. A constant assignment that is a register's
    // final write holds for the rest of the function, so a use in a nested block can take it
    // (the image base is loaded once in the prologue and read from inside every loop); only a
    // value that is rewritten later needs the "same block, ten lines" restriction below.
    let mut last_write: HashMap<u8, usize> = HashMap::new();
    for (position, line) in lines.iter().enumerate() {
        if let Some(name) = assigned_register_name(&line.text)
            && let Some(base) = register_base_any(name)
        {
            last_write.insert(base, position);
        }
    }
    let mut index = 0;
    while index < lines.len() {
        let text = lines[index].text.trim().to_owned();
        let Some(statement) = text.strip_suffix(';') else {
            index += 1;
            continue;
        };
        let Some((register, value)) = statement.split_once(" = ") else {
            index += 1;
            continue;
        };
        let register = register.trim().to_owned();
        let value = value.trim().to_owned();
        if !is_identifier(&register) || register.starts_with("var_") || register.starts_with("arg")
        {
            index += 1;
            continue;
        }
        if is_frame_register(&register) || !is_constant(&value) {
            index += 1;
            continue;
        }
        // Every spelling that still holds the constant: the 32-bit name, its 16/8-bit halves,
        // and — when the value survives the zero-extension — the 64-bit parent
        // (`r9d = 0; … (r9 + 2)`). A negative literal stays out: `eax = -1` leaves
        // `0xffffffff` in rax, which is not `-1`.
        let wide = wide_register(&register).filter(|_| stays_in_32_bits(&value));
        let mut family = vec![register.clone()];
        family.extend(narrow_register(&register).into_iter().map(str::to_owned));
        if let Some(wide) = wide {
            family.push(wide.to_owned());
        }
        // The constant holds until the register is written, so the first *foldable* read is
        // used; a read that cannot take the constant (`r9d = (rax - 5)`) does not stop the
        // scan, it only rules itself out. A use in a nested block may see a loop-carried value
        // instead of the constant above it, so it is only folded when this assignment is the
        // register's final write; otherwise the scan stays in the same block.
        let final_value = register_base_any(&register)
            .and_then(|base| last_write.get(&base).map(|last| *last == index))
            .unwrap_or(false);
        let limit = if final_value {
            (index + 400).min(lines.len())
        } else {
            (index + 10).min(lines.len())
        };
        let mut fold: Option<(usize, String, String)> = None;
        for offset in index + 1..limit {
            let statement = lines[offset].text.trim();
            let body = statement.trim_end_matches(';');
            // The constant only applies where the definition dominates the use. A `}` that
            // leaves the definition's block ends that: the following text belongs to another
            // path (`if (x) { eax = 1; return; } *(u8*)(rax) = 0;` must not fold).
            if depths[offset] < depths[index] {
                break;
            }
            if family.iter().any(|name| assigns_to(body, name)) {
                break;
            }
            // A terminator at the definition's own level also ends its path.
            if depths[offset] == depths[index]
                && (body == "return"
                    || body.starts_with("return ")
                    || body.starts_with("goto ")
                    || body == "break"
                    || body == "continue"
                    || statement.starts_with("} while"))
            {
                break;
            }
            if !final_value && depths[offset] != depths[index] {
                continue;
            }
            let Some(spelling) = family
                .iter()
                .find(|name| contains_token(statement, name))
                .cloned()
            else {
                continue;
            };
            // The literal in the width the statement reads: a 16/8-bit spelling truncates it,
            // the 32-bit name and its zero-extended parent keep it.
            let folded_value = if spelling == register || wide.is_some_and(|wide| wide == spelling)
            {
                value.clone()
            } else {
                if !is_truncated_constant(&value, &spelling) {
                    continue;
                }
                truncate_constant(&value, &spelling)
            };
            if let Some(condition) = statement
                .strip_prefix("if (")
                .and_then(|rest| rest.strip_suffix(") {"))
            {
                // A bare truth test has no comparison to fold into, and folding the only
                // operand of a comparison would print a constant condition (`if (0 >= 0)`)
                // that reads worse than the register. Only the comparison itself counts: the
                // `/* signed */` marker is a comment and a trailing `&& other` keeps the
                // condition meaningful, so the checked text stops at the first comment.
                let compared = condition.split("/*").next().unwrap_or(condition);
                if condition.trim() == spelling
                    || !has_identifier(&replace_token(compared, &spelling, ""))
                {
                    continue;
                }
                fold = Some((offset, spelling, folded_value));
                break;
            }
            // `rcx += rdx;` with `rdx = 0x140000000` is one arithmetic step: fold the constant
            // into the compound assignment. Only the right-hand side is a fold site —
            // `rdx += rcx` writes the register instead of reading it.
            if compound_operand(body, &spelling).is_some() {
                fold = Some((offset, spelling, folded_value));
                break;
            }
            // `var_30 = rax;` with `rax = 0` is a constant store written through a register.
            // Only a full-width write is folded: a narrow spelling (`var_8 = al`,
            // `var_4c0 = r13w`) also tells the reader the store width, and a vector register
            // (`xmm0 = 0; xmmword_X = xmm0;`) prints a block clear rather than an integer.
            if wide_register_base(&register).is_some()
                && (spelling == register || wide.is_some_and(|wide| wide == spelling))
                && plain_assignment(statement)
                    .is_some_and(|(target, source)| source == spelling && target != spelling)
            {
                fold = Some((offset, spelling, folded_value));
                break;
            }
            // A constant base inside an address expression: `((rax + rdi) + 0x18380)`
            // with `rdi = 0x140000000` is one image address plus an index. Only uses
            // inside a `*(type*)(…)` operand qualify; a call argument or an ordinary
            // arithmetic statement keeps the register (it may be a live named value).
            if contains_token(statement, &spelling) && statement.contains("*)(") {
                fold = Some((offset, spelling, folded_value));
                break;
            }
        }
        let Some((use_index, folded, folded_value)) = fold else {
            index += 1;
            continue;
        };
        let candidate = lines[use_index].text.clone();
        if let Some(condition) = candidate
            .trim()
            .strip_prefix("if (")
            .and_then(|rest| rest.strip_suffix(") {"))
        {
            let indent = " ".repeat(leading_spaces(&candidate));
            lines[use_index].text = format!(
                "{indent}if ({}) {{",
                replace_token(condition, &folded, &folded_value)
            );
        } else {
            lines[use_index].text = replace_token(&candidate, &folded, &folded_value);
        }
        // The assignment is dead once a full write of the register or its parent comes before
        // any read: a later `r9` read still sees the zero-extended constant, and a write to
        // `al` alone leaves the upper bits, so both keep the value alive.
        let mut dead = true;
        for line in lines.iter().skip(use_index + 1) {
            let body = line.text.trim().trim_end_matches(';');
            if assigns_to(body, &register) || wide.is_some_and(|wide| assigns_to(body, wide)) {
                break;
            }
            if family.iter().any(|name| contains_token(body, name)) {
                dead = false;
                break;
            }
        }
        if dead {
            lines.remove(index);
            depths.remove(index);
            continue;
        }
        index += 1;
    }
}

/// `(x + 0x140000000) + 0x18380` is one address: the image base plus the instruction's own
/// displacement. Both halves come from different sources (a `lea` of the base, then the
/// memory operand), so the lifter prints them as two additions. Merging them is exactly what
/// the machine does (integer addition) and lets the data-symbol naming below see one address —
/// which is how `(((i + 0x140000000) + 0x18380))` becomes `byte_140018380[i]`.
fn merge_address_constants(lines: &mut [PseudoLine]) {
    const OP: &str = " + 0x";
    for line in lines.iter_mut() {
        let mut search = 0usize;
        while let Some(offset) = line.text[search..].find(") + 0x") {
            // `(X + 0xN)` where X itself ends in `+ 0xM`: the `)` before the sum's constant
            // closes X. The sum's own `(` is one group further out.
            let close = search + offset;
            let digits = line.text[close + 1 + OP.len()..]
                .chars()
                .take_while(|ch| ch.is_ascii_hexdigit())
                .count();
            let end = close + 1 + OP.len() + digits;
            let Some(second) = (digits > 0 && line.text[end..].starts_with(')'))
                .then(|| u64::from_str_radix(&line.text[close + 1 + OP.len()..end], 16).ok())
                .flatten()
            else {
                search = close + 1;
                continue;
            };
            let (Some(open_x), Some(open)) = (
                matching_open(&line.text, close),
                matching_open(&line.text, end),
            ) else {
                search = close + 1;
                continue;
            };
            // X has to be the sum's first operand, otherwise this is not a nested addition.
            if open + 1 != open_x {
                search = close + 1;
                continue;
            }
            let inner = &line.text[open_x + 1..close];
            let Some(inner_at) = inner.rfind(OP) else {
                search = close + 1;
                continue;
            };
            let first_digits = &inner[inner_at + OP.len()..];
            let Some(first) = (first_digits.chars().all(|ch| ch.is_ascii_hexdigit())
                && !first_digits.is_empty())
            .then(|| u64::from_str_radix(first_digits, 16).ok())
            .flatten() else {
                search = close + 1;
                continue;
            };
            let Some(sum) = first.checked_add(second) else {
                search = close + 1;
                continue;
            };
            let head = &inner[..inner_at];
            let replacement = format!("({head} + 0x{sum:x})");
            // `((X) + 0xN)` becomes `(X + 0xM)`: the outer group and the inner one collapse
            // into one, so the parentheses stay balanced.
            line.text.replace_range(open..=end, &replacement);
            search = open + replacement.len();
        }
    }
}

/// `(0 + 0x1234)` is `0x1234` and `(0x1234 - 0x1234)` is `0`. The printer folds arithmetic on
/// expression trees, but two literals can meet only after a register constant is folded into
/// the text (a zeroed register becomes the base of an address). Evaluating the pair keeps the
/// address recognisable: `*(u64*)((0 + 0x…)）` would otherwise hide a global read.
fn fold_literal_arithmetic(lines: &mut [PseudoLine]) {
    for line in lines.iter_mut() {
        let mut search = 0usize;
        while let Some(offset) = line.text[search..].find('(') {
            let open = search + offset;
            let inner_start = open + 1;
            let Some((first, after_first)) = parse_literal(&line.text, inner_start) else {
                search = open + 1;
                continue;
            };
            let rest = &line.text[after_first..];
            let Some(operator) = [" + ", " - ", " * ", " & ", " | ", " ^ "]
                .iter()
                .find(|operator| rest.starts_with(**operator))
            else {
                search = open + 1;
                continue;
            };
            let Some((second, after_second)) =
                parse_literal(&line.text, after_first + operator.len())
            else {
                search = open + 1;
                continue;
            };
            if !line.text[after_second..].starts_with(')') {
                search = open + 1;
                continue;
            }
            let value = match *operator {
                " + " => first.checked_add(second),
                " - " => first.checked_sub(second),
                " * " => first.checked_mul(second),
                " & " => Some(first & second),
                " | " => Some(first | second),
                _ => Some(first ^ second),
            };
            let Some(value) = value else {
                search = open + 1;
                continue;
            };
            let replacement = if value < 10 {
                value.to_string()
            } else {
                format!("{value:#x}")
            };
            line.text.replace_range(open..=after_second, &replacement);
            search = open + replacement.len();
        }
    }
}

/// A decimal or `0x`-hex literal starting at `start`, with the index just past it.
fn parse_literal(text: &str, start: usize) -> Option<(u64, usize)> {
    let rest = &text[start..];
    if let Some(hex) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        let digits = hex.chars().take_while(|ch| ch.is_ascii_hexdigit()).count();
        if digits == 0 {
            return None;
        }
        return Some((
            u64::from_str_radix(&hex[..digits], 16).ok()?,
            start + 2 + digits,
        ));
    }
    // A bare token must be decimal: hex letters without the prefix are register names.
    let digits = rest.chars().take_while(|ch| ch.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    Some((rest[..digits].parse().ok()?, start + digits))
}

/// Index of the `(` that opens the group closed by the `)` at `close`.
fn matching_open(text: &str, close: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (index, ch) in text[..=close].char_indices().rev() {
        match ch {
            ')' => depth += 1,
            '(' => {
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

// The register named on the right of a compound assignment (`x += rdx;` → `rdx`).
fn compound_operand(statement: &str, register: &str) -> Option<String> {
    let body = statement.trim_end_matches(';');
    for operator in [
        " += ", " -= ", " &= ", " |= ", " ^= ", " *= ", " <<= ", " >>= ", " /= ", " %= ",
    ] {
        if let Some((_, right)) = body.split_once(operator) {
            let right = right.trim();
            if right == register {
                return Some(right.to_owned());
            }
        }
    }
    None
}
/// The 64-bit parent of a 32-bit register (`eax` → `rax`, `r8d` → `r8`). A 64-bit name has
/// no parent of its own.
fn wide_register(register: &str) -> Option<&'static str> {
    const BASES: [&str; 16] = [
        "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12",
        "r13", "r14", "r15",
    ];
    let wide = BASES[usize::from(wide_register_base(register)?)];
    (wide != register).then_some(wide)
}

/// Whether a constant survives the zero-extension of a 32-bit write into the parent
/// register: values up to `0xffffffff` do, a negative literal does not (`eax = -1` puts
/// `0xffffffff` in rax, not `-1`).
fn stays_in_32_bits(value: &str) -> bool {
    parse_constant(value).is_some_and(|number| number <= u64::from(u32::MAX))
}

/// The 16- and 8-bit names of a 32-bit register (`eax` → `ax`, `al`).
fn narrow_register(register: &str) -> Vec<&'static str> {
    let pair = match register {
        "eax" => ("ax", "al"),
        "ebx" => ("bx", "bl"),
        "ecx" => ("cx", "cl"),
        "edx" => ("dx", "dl"),
        "esi" => ("si", "si"),
        "edi" => ("di", "di"),
        "esp" => ("sp", "sp"),
        "ebp" => ("bp", "bp"),
        "r8d" => ("r8w", "r8b"),
        "r9d" => ("r9w", "r9b"),
        "r10d" => ("r10w", "r10b"),
        "r11d" => ("r11w", "r11b"),
        "r12d" => ("r12w", "r12b"),
        "r13d" => ("r13w", "r13b"),
        "r14d" => ("r14w", "r14b"),
        "r15d" => ("r15w", "r15b"),
        _ => return Vec::new(),
    };
    vec![pair.0, pair.1]
}

/// Whether a constant keeps the same value in the low 16 or 8 bits of the register, which is
/// the only case where folding it into a narrower comparison is exact.
fn is_truncated_constant(value: &str, narrow: &str) -> bool {
    let Some(number) = parse_constant(value) else {
        return false;
    };
    let mask: u64 = if narrow.ends_with('w') || narrow.ends_with('x') || narrow.ends_with('i') {
        0xffff
    } else {
        0xff
    };
    number & mask == number
}

/// The constant cut to the width of a narrower register, printed in the project's hex style.
fn truncate_constant(value: &str, narrow: &str) -> String {
    let Some(number) = parse_constant(value) else {
        return value.to_owned();
    };
    let mask: u64 = if narrow.ends_with('w') || narrow.ends_with('x') || narrow.ends_with('i') {
        0xffff
    } else {
        0xff
    };
    format!("0x{:x}", number & mask)
}

/// A literal as a number: `0x5a4d`, `18`, `0xffffffff80000002`.
fn parse_constant(value: &str) -> Option<u64> {
    let value = value.trim();
    if let Some(hex) = value.strip_prefix("0x") {
        return u64::from_str_radix(hex, 16).ok();
    }
    value.parse::<u64>().ok()
}
/// The brace depth before each line, i.e. how many blocks enclose it. Precomputed because the
/// constant fold asks for it on every candidate.
fn line_depths(lines: &[PseudoLine]) -> Vec<isize> {
    let mut depths = Vec::with_capacity(lines.len());
    let mut depth = 0isize;
    for line in lines {
        depths.push(depth);
        let text = line.text.trim();
        depth += text.matches('{').count() as isize - text.matches('}').count() as isize;
    }
    depths
}

/// Whether `text` holds an identifier (a number such as `0x12a` does not).
fn has_identifier(text: &str) -> bool {
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch.is_ascii_digit() {
            while let Some(&next) = chars.peek() {
                if next.is_ascii_alphanumeric() {
                    chars.next();
                } else {
                    break;
                }
            }
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            return true;
        }
    }
    false
}

/// A literal number: `0x111`, `7`, `-1`.
fn is_constant(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    if let Some(hex) = digits.strip_prefix("0x") {
        !hex.is_empty() && hex.chars().all(|ch| ch.is_ascii_hexdigit())
    } else {
        !digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_digit())
    }
}

/// Statements that do nothing and only add noise: a self assignment (`rax = rax;`), an `if`
/// whose body is empty, and a label that is not referenced and only introduces the closing
/// brace of its block.
fn drop_noop_statements(lines: &mut Vec<PseudoLine>) {
    lines.retain(|line| {
        let text = line.text.trim();
        let Some(statement) = text.strip_suffix(';') else {
            return true;
        };
        let Some((lhs, rhs)) = statement.split_once(" = ") else {
            return true;
        };
        !(lhs.trim() == rhs.trim() && is_identifier(lhs.trim()))
    });
    let mut index = 0;
    while index + 1 < lines.len() {
        let text = lines[index].text.trim();
        if text.starts_with("if (") && text.ends_with(") {") && lines[index + 1].text.trim() == "}"
        {
            lines.remove(index + 1);
            lines.remove(index);
            index = index.saturating_sub(1);
            continue;
        }
        // `} else {` + `}` is an arm that does nothing: closing the `if` there is the same
        // program and one nesting level less.
        if text == "} else {" && lines[index + 1].text.trim() == "}" {
            let indent = leading_spaces(&lines[index].text);
            lines[index].text = format!("{}}}", " ".repeat(indent));
            lines.remove(index + 1);
            continue;
        }
        index += 1;
    }
    let mut references: HashMap<String, usize> = HashMap::new();
    for line in lines.iter() {
        for token in line
            .text
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .filter(|token| token.starts_with("loc_"))
        {
            *references.entry(token.to_owned()).or_insert(0) += 1;
        }
    }
    let mut index = 0;
    while index + 1 < lines.len() {
        let text = lines[index].text.trim();
        if let Some(label) = text.strip_suffix(':')
            && label.starts_with("loc_")
            && references.get(label).copied().unwrap_or(0) == 1
            && (lines[index + 1].text.trim() == "}" || lines[index + 1].text.trim() == "return;")
        {
            lines.remove(index);
            continue;
        }
        index += 1;
    }
}

/// A `void` function does not need the `return;` that closes it: the epilogue is implicit, and
/// every other decompiler leaves it out.
fn drop_trailing_void_return(lines: &mut Vec<PseudoLine>) {
    let signature = lines
        .iter()
        .find(|line| !line.text.trim_start().starts_with("//"));
    let Some(signature) = signature else {
        return;
    };
    if !signature.text.trim_start().starts_with("void ") {
        return;
    }
    // Walk back over the closing brace to the last statement of the body. The pipeline pushes
    // that brace after the text passes, so it may not be there yet.
    let mut index = lines.len();
    let mut skipped_brace = false;
    while index > 0 {
        index -= 1;
        let text = lines[index].text.trim();
        if text.is_empty() {
            continue;
        }
        if text == "}" && !skipped_brace {
            skipped_brace = true;
            continue;
        }
        if text == "return;" {
            // A trailing return after a compound statement is the fall-through edge of
            // that statement (`if (c) { …; return; } return;`). Removing it folds that
            // path into the branch's exit and loses a CFG sink; only the plain
            // end-of-body return is redundant in the typed view.
            let compound = lines[..index]
                .iter()
                .rev()
                .find(|line| !line.text.trim().is_empty())
                .is_some_and(|line| line.text.trim() == "}");
            if !compound {
                lines.remove(index);
            }
        }
        return;
    }
}

fn fill_cross_block_arguments(lines: &mut [PseudoLine]) {
    let mut arities: HashMap<String, usize> = HashMap::new();
    for line in lines.iter() {
        let Some((target, arguments)) = direct_call(&line.text) else {
            continue;
        };
        let entry = arities.entry(target.to_owned()).or_insert(0);
        *entry = (*entry).max(count_arguments(arguments));
    }
    for line in lines.iter_mut() {
        let Some((target, arguments)) = direct_call(&line.text) else {
            continue;
        };
        if !arguments.trim().is_empty() {
            continue;
        }
        let Some(&arity) = arities.get(target) else {
            continue;
        };
        // A signature-table entry is authoritative about the target's arity.
        if crate::import_arity(target).is_some() {
            continue;
        }
        // Arguments past the fourth travel on the stack, whose position the register names
        // alone cannot place; leave those calls alone.
        if arity == 0 || arity > 4 {
            continue;
        }
        let placeholders: Vec<String> = crate::l2::X64_ARG_REGS
            .iter()
            .take(arity)
            .map(|reg| RegView::full(*reg).name().to_owned())
            .collect();
        line.text = line.text.replacen(
            &format!("{target}()"),
            &format!("{target}({})", placeholders.join(", ")),
            1,
        );
    }
}

/// The target and raw argument list of a `sub_X(…)` or `ApiName(…)` call line.
fn direct_call(text: &str) -> Option<(&str, &str)> {
    let trimmed = text.trim();
    let trimmed = trimmed.strip_prefix("return ").unwrap_or(trimmed);
    let trimmed = trimmed.strip_suffix(';')?;
    if !trimmed.ends_with(')') {
        return None;
    }
    let open = trimmed.find('(')?;
    let target = &trimmed[..open];
    let known = target.starts_with("sub_")
        || target
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_uppercase());
    if !known || target.contains(' ') {
        return None;
    }
    Some((target, &trimmed[open + 1..trimmed.len() - 1]))
}

/// Number of top-level arguments in `arguments`.
fn count_arguments(arguments: &str) -> usize {
    if arguments.trim().is_empty() {
        return 0;
    }
    let mut depth = 0usize;
    let mut count = 1;
    for ch in arguments.chars() {
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => count += 1,
            _ => {}
        }
    }
    count
}

/// Address constants that name something read better than a bare number: a constant equal to
/// a function start is that function (a callback pointer), and one inside a data segment is
/// `off_<hex>` (the address of data). Numbers that match neither stay as they are.
fn name_address_constants(
    lines: &mut [PseudoLine],
    functions: &HashMap<u64, String>,
    literals: &HashMap<u64, String>,
    data: &[(u64, u64)],
) {
    let mut replacements: Vec<(String, String)> = Vec::new();
    for name in constants(lines) {
        if let Some(function) = functions.get(&name) {
            replacements.push((format!("0x{name:x}"), function.clone()));
        } else if let Some(literal) = literals.get(&name) {
            replacements.push((format!("0x{name:x}"), literal.clone()));
        } else if data
            .iter()
            .any(|(start, end)| name >= *start && name < *end)
        {
            replacements.push((format!("0x{name:x}"), format!("off_{name:x}")));
        }
    }
    if replacements.is_empty() {
        return;
    }
    // One token pass over the body instead of one rescan per constant: a large function mentions
    // hundreds of image addresses, and `replace_token` allocates a fresh string per call.
    let renames: BTreeMap<String, String> = replacements.into_iter().collect();
    rename_slots(lines, &renames);
}

/// The image addresses mentioned as `0x<hex>` constants with at least eight digits.
fn constants(lines: &[PseudoLine]) -> BTreeSet<u64> {
    let mut found = BTreeSet::new();
    let mut quoted = false;
    for line in lines {
        let text = line.text.as_str();
        let bytes = text.as_bytes();
        let mut index = 0;
        while index + 2 < bytes.len() {
            if bytes[index] == b'"' {
                quoted = !quoted;
                index += 1;
                continue;
            }
            if quoted || bytes[index] != b'0' || bytes[index + 1] != b'x' {
                index += 1;
                continue;
            }
            let mut end = index + 2;
            while end < bytes.len() && (bytes[end] as char).is_ascii_hexdigit() {
                end += 1;
            }
            if end >= index + 10
                && let Ok(value) = u64::from_str_radix(&text[index + 2..end], 16)
            {
                found.insert(value);
            }
            index = end.max(index + 1);
        }
    }
    found
}

/// `*(u8*)((index + 0x140018380))` is a read from the array at that image address:
/// `byte_140018380[index]`. The address has to be the last addend (the lifter puts a
/// register-displacement base first) and look like an image address (eight or more hex
/// digits), so a computed offset keeps its explicit form.
fn name_indexed_global(line: &mut PseudoLine, width: &str, prefix: &str) {
    let head = format!("*({width}*)((");
    let mut search = 0usize;
    while let Some(offset) = line.text[search..].find(&head) {
        let start = search + offset;
        let inner_start = start + head.len();
        // The cast's operand closes with `))`; stop at the first `)` that brings the depth
        // back to zero, which is the second of the two.
        let mut depth = 2isize;
        let mut end = None;
        for (position, ch) in line.text[inner_start..].char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(inner_start + position);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end.filter(|end| *end > inner_start) else {
            break;
        };
        let content = &line.text[inner_start..end - 1];
        let Some(at) = content.rfind(" + 0x") else {
            search = start + 1;
            continue;
        };
        let address = &content[at + " + 0x".len()..];
        if address.len() < 8 || !address.chars().all(|ch| ch.is_ascii_hexdigit()) {
            search = start + 1;
            continue;
        }
        let index = &content[..at];
        let replacement = format!("{prefix}{address}[{index}]");
        line.text.replace_range(start..=end, &replacement);
        search = start + replacement.len();
    }
}

/// Global data addressed by an absolute image address reads as a named word, like a symbol:
/// `*(u64*)(0x140036648)` becomes `qword_140036648`, `*(u32*)(0x140034460)` `dword_140034460`,
/// `*(u8*)(…)` `byte_…`, `*(u16*)(…)` `word_…`, `*(__m128*)(…)` `xmmword_…`. The width stays
/// visible in the name.
fn name_global_data(lines: &mut [PseudoLine]) {
    const KINDS: [(&str, &str); 7] = [
        ("u8", "byte_"),
        ("u16", "word_"),
        ("u32", "dword_"),
        ("u64", "qword_"),
        ("f32", "flt_"),
        ("f64", "dbl_"),
        ("__m128", "xmmword_"),
    ];
    for line in lines.iter_mut() {
        for (width, prefix) in KINDS {
            // `*(u8*)((index + 0x140018380))` reads the array at that image address.
            name_indexed_global(line, width, prefix);
            let head = format!("*({width}*)(0x");
            let mut search = 0;
            while let Some(position) = line.text[search..].find(&head) {
                let start = search + position;
                let after = &line.text[start + head.len()..];
                let digits = after
                    .chars()
                    .take_while(|ch| ch.is_ascii_hexdigit())
                    .count();
                // An image address has eight or more hex digits and the cast closes right
                // after it; anything else is a computed address and keeps its form.
                if digits < 8 || !after[digits..].starts_with(')') {
                    search = start + head.len();
                    continue;
                }
                let address = &after[..digits];
                let replacement = format!("{prefix}{address}");
                line.text
                    .replace_range(start..start + head.len() + digits + 1, &replacement);
                search = start + replacement.len();
            }
        }
    }
}

/// Incoming stack arguments of an x64 function: a read of `[rsp + disp]` beyond the frame the
/// prologue allocates is the caller's argument, not a local. Without a user prototype the slot
/// is renamed to the parameter it is (`var_78` at frame 0x48 reads the second stack slot,
/// `arg6`) and added to the signature. With a user prototype the signature belongs to the user:
/// widening it would contradict `(void)` and duplicate the named parameters, so the slots keep
/// their `var_…` names and are listed in a comment instead. Slots the function writes are
/// outgoing arguments of its own calls and stay as slots in both cases.
fn name_stack_arguments(lines: &mut Vec<PseudoLine>, frame: u64, user_prototype: bool) {
    // Frame-relative displacements of every slot the function writes.
    let mut written: BTreeSet<u64> = BTreeSet::new();
    for line in lines.iter() {
        let text = line.text.trim();
        let Some((lhs, _)) = text.split_once(" = ") else {
            continue;
        };
        if let Some(offset) = slot_offset(lhs.trim()) {
            written.insert(offset);
        } else if let Some(offset) = slot_offset(lhs.trim().trim_start_matches('&')) {
            written.insert(offset);
        }
    }
    let mut stack_arguments: BTreeMap<u64, usize> = BTreeMap::new();
    for line in lines.iter() {
        for token in line
            .text
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        {
            let Some(offset) = slot_offset(token) else {
                continue;
            };
            // The first stack argument sits at frame + shadow space + return address.
            if offset < frame.saturating_add(0x28) || written.contains(&offset) {
                continue;
            }
            let index = (offset - frame - 0x28) / 8 + 5;
            stack_arguments.insert(offset, index as usize);
        }
    }
    if stack_arguments.is_empty() {
        return;
    }
    // Types are decided from the body before the signature line is rewritten.
    let mut stack_types: BTreeMap<usize, String> = BTreeMap::new();
    for (offset, index) in &stack_arguments {
        let slot = format!("var_{offset:x}");
        let ty = pointer_width_of_slot(lines, &slot)
            .map(|widths| match widths.as_slice() {
                [1] => "char*",
                [2] => "wchar_t*",
                [4] => "int32*",
                [8] => "int64*",
                _ => "void*",
            })
            .unwrap_or("int64");
        stack_types.insert(*index, ty.to_owned());
    }
    // A user prototype owns the parameter list, so it is never widened: `(void)` would turn into
    // five fabricated parameters, and named parameters would be followed by duplicates. The
    // recovered slots keep their `var_…` names and are reported in their own comment line.
    if user_prototype {
        let note = stack_arguments
            .iter()
            .map(|(offset, index)| {
                let ty = stack_types
                    .get(index)
                    .map(String::as_str)
                    .unwrap_or("int64");
                format!("var_{offset:x} (incoming #{index}, {ty})")
            })
            .collect::<Vec<_>>()
            .join(", ");
        if let Some(signature) = lines.iter().position(|line| {
            line.text.trim_end().ends_with('{') && !line.text.trim_start().starts_with("//")
        }) {
            let addr = lines[signature].addr;
            lines.insert(
                signature,
                PseudoLine {
                    addr,
                    text: format!("// stack args (not in the prototype): {note}"),
                },
            );
        }
        return;
    }
    for line in lines.iter_mut() {
        for (offset, index) in &stack_arguments {
            let slot = format!("var_{offset:x}");
            line.text = replace_token(&line.text, &slot, &format!("arg{index}"));
        }
    }
    // Mention the stack arguments in the parameter comment.
    if let (Some(first), Some(highest)) = (
        stack_arguments.values().copied().min(),
        stack_arguments.values().copied().max(),
    ) && let Some(line) = lines
        .iter_mut()
        .find(|line| line.text.trim_start().starts_with("// L2 params:"))
    {
        line.text = format!("{}, arg{first}+=stack (through arg{highest})", line.text);
    }

    // Widen the signature to the highest stack argument it now uses. Parameters are positional,
    // so every index between the last declared one and `highest` has to be declared too.
    let highest = stack_arguments.values().copied().max().unwrap_or(0);
    for line in lines.iter_mut() {
        let text = line.text.trim_end().to_owned();
        // Named functions and `(void)` signatures need this too: their stack arguments are
        // recovered the same way, so a signature that stops at arg4 (or declares none) while the
        // body reads arg5 is not valid output.
        if !text.ends_with('{') || !text.contains('(') {
            continue;
        }
        let Some(close) = text.rfind(')') else {
            continue;
        };
        let open = text.find('(').unwrap_or(0);
        let declared = text[open + 1..close]
            .split(',')
            .filter_map(|parameter| {
                let name = parameter.trim().rsplit(' ').next()?;
                name.strip_prefix("arg")?.parse::<usize>().ok()
            })
            .max()
            .unwrap_or(0);
        if declared >= highest {
            continue;
        }
        let mut parameters: Vec<String> = Vec::new();
        for index in declared + 1..=highest {
            // The slot behind that parameter may be a pointer: type it by the access the
            // pseudo-C makes through the value.
            let ty = stack_types
                .get(&index)
                .map(String::as_str)
                .unwrap_or("int64");
            parameters.push(format!("{ty} arg{index}"));
        }
        let existing = text[open + 1..close].trim();
        let head = &text[..open + 1];
        let tail = &text[close..];
        if existing.is_empty() || existing == "void" {
            line.text = format!("{head}{}{tail}", parameters.join(", "));
        } else {
            line.text = format!("{head}{existing}, {}{tail}", parameters.join(", "));
        }
        break;
    }
}

/// The width of the memory access made through a value copied out of a stack slot, if the
/// pseudo-C shows one: the slot holds a pointer in that case.
fn pointer_width_of_slot(lines: &[PseudoLine], slot: &str) -> Option<Vec<u8>> {
    let mut widths: BTreeSet<u8> = BTreeSet::new();
    for (index, line) in lines.iter().enumerate() {
        let text = line.text.trim();
        let Some((lhs, rhs)) = text.trim_end_matches(';').split_once(" = ") else {
            continue;
        };
        if rhs.trim() != slot || !is_register_name(lhs.trim()) {
            continue;
        }
        let register = lhs.trim();
        // Walk forward while the register still holds that pointer.
        let mut depth = 0i32;
        for next in lines.iter().skip(index + 1).take(24) {
            let text = next.text.as_str();
            if assigns_register(text, register) {
                break;
            }
            for width in [1u8, 2, 4, 8, 16] {
                let cast = match width {
                    1 => "u8",
                    2 => "u16",
                    4 => "u32",
                    8 => "u64",
                    _ => "__m128",
                };
                let head = format!("*({cast}*)(({register}");
                if let Some(position) = text.find(&head) {
                    // Only a plain displacement keeps the register as the base.
                    let after = &text[position + head.len()..];
                    if after.starts_with(')') || after.starts_with(" + ") {
                        widths.insert(width);
                    }
                }
                let bare = format!("*({cast}*)({register})");
                if text.contains(&bare) {
                    widths.insert(width);
                }
            }
            depth += 1;
            if depth > 24 {
                break;
            }
        }
    }
    if widths.is_empty() {
        None
    } else {
        Some(widths.into_iter().collect())
    }
}

/// The stack the prologue reserves (`sub rsp, imm`) in the entry block, if it is a constant.
/// MSVC spills all four argument registers into the caller's home area at the top of a
/// variadic function (`va_start` reads them back from there). A non-variadic function with the
/// same number of arguments never writes that exact pattern, so it identifies a `printf`-style
/// callee even when the image carries no symbol for it.
/// What a function's own instructions prove about its role, independent of any symbol.
#[derive(Default)]
struct LibraryFacts {
    /// Direct calls in the body. A library primitive such as `strlen` calls nothing.
    calls: usize,
    /// Instructions decoded (a thunk is one `jmp`).
    instructions: usize,
    /// Immediates the body materialises: the MSVC string-scan idioms show up here.
    immediates: BTreeSet<u64>,
    /// Argument registers whose incoming value is read before the first write.
    incoming: [bool; 4],
    /// A `sbb` in the body: how a comparison returns -1/0/1 without a branch.
    sbb: bool,
    /// Byte stores into memory (`mov [buf], al`): how a reader fills a buffer.
    byte_stores: usize,
    /// The function returns a copy of its first argument (`fgets`/`strcpy` shape).
    returns_first_argument: bool,
    /// The function is an incremental-linking thunk: its only instruction is a `jmp`.
    thunk: Option<u64>,
}

/// Classify a statically linked helper from its own instructions. Only roles whose machine
/// code is a fixed idiom are recognised, so a false positive needs a function that
/// materialises the same constants *and* has the same incoming-register shape.
fn infer_library_role(
    session: &dyn SessionView,
    start: Address,
    end: Address,
    ranges: &HashMap<u64, (Address, Address)>,
) -> Option<&'static str> {
    infer_library_role_at(session, start, end, ranges, 0)
}

fn infer_library_role_at(
    session: &dyn SessionView,
    start: Address,
    end: Address,
    ranges: &HashMap<u64, (Address, Address)>,
    depth: usize,
) -> Option<&'static str> {
    let facts = library_facts(session, start, end)?;
    // A thunk carries no behaviour of its own; classify what it jumps to.
    if let Some(target) = facts.thunk
        && depth < 2
        && let Some((next_start, next_end)) = ranges.get(&target).copied()
        && next_start != start
    {
        return infer_library_role_at(session, next_start, next_end, ranges, depth + 1);
    }
    let incoming = facts.incoming;
    // `strlen`: one string argument and the has-zero-byte constant.
    if facts.calls == 0
        && facts.immediates.contains(&0x7efefefefefefeff)
        && incoming == [true, false, false, false]
    {
        return Some("strlen");
    }
    // `strcmp`: two strings, the same idiom, and the branchless -1/0/1 return. `memcmp` reads a
    // third argument (the length), which keeps it out.
    if facts.calls == 0
        && facts.immediates.contains(&0x8080808080808080)
        && facts.sbb
        && incoming == [true, true, false, false]
    {
        return Some("strcmp");
    }
    // `fgets`: a buffer, a size and a stream. It stores `EINVAL` (0x16) when an argument is
    // bad, fills the buffer one byte at a time, and stops at a newline.
    if incoming == [true, true, true, false]
        && facts.returns_first_argument
        && facts.byte_stores > 0
        && facts.immediates.contains(&0x16)
        && facts.immediates.contains(&0xa)
    {
        return Some("fgets");
    }
    None
}

fn library_facts(session: &dyn SessionView, start: Address, end: Address) -> Option<LibraryFacts> {
    use iced_x86::{Mnemonic, OpKind, Register};
    const ARGUMENTS: [Register; 4] = [Register::RCX, Register::RDX, Register::R8, Register::R9];
    let mut facts = LibraryFacts::default();
    let mut written = [false; 4];
    // `alias` marks the registers that hold a copy of the incoming first argument.
    let mut alias = [false; 16];
    alias[1] = true;
    let mut address = start;
    // A library primitive is small; anything longer is user code and is not classified.
    for _ in 0..512 {
        if address.get() >= end.get() {
            break;
        }
        let insn = session.insn_at(address).ok().flatten()?;
        if facts.instructions == 0
            && insn.mnemonic() == Mnemonic::Jmp
            && let Some(target) = insn.branch_target()
        {
            facts.thunk = Some(target.get());
        }
        if insn.mnemonic() == Mnemonic::Mov
            && insn.op_count() > 1
            && insn.op_kind(0) == OpKind::Memory
            && insn.op_kind(1) == OpKind::Register
            && insn.memory_size() == iced_x86::MemorySize::UInt8
        {
            facts.byte_stores += 1;
        }
        facts.instructions += 1;
        if insn.mnemonic() == Mnemonic::Mov
            && insn.op_count() == 2
            && insn.op_kind(0) == OpKind::Register
            && insn.op_kind(1) == OpKind::Register
        {
            let destination = insn.op_register(0).full_register().number();
            let source = insn.op_register(1).full_register().number();
            if destination < 16 && source < 16 {
                alias[destination] = alias[source];
                if destination == 0 && alias[source] {
                    facts.returns_first_argument = true;
                }
            }
        }
        match insn.mnemonic() {
            Mnemonic::Call => facts.calls += 1,
            Mnemonic::Sbb => facts.sbb = true,
            _ => {}
        }
        for index in 0..insn.op_count() {
            let kind = insn.op_kind(index);
            if matches!(
                kind,
                OpKind::Immediate8
                    | OpKind::Immediate8to16
                    | OpKind::Immediate8to32
                    | OpKind::Immediate8to64
                    | OpKind::Immediate16
                    | OpKind::Immediate32
                    | OpKind::Immediate32to64
                    | OpKind::Immediate64
            ) {
                facts.immediates.insert(insn.immediate64());
                facts.immediates.insert(u64::from(insn.immediate32()));
            }
            if kind != OpKind::Register {
                continue;
            }
            let register = insn.op_register(index).full_register();
            let Some(slot) = ARGUMENTS.iter().position(|argument| *argument == register) else {
                continue;
            };
            // iced's access flags are not on the instruction itself; the first operand is a
            // destination except for the pure-read forms, and a destination that is not a
            // plain mov also reads its old value (sub rdx, rcx).
            let mnemonic = insn.mnemonic();
            let pure_read = matches!(mnemonic, Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Push);
            let write_only = matches!(
                mnemonic,
                Mnemonic::Mov | Mnemonic::Lea | Mnemonic::Movzx | Mnemonic::Movsx | Mnemonic::Pop
            );
            let reads = index > 0 || !write_only;
            let writes = index == 0 && !pure_read;
            if reads && !written[slot] {
                facts.incoming[slot] = true;
            }
            if writes {
                written[slot] = true;
            }
        }
        address = insn.next_addr();
    }
    Some(facts)
}
pub(crate) fn is_variadic_target(session: &dyn SessionView, start: Address, end: Address) -> bool {
    use iced_x86::{Mnemonic, OpKind, Register};
    // The four home-area slots of the x64 calling convention.
    const HOME: [(u64, Register); 4] = [
        (0x08, Register::RCX),
        (0x10, Register::RDX),
        (0x18, Register::R8),
        (0x20, Register::R9),
    ];
    let mut spilled = 0u8;
    let mut address = start;
    for _ in 0..8 {
        if address.get() >= end.get() {
            break;
        }
        let Ok(Some(insn)) = session.insn_at(address) else {
            return false;
        };
        if insn.mnemonic() == Mnemonic::Mov
            && insn.op_kind(0) == OpKind::Memory
            && insn.memory_base() == Register::RSP
            && insn.op_kind(1) == OpKind::Register
        {
            let displacement = insn.memory_displacement64();
            let source = insn.op_register(1);
            if let Some(slot) = HOME
                .iter()
                .position(|(offset, register)| *offset == displacement && *register == source)
            {
                spilled |= 1 << slot;
            }
        }
        address = insn.next_addr();
    }
    spilled == 0b1111
}

fn entry_frame_size(session: &dyn SessionView, cfg: &Cfg) -> Option<u64> {
    let block = cfg.blocks.first()?;
    for cfg_insn in &block.insns {
        let insn = session.insn_at(cfg_insn.addr).ok()??;
        if insn.is_invalid() {
            return None;
        }
        match insn.mnemonic() {
            iced_x86::Mnemonic::Sub
                if insn.op_count() >= 2
                    && insn.op_register(0) == iced_x86::Register::RSP
                    && matches!(
                        insn.op_kind(1),
                        iced_x86::OpKind::Immediate8
                            | iced_x86::OpKind::Immediate8to16
                            | iced_x86::OpKind::Immediate8to32
                            | iced_x86::OpKind::Immediate8to64
                            | iced_x86::OpKind::Immediate16
                            | iced_x86::OpKind::Immediate32
                            | iced_x86::OpKind::Immediate32to64
                            | iced_x86::OpKind::Immediate64
                    ) =>
            {
                return u64::try_from(insn.immediate32to64()).ok();
            }
            // A push moves rsp by 8, so the frame offsets in the body would no longer be
            // relative to the value this scan returns.
            iced_x86::Mnemonic::Push => return None,
            iced_x86::Mnemonic::Nop | iced_x86::Mnemonic::Mov => continue,
            _ => return None,
        }
    }
    None
}

/// The displacement of a `var_<hex>` slot name.
fn slot_offset(token: &str) -> Option<u64> {
    let hex = token.strip_prefix("var_")?;
    u64::from_str_radix(hex, 16).ok()
}

/// Name the fields of a pointer argument the type inference left as `void*`: when every
/// access to `arg1 + 0x10` uses the same width, `*(u32*)((arg1 + 0x10))` reads
/// `arg1->field_10`. An offset that is read at two widths keeps its casts, because a field
/// name cannot say which one it means.
fn name_void_pointer_fields(lines: &mut [PseudoLine]) {
    let mut widths: HashMap<(String, u64), BTreeSet<String>> = HashMap::new();
    for line in lines.iter() {
        for (width, base, offset) in raw_field_uses(&line.text) {
            widths.entry((base, offset)).or_default().insert(width);
        }
    }
    if widths.is_empty() {
        return;
    }
    for line in lines.iter_mut() {
        for (width, base, offset) in raw_field_uses(&line.text) {
            let Some(seen) = widths.get(&(base.clone(), offset)) else {
                continue;
            };
            if seen.len() != 1 {
                continue;
            }
            let from = raw_field_text(&width, &base, offset);
            let to = format!("{base}->field_{offset:x}");
            line.text = line.text.replace(&from, &to);
        }
    }
}

/// The exact text [`raw_field_uses`] recognises for one access.
fn raw_field_text(width: &str, base: &str, offset: u64) -> String {
    if offset == 0 {
        format!("*({width}*)({base})")
    } else {
        let offset = if offset < 10 {
            format!("{offset}")
        } else {
            format!("0x{offset:x}")
        };
        format!("*({width}*)(({base} + {offset}))")
    }
}

// Rename several `var_…` slots in one pass. Renaming one slot at a time rescans every line for
/// each slot, which is O(slots × lines) on a function with hundreds of named slots; this rewrites
/// each line once and only allocates when a token is actually renamed.
fn rename_slots(lines: &mut [PseudoLine], names: &BTreeMap<String, String>) {
    if names.is_empty() {
        return;
    }
    for line in lines.iter_mut() {
        if !names.keys().any(|from| line.text.contains(from.as_str())) {
            continue;
        }
        let mut output = String::with_capacity(line.text.len());
        let mut word = String::new();
        let mut quoted = false;
        let mut escaped = false;
        let mut changed = false;
        for ch in line.text.chars() {
            if quoted {
                word.push(ch);
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    quoted = false;
                    output.push_str(&word);
                    word.clear();
                }
                continue;
            }
            if ch == '"' {
                output.push_str(&word);
                word.clear();
                quoted = true;
                output.push(ch);
                continue;
            }
            if ch.is_ascii_alphanumeric() || ch == '_' {
                word.push(ch);
                continue;
            }
            if !word.is_empty() {
                match names.get(&word) {
                    Some(replacement) => {
                        output.push_str(replacement);
                        changed = true;
                    }
                    None => output.push_str(&word),
                }
                word.clear();
            }
            output.push(ch);
        }
        if !word.is_empty() {
            match names.get(&word) {
                Some(replacement) => {
                    output.push_str(replacement);
                    changed = true;
                }
                None => output.push_str(&word),
            }
        }
        if changed {
            line.text = output;
        }
    }
}
/// The `*(u32*)((arg1 + 0x10))` and `*(u8*)(arg1)` occurrences of a line: width, base and
/// offset.
fn raw_field_uses(text: &str) -> Vec<(String, String, u64)> {
    const WIDTHS: [&str; 7] = ["u8", "u16", "u32", "u64", "f32", "f64", "__m128"];
    let mut uses = Vec::new();
    for width in WIDTHS {
        let head = format!("*({width}*)(");
        let mut rest = text;
        while let Some(position) = rest.find(&head) {
            let after = &rest[position + head.len()..];
            // `((arg1 + 0x10))` keeps the address in parentheses, `(arg1)` does not.
            let (inner, consumed) = if let Some(body) = after.strip_prefix('(') {
                let mut depth = 1usize;
                let mut end = None;
                for (offset, ch) in body.char_indices() {
                    match ch {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                end = Some(offset);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                match end {
                    Some(end) => (&body[..end], end + 2),
                    None => break,
                }
            } else {
                let length = after
                    .chars()
                    .take_while(|ch| ch.is_ascii_alphanumeric())
                    .count();
                (&after[..length], length + 1)
            };
            if let Some((base, offset)) = parse_address(inner) {
                uses.push((width.to_owned(), base, offset));
            }
            rest = &after[consumed.min(after.len())..];
        }
    }
    uses
}

/// Split `arg1 + 0x10` (or a bare `arg1`) into the base name and the displacement.
fn parse_address(inner: &str) -> Option<(String, u64)> {
    let inner = inner.trim();
    let (base, offset) = match inner.split_once(" + ") {
        Some((base, offset)) => (base.trim(), Some(offset.trim())),
        None => (inner, None),
    };
    if !base.starts_with("arg") || !base[3..].chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    let offset = match offset {
        Some(text) => parse_offset(text)?,
        None => 0,
    };
    Some((base.to_owned(), offset))
}

/// A rendered displacement: `0x10` is hexadecimal, `8` decimal.
fn parse_offset(text: &str) -> Option<u64> {
    if let Some(hex) = text.strip_prefix("0x") {
        u64::from_str_radix(hex, 16).ok()
    } else {
        text.parse().ok()
    }
}

/// Handle-typed arguments of well-known APIs: (API, argument index, name). Specific kinds come
/// first so a slot passed to several APIs gets the most telling name.
const HANDLE_SLOTS: &[(&str, usize, &str)] = &[
    ("ReleaseMutex", 0, "hMutex"),
    ("ReleaseSemaphore", 0, "hSemaphore"),
    ("SetEvent", 0, "hEvent"),
    ("ResetEvent", 0, "hEvent"),
    ("RegCloseKey", 0, "hKey"),
    ("RegOpenKeyExW", 0, "hKey"),
    ("RegQueryValueExW", 0, "hKey"),
    ("RegSetValueExW", 0, "hKey"),
    ("RegEnumKeyExW", 0, "hKey"),
    ("DestroyIcon", 0, "hIcon"),
    ("DestroyCursor", 0, "hCursor"),
    ("UnhookWindowsHookEx", 0, "hHook"),
    ("WindowsCreateStringReference", 2, "hstringHeader"),
    ("WindowsCreateStringReference", 3, "hstring"),
    ("FindClose", 0, "hFind"),
    ("FreeLibrary", 0, "hModule"),
    ("DestroyWindow", 0, "hwnd"),
    ("ShowWindow", 0, "hwnd"),
    ("SendMessageW", 0, "hwnd"),
    ("PostMessageW", 0, "hwnd"),
    ("SetWindowPos", 0, "hwnd"),
    ("InvalidateRect", 0, "hwnd"),
    ("RedrawWindow", 0, "hwnd"),
    ("SetWindowTextW", 0, "hwnd"),
    ("GetWindowLongPtrW", 0, "hwnd"),
    ("DestroyMenu", 0, "hMenu"),
    ("ImageList_Destroy", 0, "himl"),
    ("WindowsDeleteString", 0, "hstring"),
    ("ReleaseDC", 1, "hdc"),
    ("CloseHandle", 0, "hObject"),
    ("DeleteObject", 0, "hObject"),
    ("WaitForSingleObject", 0, "hObject"),
    ("WaitForSingleObjectEx", 0, "hObject"),
];

/// Name the slot that a handle API receives, so `CloseHandle(var_28)` reads
/// `CloseHandle(hObject)`. Runs after the structure names, which claim their slots first.
fn name_handle_slots(lines: &mut [PseudoLine]) {
    let mut assigned: Vec<(u64, &'static str)> = Vec::new();
    for (api, index, name) in HANDLE_SLOTS {
        // Building the needle once per API keeps the scan allocation-free: the table has dozens
        // of entries and the body thousands of lines.
        let needle = format!("{api}(");
        for line in lines.iter() {
            let text = line.text.as_str();
            if !text.contains(&needle) {
                continue;
            }
            let Some(arguments) = call_arguments(text, api) else {
                continue;
            };
            let Some(argument) = top_level_argument(arguments, *index) else {
                continue;
            };
            let Some(slot) = slot_name_address(argument.trim()) else {
                continue;
            };
            if !assigned.iter().any(|(existing, _)| *existing == slot) {
                assigned.push((slot, name));
            }
        }
    }
    if assigned.is_empty() {
        return;
    }
    let mut used: BTreeSet<String> = BTreeSet::new();
    for line in lines.iter() {
        for token in line
            .text
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .filter(|token| !token.is_empty())
        {
            used.insert(token.to_owned());
        }
    }
    for (slot, stem) in assigned {
        let from = format!("var_{slot:x}");
        // The structure pass may already have named this slot.
        if !used.contains(&from) {
            continue;
        }
        let mut name = stem.to_owned();
        let mut suffix = 2;
        while used.contains(&name) {
            name = format!("{stem}{suffix}");
            suffix += 1;
        }
        used.insert(name.clone());
        for line in lines.iter_mut() {
            line.text = replace_token(&line.text, &from, &name);
        }
    }
}

/// The raw argument list of the first `api(` call in `text`.
fn call_arguments<'a>(text: &'a str, api: &str) -> Option<&'a str> {
    let start = text.find(&format!("{api}("))? + api.len() + 1;
    let rest = &text[start..];
    let mut depth = 1usize;
    for (offset, ch) in rest.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&rest[..offset]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Names for callees whose role the body structure proves, keyed by the `sub_…` spelling the
/// lift used. Only the printf family for now: a variadic callee that every visible call site
/// feeds a string literal as its first argument is a formatter writing to an implicit stream
/// (`printf`, or `wprintf` for a wide literal). `fprintf`/`sprintf` callers pass a stream or a
/// buffer first, so they cannot match. Nothing is persisted — the caller renders these names
/// and lists them in a header comment.
fn infer_library_names(
    lines: &[PseudoLine],
    variadic: &BTreeSet<String>,
) -> BTreeMap<String, String> {
    let mut inferred = BTreeMap::new();
    for name in variadic {
        let mut calls = 0usize;
        let mut wide = false;
        let mut literal_format = true;
        for line in lines {
            let Some(arguments) = call_arguments(&line.text, name) else {
                continue;
            };
            calls += 1;
            match top_level_argument(arguments, 0).map(str::trim) {
                Some(argument) if argument.starts_with('"') => {}
                Some(argument) if argument.starts_with("L\"") => wide = true,
                _ => {
                    literal_format = false;
                    break;
                }
            }
        }
        // A callee that already carries a name needs no inference; the header would only
        // repeat it (`printf = printf`).
        if calls > 0 && literal_format && name.starts_with("sub_") {
            inferred.insert(
                name.clone(),
                if wide { "wprintf" } else { "printf" }.to_owned(),
            );
        }
    }
    inferred
}

/// Replace every whole-token occurrence of the lifted `sub_…` names by their inferred names.
fn apply_inferred_names(lines: &mut [PseudoLine], inferred: &BTreeMap<String, String>) {
    for line in lines.iter_mut() {
        for (from, to) in inferred {
            if line.text.contains(from.as_str()) {
                line.text = replace_token(&line.text, from, to);
            }
        }
    }
}

/// Drop the trailing register arguments a variadic call passes to a literal format string.
///
/// `printf("Enter flag: ")` reaches the printer as a call with the leftover `rdx`, `r8`, `r9`
/// registers, because the call site loads their values for the ABI and nothing proves them
/// dead. A format string with no conversions consumes no variadic arguments, and one with
/// `%s`/`%d`/`%*d` consumes exactly as many as it names, so the source arity is recoverable
/// from the call itself. Only callees whose prologue spills all four argument registers are
/// treated as variadic (`is_variadic_target`), so a non-format literal is never touched.
fn trim_variadic_calls(lines: &mut [PseudoLine], variadic: &BTreeSet<String>) {
    if variadic.is_empty() {
        return;
    }
    for line in lines.iter_mut() {
        let text = line.text.clone();
        let Some((_, name)) = variadic
            .iter()
            .map(|name| (&text, name))
            .find(|(text, name)| text.contains(&format!("{name}(")))
        else {
            continue;
        };
        let Some(arguments) = call_arguments(&text, name) else {
            continue;
        };
        let Some(format) = top_level_argument(arguments, 0).and_then(string_literal) else {
            continue;
        };
        let wanted = 1 + format_argument_count(&format);
        if count_arguments(arguments) <= wanted {
            continue;
        }
        let kept: Vec<&str> = (0..wanted)
            .filter_map(|index| top_level_argument(arguments, index))
            .map(str::trim)
            .collect();
        let start = text.find(&format!("{name}(")).unwrap_or(0) + name.len() + 1;
        line.text
            .replace_range(start..start + arguments.len(), &kept.join(", "));
    }
}

/// The string a literal argument spells, with any `L`/cast decoration removed.
fn string_literal(argument: &str) -> Option<String> {
    let mut text = argument.trim();
    while let Some(stripped) = text.strip_prefix('(') {
        // Drop a leading cast such as `(char*)`.
        let close = stripped.find(')')?;
        text = stripped[close + 1..].trim_start();
    }
    let text = text.strip_prefix('L').unwrap_or(text);
    let text = text.strip_prefix('"')?.strip_suffix('"')?;
    Some(text.to_owned())
}

/// How many variadic arguments a `printf`-style format string consumes.
pub(crate) fn format_argument_count(format: &str) -> usize {
    let bytes = format.as_bytes();
    let mut index = 0usize;
    let mut count = 0usize;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            index += 1;
            continue;
        }
        index += 1;
        if index < bytes.len() && bytes[index] == b'%' {
            index += 1;
            continue;
        }
        // Flags; `*` takes an argument for a width or precision.
        while index < bytes.len() {
            match bytes[index] {
                b'*' => {
                    count += 1;
                    index += 1;
                }
                b'-' | b'+' | b' ' | b'#' | b'0' | b'\'' | b'.' => index += 1,
                _ => break,
            }
        }
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        // Length modifiers (`h`, `l`, `ll`, `I64`, `z`, …).
        while index < bytes.len()
            && matches!(
                bytes[index],
                b'h' | b'l' | b'j' | b'z' | b't' | b'L' | b'I' | b'6' | b'4' | b'3' | b'2'
            )
        {
            index += 1;
        }
        if index < bytes.len() {
            index += 1;
        }
        count += 1;
    }
    count
}

/// The `index`-th top-level argument of `arguments`.
fn top_level_argument(arguments: &str, index: usize) -> Option<&str> {
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut current = 0usize;
    for (offset, ch) in arguments.char_indices() {
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                if current == index {
                    return Some(&arguments[start..offset]);
                }
                current += 1;
                start = offset + 1;
            }
            _ => {}
        }
    }
    (current == index).then(|| &arguments[start..])
}

/// The frame displacement of a bare `var_XX` argument.
fn slot_name_address(argument: &str) -> Option<u64> {
    // An out-parameter is written through its address (`&var_58`), so both forms name the slot.
    let argument = argument.strip_prefix('&').unwrap_or(argument);
    let digits = argument.strip_prefix("var_")?;
    u64::from_str_radix(digits, 16).ok()
}

/// The name a structure instance takes when an API fills it: a `RECT` is a rectangle, a
/// `POINT` a position, a `MSG` a message.
fn structure_instance_name(kind: &str) -> &'static str {
    match kind {
        "RECT" => "rect",
        "POINT" => "pt",
        _ => "msg",
    }
}

/// Give the slots that a known API fills a name, so the structure reads `rect.bottom`
/// instead of `var_30.bottom`. Runs after [`name_known_struct_fields`], which produced the
/// member accesses.
fn name_structure_instances(lines: &mut [PseudoLine]) {
    let mut instances: Vec<(u64, &'static str)> = Vec::new();
    let needles = structure_needles();
    for line in lines.iter() {
        let text = line.text.clone();
        let Some(structure) = structure_matching(&text, &needles) else {
            continue;
        };
        let Some(base) = slot_address_after(&text, "&var_") else {
            continue;
        };
        let kind = if structure.fields.iter().any(|(_, field)| *field == "right") {
            "RECT"
        } else if structure.fields.iter().any(|(_, field)| *field == "hwnd") {
            "MSG"
        } else {
            "POINT"
        };
        if !instances.iter().any(|(existing, _)| *existing == base) {
            instances.push((base, kind));
        }
    }
    if instances.is_empty() {
        return;
    }
    let mut used: BTreeSet<String> = BTreeSet::new();
    for line in lines.iter() {
        for token in line
            .text
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .filter(|token| !token.is_empty())
        {
            used.insert(token.to_owned());
        }
    }
    let mut renames: BTreeMap<String, String> = BTreeMap::new();
    for (base, kind) in instances {
        let stem = structure_instance_name(kind);
        let mut name = stem.to_owned();
        let mut suffix = 2;
        while used.contains(&name) {
            name = format!("{stem}{suffix}");
            suffix += 1;
        }
        used.insert(name.clone());
        renames.insert(format!("var_{base:x}"), name);
    }
    rename_slots(lines, &renames);
}

// Call needles for the known structures, built once per pass instead of once per line.
fn structure_needles() -> Vec<(usize, String)> {
    KNOWN_STRUCTS
        .iter()
        .enumerate()
        .flat_map(|(index, structure)| {
            structure
                .apis
                .iter()
                .map(move |api| (index, format!("{api}(")))
        })
        .collect()
}

/// The known structure whose API appears in `text`, if any.
fn structure_matching(text: &str, needles: &[(usize, String)]) -> Option<&'static KnownStruct> {
    let index = needles
        .iter()
        .find(|(_, needle)| text.contains(needle.as_str()))?
        .0;
    KNOWN_STRUCTS.get(index)
}
/// `GetClientRect(hwnd, &var_30)` makes the four 32-bit slots starting at `var_30` a `RECT`;
/// naming the later slots after their fields reads like the structure the API fills.
fn name_known_struct_fields(lines: &mut [PseudoLine]) {
    let needles = structure_needles();
    for index in 0..lines.len() {
        let text = lines[index].text.clone();
        let Some(structure) = structure_matching(&text, &needles) else {
            continue;
        };
        let Some(base) = slot_address_after(&text, "&var_") else {
            continue;
        };
        for (delta, field) in structure.fields {
            let Ok(offset) = u64::from_str_radix(delta, 16) else {
                continue;
            };
            let from = format!("var_{:x}", base + offset);
            let to = format!("var_{base:x}.{field}");
            // The structure's first field is named only where the slot is read: an address
            // (`&var_30`) and a wide clear (`var_30 = xmm0;`) keep the plain name.
            let skip_target = *delta == "0";
            for line in lines.iter_mut().skip(index + 1) {
                line.text = rename_struct_slot(&line.text, &from, &to, skip_target);
            }
        }
    }
}

/// Hexadecimal displacement of the first `&var_…` argument in `text`.
fn slot_address_after(text: &str, marker: &str) -> Option<u64> {
    let start = text.find(marker)? + marker.len();
    let digits: String = text[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_hexdigit())
        .collect();
    u64::from_str_radix(&digits, 16).ok()
}

/// Rename `from` to `to` where it names a slot value. The address (`&var_40`) and a pointer
/// base (`(var_40 + 8)`) keep the plain name: both mean "the pointer stored in this slot".
/// `skip_target` also keeps an assignment target plain, because a store to the first slot can
/// be a wide clear of the whole structure (`var_40 = xmm0;`).
fn rename_struct_slot(text: &str, from: &str, to: &str, skip_target: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(position) = rest.find(from) {
        let before = &rest[..position];
        let after = &rest[position + from.len()..];
        let boundary = before
            .chars()
            .last()
            .is_none_or(|ch| !(ch.is_ascii_alphanumeric() || ch == '_'))
            && after
                .chars()
                .next()
                .is_none_or(|ch| !(ch.is_ascii_alphanumeric() || ch == '_'));
        let address_taken = before.trim_end().ends_with('&');
        let trimmed = after.trim_start();
        let pointer_base = trimmed.starts_with('+') || trimmed.starts_with('-');
        // Already a member path (`var_30.left`) or the tail of one: never rename twice.
        let member = trimmed.starts_with('.') || before.trim_end().ends_with('.');
        let target = skip_target
            && before.trim().is_empty()
            && (trimmed.starts_with('=') || trimmed.starts_with('+') || trimmed.starts_with('-'));
        out.push_str(before);
        if boundary && !address_taken && !pointer_base && !member && !target {
            out.push_str(to);
        } else {
            out.push_str(from);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// `do { ... } while (1);` is the structurer's no-condition loop; `while (1) { ... }` reads
/// the same and is idiomatic C, so the `do` form is rewritten.
fn normalize_infinite_loops(lines: &mut [PseudoLine]) {
    let mut index = 0;
    while index < lines.len() {
        if lines[index].text.trim() != "do {" {
            index += 1;
            continue;
        }
        let Some(close) = matching_brace(lines, index) else {
            index += 1;
            continue;
        };
        if lines[close].text.trim() != "} while (1);" {
            index += 1;
            continue;
        }
        let indent = " ".repeat(leading_spaces(&lines[index].text));
        lines[index].text = format!("{indent}while (1) {{");
        lines[close].text = format!("{indent}}}");
        // Nested loops inside the body are still candidates.
        index += 1;
    }
}

fn entry_arg_value_map(cfg: &Cfg, bodies: &[BlockLift]) -> Vec<[Option<String>; 4]> {
    let count = bodies.len();
    let mut predecessors = vec![Vec::new(); count];
    for (index, block) in cfg.blocks.iter().enumerate() {
        for (target, _) in &block.edges {
            if *target < count {
                predecessors[*target].push(index);
            }
        }
    }
    // A carried value remembers the registers it reads; overwriting one of them anywhere
    // between the definition and the call invalidates it.
    type Carried = (String, BTreeSet<Reg>);
    let mut entering: Vec<[Option<Carried>; 4]> = vec![Default::default(); count];
    let mut leaving: Vec<[Option<Carried>; 4]> = vec![Default::default(); count];
    for _ in 0..(count + 4) {
        let mut changed = false;
        for block in 0..count {
            let mut set: [Option<Carried>; 4] = Default::default();
            if block != cfg.entry
                && let Some(&first) = predecessors[block].first()
            {
                set = leaving[first].clone();
                for &pred in &predecessors[block][1..] {
                    for slot in 0..4 {
                        if set[slot] != leaving[pred][slot] {
                            set[slot] = None;
                        }
                    }
                }
            }
            if set != entering[block] {
                entering[block] = set.clone();
                changed = true;
            }
            let mut out = set;
            let written = &bodies[block].written;
            for value in out.iter_mut() {
                if let Some((_, reads)) = value
                    && reads.iter().any(|reg| written.contains(reg))
                {
                    *value = None;
                }
            }
            for (slot, value, reads) in &bodies[block].arg_writes {
                out[*slot] = value.clone().map(|text| (text, reads.clone()));
            }
            for value in out.iter_mut() {
                if let Some((_, reads)) = value
                    && reads.iter().any(|reg| written.contains(reg))
                {
                    *value = None;
                }
            }
            if out != leaving[block] {
                leaving[block] = out;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    entering
        .into_iter()
        .map(|slots| slots.map(|value| value.map(|(text, _)| text)))
        .collect()
}

/// Which argument copies hold on entry to each block.
///
/// Must-alias dataflow: `in[b]` is the intersection of the predecessors' outgoing maps (an
/// alias is only trusted when every path agrees), and `out[b]` applies the block's own
/// writes — a full-width copy of a register keeps its alias, any other write drops it.
fn entry_alias_map(
    cfg: &Cfg,
    effects: &[Vec<(Reg, Option<Reg>)>],
    is_argument: &dyn Fn(Reg) -> bool,
) -> Vec<BTreeMap<Reg, Reg>> {
    let count = effects.len();
    let mut predecessors = vec![Vec::new(); count];
    for (index, block) in cfg.blocks.iter().enumerate() {
        for (target, _) in &block.edges {
            if *target < count {
                predecessors[*target].push(index);
            }
        }
    }
    let mut entering: Vec<BTreeMap<Reg, Reg>> = vec![BTreeMap::new(); count];
    let mut leaving = entering.clone();
    for _ in 0..(count + 4) {
        let mut changed = false;
        for block in 0..count {
            let set: BTreeMap<Reg, Reg> = if block == cfg.entry {
                // Argument registers hold their own value on entry.
                [Reg::Rcx, Reg::Rdx, Reg::R8, Reg::R9]
                    .into_iter()
                    .filter(|reg| is_argument(*reg))
                    .map(|reg| (reg, reg))
                    .collect()
            } else {
                let mut set: Option<BTreeMap<Reg, Reg>> = None;
                for &pred in &predecessors[block] {
                    let out = &leaving[pred];
                    set = Some(match set {
                        None => out.clone(),
                        Some(current) => current
                            .into_iter()
                            .filter(|(reg, source)| out.get(reg) == Some(source))
                            .collect(),
                    });
                }
                set.unwrap_or_default()
            };
            if set != entering[block] {
                entering[block] = set.clone();
                changed = true;
            }
            let mut out = set;
            let mut written_here: BTreeSet<Reg> = BTreeSet::new();
            for (reg, source) in &effects[block] {
                written_here.insert(*reg);
                let target = source.and_then(|source| {
                    if written_here.contains(&source) {
                        return None;
                    }
                    out.get(&source)
                        .copied()
                        .or_else(|| is_argument(source).then_some(source))
                });
                match target {
                    Some(target) => {
                        out.insert(*reg, target);
                    }
                    None => {
                        out.remove(reg);
                    }
                }
            }
            if out != leaving[block] {
                leaving[block] = out;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    entering
}

/// Which registers may already have been overwritten whenever a block is entered.
///
/// Forward may-write dataflow: `in[b] = 闁?out[pred]`, `out[b] = in[b] 闁?written[b]`.
/// The function entry starts empty (incoming argument registers are intact there).
fn entry_written(cfg: &Cfg, written: &[BTreeSet<Reg>]) -> Vec<BTreeSet<Reg>> {
    let count = written.len();
    let mut predecessors = vec![Vec::new(); count];
    for (index, block) in cfg.blocks.iter().enumerate() {
        for (target, _) in &block.edges {
            if *target < count {
                predecessors[*target].push(index);
            }
        }
    }
    let mut entering: Vec<BTreeSet<Reg>> = vec![BTreeSet::new(); count];
    let mut leaving = written.to_vec();
    for _ in 0..(count + 4) {
        let mut changed = false;
        for block in 0..count {
            let mut set = BTreeSet::new();
            if block != cfg.entry {
                for &pred in &predecessors[block] {
                    set.extend(leaving[pred].iter().copied());
                }
            }
            if set != entering[block] {
                entering[block] = set;
                changed = true;
            }
            let mut out = entering[block].clone();
            out.extend(written[block].iter().copied());
            if out != leaving[block] {
                leaving[block] = out;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    entering
}

struct Block {
    entry: Address,
    /// Address of the instruction that ends the block (its branch, jump or return). Lines
    /// that print that transfer are labelled with it, not with `entry`: a reader of the
    /// listing, and the UI's xref dialog, can then tell which instruction a line stands for.
    term: Address,
    flow: Flow,
    condition: Option<String>,
    taken: Option<usize>,
    not_taken: Option<usize>,
    goto_target: Option<usize>,
    has_table: bool,
    /// Jump-table targets in table (case) order.
    table_targets: Vec<usize>,
    /// Traced selector register of the jump table, if any.
    table_selector: Option<recraft_ir::RegView>,
}

/// One bounded, acyclic local clone planned for a `goto loc_…` printed by the emitter
/// (docs/REPORT-2026-12-17-cfg-structuring-spike.md §4).
#[derive(Clone)]
struct ClonePlan {
    src: usize,
    target: usize,
    join: usize,
    region: Vec<usize>,
    join_case: bool,
    /// Blocks whose edge into `target` belongs to the same local convergence and moves to
    /// the clone entry as well (the source itself, plus the other arm's path when the
    /// target is the branch's own join).
    redirect_from: Vec<usize>,
}

fn clone_lift(body: &BlockLift) -> BlockLift {
    BlockLift {
        statements: body.statements.clone(),
        condition: body.condition.clone(),
        flow: body.flow,
        term: body.term,
        written: body.written.clone(),
        calls: body.calls.clone(),
        pushes: body.pushes.clone(),
        pops: body.pops.clone(),
        stack_net: body.stack_net,
        stack_min: body.stack_min,
        stack_pointers: body.stack_pointers.clone(),
        arg_writes: body.arg_writes.clone(),
        alias_writes: body.alias_writes.clone(),
        literals: body.literals.clone(),
        slots: body.slots.clone(),
    }
}

struct Structurer {
    blocks: Vec<Block>,
    entry: usize,
    successors: Vec<Vec<usize>>,
    predecessors: Vec<Vec<usize>>,
    rpo: Vec<usize>,
    idom: Vec<Option<usize>>,
    ipdom: Vec<Option<usize>>,
    /// Nearest block that every continuing path from a node passes through, where a path
    /// that ends in a `ret`/`int3`/noreturn block imposes no constraint. See
    /// [`Structurer::may_post_dominators`].
    join_ipdom: Vec<Option<usize>>,
    loop_headers: BTreeSet<usize>,
    loop_of: Vec<Option<usize>>,
    loop_blocks: BTreeMap<usize, BTreeSet<usize>>,
    /// Active loops while emitting bodies: `(header, exit)` for break/continue.
    loop_stack: Vec<(usize, usize)>,
    /// Loop headers currently emitted as an unstructured `while (1)` body (avoids
    /// recursing back into `emit_loop` for the same header).
    fallback_headers: BTreeSet<usize>,
    /// Top-level loops whose inner exit leaves the loop: their whole body is emitted as
    /// Loop headers emitted as `while (1) { … }`: falling out of the body is a jump, not
    /// the end of the construct, so a `break` has to be written explicitly.
    infinite_headers: BTreeSet<usize>,
    /// labels so one jump cannot place the enclosing continuation on the wrong path.
    flat_headers: BTreeSet<usize>,
    /// Inferred argument counts for direct call targets, used to bound how many setup lines
    /// a tail call may take as arguments.
    call_arg_counts: HashMap<u64, usize>,
    emitted: Vec<bool>,
    labeled: Vec<bool>,
    /// Blocks a `goto` names although they have a single predecessor: the label has to be
    /// printed wherever the block ends up.
    forced_labels: Vec<bool>,
    /// Instruction count of each block (before cloning); bounds a cloned region.
    insn_counts: Vec<usize>,
    bodies: Vec<BlockLift>,
    /// Instruction addresses of `push`/`pop` bookkeeping kept out of the listing.
    hidden: BTreeSet<u64>,
    args: Option<ArgNames>,
    /// Exclusive end of the analysed function. CFG construction can follow a tail `jmp`
    /// into the next function; such blocks are foreign code and only the jump back to the
    /// caller (`return sub_x();`) should be rendered.
    end: Address,
}

impl Structurer {
    fn new(
        cfg: &Cfg,
        bodies: Vec<BlockLift>,
        args: Option<ArgNames>,
        end: Address,
        call_arg_counts: HashMap<u64, usize>,
    ) -> Self {
        let index_of =
            |address: Address| cfg.blocks.iter().position(|block| block.start == address);
        let mut blocks = Vec::with_capacity(cfg.blocks.len());
        let mut successors = vec![Vec::new(); cfg.blocks.len()];
        for (index, block) in cfg.blocks.iter().enumerate() {
            let mut taken = None;
            let mut not_taken = None;
            let mut goto_target = None;
            let mut has_table = false;
            for &(target, kind) in &block.edges {
                match kind {
                    EdgeKind::Taken => taken = Some(target),
                    EdgeKind::NotTaken | EdgeKind::Fallthrough => not_taken = Some(target),
                    EdgeKind::Unconditional => goto_target = Some(target),
                    EdgeKind::JumpTable => has_table = true,
                }
                if !successors[index].contains(&target) {
                    successors[index].push(target);
                }
            }
            let lifted = &bodies[index];
            // Prefer the CFG's own table (ordered targets + traced selector); the
            // deduplicated JumpTable edges are only a fallback.
            let dispatch = cfg
                .jump_tables
                .iter()
                .find(|(addr, _)| **addr >= block.start && **addr < block.end);
            let (table_targets, table_selector) = if let Some((_, table)) = dispatch {
                (
                    table
                        .targets
                        .iter()
                        .filter_map(|target| index_of(*target))
                        .collect(),
                    table.selector,
                )
            } else {
                (
                    block
                        .edges
                        .iter()
                        .filter(|(_, kind)| *kind == EdgeKind::JumpTable)
                        .map(|(target, _)| *target)
                        .collect(),
                    None,
                )
            };
            blocks.push(Block {
                entry: block.start,
                term: lifted.term,
                flow: lifted.flow,
                condition: lifted.condition.clone(),
                taken,
                not_taken,
                goto_target: match lifted.flow {
                    Flow::Goto(address) => index_of(address),
                    _ => goto_target,
                },
                has_table,
                table_targets,
                table_selector,
            });
        }
        let mut predecessors = vec![Vec::new(); cfg.blocks.len()];
        for (index, nexts) in successors.iter().enumerate() {
            for &next in nexts {
                predecessors[next].push(index);
            }
        }
        let entry = cfg.entry;
        let mut emitted = vec![false; bodies.len()];
        for (index, block) in blocks.iter().enumerate() {
            if block.entry.get() >= end.get() {
                emitted[index] = true;
            }
        }
        let insn_counts = cfg.blocks.iter().map(|block| block.insns.len()).collect();
        Structurer {
            blocks,
            entry,
            successors,
            predecessors,
            rpo: Vec::new(),
            idom: vec![None; bodies.len()],
            ipdom: vec![None; bodies.len()],
            join_ipdom: vec![None; bodies.len()],
            loop_headers: BTreeSet::new(),
            loop_of: vec![None; bodies.len()],
            loop_blocks: BTreeMap::new(),
            loop_stack: Vec::new(),
            fallback_headers: BTreeSet::new(),
            infinite_headers: BTreeSet::new(),
            flat_headers: BTreeSet::new(),
            call_arg_counts,
            emitted,
            labeled: vec![false; bodies.len()],
            forced_labels: vec![false; bodies.len()],
            insn_counts,
            hidden: hidden_push_pop_pairs(
                cfg.blocks
                    .iter()
                    .map(|block| block.start)
                    .zip(bodies.iter()),
                end,
            ),
            bodies,
            args,
            end,
        }
    }

    // ------------------------------------------------------------ graph math --

    fn compute_rpo(&mut self) {
        let count = self.blocks.len();
        let mut visited = vec![false; count];
        let mut postorder = Vec::with_capacity(count);
        let mut stack = vec![(self.entry, 0usize)];
        visited[self.entry] = true;
        while let Some((node, next_index)) = stack.pop() {
            if next_index < self.successors[node].len() {
                stack.push((node, next_index + 1));
                let next = self.successors[node][next_index];
                if !visited[next] {
                    visited[next] = true;
                    stack.push((next, 0));
                }
            } else {
                postorder.push(node);
            }
        }
        self.rpo = postorder.into_iter().rev().collect();
    }

    fn compute_dominators(&mut self) {
        let count = self.blocks.len();
        let mut idom: Vec<Option<usize>> = vec![None; count];
        idom[self.entry] = Some(self.entry);
        let order: BTreeMap<usize, usize> = self
            .rpo
            .iter()
            .enumerate()
            .map(|(index, node)| (*node, index))
            .collect();
        let mut changed = true;
        while changed {
            changed = false;
            for &node in self.rpo.iter().skip(1) {
                let mut new_idom = None;
                for &pred in &self.predecessors[node] {
                    if idom[pred].is_some() {
                        new_idom = Some(match new_idom {
                            None => pred,
                            Some(current) => intersect(&order, &idom, current, pred),
                        });
                    }
                }
                if let Some(new_idom) = new_idom
                    && idom[node] != Some(new_idom)
                {
                    idom[node] = Some(new_idom);
                    changed = true;
                }
            }
        }
        self.idom = idom;
    }

    /// Post-dominators with a virtual exit node; `None` means "can reach function end
    /// without reconverging", which disables if/else packaging for that header.
    fn compute_post_dominators(&mut self) {
        self.ipdom = self.post_dominator_links();
        self.join_ipdom = self.may_post_dominators();
    }

    fn post_dominator_links(&self) -> Vec<Option<usize>> {
        let count = self.blocks.len();
        let virtual_exit = count;
        let mut predecessors = vec![Vec::new(); count + 1];
        for (node, successors) in self.successors.iter().enumerate() {
            if successors.is_empty() {
                predecessors[virtual_exit].push(node);
            }
            for &next in successors {
                predecessors[next].push(node);
            }
        }
        let mut visited = vec![false; count + 1];
        let mut postorder = Vec::new();
        let mut stack = vec![(virtual_exit, 0usize)];
        visited[virtual_exit] = true;
        while let Some((node, next_index)) = stack.pop() {
            if next_index < predecessors[node].len() {
                stack.push((node, next_index + 1));
                let next = predecessors[node][next_index];
                if !visited[next] {
                    visited[next] = true;
                    stack.push((next, 0));
                }
            } else {
                postorder.push(node);
            }
        }
        let rpo: Vec<usize> = postorder.into_iter().rev().collect();
        let order: BTreeMap<usize, usize> = rpo
            .iter()
            .enumerate()
            .map(|(index, node)| (*node, index))
            .collect();
        let mut ipdom: Vec<Option<usize>> = vec![None; count + 1];
        ipdom[virtual_exit] = Some(virtual_exit);
        // Exit blocks post-dominate directly from the virtual exit.
        for (node, nexts) in self.successors.iter().enumerate() {
            if nexts.is_empty() {
                ipdom[node] = Some(virtual_exit);
            }
        }
        let mut changed = true;
        while changed {
            changed = false;
            for &node in rpo.iter().skip(1) {
                if node == virtual_exit {
                    continue;
                }
                let mut new_ipdom = None;
                for &next in &self.successors[node] {
                    if ipdom[next].is_some() {
                        new_ipdom = Some(match new_ipdom {
                            None => next,
                            Some(current) => intersect(&order, &ipdom, current, next),
                        });
                    }
                }
                if let Some(new_ipdom) = new_ipdom
                    && ipdom[node] != Some(new_ipdom)
                {
                    ipdom[node] = Some(new_ipdom);
                    changed = true;
                }
            }
        }
        (0..count)
            .map(|node| ipdom[node].filter(|&value| value != virtual_exit))
            .collect()
    }

    /// Nearest block that every *continuing* path from a node passes through.
    ///
    /// `post_dominator_links` gives up (`None`) as soon as one path ends in a `ret`/`int3`
    /// block. That is what lets an `if` / `else if` chain whose middle arm never returns
    /// swallow the join into its first arm, leaving the other arm's fallthrough as a `goto`.
    /// Here a terminating path imposes no constraint: leaf successors are left out of the
    /// intersection, so the paths that do continue still share a join.
    fn may_post_dominators(&self) -> Vec<Option<usize>> {
        let count = self.blocks.len();
        if count == 0 {
            return Vec::new();
        }
        let words = count.div_ceil(64);
        let mut universe = vec![!0u64; words];
        if !count.is_multiple_of(64) {
            universe[words - 1] = (1u64 << (count % 64)) - 1;
        }
        let terminal: Vec<bool> = self
            .successors
            .iter()
            .map(|nexts| nexts.is_empty())
            .collect();
        let mut sets = vec![0u64; count * words];
        for node in 0..count {
            let base = node * words;
            if terminal[node] {
                sets[base + node / 64] = 1u64 << (node % 64);
            } else {
                sets[base..base + words].copy_from_slice(&universe);
            }
        }
        let mut acc = vec![0u64; words];
        let mut changed = true;
        let mut rounds = 0usize;
        while changed && rounds <= count {
            rounds += 1;
            changed = false;
            for node in 0..count {
                if terminal[node] {
                    continue;
                }
                let mut constrained = false;
                acc.copy_from_slice(&universe);
                for &next in &self.successors[node] {
                    if terminal[next] {
                        continue;
                    }
                    constrained = true;
                    let base = next * words;
                    for (word, other) in acc.iter_mut().zip(&sets[base..base + words]) {
                        *word &= *other;
                    }
                }
                if !constrained {
                    acc.fill(0);
                }
                let base = node * words;
                for word in 0..words {
                    let mut value = acc[word];
                    if word == node / 64 {
                        value |= 1u64 << (node % 64);
                    }
                    if value != sets[base + word] {
                        sets[base + word] = value;
                        changed = true;
                    }
                }
            }
        }
        // Nearest = the candidate with the largest set: the first block on the continuing
        // paths has every later one in its own set.
        let sizes: Vec<u32> = (0..count)
            .map(|node| {
                let base = node * words;
                sets[base..base + words]
                    .iter()
                    .map(|word| word.count_ones())
                    .sum()
            })
            .collect();
        let mut nearest = vec![None; count];
        for (node, slot) in nearest.iter_mut().enumerate() {
            let base = node * words;
            let mut best: Option<(u32, usize)> = None;
            for candidate in 0..count {
                if candidate == node
                    || sets[base + candidate / 64] & (1u64 << (candidate % 64)) == 0
                {
                    continue;
                }
                let better = match best {
                    None => true,
                    Some((best_size, _)) => sizes[candidate] > best_size,
                };
                if better {
                    best = Some((sizes[candidate], candidate));
                }
            }
            *slot = best.map(|(_, candidate)| candidate);
        }
        nearest
    }

    fn compute_loops(&mut self) {
        let count = self.blocks.len();
        // Recomputing after cloning must not keep loops of the untransformed graph.
        self.loop_headers.clear();
        self.loop_of = vec![None; count];
        self.loop_blocks.clear();
        let mut loops: Vec<(usize, BTreeSet<usize>)> = Vec::new();
        for node in 0..count {
            for &next in &self.successors[node] {
                if self.dominates(next, node) {
                    let mut body = BTreeSet::new();
                    body.insert(next);
                    // Natural loop: the back-edge source and everything reaching it
                    // without passing through the header (a self-loop is just {header}).
                    if node != next {
                        let mut work = vec![node];
                        while let Some(block) = work.pop() {
                            if body.insert(block) {
                                for &pred in &self.predecessors[block] {
                                    if !body.contains(&pred) {
                                        work.push(pred);
                                    }
                                }
                            }
                        }
                    }
                    loops.push((next, body));
                }
            }
        }
        // Innermost loop wins for shared blocks (sort by size, smallest first).
        loops.sort_by_key(|(_, body)| body.len());
        for (header, body) in loops {
            self.loop_headers.insert(header);
            self.loop_of[header] = Some(header);
            for &block in &body {
                if block != header && self.loop_of[block].is_none() {
                    self.loop_of[block] = Some(header);
                }
            }
            self.loop_blocks.entry(header).or_insert(body);
        }
    }

    fn dominates(&self, candidate: usize, node: usize) -> bool {
        let mut current = node;
        for _ in 0..=self.blocks.len() {
            if current == candidate {
                return true;
            }
            match self.idom[current] {
                Some(parent) if parent != current => current = parent,
                _ => return false,
            }
        }
        false
    }

    /// Whether `to` can be reached from `from` along CFG edges.
    fn reaches(&self, from: usize, to: usize) -> bool {
        if from == to {
            return true;
        }
        let mut seen = vec![false; self.blocks.len()];
        let mut work = vec![from];
        seen[from] = true;
        while let Some(block) = work.pop() {
            for &next in &self.successors[block] {
                if next == to {
                    return true;
                }
                if !seen[next] {
                    seen[next] = true;
                    work.push(next);
                }
            }
        }
        false
    }

    // -------------------------------------------------------------- emission --

    /// Address a structural line of `block` stands for: the instruction that performs the
    /// block's control transfer (its branch, jump or return), not the block's first
    /// instruction. A line's address is a handle back to the listing — the Decompile view's
    /// `X` and "follow a reference" both map a line to the instruction it prints — so each
    /// line names its own instruction instead of repeating the block's entry.
    fn term(&self, block: usize) -> Address {
        self.blocks[block].term
    }

    fn emit_all(&mut self, lines: &mut Vec<PseudoLine>) {
        self.flat_headers = self.flat_loop_headers();
        if !self.flat_headers.is_empty() {
            lines.push(PseudoLine {
                addr: self.blocks[self.entry].entry,
                text: "// some loops keep labels (an inner loop exits its parent)".to_owned(),
            });
        }
        self.emit_linear(lines, self.entry, 1, &BTreeSet::new());
        for index in 0..self.blocks.len() {
            if self.emitted[index] {
                continue;
            }
            self.emitted[index] = true;
            self.labeled[index] = true;
            lines.push(PseudoLine {
                addr: self.blocks[index].entry,
                text: format!("{}loc_{:x}:", indent(1), self.blocks[index].entry.get()),
            });
            self.emit_simple(lines, index, 1);
            self.emit_raw_flow(lines, index, 1);
        }
    }

    /// Plan bounded local clones for the `goto loc_…` lines the final listing still contains.
    ///
    /// Each plan copies the blocks reachable from the goto target up to the source's
    /// immediate post-dominator (the join): the region must be acyclic, closed at the join,
    /// and within 16 blocks / 64 instructions. The function-level guard rejects all plans
    /// when their total clone cost exceeds half of the original block count.
    fn plan_local_clones(&self, lines: &[PseudoLine]) -> Vec<ClonePlan> {
        // Phase 1 starts with the smallest measured regions (the 5-block epilogue copy of
        // sub_14000e950 is the largest accepted seed); larger regions stay on the old path
        // until their emission is validated.
        const MAX_BLOCKS: usize = 5;
        const MAX_INSNS: usize = 64;
        if std::env::var_os("RECRAFT_DISABLE_LOCAL_CLONES").is_some() {
            return Vec::new();
        }
        let debug = std::env::var_os("RECRAFT_DEBUG_CLONES").is_some();
        let original = self.blocks.len();
        // The 1,620-block state machine `sub_140013150` stays on the old safe `goto`
        // fallback (docs/REPORT-2026-12-17-cfg-structuring-spike.md §6.3): local clones in
        // it multiply into hundreds of tiny copies without structuring the function.
        if original > 512 {
            return Vec::new();
        }
        let mut by_entry: Vec<(u64, usize)> = self
            .blocks
            .iter()
            .enumerate()
            .map(|(index, block)| (block.entry.get(), index))
            .collect();
        by_entry.sort_unstable();
        let mut entry_to_block: HashMap<u64, usize> = HashMap::new();
        for (index, block) in self.blocks.iter().enumerate() {
            entry_to_block.entry(block.entry.get()).or_insert(index);
        }
        let mut gotos: Vec<(usize, usize)> = Vec::new();
        for line in lines {
            let text = line.text.trim();
            let (conditional, rest) = if let Some(rest) = text.strip_prefix("goto loc_") {
                (false, rest)
            } else if text.starts_with("if (") {
                let Some(index) = text.rfind(") goto loc_") else {
                    continue;
                };
                (true, &text[index + ") goto loc_".len()..])
            } else {
                continue;
            };
            let Some(hex) = rest.strip_suffix(';') else {
                continue;
            };
            if hex.is_empty() || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                continue;
            }
            let Ok(target_address) = u64::from_str_radix(hex, 16) else {
                continue;
            };
            let addr = line.addr.get();
            let src = match by_entry.binary_search_by_key(&addr, |(entry, _)| *entry) {
                Ok(position) => by_entry[position].1,
                Err(position) if position > 0 => {
                    let block = by_entry[position - 1].1;
                    if addr > self.blocks[block].term.get() {
                        continue;
                    }
                    block
                }
                Err(_) => continue,
            };
            let Some(&target) = entry_to_block.get(&target_address) else {
                continue;
            };
            let edge_ok = if conditional {
                matches!(self.blocks[src].flow, Flow::CondGoto { .. })
                    && self.blocks[src].taken == Some(target)
                    && self.blocks[src].not_taken != Some(target)
            } else {
                matches!(self.blocks[src].flow, Flow::Goto(_))
                    && self.blocks[src].goto_target == Some(target)
            };
            if edge_ok && src != target && !gotos.contains(&(src, target)) {
                gotos.push((src, target));
            } else if debug && !edge_ok {
                eprintln!(
                    "[clone-plan] {text} at {:#x}: no matching CFG edge (src={src} target={target})",
                    line.addr.get()
                );
            }
        }
        if debug {
            eprintln!("[clone-plan] candidate edges: {gotos:?}");
        }
        let mut plans = Vec::new();
        for (src, target) in gotos {
            let Some(mut join) = self.ipdom[src] else {
                if debug {
                    eprintln!("[clone-plan] {src}->{target}: no immediate post-dominator");
                }
                continue;
            };
            // The branch target itself can be the branch's join (both arms reach it). Then
            // the region worth copying is the shared continuation *after* that join: walk
            // post-dominators until a real boundary block is reached.
            let mut hops = 0usize;
            let mut join_case = false;
            while join == target && hops < 8 {
                join_case = true;
                let Some(next) = self.ipdom.get(join).copied().flatten() else {
                    break;
                };
                if next == join || next >= original {
                    break;
                }
                join = next;
                hops += 1;
            }
            if join == target || join >= original {
                if debug {
                    eprintln!(
                        "[clone-plan] {src}->{target}: join {join} equals target or external"
                    );
                }
                continue;
            }
            let mut region: BTreeSet<usize> = BTreeSet::new();
            let mut work = vec![target];
            let mut closed = true;
            while let Some(node) = work.pop() {
                if node == join {
                    continue;
                }
                if node >= original {
                    closed = false;
                    break;
                }
                if !region.insert(node) {
                    continue;
                }
                for &next in &self.successors[node] {
                    if next != join {
                        work.push(next);
                    }
                }
            }
            if !closed || region.is_empty() || region.contains(&src) {
                if debug {
                    eprintln!(
                        "[clone-plan] {src}->{target} join={join}: rejected closed={closed} region={region:?}"
                    );
                }
                continue;
            }
            if region.iter().any(|&node| {
                self.successors[node]
                    .iter()
                    .any(|&next| next != join && next < original && !region.contains(&next))
                    || self.blocks[node].has_table
                    || self.blocks[node].entry.get() >= self.end.get()
            }) {
                if debug {
                    eprintln!(
                        "[clone-plan] {src}->{target} join={join}: region has table/external/open edge"
                    );
                }
                continue;
            }
            // Kahn's algorithm over the region: any cycle keeps the region with the loop model.
            let mut indegree: HashMap<usize, usize> =
                region.iter().map(|&node| (node, 0)).collect();
            for &node in &region {
                for &next in &self.successors[node] {
                    if region.contains(&next) {
                        *indegree.entry(next).or_insert(0) += 1;
                    }
                }
            }
            let mut ready: Vec<usize> = indegree
                .iter()
                .filter(|(_, degree)| **degree == 0)
                .map(|(&node, _)| node)
                .collect();
            let mut settled = 0usize;
            while let Some(node) = ready.pop() {
                settled += 1;
                for &next in &self.successors[node] {
                    if let Some(degree) = indegree.get_mut(&next) {
                        *degree -= 1;
                        if *degree == 0 {
                            ready.push(next);
                        }
                    }
                }
            }
            if settled != region.len() || region.len() > MAX_BLOCKS {
                if debug {
                    eprintln!(
                        "[clone-plan] {src}->{target} join={join}: settled={settled} region={} rejected (cycle/budget)",
                        region.len()
                    );
                }
                continue;
            }
            let insns: usize = region.iter().map(|&node| self.insn_counts[node]).sum();
            if insns > MAX_INSNS {
                if debug {
                    eprintln!(
                        "[clone-plan] {src}->{target} join={join}: {insns} insns over budget"
                    );
                }
                continue;
            }
            let mut redirect_from = vec![src];
            if join_case && matches!(self.blocks[src].flow, Flow::CondGoto { .. }) {
                // Both arms of `src` converge on `target`. The other arm's path into the
                // target has to enter the same clone, otherwise that arm would be left
                // jumping into the original copy that was emitted elsewhere.
                let other = match (self.blocks[src].taken, self.blocks[src].not_taken) {
                    (Some(taken), Some(not_taken)) if taken == target => Some(not_taken),
                    (Some(taken), Some(not_taken)) if not_taken == target => Some(taken),
                    _ => None,
                };
                if let Some(start) = other
                    && start != target
                {
                    let mut seen = BTreeSet::new();
                    let mut work = vec![start];
                    while let Some(node) = work.pop() {
                        if node == target || node >= original || !seen.insert(node) {
                            continue;
                        }
                        for &next in &self.successors[node] {
                            if next == target {
                                if !redirect_from.contains(&node) {
                                    redirect_from.push(node);
                                }
                            } else {
                                work.push(next);
                            }
                        }
                    }
                }
            }
            plans.push(ClonePlan {
                src,
                target,
                join,
                join_case,
                region: region.into_iter().collect(),
                redirect_from,
            });
        }
        let total: usize = plans.iter().map(|plan| plan.region.len()).sum();
        if total > original / 2 {
            if debug {
                eprintln!("[clone-plan] function guard: {total} cloned blocks > {original}/2");
            }
            return Vec::new();
        }
        plans
    }

    /// Append clone blocks for `plan` and return `(first clone index, clone entry for target)`.
    /// The clones share instruction addresses with their originals; they never print labels.
    fn materialize_clones(&mut self, plan: &ClonePlan) -> (usize, usize) {
        let base = self.blocks.len();
        let count = plan.region.len();
        let mut local: BTreeMap<usize, usize> = BTreeMap::new();
        for (offset, &node) in plan.region.iter().enumerate() {
            local.insert(node, base + offset);
        }
        let mut new_blocks = Vec::with_capacity(count);
        let mut new_bodies = Vec::with_capacity(count);
        let mut new_insns = Vec::with_capacity(count);
        let mut new_successors = Vec::with_capacity(count);
        let mut new_ipdom = Vec::with_capacity(count);
        let mut new_join_ipdom = Vec::with_capacity(count);
        let mut new_idom = Vec::with_capacity(count);
        for &node in &plan.region {
            let original = &self.blocks[node];
            let map = |value: Option<usize>| {
                value.map(|target| local.get(&target).copied().unwrap_or(target))
            };
            new_blocks.push(Block {
                entry: original.entry,
                term: original.term,
                flow: original.flow,
                condition: original.condition.clone(),
                taken: map(original.taken),
                not_taken: map(original.not_taken),
                goto_target: map(original.goto_target),
                has_table: false,
                table_targets: original
                    .table_targets
                    .iter()
                    .map(|target| local.get(target).copied().unwrap_or(*target))
                    .collect(),
                table_selector: original.table_selector,
            });
            new_bodies.push(clone_lift(&self.bodies[node]));
            new_insns.push(self.insn_counts[node]);
            new_successors.push(
                self.successors[node]
                    .iter()
                    .map(|target| local.get(target).copied().unwrap_or(*target))
                    .collect::<Vec<usize>>(),
            );
            // Post-dominators inside the cloned region: an internal node maps to its clone,
            // the join stays the original join, and anything past the join becomes the join
            // (the region is closed at it) or `None` when the original had no continuation.
            new_ipdom.push(self.ipdom[node].and_then(|target| {
                local
                    .get(&target)
                    .copied()
                    .or_else(|| (target == plan.join).then_some(plan.join))
            }));
            new_join_ipdom.push(
                self.join_ipdom[node]
                    .map(|target| local.get(&target).copied().unwrap_or(plan.join)),
            );
            new_idom
                .push(self.idom[node].map(|target| local.get(&target).copied().unwrap_or(target)));
        }
        // Predecessors of clones only count edges inside the cloned region; adding a clone
        // as a predecessor of the shared join would change how the rest of the function is
        // structured and labelled.
        let mut new_predecessors = vec![Vec::new(); count];
        for (offset, successors) in new_successors.iter().enumerate() {
            for &next in successors {
                if next >= base && next < base + count {
                    new_predecessors[next - base].push(base + offset);
                }
            }
        }
        self.blocks.extend(new_blocks);
        self.bodies.extend(new_bodies);
        self.insn_counts.extend(new_insns);
        self.successors.extend(new_successors);
        self.predecessors.extend(new_predecessors);
        self.ipdom.extend(new_ipdom);
        self.join_ipdom.extend(new_join_ipdom);
        self.idom.extend(new_idom);
        self.loop_of.extend(std::iter::repeat_n(None, count));
        self.emitted.extend(std::iter::repeat_n(false, count));
        // Clones share statement addresses with the original listing: never print a second
        // `loc_…` label for them.
        self.labeled.extend(std::iter::repeat_n(true, count));
        self.forced_labels.extend(std::iter::repeat_n(false, count));
        (base, local[&plan.target])
    }

    fn reset_emission(&mut self) {
        let count = self.blocks.len();
        self.emitted = self
            .blocks
            .iter()
            .map(|block| block.entry.get() >= self.end.get())
            .collect();
        self.labeled = vec![false; count];
        self.forced_labels = vec![false; count];
        self.loop_stack.clear();
        self.fallback_headers.clear();
        self.infinite_headers.clear();
        self.flat_headers.clear();
    }

    /// Pre-emission variant of node splitting: append clones for every planned edge, redirect
    /// the source CFG edges to the clone entries, and rebuild the graph analyses.
    fn apply_local_clones(&mut self, plans: &[ClonePlan]) {
        let mut ordered: Vec<&ClonePlan> = plans.iter().collect();
        // Join-case plans first: their secondary-arm redirects may already move another
        // plan's goto edge onto the same clone, in which case that plan is redundant.
        ordered.sort_by_key(|plan| !plan.join_case);
        for plan in ordered {
            let primary_still = self.blocks[plan.src].goto_target == Some(plan.target)
                || self.blocks[plan.src].taken == Some(plan.target)
                || self.blocks[plan.src].not_taken == Some(plan.target);
            if !primary_still {
                continue;
            }
            let (_, entry) = self.materialize_clones(plan);
            for &from in &plan.redirect_from {
                let block = &mut self.blocks[from];
                if block.goto_target == Some(plan.target) {
                    block.goto_target = Some(entry);
                }
                if block.taken == Some(plan.target) {
                    block.taken = Some(entry);
                }
                if block.not_taken == Some(plan.target) {
                    block.not_taken = Some(entry);
                }
                for target in &mut self.successors[from] {
                    if *target == plan.target {
                        *target = entry;
                    }
                }
            }
        }
        let count = self.blocks.len();
        let mut predecessors = vec![Vec::new(); count];
        for (index, nexts) in self.successors.iter().enumerate() {
            for &next in nexts {
                if next < count {
                    predecessors[next].push(index);
                }
            }
        }
        self.predecessors = predecessors;
    }

    /// Top-level loops that contain a nested loop whose body jumps out of the top loop into
    /// a different region. `while` bodies cannot express that jump (the parent's
    /// continuation would move), so such a loop is emitted as labelled blocks instead —
    /// locally, so the rest of the function still gets structured.
    fn flat_loop_headers(&self) -> BTreeSet<usize> {
        flat_loop_headers_of(&self.loop_blocks, &self.successors)
    }

    /// Emit a loop body as labelled blocks, in address order, with raw gotos for every edge.
    /// Control enters at the header and leaves through the same gotos the machine code uses,
    /// so the enclosing structure never assumes a single continuation. `None` means the
    /// region cannot be emitted inside this `stop` scope (the caller falls back to the
    /// unstructured loop); `Some(None)` means every path returns.
    fn emit_flat_region(
        &mut self,
        lines: &mut Vec<PseudoLine>,
        header: usize,
        level: usize,
        stop: &BTreeSet<usize>,
    ) -> Option<Option<usize>> {
        let body = self.loop_blocks.get(&header)?.clone();
        let exit = self.ipdom[header].filter(|exit| !body.contains(exit));
        // Inside a surrounding region the continuation has to be one of that region's stop
        // blocks, otherwise the text after the loop would belong to the wrong scope.
        if !stop.is_empty() && !exit.is_some_and(|exit| stop.contains(&exit)) {
            return None;
        }
        if header != self.entry && !self.labeled[header] {
            lines.push(PseudoLine {
                addr: self.blocks[header].entry,
                text: format!(
                    "{}loc_{:x}:",
                    indent(level),
                    self.blocks[header].entry.get()
                ),
            });
            self.labeled[header] = true;
        }
        let order: Vec<usize> = body.iter().copied().collect();
        for (position, &block) in order.iter().enumerate() {
            if self.emitted[block] {
                continue;
            }
            self.emitted[block] = true;
            if block != header && self.predecessors[block].len() > 1 && !self.labeled[block] {
                lines.push(PseudoLine {
                    addr: self.blocks[block].entry,
                    text: format!("{}loc_{:x}:", indent(level), self.blocks[block].entry.get()),
                });
                self.labeled[block] = true;
            }
            self.emit_simple(lines, block, level);
            let next = order[position + 1..]
                .iter()
                .copied()
                .find(|&other| !self.emitted[other]);
            self.emit_raw_flow_next(lines, block, level, next);
        }
        Some(exit)
    }

    fn emit_linear(
        &mut self,
        lines: &mut Vec<PseudoLine>,
        start: usize,
        level: usize,
        stop: &BTreeSet<usize>,
    ) {
        let mut current = start;
        let mut guard = 0usize;
        while guard <= self.blocks.len() + 8 {
            guard += 1;
            if current >= self.blocks.len() || self.emitted[current] || stop.contains(&current) {
                // Falling out of a `while (1)` body loops back, so a body that leaves the
                // loop has to say so. Only the loop exit is handled here: it needs a
                // `break`, and the caller already continues at that block after the loop.
                //
                // The other exit cannot be written as a `goto` here: measured 2026-11-07,
                // doing so costs the structured rate (crackme 460→443, notepad 494→485
                // functions with gotos) because the added jump forces the enclosing region
                // out of shape. It needs the alternate exit block to stay in place
                // (node splitting), see docs/NEXT.md §1.0.
                if current < self.blocks.len()
                    && let Some(&(loop_header, loop_exit)) = self.loop_stack.last()
                    && current == loop_exit
                    && self.infinite_headers.contains(&loop_header)
                {
                    lines.push(PseudoLine {
                        addr: self.term(current),
                        text: format!("{}break;", indent(level)),
                    });
                }
                return;
            }
            if let Some(header) = self.loop_of[current]
                && header != current
                && !self.emitted[header]
            {
                // Entered a loop body without its header first: keep output safe.
                self.emitted[current] = true;
                self.emit_simple(lines, current, level);
                self.emit_raw_flow(lines, current, level);
                return;
            }
            if self.loop_headers.contains(&current) && !self.fallback_headers.contains(&current) {
                let flat = if self.flat_headers.contains(&current) {
                    self.emit_flat_region(lines, current, level, stop)
                } else {
                    None
                };
                match flat {
                    Some(Some(exit)) => {
                        current = exit;
                        continue;
                    }
                    Some(None) => return,
                    None => {}
                }
                match self.emit_loop(lines, current, level) {
                    Some(exit) => {
                        current = exit;
                        continue;
                    }
                    None => {
                        self.emitted[current] = true;
                        self.emit_simple(lines, current, level);
                        self.emit_raw_flow(lines, current, level);
                        return;
                    }
                }
            }
            if (self.predecessors[current].len() > 1 || self.forced_labels[current])
                && !self.labeled[current]
                && current != self.entry
            {
                lines.push(PseudoLine {
                    addr: self.blocks[current].entry,
                    text: format!(
                        "{}loc_{:x}:",
                        indent(level),
                        self.blocks[current].entry.get()
                    ),
                });
                self.labeled[current] = true;
            }
            self.emitted[current] = true;
            let block_statements = lines.len();
            self.emit_simple(lines, current, level);
            if self.blocks[current].has_table {
                self.emit_switch(lines, current, level, block_statements);
                return;
            }

            match self.blocks[current].flow {
                Flow::Return => {
                    lines.push(PseudoLine {
                        addr: self.term(current),
                        text: format!("{}return;", indent(level)),
                    });
                    return;
                }
                Flow::Goto(address) => {
                    if address.get() >= self.end.get() {
                        // A tail call keeps the caller's argument setup when it sits on the
                        // immediately preceding lines, bounded by the callee's arity (the
                        // same rule the cross-block call fill uses for direct calls).
                        let limit = self
                            .call_arg_counts
                            .get(&address.get())
                            .copied()
                            .unwrap_or(1);
                        let arguments = take_adjacent_arguments(lines, limit);
                        let call = if arguments.is_empty() {
                            format!("{}return sub_{:x}();", indent(level), address.get())
                        } else {
                            format!(
                                "{}return sub_{:x}({});",
                                indent(level),
                                address.get(),
                                arguments.join(", ")
                            )
                        };
                        lines.push(PseudoLine {
                            addr: self.term(current),
                            text: call,
                        });
                        return;
                    }
                    let Some(target) = self.blocks[current].goto_target else {
                        self.emit_raw_flow(lines, current, level);
                        return;
                    };
                    if let Some(&(loop_header, loop_exit)) = self.loop_stack.last() {
                        if target == loop_exit {
                            lines.push(PseudoLine {
                                addr: self.term(current),
                                text: format!("{}break;", indent(level)),
                            });
                            return;
                        }
                        if target == loop_header {
                            lines.push(PseudoLine {
                                addr: self.term(current),
                                text: format!("{}continue;", indent(level)),
                            });
                            return;
                        }
                    }
                    if target == current {
                        self.emit_raw_flow(lines, current, level);
                        return;
                    }
                    if stop.contains(&target) {
                        // Leaving the current arm/region: the enclosing construct resumes
                        // at the join, so no explicit jump is needed. Inside a loop body
                        // only targets that stay in the body may fall out; anything else
                        // that is not break/continue must stay an explicit jump.
                        if let Some(&(loop_header, _)) = self.loop_stack.last() {
                            let inside_body = self
                                .loop_blocks
                                .get(&loop_header)
                                .is_some_and(|body| body.contains(&target));
                            if !inside_body {
                                self.emit_raw_flow(lines, current, level);
                            }
                            return;
                        }
                        return;
                    }
                    if self.emitted[target] {
                        if self.duplicate_leaf(lines, target, level) {
                            return;
                        }
                        self.emit_raw_flow(lines, current, level);
                        return;
                    }
                    current = target;
                }
                Flow::CondGoto { .. } => {
                    let (Some(condition), Some(taken), Some(not_taken)) = (
                        self.blocks[current].condition.clone(),
                        self.blocks[current].taken,
                        self.blocks[current].not_taken,
                    ) else {
                        self.emit_raw_flow(lines, current, level);
                        return;
                    };
                    if taken == not_taken {
                        current = taken;
                        continue;
                    }
                    // A branch that leaves the analysed function is a tail call into the
                    // next function; the CFG may have followed that jump.
                    if self.blocks[taken].entry.get() >= self.end.get() {
                        lines.push(PseudoLine {
                            addr: self.term(current),
                            text: format!(
                                "{}if ({condition}) return sub_{:x}();",
                                indent(level),
                                self.blocks[taken].entry.get()
                            ),
                        });
                        current = not_taken;
                        continue;
                    }
                    if self.blocks[not_taken].entry.get() >= self.end.get() {
                        lines.push(PseudoLine {
                            addr: self.term(current),
                            text: format!(
                                "{}if ({}) return sub_{:x}();",
                                indent(level),
                                negate(&condition),
                                self.blocks[not_taken].entry.get()
                            ),
                        });
                        current = taken;
                        continue;
                    }
                    // Inside a loop body: a branch to the loop exit is `break`, a branch
                    // back to the header is `continue`.
                    if let Some(&(loop_header, loop_exit)) = self.loop_stack.last() {
                        if taken == loop_exit
                            || self.alternate_loop_exit(taken, loop_header, loop_exit)
                        {
                            lines.push(PseudoLine {
                                addr: self.term(current),
                                text: format!("{}if ({condition}) break;", indent(level)),
                            });
                            current = not_taken;
                            continue;
                        }
                        if not_taken == loop_exit
                            || self.alternate_loop_exit(not_taken, loop_header, loop_exit)
                        {
                            lines.push(PseudoLine {
                                addr: self.term(current),
                                text: format!(
                                    "{}if ({}) break;",
                                    indent(level),
                                    negate(&condition)
                                ),
                            });
                            current = taken;
                            continue;
                        }
                        if taken == loop_header {
                            lines.push(PseudoLine {
                                addr: self.term(current),
                                text: format!("{}if ({condition}) continue;", indent(level)),
                            });
                            current = not_taken;
                            continue;
                        }
                        if not_taken == loop_header {
                            lines.push(PseudoLine {
                                addr: self.term(current),
                                text: format!(
                                    "{}if ({}) continue;",
                                    indent(level),
                                    negate(&condition)
                                ),
                            });
                            current = taken;
                            continue;
                        }
                    }
                    // A conditional inside a loop whose *fall-through* leaves the loop and ends
                    // at the function's return is not a diamond: the return block is the join
                    // only because both paths stop there, and the join logic would then emit the
                    // fall-through arm as nothing (it sits in the stop set). Emit it as an
                    // explicit `else { …; return; }` instead — that is where the machine code
                    // jumps, and dropping it silently loses a failure path (docs/NEXT.md §5).
                    if !self.loop_stack.is_empty()
                        && taken != not_taken
                        && !self.emitted[taken]
                        && !self.emitted[not_taken]
                    {
                        if let Some(escape) = self.escape_to_return(not_taken) {
                            if self.escape_to_return(taken).is_none() {
                                let mut then_lines = Vec::new();
                                self.emit_linear(&mut then_lines, taken, level + 1, stop);
                                let term = self.term(current);
                                lines.push(PseudoLine {
                                    addr: term,
                                    text: format!("{}if ({condition}) {{", indent(level)),
                                });
                                lines.extend(then_lines);
                                lines.push(PseudoLine {
                                    addr: term,
                                    text: format!("{}}} else {{", indent(level)),
                                });
                                self.emit_escape_chain(lines, &escape, level + 1);
                                lines.push(PseudoLine {
                                    addr: term,
                                    text: format!("{}}}", indent(level)),
                                });
                                return;
                            }
                        } else if let Some(escape) = self.escape_to_return(taken)
                            && self.escape_to_return(not_taken).is_none()
                        {
                            let mut else_lines = Vec::new();
                            self.emit_linear(&mut else_lines, not_taken, level + 1, stop);
                            let term = self.term(current);
                            // The escape chain is the *taken* arm here, so the branch
                            // keeps the condition as-is; only the arm order flips.
                            lines.push(PseudoLine {
                                addr: term,
                                text: format!("{}if ({condition}) {{", indent(level)),
                            });
                            self.emit_escape_chain(lines, &escape, level + 1);
                            lines.push(PseudoLine {
                                addr: term,
                                text: format!("{}}} else {{", indent(level)),
                            });
                            lines.extend(else_lines);
                            lines.push(PseudoLine {
                                addr: term,
                                text: format!("{}}}", indent(level)),
                            });
                            return;
                        }
                    }
                    let join = self.ipdom[current].or_else(|| {
                        // Strict post-dominance failed: some path ends without continuing.
                        // When both arms still reconverge on a shared block, package them
                        // around it instead of letting the first arm run past the join and
                        // turn the other arm's fallthrough into a `goto`.
                        let join = self.join_ipdom[current]?;
                        if join >= self.blocks.len()
                            || self.successors[join].is_empty()
                            || self.loop_headers.contains(&join)
                        {
                            return None;
                        }
                        // A join is a clean diamond only when every predecessor falls into it
                        // unconditionally: a predecessor that branches to the join as one of
                        // several edges leaves the region mid-arm, and stopping the arm there
                        // drops that branch.
                        let clean = self.predecessors[join]
                            .iter()
                            .all(|&pred| self.successors[pred].len() == 1);
                        // Joining at the taken successor is a plain diamond only when the
                        // other arm jumps straight there.
                        let direct = join != taken || self.predecessors[join].contains(&not_taken);
                        let reachable = join == not_taken
                            || (self.reaches(taken, join) && self.reaches(not_taken, join));
                        // Inside a loop the join has to stay in the body: joining past the
                        // latch would end the `while` early and push the rest of the body
                        // outside it. Both arms must still be unemitted, or there is no code
                        // left to put at the join.
                        let inside_loop = match self.loop_stack.last() {
                            Some(&(header, _)) => self
                                .loop_blocks
                                .get(&header)
                                .is_some_and(|body| body.contains(&join)),
                            None => true,
                        };
                        (direct
                            && clean
                            && reachable
                            && inside_loop
                            && !self.emitted[taken]
                            && !self.emitted[not_taken])
                            .then_some(join)
                    });
                    if let Some(join) = join {
                        // A join inside the enclosing region's stop set is fine: the arms
                        // stop at it and the region ends there (early-exit chains).
                        if join >= self.blocks.len() || self.emitted[join] {
                            // The join was consumed by an earlier arm. If the taken arm is
                            // a short acyclic tail, duplicate it here rather than leaving a
                            // dangling labelled jump and abandoning the fallthrough path.
                            let mut arm_lines = Vec::new();
                            if self.duplicate_leaf(&mut arm_lines, taken, level + 1) {
                                lines.push(PseudoLine {
                                    addr: self.term(current),
                                    text: format!("{}if ({condition}) {{", indent(level)),
                                });
                                lines.extend(arm_lines);
                                lines.push(PseudoLine {
                                    addr: self.term(current),
                                    text: format!("{}}}", indent(level)),
                                });
                                current = not_taken;
                                continue;
                            }
                            let mut else_lines = Vec::new();
                            if self.duplicate_leaf(&mut else_lines, not_taken, level + 1) {
                                lines.push(PseudoLine {
                                    addr: self.term(current),
                                    text: format!("{}if (!{condition}) {{", indent(level)),
                                });
                                lines.extend(else_lines);
                                lines.push(PseudoLine {
                                    addr: self.term(current),
                                    text: format!("{}}}", indent(level)),
                                });
                                current = taken;
                                continue;
                            }
                            self.emit_raw_flow(lines, current, level);
                            return;
                        }
                        let mut arm_stop = stop.clone();
                        arm_stop.insert(join);
                        // Emit both arms into buffers so empty arms do not produce empty
                        // `if` blocks (common for early-exit joins).
                        let mut then_lines = Vec::new();
                        if !self.emitted[taken] {
                            self.emit_linear(&mut then_lines, taken, level + 1, &arm_stop);
                        } else {
                            self.duplicate_leaf(&mut then_lines, taken, level + 1);
                        }
                        let mut else_lines = Vec::new();
                        if !self.emitted[not_taken] {
                            self.emit_linear(&mut else_lines, not_taken, level + 1, &arm_stop);
                        } else {
                            self.duplicate_leaf(&mut else_lines, not_taken, level + 1);
                        }
                        let term = self.term(current);
                        match (then_lines.is_empty(), else_lines.is_empty()) {
                            (true, true) => {}
                            (true, false) => {
                                lines.push(PseudoLine {
                                    addr: term,
                                    text: format!("{}if (!{condition}) {{", indent(level)),
                                });
                                lines.extend(else_lines);
                                lines.push(PseudoLine {
                                    addr: term,
                                    text: format!("{}}}", indent(level)),
                                });
                            }
                            (false, true) => {
                                lines.push(PseudoLine {
                                    addr: term,
                                    text: format!("{}if ({condition}) {{", indent(level)),
                                });
                                lines.extend(then_lines);
                                lines.push(PseudoLine {
                                    addr: term,
                                    text: format!("{}}}", indent(level)),
                                });
                            }
                            (false, false) => {
                                lines.push(PseudoLine {
                                    addr: term,
                                    text: format!("{}if ({condition}) {{", indent(level)),
                                });
                                lines.extend(then_lines);
                                lines.push(PseudoLine {
                                    addr: term,
                                    text: format!("{}}} else {{", indent(level)),
                                });
                                lines.extend(else_lines);
                                lines.push(PseudoLine {
                                    addr: term,
                                    text: format!("{}}}", indent(level)),
                                });
                            }
                        }
                        current = join;
                        continue;
                    }
                    // No reconvergence (both arms terminate): emit the taken arm as an
                    // early-exit `if` and continue with the fallthrough path.
                    //
                    // A target shared by several failure checks must not be inlined at
                    // the first check: doing so consumes the block, and later checks fall
                    // back to a raw `goto` that also *ends the current region*, pushing
                    // the rest of the loop body outside the `while`. Emit a labelled jump
                    // instead and keep following the fallthrough path.
                    let shared_loop_exit = self.loop_stack.last().is_some_and(|(header, _)| {
                        self.loop_blocks
                            .get(header)
                            .is_some_and(|body| body.contains(&taken))
                    });
                    if taken != not_taken
                        && !self.emitted[taken]
                        && shared_loop_exit
                        && self.predecessors[taken].len() > 1
                    {
                        lines.push(PseudoLine {
                            addr: self.term(current),
                            text: format!(
                                "{}if ({condition}) goto loc_{:x};",
                                indent(level),
                                self.blocks[taken].entry.get()
                            ),
                        });
                        current = not_taken;
                        continue;
                    }
                    if !self.emitted[taken] && taken != not_taken {
                        lines.push(PseudoLine {
                            addr: self.term(current),
                            text: format!("{}if ({condition}) {{", indent(level)),
                        });
                        self.emit_linear(lines, taken, level + 1, stop);
                        lines.push(PseudoLine {
                            addr: self.term(current),
                            text: format!("{}}}", indent(level)),
                        });
                        current = not_taken;
                        continue;
                    }
                    if self.emitted[taken] && taken != not_taken {
                        let mut arm_lines = Vec::new();
                        if self.duplicate_leaf(&mut arm_lines, taken, level + 1) {
                            lines.push(PseudoLine {
                                addr: self.term(current),
                                text: format!("{}if ({condition}) {{", indent(level)),
                            });
                            lines.extend(arm_lines);
                            lines.push(PseudoLine {
                                addr: self.term(current),
                                text: format!("{}}}", indent(level)),
                            });
                            current = not_taken;
                            continue;
                        }
                    }
                    self.emit_raw_flow(lines, current, level);
                    return;
                }
                _ => {
                    let Some(next) = self.blocks[current].not_taken else {
                        return;
                    };
                    if next == current {
                        return;
                    }
                    current = next;
                }
            }
        }
    }

    /// A statement-free, single-successor block just outside the loop that rejoins at the
    /// same immediate post-dominator as the chosen exit is another exit trampoline. The
    /// compiler often splits one exit into several; jumping to any of them leaves the
    /// loop just like the header exit does.
    fn alternate_loop_exit(&self, target: usize, loop_header: usize, loop_exit: usize) -> bool {
        // L1 is the register-level golden view; keep its loop layout stable. The typed L2
        // view (what readers and the DecBench exporter consume) gets the extra breaks.
        if self.args.is_none()
            || target == loop_exit
            || self.emitted[target]
            || self.loop_headers.contains(&target)
        {
            return false;
        }
        let outside = self
            .loop_blocks
            .get(&loop_header)
            .is_some_and(|body| !body.contains(&target));
        let empty = self
            .bodies
            .get(target)
            .is_some_and(|body| body.statements.is_empty());
        let one_successor = self
            .successors
            .get(target)
            .is_some_and(|next| next.len() == 1);
        let same_continuation = self
            .ipdom
            .get(loop_exit)
            .copied()
            .flatten()
            .is_some_and(|next| self.ipdom.get(target).copied().flatten() == Some(next));
        outside && empty && one_successor && same_continuation
    }

    fn emit_loop(
        &mut self,
        lines: &mut Vec<PseudoLine>,
        header: usize,
        level: usize,
    ) -> Option<usize> {
        // Loop constructs are emitted without a label, but another path may still jump to
        // the header (an external `goto`, or a duplicate arm). Keep a label in front of the
        // construct so those jumps have a target; the final tidy pass drops it when unused.
        if header != self.entry && !self.labeled[header] {
            lines.push(PseudoLine {
                addr: self.blocks[header].entry,
                text: format!(
                    "{}loc_{:x}:",
                    indent(level),
                    self.blocks[header].entry.get()
                ),
            });
            self.labeled[header] = true;
        }
        let body = self.loop_blocks.get(&header)?.clone();
        if self.blocks[header].condition.is_none() {
            // No condition at the header: try a do-while whose latch tests the condition
            // at the bottom of the body.
            return self.emit_do_while(lines, header, level, &body);
        }
        let condition = self.blocks[header].condition.clone()?;
        let taken = self.blocks[header].taken?;
        let not_taken = self.blocks[header].not_taken?;
        // One successor stays in the loop, the other leaves it; otherwise this is not a
        // structured pre-test loop and the caller falls back to gotos.
        let (inside, exit, condition) = if body.contains(&taken) && !body.contains(&not_taken) {
            (taken, not_taken, condition)
        } else if body.contains(&not_taken) && !body.contains(&taken) {
            (not_taken, taken, negate(&condition))
        } else {
            return self.emit_unstructured_loop(lines, header, level, &body);
        };
        // The header's outside successor is an early exit, not necessarily the loop's
        // continuation: when the body ends at a latch, the loop continues at the latch's
        // fallthrough. That rewrite needs the early exit copied into the branch (the text
        // layer cannot keep a jump into the enclosing body in place), so it is only taken
        // when the copy succeeds; otherwise the old shape is kept.
        let header_exit = exit;
        let mut copied_arm = Vec::new();
        let mut latch: Option<(usize, Vec<PseudoLine>)> = None;
        if let Some(latch_exit) = self.latch_exit(header, &body) {
            let target = self.resolved_target(latch_exit);
            if self.copy_linear_chain(&mut copied_arm, header_exit, level + 2, target) {
                latch = Some((latch_exit, copied_arm));
            }
        }
        let exit = latch.as_ref().map_or(exit, |(latch_exit, _)| *latch_exit);

        // A single-block loop whose header is also the latch is a do-while: emit the
        // statements then test the condition at the bottom.
        if body.len() == 1 {
            self.loop_stack.push((header, exit));
            lines.push(PseudoLine {
                addr: self.term(header),
                text: format!("{}do {{", indent(level)),
            });
            self.emitted[header] = true;
            self.emit_simple(lines, header, level + 1);
            lines.push(PseudoLine {
                addr: self.term(header),
                text: format!("{}}} while ({condition});", indent(level)),
            });
            self.loop_stack.pop();
            return Some(exit);
        }

        // Header statements run once per iteration: keep them inside the loop and
        // break when the condition says to leave.
        self.loop_stack.push((header, exit));
        self.infinite_headers.insert(header);
        lines.push(PseudoLine {
            addr: self.term(header),
            text: format!("{}while (1) {{", indent(level)),
        });
        self.emitted[header] = true;
        self.emit_simple(lines, header, level + 1);
        // `condition` above is the condition that stays in the loop (the fallthrough path
        // after the rewrite), so leaving takes its negation.
        match latch {
            Some((_, arm)) => {
                lines.push(PseudoLine {
                    addr: self.term(header),
                    text: format!("{}if ({}) {{", indent(level + 1), negate(&condition)),
                });
                lines.extend(arm);
                lines.push(PseudoLine {
                    addr: self.term(header),
                    text: format!("{}}}", indent(level + 1)),
                });
            }
            None => lines.push(PseudoLine {
                addr: self.term(header),
                text: format!("{}if ({}) break;", indent(level + 1), negate(&condition)),
            }),
        }

        let mut stop = BTreeSet::new();
        for block in 0..self.blocks.len() {
            if !body.contains(&block) {
                stop.insert(block);
            }
        }
        if inside != header {
            self.emit_linear(lines, inside, level + 1, &stop);
        }
        lines.push(PseudoLine {
            addr: self.term(header),
            text: format!("{}}}", indent(level)),
        });
        // The leftovers are emitted after the loop's closing brace, so they are no longer
        // inside the loop: `continue`/`break` would be invalid C there. Pop the loop before
        // emitting them and let the jump become a labelled `goto`.
        self.loop_stack.pop();
        self.emit_leftovers(lines, &body, level);

        Some(exit)
    }

    /// Exit implied by a conditional latch: the block whose conditional jumps back to the
    /// header and whose fallthrough leaves the body.
    ///
    /// That fallthrough is where the loop really continues; a different external successor
    /// (the header's own early-exit branch) is a jump inside the body, not the construct's
    /// continuation.
    fn latch_exit(&self, header: usize, body: &BTreeSet<usize>) -> Option<usize> {
        for &block in body.iter().rev() {
            let (Some(taken), Some(not_taken)) =
                (self.blocks[block].taken, self.blocks[block].not_taken)
            else {
                continue;
            };
            if taken == header && !body.contains(&not_taken) {
                return Some(not_taken);
            }
            if not_taken == header && !body.contains(&taken) {
                return Some(taken);
            }
        }
        None
    }

    /// Follow `jmp`-only blocks (no statements) to the block control really reaches.
    ///
    /// A latch's fallthrough is often a one-instruction trampoline (`jmp loc_x`): the text
    /// after the loop starts at `loc_x`, so a copied chain has to stop there.
    fn resolved_target(&self, mut block: usize) -> usize {
        for _ in 0..4 {
            let trampoline = self
                .bodies
                .get(block)
                .is_some_and(|body| body.statements.is_empty())
                && matches!(self.blocks[block].flow, Flow::Goto(_));
            let Some(next) = self.blocks[block].goto_target else {
                break;
            };
            if !trampoline || next == block || next >= self.blocks.len() {
                break;
            }
            block = next;
        }
        block
    }

    /// Copy a straight-line chain of blocks to the current position, ending in `break`.
    ///
    /// A loop's alternate exit (the "found" path of a search loop, for example) usually
    /// sits in the middle of the function: naming it with a `goto` forces the enclosing
    /// region out of shape and costs the structured rate (measured 2026-11-07). Copying
    /// its chain into the branch keeps both exits structured — the smallest useful form of
    /// node splitting.
    ///
    /// Only plain fallthrough/goto links are copied, the chain has to reach `target` (the
    /// loop's continuation) within a few blocks, and every block must be private to this
    /// path: one predecessor, not a loop header, not labelled or emitted yet.
    /// Short acyclic chain that leaves the current region and ends at the function's return
    /// (`None` when `start` does not escape that way).
    ///
    /// The chain stops at the return block; the caller emits `return;` itself so the value in
    /// the return register stays the arm's own.
    fn escape_to_return(&self, start: usize) -> Option<Vec<usize>> {
        const MAX_BLOCKS: usize = 4;
        let mut chain = Vec::new();
        let mut current = start;
        loop {
            if chain.len() >= MAX_BLOCKS
                || current >= self.blocks.len()
                || self.emitted[current]
                || self.labeled[current]
                || self.loop_headers.contains(&current)
                || self.blocks[current].has_table
                || self.predecessors[current].len() > 1
            {
                return None;
            }
            match self.blocks[current].flow {
                Flow::Return => return Some(chain),
                Flow::Goto(_) => {
                    let target = self.blocks[current].goto_target?;
                    chain.push(current);
                    if target < self.blocks.len()
                        && matches!(self.blocks[target].flow, Flow::Return)
                    {
                        return Some(chain);
                    }
                    current = target;
                }
                Flow::Fallthrough => {
                    let next = self.blocks[current].not_taken?;
                    chain.push(current);
                    current = next;
                }
                _ => return None,
            }
        }
    }

    /// Emit an escape chain and its `return;`.
    fn emit_escape_chain(&mut self, lines: &mut Vec<PseudoLine>, chain: &[usize], level: usize) {
        for block in chain {
            self.emitted[*block] = true;
            self.emit_simple(lines, *block, level);
        }
        lines.push(PseudoLine {
            addr: chain
                .first()
                .map(|block| self.blocks[*block].entry)
                .unwrap_or_default(),
            text: format!("{}return;", indent(level)),
        });
    }

    fn copy_linear_chain(
        &mut self,
        lines: &mut Vec<PseudoLine>,
        start: usize,
        level: usize,
        target: usize,
    ) -> bool {
        const MAX_BLOCKS: usize = 8;
        let mut chain = Vec::new();
        let mut current = start;
        while current != target {
            if chain.len() >= MAX_BLOCKS
                || current >= self.blocks.len()
                || self.emitted[current]
                || self.labeled[current]
                || self.loop_headers.contains(&current)
                || self.blocks[current].has_table
                || self.predecessors[current].len() > 1
            {
                return false;
            }
            chain.push(current);
            current = match self.blocks[current].flow {
                Flow::Fallthrough => match self.blocks[current].not_taken {
                    Some(next) => next,
                    None => return false,
                },
                Flow::Goto(_) => match self.blocks[current].goto_target {
                    Some(next) => next,
                    None => return false,
                },
                _ => return false,
            };
        }
        if chain.is_empty() {
            // The early exit already *is* the continuation: `break` says it better.
            return false;
        }
        for &block in &chain {
            self.emitted[block] = true;
            self.emit_simple(lines, block, level);
        }
        lines.push(PseudoLine {
            addr: self.term(start),
            text: format!("{}break;", indent(level)),
        });
        true
    }

    /// The header condition does not split into "stay in loop" vs "leave loop" (e.g. a
    /// short-circuit guard at the top of the body). Emit `while (1) { <header structured>
    /// ... }` and let break/continue carry the exits.
    fn emit_unstructured_loop(
        &mut self,
        lines: &mut Vec<PseudoLine>,
        header: usize,
        level: usize,
        body: &BTreeSet<usize>,
    ) -> Option<usize> {
        if self.emitted[header] || self.fallback_headers.contains(&header) {
            return None;
        }
        let mut exit = None;
        for &block in body {
            for &next in &self.successors[block] {
                if !body.contains(&next) {
                    exit = Some(next);
                    break;
                }
            }
            if exit.is_some() {
                break;
            }
        }
        let exit = exit?;
        let mut stop = BTreeSet::new();
        for block in 0..self.blocks.len() {
            if !body.contains(&block) {
                stop.insert(block);
            }
        }
        lines.push(PseudoLine {
            addr: self.term(header),
            text: format!("{}while (1) {{", indent(level)),
        });
        self.loop_stack.push((header, exit));
        self.infinite_headers.insert(header);
        self.fallback_headers.insert(header);
        self.emit_linear(lines, header, level + 1, &stop);
        self.fallback_headers.remove(&header);
        self.loop_stack.pop();
        lines.push(PseudoLine {
            addr: self.term(header),
            text: format!("{}}}", indent(level)),
        });
        self.emit_leftovers(lines, body, level + 1);

        Some(exit)
    }

    /// Emit `do { ... } while (cond);` when the header has no condition and a latch block
    /// inside the body branches back to the header (or leaves the loop).
    fn emit_do_while(
        &mut self,
        lines: &mut Vec<PseudoLine>,
        header: usize,
        level: usize,
        body: &BTreeSet<usize>,
    ) -> Option<usize> {
        let mut latch = None;
        for &block in body {
            if block == header {
                continue;
            }
            let Some(condition) = self.blocks[block].condition.clone() else {
                continue;
            };
            let (Some(taken), Some(not_taken)) =
                (self.blocks[block].taken, self.blocks[block].not_taken)
            else {
                continue;
            };
            let (exit, continue_condition) = if taken == header && !body.contains(&not_taken) {
                (not_taken, condition)
            } else if not_taken == header && !body.contains(&taken) {
                (taken, negate(&condition))
            } else {
                continue;
            };
            latch = Some((block, exit, continue_condition));
            break;
        }
        let (latch, exit, continue_condition) = latch?;

        let mut stop = BTreeSet::new();
        for block in 0..self.blocks.len() {
            if !body.contains(&block) {
                stop.insert(block);
            }
        }
        let mut body_stop = stop.clone();
        body_stop.insert(latch);

        lines.push(PseudoLine {
            addr: self.term(header),
            text: format!("{}do {{", indent(level)),
        });
        self.emitted[header] = true;
        self.loop_stack.push((header, exit));
        self.emit_simple(lines, header, level + 1);
        // Follow the header's flow into the body (stop before the latch).
        if let Some(next) = self.blocks[header].not_taken
            && next != latch
        {
            self.emit_linear(lines, next, level + 1, &body_stop);
        } else if let Some(target) = self.blocks[header].goto_target
            && target != latch
        {
            self.emit_linear(lines, target, level + 1, &body_stop);
        }
        if !self.emitted[latch] {
            self.emitted[latch] = true;
            self.emit_simple(lines, latch, level + 1);
        }
        lines.push(PseudoLine {
            addr: self.term(latch),
            text: format!("{}}} while ({continue_condition});", indent(level)),
        });
        // Any body blocks that were not reached linearly stay as labelled leftovers. They
        // are outside the loop now, so a jump back to the header must be a `goto`, not
        // `continue`/`break`.
        self.loop_stack.pop();
        self.emit_leftovers(lines, body, level + 1);

        Some(exit)
    }

    fn emit_switch(
        &mut self,
        lines: &mut Vec<PseudoLine>,
        block: usize,
        level: usize,
        block_statements: usize,
    ) {
        let targets = self.blocks[block].table_targets.clone();
        if targets.is_empty() {
            self.emit_raw_flow(lines, block, level);
            return;
        }
        // The block's statements are the compiler's dispatch (bounds-scaled table load and
        // indirect jump); `switch` already says what they do. Drop them only when the range
        // holds nothing but register arithmetic and that jump, so a call or store that
        // happens to share the block is never hidden.
        if is_dispatch_only(&lines[block_statements..]) {
            lines.truncate(block_statements);
        }
        let term = self.term(block);
        // Prefer a traced selector: map argument registers back to `argN` when intact.
        let selector = self.blocks[block]
            .table_selector
            .map(|view| {
                if let Some(args) = self.args.as_ref()
                    && let Some(name) = args.name_for(view.base)
                {
                    return name.to_owned();
                }
                view.name().to_owned()
            })
            .unwrap_or_else(|| "index".to_owned());
        lines.push(PseudoLine {
            addr: term,
            text: format!(
                "{}/* jump table: {} targets, selector={selector} */",
                indent(level),
                targets.len()
            ),
        });
        lines.push(PseudoLine {
            addr: term,
            text: format!("{}switch ({selector}) {{", indent(level)),
        });
        let join = self.ipdom[block];
        if self.switch_inline_safe(&targets, join) {
            let mut previous = None;
            for (case, &target) in targets.iter().enumerate() {
                if previous == Some(target) {
                    lines.push(PseudoLine {
                        addr: term,
                        text: format!("{}case {case}:", indent(level + 1)),
                    });
                    continue;
                }
                previous = Some(target);
                lines.push(PseudoLine {
                    addr: self.term(target),
                    text: format!("{}case {case}: {{", indent(level + 1)),
                });
                self.emitted[target] = true;
                self.emit_simple(lines, target, level + 2);
                match &self.blocks[target].flow {
                    Flow::Return => lines.push(PseudoLine {
                        addr: self.term(target),
                        text: format!("{}return;", indent(level + 2)),
                    }),
                    Flow::Goto(_) => lines.push(PseudoLine {
                        addr: self.term(target),
                        text: format!("{}break;", indent(level + 2)),
                    }),
                    _ => {}
                }
                lines.push(PseudoLine {
                    addr: self.term(target),
                    text: format!("{}}}", indent(level + 1)),
                });
            }
            lines.push(PseudoLine {
                addr: term,
                text: format!("{}}}", indent(level)),
            });
            return;
        }
        for (case, target) in targets.iter().enumerate() {
            lines.push(PseudoLine {
                addr: self.term(*target),
                text: format!(
                    "{}case {case}: goto loc_{:x};",
                    indent(level + 1),
                    self.blocks[*target].entry.get()
                ),
            });
        }
        lines.push(PseudoLine {
            addr: term,
            text: format!("{}}}", indent(level)),
        });
        // Case bodies are emitted as labelled regions by the unvisited-block pass.
    }

    /// Inline a jump table only when every target is a distinct, already-unemitted leaf
    /// that returns or jumps to the switch join; otherwise keep the label/goto form.
    fn switch_inline_safe(&self, targets: &[usize], join: Option<usize>) -> bool {
        let mut seen = BTreeSet::new();
        let mut previous = None;
        for &target in targets {
            if let Some(previous) = previous {
                if previous == target {
                    continue;
                }
                if seen.contains(&target) {
                    return false; // non-adjacent duplicate case target
                }
            }
            previous = Some(target);
            if !seen.insert(target) {
                continue;
            }
            if self.emitted[target] {
                return false;
            }
            match &self.blocks[target].flow {
                Flow::Return => {}
                Flow::Goto(goto) if join.is_some_and(|index| self.blocks[index].entry == *goto) => {
                }
                _ => return false,
            }
        }
        true
    }

    /// Re-emit an already-emitted straight-line chain that ends in `return`/tail call
    /// instead of emitting a `goto` to it. The chain is duplicated only inside the one
    /// branch that reaches it, so extra copies never both execute; this removes most
    /// shared-epilogue and shared-tail `goto`s.
    fn duplicate_leaf(&mut self, lines: &mut Vec<PseudoLine>, block: usize, level: usize) -> bool {
        let mut chain: Vec<usize> = Vec::new();
        let mut seen: BTreeSet<usize> = BTreeSet::new();
        let mut current = block;
        let mut budget = 24usize;
        while budget > 0 {
            if current >= self.blocks.len() || !seen.insert(current) {
                return false;
            }
            if self.blocks[current].has_table || self.loop_headers.contains(&current) {
                return false;
            }
            chain.push(current);
            budget -= 1;
            match self.blocks[current].flow {
                Flow::Return => break,
                Flow::Goto(_) if self.blocks[current].goto_target.is_none() => break,
                Flow::Goto(_) => {
                    let Some(target) = self.blocks[current].goto_target else {
                        return false;
                    };
                    current = target;
                }
                Flow::Fallthrough => {
                    let Some(next) = self.blocks[current].not_taken else {
                        // No successor: the block ends in padding/an external tail call.
                        break;
                    };
                    if next == current {
                        return false;
                    }
                    current = next;
                }
                Flow::CondGoto { .. } => return false,
            }
        }
        if budget == 0 {
            return false;
        }
        let Some(&last) = chain.last() else {
            return false;
        };
        let ends_leaf = matches!(self.blocks[last].flow, Flow::Return)
            || (self.blocks[last].goto_target.is_none()
                && matches!(self.blocks[last].flow, Flow::Goto(_)))
            // A block ending in `int3`/an external tail call can have no successor without
            // being a `Flow::Return`; it still terminates this duplicated leaf.
            || self.successors[last].is_empty();
        if !ends_leaf {
            return false;
        }
        let statements: usize = chain
            .iter()
            .map(|index| self.bodies[*index].statements.len())
            .sum();
        if statements > 24 {
            return false;
        }
        for &index in &chain {
            self.emit_simple(lines, index, level);
        }
        if matches!(self.blocks[last].flow, Flow::Return) || self.successors[last].is_empty() {
            lines.push(PseudoLine {
                addr: self.term(last),
                text: format!("{}return;", indent(level)),
            });
        } else {
            self.emit_raw_flow(lines, last, level);
        }
        true
    }

    /// Copy a short shared tail that ends in `return` to the current jump site.
    ///
    /// A cold path often computes its result and jumps back into the function's shared
    /// epilogue (`xor eax, eax` + register pops + `ret`). Emitting that as `goto loc_…`
    /// after the main `return;` leaves the reader with a jump across a return; copying the
    /// (short, side-effect-free) tail keeps the path readable and drops the label. Only
    /// tails that already sit earlier in the listing are copied (the definition is what we
    /// copy from), only straight-line links are followed, and the tail must end in
    /// `return` — a tail that rejoins live code would duplicate work instead of closing a
    /// path.
    fn copy_return_tail(&self, lines: &mut Vec<PseudoLine>, target: usize, level: usize) -> bool {
        const MAX_BLOCKS: usize = 4;
        const MAX_STATEMENTS: usize = 16;
        let mut chain = Vec::new();
        let mut current = target;
        let mut statements = 0usize;
        loop {
            if chain.len() >= MAX_BLOCKS
                || current >= self.blocks.len()
                || !self.emitted[current]
                || self.blocks[current].has_table
                || self.loop_headers.contains(&current)
            {
                return false;
            }
            chain.push(current);
            statements += self.bodies[current].statements.len();
            if statements > MAX_STATEMENTS {
                return false;
            }
            match self.blocks[current].flow {
                Flow::Fallthrough => match self.blocks[current].not_taken {
                    Some(next) => current = next,
                    None => return false,
                },
                Flow::Goto(_) => match self.blocks[current].goto_target {
                    Some(next) => current = next,
                    None => return false,
                },
                Flow::Return => break,
                _ => return false,
            }
        }
        for &block in &chain {
            self.emit_simple(lines, block, level);
        }
        let last = *chain.last().expect("chain is never empty");
        lines.push(PseudoLine {
            addr: self.term(last),
            text: format!("{}return;", indent(level)),
        });
        true
    }

    fn emit_simple(&self, lines: &mut Vec<PseudoLine>, block: usize, level: usize) {
        for statement in &self.bodies[block].statements {
            if self.hidden.contains(&statement.addr.get()) {
                continue;
            }
            lines.push(PseudoLine {
                addr: statement.addr,
                text: format!("{}{}", indent(level), statement.text),
            });
        }
    }

    /// Emit the blocks of `body` that no structured construct consumed, in address order,
    /// each behind its own label. The lookahead keeps each block fallthrough edge honest when the
    /// address order does not match the CFG's fallthrough successor.
    fn emit_leftovers(
        &mut self,
        lines: &mut Vec<PseudoLine>,
        body: &BTreeSet<usize>,
        level: usize,
    ) {
        // Only the blocks this listing will actually print: `next` has to be the block that
        // really follows, otherwise a fallthrough looks implicit but lands nowhere.
        let order: Vec<usize> = body
            .iter()
            .copied()
            .filter(|block| !self.emitted[*block])
            .collect();
        for (position, &block) in order.iter().enumerate() {
            self.emitted[block] = true;
            lines.push(PseudoLine {
                addr: self.blocks[block].entry,
                text: format!("{}loc_{:x}:", indent(level), self.blocks[block].entry.get()),
            });
            self.emit_simple(lines, block, level);
            let next = order.get(position + 1).copied();
            self.emit_raw_flow_next(lines, block, level, next);
        }
    }
    /// Emit a block's own flow as raw jumps. `next` is the block that will be emitted right
    /// after this one, when the caller knows it: a conditional's fallthrough edge only reads
    /// as "fall through" when the next emitted block really is its `not_taken` successor, so
    /// a reordered (address-ordered) listing has to spell that edge out as a jump.
    fn emit_raw_flow_next(
        &mut self,
        lines: &mut Vec<PseudoLine>,
        block: usize,
        level: usize,
        next: Option<usize>,
    ) {
        let falls_through = matches!(
            self.blocks[block].flow,
            Flow::CondGoto { .. } | Flow::Fallthrough
        );
        self.emit_raw_flow(lines, block, level);
        if !falls_through {
            return;
        }
        let Some(not_taken) = self.blocks[block].not_taken else {
            return;
        };
        // The block right after this one in the listing: its fallthrough is implicit only
        // when that really is its successor.
        if next == Some(not_taken) {
            return;
        }
        if not_taken == block || self.blocks[not_taken].entry.get() >= self.end.get() {
            return;
        }
        if self.emitted[not_taken] {
            // Emitted before this block, so falling further down the listing does not reach
            // it. It keeps its own placement: only a labelled jump can name it, and a block
            // reached from another path as well already carries that label.
            if !self.labeled[not_taken] {
                return;
            }
        } else {
            // It is printed later; force the label so the jump can name it.
            self.forced_labels[not_taken] = true;
        }
        lines.push(PseudoLine {
            addr: self.term(block),
            text: format!(
                "{}goto loc_{:x};",
                indent(level),
                self.blocks[not_taken].entry.get()
            ),
        });
    }

    fn emit_raw_flow(&mut self, lines: &mut Vec<PseudoLine>, block: usize, level: usize) {
        let term = self.term(block);
        let flow = self.blocks[block].flow;
        match flow {
            Flow::Return => lines.push(PseudoLine {
                addr: term,
                text: format!("{}return;", indent(level)),
            }),
            Flow::Goto(target) => {
                if target.get() >= self.end.get() {
                    lines.push(PseudoLine {
                        addr: term,
                        text: format!("{}return sub_{:x}();", indent(level), target.get()),
                    });
                } else if self.blocks[block].goto_target.is_some() {
                    // Labelled leftovers are emitted while a loop is still active; keep
                    // its back edge as `continue` and its exit as `break`.
                    if let Some(&(header, exit)) = self.loop_stack.last() {
                        if Some(header) == self.blocks[block].goto_target {
                            lines.push(PseudoLine {
                                addr: term,
                                text: format!("{}continue;", indent(level)),
                            });
                            return;
                        }
                        if Some(exit) == self.blocks[block].goto_target {
                            lines.push(PseudoLine {
                                addr: term,
                                text: format!("{}break;", indent(level)),
                            });
                            return;
                        }
                    }
                    if let Some(next) = self.blocks[block].goto_target
                        && self.blocks[next].entry < self.blocks[block].entry
                    {
                        let mut copied = Vec::new();
                        if self.copy_return_tail(&mut copied, next, level) {
                            lines.extend(copied);
                            return;
                        }
                    }
                    lines.push(PseudoLine {
                        addr: term,
                        text: format!("{}goto loc_{:x};", indent(level), target.get()),
                    });
                } else {
                    lines.push(PseudoLine {
                        addr: term,
                        text: format!("{}return sub_{:x}();", indent(level), target.get()),
                    });
                }
            }
            Flow::CondGoto { target, .. } => {
                let condition = self.blocks[block]
                    .condition
                    .clone()
                    .unwrap_or_else(|| "/* cond */".to_owned());
                if target.get() >= self.end.get() {
                    lines.push(PseudoLine {
                        addr: term,
                        text: format!(
                            "{}if ({condition}) return sub_{:x}();",
                            indent(level),
                            target.get()
                        ),
                    });
                    return;
                }
                if let Some(&(header, exit)) = self.loop_stack.last() {
                    if Some(header) == self.blocks[block].taken {
                        lines.push(PseudoLine {
                            addr: term,
                            text: format!("{}if ({condition}) continue;", indent(level)),
                        });
                        return;
                    }
                    if Some(header) == self.blocks[block].not_taken {
                        lines.push(PseudoLine {
                            addr: term,
                            text: format!("{}if ({}) continue;", indent(level), negate(&condition)),
                        });
                        return;
                    }
                    if Some(exit) == self.blocks[block].taken {
                        lines.push(PseudoLine {
                            addr: term,
                            text: format!("{}if ({condition}) break;", indent(level)),
                        });
                        return;
                    }
                    if Some(exit) == self.blocks[block].not_taken {
                        lines.push(PseudoLine {
                            addr: term,
                            text: format!("{}if ({}) break;", indent(level), negate(&condition)),
                        });
                        return;
                    }
                }
                if let Some(next) = self.blocks[block].taken
                    && self.blocks[next].entry < self.blocks[block].entry
                {
                    let mut copied = Vec::new();
                    if self.copy_return_tail(&mut copied, next, level + 1) {
                        lines.push(PseudoLine {
                            addr: term,
                            text: format!("{}if ({condition}) {{", indent(level)),
                        });
                        lines.extend(copied);
                        lines.push(PseudoLine {
                            addr: term,
                            text: format!("{}}}", indent(level)),
                        });
                        return;
                    }
                }
                lines.push(PseudoLine {
                    addr: term,
                    text: format!(
                        "{}if ({condition}) goto loc_{:x};",
                        indent(level),
                        target.get()
                    ),
                });
            }
            _ => {}
        }
    }
}

/// Top-level loops that contain a nested loop whose body jumps out of the top loop. Such a
/// loop cannot be expressed with `while`/`break` alone, so its body is emitted as labelled
/// blocks (the rest of the function still structures normally).
fn flat_loop_headers_of(
    loops: &BTreeMap<usize, BTreeSet<usize>>,
    successors: &[Vec<usize>],
) -> BTreeSet<usize> {
    let mut headers = BTreeSet::new();
    for (header, body) in loops {
        let top_level = !loops.iter().any(|(other, outer)| {
            other != header && outer.len() > body.len() && outer.contains(header)
        });
        if !top_level {
            continue;
        }
        let leaves = loops.iter().any(|(inner, inner_body)| {
            inner != header
                && body.contains(inner)
                && inner_body.len() < body.len()
                && inner_body.iter().any(|block| {
                    successors
                        .get(*block)
                        .is_some_and(|nexts| nexts.iter().any(|next| !body.contains(next)))
                })
        });
        if leaves {
            headers.insert(*header);
        }
    }
    headers
}

/// For a block that starts with a conditional branch, the pure flag-setting instruction of
/// its unique predecessor that ends with a conditional branch. A branch does not modify the
/// flags, so the second test compares the same operands; re-lifting `cmp`/`test`/`bt` there
/// expresses the condition in the new block's own arena.
fn block_flag_sources(session: &dyn SessionView, cfg: &Cfg) -> Result<Vec<Option<Address>>> {
    use iced_x86::Mnemonic as M;
    let mut predecessors: Vec<Vec<usize>> = vec![Vec::new(); cfg.blocks.len()];
    for (index, block) in cfg.blocks.iter().enumerate() {
        for &(target, _) in &block.edges {
            if target < cfg.blocks.len() {
                predecessors[target].push(index);
            }
        }
    }
    let mut sources = vec![None; cfg.blocks.len()];
    for (index, block) in cfg.blocks.iter().enumerate() {
        let Some(first) = session.insn_at(block.start)? else {
            continue;
        };
        if first.flow() != recraft_decode::FlowKind::ConditionalBranch {
            continue;
        }
        let Some(&predecessor) = predecessors[index].first() else {
            continue;
        };
        if predecessors[index].len() != 1 {
            continue;
        }
        // Walk the predecessor: the last flag definition must be a pure comparison, with
        // nothing else touching the flags after it.
        let mut addr = cfg.blocks[predecessor].start;
        let mut last: Option<Address> = None;
        let mut clobbered = false;
        while addr < cfg.blocks[predecessor].end {
            let Some(insn) = session.insn_at(addr)? else {
                break;
            };
            let next = insn.next_addr();
            if next <= addr {
                break;
            }
            match insn.mnemonic() {
                M::Cmp | M::Test | M::Bt => {
                    last = Some(addr);
                    clobbered = false;
                }
                M::Add
                | M::Sub
                | M::And
                | M::Or
                | M::Xor
                | M::Neg
                | M::Inc
                | M::Dec
                | M::Shl
                | M::Shr
                | M::Sar
                | M::Rol
                | M::Ror
                | M::Imul
                | M::Mul
                | M::Div
                | M::Idiv => {
                    clobbered = true;
                }
                _ => {}
            }
            addr = next;
        }
        if !clobbered {
            sources[index] = last;
        }
    }
    Ok(sources)
}

/// `rsp` displacement at each block entry, plus the depth of the frame bottom.
///
/// Propagation stops at a block whose stack-pointer updates are not constant steps, and a
/// block reached with two different displacements is left unknown (an alloca or a dynamic
/// stack adjustment); such blocks keep the unnormalised names.
fn entry_stack_deltas(cfg: &Cfg, bodies: &[BlockLift]) -> (Vec<Option<i64>>, i64) {
    let count = cfg.blocks.len();
    let mut entry: Vec<Option<i64>> = vec![None; count];
    let mut conflict = vec![false; count];
    if count > 0 {
        entry[0] = Some(0);
    }
    let mut changed = true;
    while changed {
        changed = false;
        for (index, block) in cfg.blocks.iter().enumerate() {
            let (Some(start), Some(net)) = (entry[index], bodies[index].stack_net) else {
                continue;
            };
            let next = start + net;
            for &(target, _) in &block.edges {
                if target >= count || conflict[target] {
                    continue;
                }
                match entry[target] {
                    None => {
                        entry[target] = Some(next);
                        changed = true;
                    }
                    Some(existing) if existing != next => {
                        conflict[target] = true;
                        changed = true;
                    }
                    _ => {}
                }
            }
        }
    }
    for (index, conflicted) in conflict.iter().enumerate() {
        if *conflicted {
            entry[index] = None;
        }
    }
    let frame_base = cfg
        .blocks
        .iter()
        .enumerate()
        .filter_map(|(index, _)| Some(entry[index]? + bodies[index].stack_min?))
        .min()
        .unwrap_or(0);
    (entry, frame_base)
}

/// Instruction addresses of matched `push`/`pop` pairs. The value a push stores is read
/// only by the matching pop, so both lines are compiler bookkeeping rather than source
/// logic. Pairs are matched per register in LIFO order (the first push is read by the last
/// pop) and only when the counts agree, so an unbalanced use (e.g. `push` as a stack
/// argument) keeps every line visible.
fn hidden_push_pop_pairs<'a>(
    blocks: impl Iterator<Item = (Address, &'a BlockLift)>,
    end: Address,
) -> BTreeSet<u64> {
    let mut pushes: BTreeMap<Reg, Vec<u64>> = BTreeMap::new();
    let mut pops: BTreeMap<Reg, Vec<u64>> = BTreeMap::new();
    for (start, body) in blocks {
        // A tail jump can pull the next function's blocks into the CFG; its `pop`s must not
        // pair with this function's `push`es.
        if start >= end {
            continue;
        }
        for &(addr, reg) in &body.pushes {
            pushes.entry(reg).or_default().push(addr);
        }
        for &(addr, reg) in &body.pops {
            pops.entry(reg).or_default().push(addr);
        }
    }
    let mut hidden = BTreeSet::new();
    for (reg, saved) in &pushes {
        let Some(restored) = pops.get(reg) else {
            continue;
        };
        if saved.is_empty() || saved.len() != restored.len() {
            continue;
        }
        for (push, pop) in saved.iter().zip(restored.iter().rev()) {
            hidden.insert(*push);
            hidden.insert(*pop);
        }
    }
    hidden
}

fn is_callee_saved(reg: &str) -> bool {
    matches!(
        reg,
        "rbx" | "rbp" | "rsi" | "rdi" | "r12" | "r13" | "r14" | "r15"
    )
}

/// Hide the stack-protector bookkeeping GCC and Clang emit around a function.
///
/// The guard is saved once at entry (`__asm("mov rax, fs:[0x28]")`, `<slot> = rax;`) and
/// checked before every return (`<reg> = <slot>;`, `__asm("sub <reg>, fs:[0x28]")`,
/// `__asm("if (jne …) goto …")`). The check only calls `__stack_chk_fail` on a corrupted
/// frame, so it is compiler bookkeeping like the epilogue restores: dropping it leaves the
/// function's own logic readable and lets the return value fold again. The rewrite only runs
/// when every mention of `<slot>` is part of that idiom, so a slot the code itself reads keeps
/// the check.
fn hide_stack_guard(lines: &mut Vec<PseudoLine>) {
    let entry = lines.windows(2).enumerate().find_map(|(index, pair)| {
        let asm = pair[0].text.trim();
        let reg = asm
            .strip_prefix("__asm(\"mov ")
            .and_then(|rest| rest.strip_suffix(", fs:[0x28]\");"))?;
        let saved = pair[1].text.trim().strip_suffix(';')?;
        let slot = saved.strip_suffix(reg)?.strip_suffix(" = ")?;
        (slot.starts_with("var_")).then_some((index, slot.to_owned(), reg.to_owned()))
    });
    let Some((entry_index, slot, saved_reg)) = entry else {
        return;
    };
    // Each check is exactly three lines: reload the guard, subtract it, branch on the flags.
    let mut checks: Vec<usize> = Vec::new();
    for index in 1..lines.len().saturating_sub(1) {
        let asm = lines[index].text.trim();
        let Some(reg) = asm
            .strip_prefix("__asm(\"sub ")
            .and_then(|rest| rest.strip_suffix(", fs:[0x28]\");"))
        else {
            continue;
        };
        let reload = lines[index - 1].text.trim();
        let branch = lines[index + 1].text.trim();
        if reload == format!("{reg} = {slot};") && branch.starts_with("__asm(\"if (jne") {
            checks.push(index);
        }
    }
    if checks.is_empty() {
        return;
    }
    // The slot must belong to the guard alone: the entry save and the reloads above.
    let reloads: Vec<&str> = checks
        .iter()
        .map(|index| lines[index - 1].text.trim())
        .collect();
    let shared = lines.iter().any(|line| {
        let text = line.text.trim();
        mentions_token(text, &slot)
            && text != format!("{slot} = {saved_reg};")
            && !reloads.contains(&text)
    });
    if shared {
        return;
    }
    for index in checks.into_iter().rev() {
        lines.remove(index + 1);
        lines.remove(index);
        lines.remove(index - 1);
    }
    lines.remove(entry_index + 1);
    lines.remove(entry_index);
}

/// Whether `text` mentions `token` as a whole word.
fn mentions_token(text: &str, token: &str) -> bool {
    text.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .any(|word| word == token)
}

/// Drop callee-saved restores that lead directly to a `return`. `rsi = var_50; return;`
/// only restores the caller's register; it does not contribute to the pseudo-code result
/// (the return value is in `rax`) and hides the fact that `rsi` still held an argument.
fn is_epilogue_restore(text: &str) -> bool {
    let Some((lhs, rhs)) = plain_assignment(text) else {
        return false;
    };
    if !is_callee_saved(lhs) || contains_call(rhs) {
        return false;
    }
    // A callee-saved assignment immediately before `return` cannot affect the returned
    // value (which is in rax) or any later statement; it only restores the caller's
    // register, so any side-effect-free expression qualifies.
    true
}

fn hide_epilogue_restores(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index < lines.len() {
        if !is_epilogue_restore(lines[index].text.trim()) {
            index += 1;
            continue;
        }
        let mut cursor = index + 1;
        let mut terminates = false;
        while cursor < lines.len() {
            let next = lines[cursor].text.trim();
            if next.is_empty() {
                cursor += 1;
                continue;
            }
            if next == "return;" {
                terminates = true;
                break;
            }
            if !is_epilogue_restore(next) {
                break;
            }
            cursor += 1;
        }
        if terminates {
            lines.remove(index);
        } else {
            index += 1;
        }
    }
}

/// Fold the value left in the return register into the `return` statement:
/// `eax = f(); return;` becomes `return f();`, `eax += x; return;` becomes
/// `return (eax + x);`, and a bare `return;` in a value-returning function at least reads
/// `return eax;`. The compiler leaves the result in `eax`/`rax`, so the folded form states
/// what the source returned rather than naming a scratch register after the fact.
///
/// Only a statement directly above the `return` at the same brace depth is folded: there
/// the value is computed unconditionally on the path that returns. Other paths keep their
/// bare `return;` unless the return register is written somewhere in the function, so a
/// `void`-looking tail never invents a value.
fn fold_return_values(lines: &mut Vec<PseudoLine>, ret: ReturnKind) {
    let register = match ret {
        ReturnKind::Void => return,
        ReturnKind::Int32 => "eax",
        ReturnKind::Int64
        | ReturnKind::SizeT
        | ReturnKind::CharPtr
        | ReturnKind::WCharPtr
        | ReturnKind::Int32Ptr
        | ReturnKind::Int64Ptr
        | ReturnKind::VoidPtr
        | ReturnKind::FilePtr => "rax",
        // A float result stays in `xmm0`; there is no variable to fold it into, so the
        // statement keeps reading `return;`.
        ReturnKind::F32 | ReturnKind::F64 => return,
    };
    // A value-returning function may compute only into the 32-bit half; both spellings
    // name the same machine register.
    let is_return_register = |name: &str| name == "eax" || name == "rax";
    let writes_return_register = lines.iter().any(|line| {
        let text = line.text.trim();
        plain_assignment(text).is_some_and(|(lhs, _)| is_return_register(lhs))
            || parse_compound(text).is_some_and(|(lhs, _, _)| is_return_register(lhs))
    });
    // (return line, statement to remove, replacement), applied bottom-up so removing a
    // statement does not shift a return that was already handled.
    let mut folds: Vec<(usize, Option<usize>, String)> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if line.text.trim() != "return;" {
            continue;
        }
        let spaces = leading_spaces(&line.text);
        let replacement = index.checked_sub(1).and_then(|previous| {
            let statement = lines[previous].text.trim();
            // The value is only certain when the assignment is the immediately preceding
            // statement of the same block: a closing brace or a label starts another path.
            let same_block = leading_spaces(&lines[previous].text) == spaces
                && !statement.starts_with('}')
                && !statement.starts_with("loc_")
                && statement.ends_with(';');
            if !same_block {
                return None;
            }
            if let Some((lhs, rhs)) = plain_assignment(statement) {
                return is_return_register(lhs).then(|| (previous, format!("return {rhs};")));
            }
            if let Some((lhs, op, value)) = parse_compound(statement) {
                return is_return_register(lhs)
                    .then(|| (previous, format!("return ({lhs} {op} {value});")));
            }
            // A call as the last statement leaves its result in the return register. An
            // intrinsic is not a call: `return __asm("...");` is not valid C and the
            // instruction does not produce a value.
            (statement.ends_with(");")
                && !statement.starts_with("__asm(")
                && contains_call(statement)
                && !statement.contains(" = "))
            .then(|| (previous, format!("return {statement}")))
        });
        let replacement = match replacement {
            Some((previous, text)) => (Some(previous), text),
            None if writes_return_register => (None, format!("return {register};")),
            None => continue,
        };
        folds.push((
            index,
            replacement.0,
            format!("{}{}", " ".repeat(spaces), replacement.1),
        ));
    }
    for (index, previous, text) in folds.into_iter().rev() {
        lines[index].text = text;
        if let Some(previous) = previous {
            lines.remove(previous);
        }
    }
}

/// AArch64 version of [`fold_return_values`]: the result lives in `x0`/`w0`, not
/// `rax`/`eax`. The rest of the fold is identical: a value assigned immediately before
/// `return;` becomes `return value;`, and a value-returning function with no direct
/// predecessor keeps `return x0;`.
fn fold_return_values_aarch64(lines: &mut Vec<PseudoLine>, ret: ReturnKind) {
    let register = match ret {
        ReturnKind::Void | ReturnKind::F32 | ReturnKind::F64 => return,
        ReturnKind::Int32 => "w0",
        _ => "x0",
    };
    let is_return_register = |name: &str| name == "x0" || name == "w0";
    let writes_return_register = lines.iter().any(|line| {
        let text = line.text.trim();
        plain_assignment(text).is_some_and(|(lhs, _)| is_return_register(lhs))
            || parse_compound(text).is_some_and(|(lhs, _, _)| is_return_register(lhs))
    });
    let mut folds: Vec<(usize, Option<usize>, String)> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if line.text.trim() != "return;" {
            continue;
        }
        let spaces = leading_spaces(&line.text);
        let replacement = index.checked_sub(1).and_then(|previous| {
            let statement = lines[previous].text.trim();
            let same_block = leading_spaces(&lines[previous].text) == spaces
                && !statement.starts_with('}')
                && !statement.starts_with("loc_")
                && statement.ends_with(';');
            if !same_block {
                return None;
            }
            if let Some((lhs, rhs)) = plain_assignment(statement) {
                return is_return_register(lhs).then(|| (previous, format!("return {rhs};")));
            }
            if let Some((lhs, op, value)) = parse_compound(statement) {
                return is_return_register(lhs)
                    .then(|| (previous, format!("return ({lhs} {op} {value});")));
            }
            (statement.ends_with(");")
                && !statement.starts_with("__asm(")
                && contains_call(statement)
                && !statement.contains(" = "))
            .then(|| (previous, format!("return {statement}")))
        });
        let replacement = match replacement {
            Some((previous, text)) => (Some(previous), text),
            None if writes_return_register => (None, format!("return {register};")),
            None => continue,
        };
        folds.push((
            index,
            replacement.0,
            format!("{}{}", " ".repeat(spaces), replacement.1),
        ));
    }
    for (index, previous, text) in folds.into_iter().rev() {
        lines[index].text = text;
        if let Some(previous) = previous {
            lines.remove(previous);
        }
    }
}

/// Last-resort repair for a `goto` whose target block was emitted without a label: insert
/// the label in front of the first statement carrying that address. Emitted lines keep the
/// instruction address, so the jump lands at the right place even when the structurer
/// forgot to label a single-predecessor block (seen on Go and kernel32 samples).
fn materialize_missing_labels(lines: &mut Vec<PseudoLine>) {
    // A jump back to the entry address must label the first statement, not the header comment
    // above the function (the header shares the entry address).
    let body_start = lines
        .iter()
        .position(|line| {
            let text = line.text.trim_end();
            text.ends_with('{') && !text.trim_start().starts_with("//")
        })
        .map(|index| index + 1)
        .unwrap_or(0);
    for _ in 0..64 {
        let labels: BTreeSet<u64> = lines
            .iter()
            .filter_map(|line| {
                let text = line.text.trim();
                text.strip_suffix(':')
                    .and_then(|label| label.strip_prefix("loc_"))
                    .and_then(|hex| u64::from_str_radix(hex, 16).ok())
            })
            .collect();
        let missing: BTreeSet<u64> = lines
            .iter()
            .filter_map(|line| goto_target(&line.text))
            .filter(|target| !labels.contains(target))
            .collect();
        if missing.is_empty() {
            return;
        }
        let mut inserted = false;
        for target in missing {
            let statement_at = |line: &PseudoLine| {
                let text = line.text.trim();
                // A statement, not a structural row (`if (…) {`, `}`): those carry the
                // address of the branch that terminates their block now, and a label has to
                // land on the statement that starts the target.
                text.ends_with(';')
                    && line.addr.get() == target
                    && !text.is_empty()
                    && text != "}"
                    && !text.starts_with("//")
                    && !(text.starts_with("loc_") && text.ends_with(':'))
            };
            let index = lines
                .iter()
                .enumerate()
                .skip(body_start)
                .find(|(_, line)| statement_at(line))
                .map(|(index, _)| index)
                .or_else(|| {
                    // Otherwise the label belongs in front of the *closest* statement after
                    // the target. Lines are not in address order (structured rows carry the
                    // branch that ends their block, and copied tails keep their original
                    // addresses), so the nearest address wins over the first one found.
                    lines
                        .iter()
                        .enumerate()
                        .skip(body_start)
                        .filter(|(_, line)| {
                            line.addr.get() > target
                                && !line.text.trim().is_empty()
                                && line.text.trim() != "}"
                        })
                        .min_by_key(|(_, line)| line.addr.get())
                        .map(|(index, _)| index)
                });
            if let Some(index) = index {
                let indent = " ".repeat(leading_spaces(&lines[index].text));
                lines.insert(
                    index,
                    PseudoLine {
                        addr: Address::new(target),
                        text: format!("{indent}loc_{target:x}:"),
                    },
                );
                inserted = true;
            }
        }
        if !inserted {
            return;
        }
    }
}

/// Hide compiler callee-saved spills (`var_XX = rbx` ... `rbx = var_XX`) when the slot
/// is used for nothing else. They preserve the caller's register but add no meaning to
/// pseudo-C. One save may be paired with several restores (every return path restores the
/// register); a slot with any other reference stays visible.
fn hide_callee_saves(lines: &mut Vec<PseudoLine>) {
    let mut saves: BTreeMap<String, (&str, usize)> = BTreeMap::new();
    for (index, line) in lines.iter().enumerate() {
        let text = line.text.trim();
        let Some((lhs, rhs)) = text.strip_suffix(';').and_then(|t| t.split_once(" = ")) else {
            continue;
        };
        if !lhs.starts_with("var_") || !is_register_name(rhs) {
            continue;
        }
        saves.entry(lhs.to_owned()).or_insert((rhs, index));
    }
    if saves.is_empty() {
        return;
    }

    let mut remove = BTreeSet::new();
    // Index of the first branch or call: prologue spills precede it.
    let first_control = lines.iter().position(|line| {
        let text = line.text.trim();
        is_control_line(text) || is_call_line(text)
    });
    // One reverse index instead of a full scan per saved slot: this pass runs over every
    // function and the quadratic form dominated the pipeline on large functions.
    let mut mentions: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, line) in lines.iter().enumerate() {
        for token in line
            .text
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .filter(|token| is_stack_slot_name(token))
        {
            mentions.entry(token).or_default().push(index);
        }
    }
    for (slot, (reg, save_index)) in &saves {
        let references: Vec<usize> = mentions.get(slot.as_str()).cloned().unwrap_or_default();
        if references.len() > 8 {
            continue;
        }
        if references.len() == 1 {
            // A lone store in the prologue is a spill whose restore never made it into the
            // listing. After the first branch or call it may instead be an outgoing stack
            // argument that the call reads, so it is kept.
            if first_control.is_none_or(|control| *save_index < control) {
                remove.insert(*save_index);
            }
            continue;
        }
        let expected_restore = format!("{reg} = {slot};");
        let mut restores = Vec::new();
        for &index in &references {
            if index == *save_index {
                continue;
            }
            if index < *save_index || lines[index].text.trim() != expected_restore {
                restores.clear();
                break;
            }
            restores.push(index);
        }
        if restores.is_empty() {
            continue;
        }
        remove.insert(*save_index);
        remove.extend(restores);
    }
    if remove.is_empty() {
        return;
    }
    let mut index = 0;
    lines.retain(|_| {
        let keep = !remove.contains(&index);
        index += 1;
        keep
    });
}

/// MSVC's `__chkstk` probe touches the guard pages of a frame larger than one page: the
/// frame size goes into `eax` and the helper is called before the frame is set up. It has no
/// source-level effect, so the call and its size load are compiler bookkeeping.
fn hide_stack_probes(session: &dyn SessionView, lines: &mut Vec<PseudoLine>) -> Result<()> {
    if lines.len() < 2 {
        return Ok(());
    }
    let mut probes: BTreeMap<u64, bool> = BTreeMap::new();
    let mut drop = vec![false; lines.len()];
    for index in 0..lines.len() {
        let text = lines[index].text.trim();
        let Some(target) = text
            .strip_suffix("();")
            .and_then(|call| call.strip_prefix("sub_"))
            .and_then(|hex| u64::from_str_radix(hex, 16).ok())
        else {
            continue;
        };
        let probe = match probes.get(&target) {
            Some(known) => *known,
            None => {
                let known = crate::is_stack_probe(session, Address::new(target))?;
                probes.insert(target, known);
                known
            }
        };
        if !probe {
            continue;
        }
        drop[index] = true;
        if index > 0 {
            let previous = lines[index - 1].text.trim();
            let size_load = previous
                .strip_suffix(';')
                .and_then(|statement| statement.split_once(" = "))
                .is_some_and(|(lhs, rhs)| (lhs == "eax" || lhs == "rax") && rhs.starts_with("0x"));
            if size_load {
                drop[index - 1] = true;
            }
        }
    }
    if drop.iter().any(|dropped| *dropped) {
        let mut kept = Vec::with_capacity(lines.len());
        for (index, line) in lines.drain(..).enumerate() {
            if !drop[index] {
                kept.push(line);
            }
        }
        *lines = kept;
    }
    Ok(())
}

/// True when the value is a frame slot holding the cookie. The printer names it (`var_XX`)
/// when the block knows the frame alias; without that (L1, where no register seeds are
/// used) the check keeps the raw stack expression (`*(u64*)((rbp + 0x200))`), so both forms
/// identify the check.
fn is_cookie_slot(value: &str) -> bool {
    is_stack_slot_name(value)
        || (value.starts_with("*(u64*)(")
            && (reads_register(value, "rbp") || reads_register(value, "rsp")))
}

/// MSVC's `/GS` stack cookie is compiler bookkeeping, not program logic: the prologue stores
/// `__security_cookie ^ rsp` in a frame slot and every return path folds it back and calls
/// `__security_check_cookie`. Source code has neither, and printing the check as the result
/// (`return sub_1400019f0(rcx);`) hides the value the function really returns. The prologue
/// stores a global mixed with the stack pointer, and only a function with such a setup has
/// its `frame-slot ^ rsp` calls removed, so an unrelated tail call cannot match. The setup
/// goes too when nothing reads its slot any more.
/// Drop the inlined stack-guard check.
///
/// GCC's `-fstack-protector` reads the canary from TLS (`fs:0x28`, `gs:0x28` on PE), stores it
/// in the frame, and before returning compares it against the TLS value, calling
/// `__stack_chk_fail` on mismatch. The lifter now renders those reads as `__readfsqword`, so
/// the check is real pseudo-C instead of `__asm`; the guard is still bookkeeping and is removed
/// here, which also restores the plain `return;` the function really has.
fn hide_stack_guard_typed(lines: &mut Vec<PseudoLine>) {
    if lines.len() < 3 {
        return;
    }
    let mut drop = vec![false; lines.len()];
    let is_tls_read =
        |text: &str| text.contains("__readfsqword(0x28)") || text.contains("__readgsqword(0x28)");
    let mut index = 0;
    while index + 2 < lines.len() {
        let head = lines[index].text.trim().to_owned();
        let body = lines[index + 1].text.trim().to_owned();
        let close = lines[index + 2].text.trim().to_owned();
        let fail_call = body == "__stack_chk_fail();" || body == "return __stack_chk_fail();";
        if head.starts_with("if (") && head.ends_with('{') && fail_call && close == "}" {
            drop[index] = true;
            drop[index + 1] = true;
            drop[index + 2] = true;
            // The comparison is set up on the lines directly before the `if`.
            let mut back = index;
            while back > 0 {
                let previous = lines[back - 1].text.trim();
                let setup = previous.ends_with(';')
                    && !previous.starts_with("if (")
                    && (is_tls_read(previous)
                        || previous.ends_with("-= __readfsqword(0x28);")
                        || previous.ends_with("-= __readgsqword(0x28);")
                        || previous.split_once(" = ").is_some_and(|(_, rhs)| {
                            rhs.ends_with(';') && is_stack_slot_name(rhs.trim_end_matches(';'))
                        }));
                if !setup {
                    break;
                }
                drop[back - 1] = true;
                back -= 1;
            }
            index += 3;
            continue;
        }
        index += 1;
    }
    let mut kept = Vec::with_capacity(lines.len());
    for (index, line) in lines.drain(..).enumerate() {
        if !drop[index] {
            kept.push(line);
        }
    }
    *lines = kept;

    // The guard store itself (`v12 = __readfsqword(0x28);`) is dead once the check is gone.
    let stored: Vec<(usize, String)> = lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            let text = line.text.trim();
            let name = text
                .strip_suffix(" = __readfsqword(0x28);")
                .or_else(|| text.strip_suffix(" = __readgsqword(0x28);"))?;
            is_identifier(name).then(|| (index, name.to_owned()))
        })
        .collect();
    for (index, name) in stored.iter().rev() {
        let used = lines
            .iter()
            .enumerate()
            .any(|(position, line)| position != *index && mention_of(&line.text, name));
        if !used {
            lines.remove(*index);
        }
    }
}

/// Whole-word occurrence check for identifiers.
fn mention_of(text: &str, name: &str) -> bool {
    text.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .any(|token| token == name)
}

fn hide_security_cookies(lines: &mut Vec<PseudoLine>) {
    if lines.len() < 4 {
        return;
    }
    // Setup: `rax = *(u64*)(0x...); rax = (rax ^ rsp); var_XX = rax;`
    let mut cookies: BTreeMap<String, (usize, String)> = BTreeMap::new();
    for index in 0..lines.len().saturating_sub(2) {
        let Some((register, load)) = plain_assignment(&lines[index].text) else {
            continue;
        };
        if !is_identifier(register) || !load.starts_with("*(u64*)(0x") || !load.ends_with(')') {
            continue;
        }
        if !folds_stack_pointer(register, &lines[index + 1].text) {
            continue;
        }
        let Some((slot, source)) = plain_assignment(&lines[index + 2].text) else {
            continue;
        };
        if source != register || !is_stack_slot_name(slot) {
            continue;
        }
        cookies
            .entry(slot.to_owned())
            .or_insert((index, register.to_owned()));
    }
    if cookies.is_empty() {
        return;
    }

    // Check: `rcx = var_XX; rcx = (rcx ^ rsp); sub_...(rcx); return;` before the return call
    // is folded, or the folded `return sub_...(rcx);` afterwards.
    let mut drop = vec![false; lines.len()];
    let mut index = 0;
    while index + 2 < lines.len() {
        let Some((register, slot)) = plain_assignment(&lines[index].text) else {
            index += 1;
            continue;
        };
        // The slot names of the store and the check can disagree when the frame base is
        // recovered differently on the two paths, so the `^ rsp` fold and the call shape
        // identify the check, not the slot name.
        if !is_cookie_slot(slot) || !folds_stack_pointer(register, &lines[index + 1].text) {
            index += 1;
            continue;
        }
        let third = lines[index + 2].text.trim().to_owned();
        let spaces = leading_spaces(&lines[index + 2].text);
        if let Some(call) = third
            .strip_prefix("return ")
            .and_then(|t| t.strip_suffix(';'))
            && calls_cookie_check(call, register)
        {
            drop[index] = true;
            drop[index + 1] = true;
            lines[index + 2].text = format!("{}return;", " ".repeat(spaces));
            index += 3;
            continue;
        }
        if let Some(call) = third.strip_suffix(';')
            && calls_cookie_check(call, register)
        {
            // The check is a statement call with no result of its own; frame restores or a
            // bare `return;` may follow it.
            drop[index] = true;
            drop[index + 1] = true;
            drop[index + 2] = true;
            index += 3;
            continue;
        }
        index += 1;
    }

    // A cookie slot that no check reads any more only carried frame canaries (or the check
    // path is not expressible in pseudo-C). Its setup is dead once the register it used is
    // rewritten before being read.
    for (slot, (setup, register)) in &cookies {
        let read_elsewhere = lines.iter().enumerate().any(|(index, line)| {
            !drop[index]
                && index != *setup
                && index != setup + 1
                && index != setup + 2
                && mentions_slot(&line.text, slot)
        });
        if read_elsewhere {
            continue;
        }
        // Walk forward: a write of the same register first makes the cookie value dead, a
        // read keeps it alive, and for `rax` a call (which clobbers it) ends the value too.
        let mut dead = true;
        for (index, line) in lines.iter().enumerate().skip(setup + 3) {
            if drop[index] {
                continue;
            }
            let text = line.text.trim();
            if text.is_empty() {
                continue;
            }
            if reads_register(text, register) {
                dead = plain_assignment(text)
                    .is_some_and(|(lhs, _)| register_base_any(lhs) == register_base_any(register));
                break;
            }
            if register_base_any(register) == Some(0) && is_call_line(text) {
                dead = true;
                break;
            }
        }
        if dead {
            drop[*setup] = true;
            drop[*setup + 1] = true;
            drop[*setup + 2] = true;
        }
    }
    if drop.iter().any(|gone| *gone) {
        let mut index = 0;
        lines.retain(|_| {
            let keep = !drop[index];
            index += 1;
            keep
        });
    }
}

/// True when the statement mixes `register` with the stack pointer, in either the raw
/// (`rax = (rax ^ rsp);`) or the folded (`rax ^= rsp;`) spelling.
fn folds_stack_pointer(register: &str, text: &str) -> bool {
    let mixes = |base: &str| base == "rsp" || base == "esp";
    if let Some((folded, op, base)) = parse_compound(text) {
        return folded == register && op == "^" && mixes(base);
    }
    plain_assignment(text).is_some_and(|(target, value)| {
        target == register
            && ["rsp", "esp"]
                .iter()
                .any(|base| value == format!("({register} ^ {base})"))
    })
}

/// True for `sub_...(rcx)` / `Api(rcx)` where the callee receives only the cookie value.
fn calls_cookie_check(call: &str, register: &str) -> bool {
    let Some(open) = call.find('(') else {
        return false;
    };
    call.ends_with(')')
        && is_identifier(&call[..open])
        && &call[open + 1..call.len() - 1] == register
}

/// x64 argument slot of a register spelling (`rcx`/`ecx`/`cl` -> 0, `r8`/`r8d` -> 2).
fn abi_argument_slot(name: &str) -> Option<usize> {
    const ARGUMENTS: [&str; 4] = ["rcx", "rdx", "r8", "r9"];
    let base = register_base_any(name)?;
    ARGUMENTS
        .iter()
        .position(|argument| register_base_any(argument) == Some(base))
}

/// Blocks are split at jump targets, so a call can sit in its own block while its arguments
/// were set up in the block that falls through into it; the printer then renders the call
/// without arguments. Recover them from the straight-line run above the call, stopping at
/// anything that ends the run (a label, branch, brace or another call, whose clobbering of
/// the argument registers would make the value unknown).
///
/// A callee with a known positive argument count is filled from the whole run. Otherwise only
/// a direct `sub_...` call whose first argument was written on the immediately preceding line
/// is filled: a stray register value further up belongs to whatever produced it, not to an
/// argument-less call (`GetProcessHeap()`), and an import's arity is unknown without a
/// prototype.
fn fill_split_call_arguments(lines: &mut [PseudoLine], callers_with_arguments: &BTreeSet<String>) {
    let mut values: [Option<String>; 4] = [None, None, None, None];
    // The previous line defines the first argument register (the setup/call block split).
    let mut first_argument_written_just_now = false;
    for line in lines.iter_mut() {
        let spaces = leading_spaces(&line.text);
        let text = line.text.trim();
        if text.is_empty() {
            continue;
        }
        let control = text.starts_with('{')
            || text.starts_with('}')
            || (text.starts_with("loc_") && text.ends_with(':'))
            || text.starts_with("goto ")
            || text.starts_with("return")
            || text.starts_with("if ")
            || text.starts_with("else")
            || text.starts_with("while ")
            || text.starts_with("do ")
            || text.starts_with("switch ")
            || text.starts_with("for ")
            || text.starts_with("break")
            || text.starts_with("continue")
            || text.starts_with("__asm");
        if control || is_call_line(text) {
            if is_call_line(text) {
                let head = text[..text.len() - 3].trim_end();
                let known = callers_with_arguments.contains(head);
                let adjacent = head.starts_with("sub_") && first_argument_written_just_now;
                if text.ends_with("();") && values[0].is_some() && (known || adjacent) {
                    let Some(last) = values.iter().rposition(Option::is_some) else {
                        unreachable!("the first slot is known")
                    };
                    let arguments = (0..=last)
                        .map(|slot| match &values[slot] {
                            Some(value) => value.clone(),
                            None => ["rcx", "rdx", "r8", "r9"][slot].to_owned(),
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    line.text = format!("{}{head}({arguments});", " ".repeat(spaces));
                }
            }
            values = [None, None, None, None];
            first_argument_written_just_now = false;
            continue;
        }
        let mut wrote_argument = false;
        if let Some((lhs, rhs)) = plain_assignment(text)
            && let Some(slot) = abi_argument_slot(lhs)
        {
            // A sub-register write does not define the whole argument; keep the register
            // name so the width stays visible. A value that reads its own register was
            // computed from the previous value, so the register already holds the result.
            let full = matches!(
                lhs,
                "rcx" | "rdx" | "r8" | "r9" | "ecx" | "edx" | "r8d" | "r9d"
            );
            values[slot] = Some(if full && !reads_register(rhs, lhs) {
                rhs.to_owned()
            } else {
                lhs.to_owned()
            });
            wrote_argument = slot == 0;
        } else if let Some((lhs, _, _)) = parse_compound(text)
            && let Some(slot) = abi_argument_slot(lhs)
        {
            values[slot] = Some(lhs.to_owned());
            wrote_argument = slot == 0;
        }
        first_argument_written_just_now = wrote_argument;
    }
}

/// A call statement (`Api(...);`, `sub_x(...);`, `(*rax)(...);`), as opposed to a
/// declaration or a branch.
fn is_call_line(text: &str) -> bool {
    let text = text.trim();
    if !text.ends_with(");") || text.starts_with("return ") {
        return false;
    }
    text.starts_with("(*")
        || text
            .split('(')
            .next()
            .is_some_and(|head| is_identifier(head.trim()))
}

/// True for any general-purpose register spelling (`rax`/`eax`/`ax`/`al`, `r8d`, ...).
fn is_machine_register(text: &str) -> bool {
    const NAMED: [&str; 39] = [
        "rax", "eax", "ax", "al", "ah", "rbx", "ebx", "bx", "bl", "bh", "rcx", "ecx", "cx", "cl",
        "ch", "rdx", "edx", "dx", "dl", "dh", "rsi", "esi", "si", "sil", "rdi", "edi", "di", "dil",
        "rsp", "esp", "sp", "spl", "rbp", "ebp", "bp", "bpl", "rip", "eip", "ip",
    ];
    if NAMED.contains(&text) {
        return true;
    }
    // AArch64 integer registers in the dispatch sequence of a jump table. x86 passes that
    // call this helper can never see an `xN`/`wN` spelling, so extending it is harmless.
    if matches!(text, "xzr" | "wzr") {
        return true;
    }
    if let Some(rest) = text.strip_prefix('x').or_else(|| text.strip_prefix('w'))
        && let Ok(number) = rest.parse::<u8>()
    {
        return number <= 30;
    }
    let Some(rest) = text.strip_prefix('r') else {
        return false;
    };
    matches!(
        rest.trim_end_matches(['d', 'w', 'b']).parse::<u8>(),
        Ok(8..=15)
    )
}

/// True when the lines are only a jump-table dispatch: arithmetic on machine registers
/// followed by the indirect jump itself.
fn is_dispatch_only(lines: &[PseudoLine]) -> bool {
    let Some((last, setup)) = lines.split_last() else {
        return false;
    };
    if !last.text.trim().starts_with("__asm(\"jmp") && !last.text.trim().starts_with("__asm(\"br ")
    {
        return false;
    }
    setup.iter().all(|line| {
        let text = line.text.trim();
        plain_assignment(text)
            .map(|(lhs, _)| lhs)
            .or_else(|| parse_compound(text).map(|(lhs, _, _)| lhs))
            .is_some_and(is_machine_register)
    })
}

fn is_register_name(text: &str) -> bool {
    matches!(
        text,
        "rax"
            | "rbx"
            | "rcx"
            | "rdx"
            | "rsi"
            | "rdi"
            | "rbp"
            | "rsp"
            | "r8"
            | "r9"
            | "r10"
            | "r11"
            | "r12"
            | "r13"
            | "r14"
            | "r15"
    )
}

fn mentions_slot(text: &str, slot: &str) -> bool {
    text.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .any(|token| token == slot)
}

/// A stack-slot name as the printer emits it (`var_20`, `var_n48`, `frame_10`).
fn is_stack_slot_name(text: &str) -> bool {
    ["var_", "frame_"].iter().any(|prefix| {
        text.strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty())
    })
}

fn indent(level: usize) -> String {
    "    ".repeat(level)
}

/// Drop straight-line code emitted after an unconditional `return;` inside the same
/// block. Structuring can leave an alternate-entry tail after the common return block
/// (`return; al = 1; goto epilogue;`); without this pass those dead lines also count as a
/// goto fallback and hide the recovered structure.
fn drop_unreachable_tails(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index < lines.len() {
        let trimmed = lines[index].text.trim();
        let returns = trimmed == "return;"
            || (trimmed.starts_with("return ")
                && !trimmed.starts_with("return sub_")
                && trimmed.ends_with(';'));
        if !returns {
            index += 1;
            continue;
        }
        let indent = leading_spaces(&lines[index].text);
        let mut end = index + 1;
        let mut depth = 0usize;
        while end < lines.len() {
            let text = lines[end].text.trim();
            let is_label = text.starts_with("loc_") && text.ends_with(':');
            if depth == 0 {
                if is_label {
                    // A forward `goto` may appear after the label; removing the label
                    // would leave that jump dangling. Only drop labels that no live jump
                    // names.
                    let label = text.trim_end_matches(':');
                    let referenced = lines
                        .iter()
                        .any(|line| line.text.contains(&format!("goto {label}")));
                    if !referenced {
                        // An orphan label after `return` cannot be reached; drop it and
                        // keep scanning the dead tail behind it.
                        lines.remove(end);
                        continue;
                    }
                }
                if text.starts_with('}') || leading_spaces(&lines[end].text) < indent || is_label {
                    break;
                }
            }
            // A nested `if { ... }` in the dead tail is removed as a whole; stopping at
            // its closing brace would leave a stray `}` behind.
            if text.starts_with('}') {
                depth = depth.saturating_sub(1);
            }
            depth += text.matches('{').count();
            depth = depth.saturating_sub(
                text.matches('}')
                    .count()
                    .saturating_sub(usize::from(text.starts_with('}'))),
            );
            end += 1;
        }
        if end > index + 1 {
            // A nested label inside the region may be the target of a live jump from
            // outside it; then the region is reachable through that jump and must stay.
            let labels: BTreeSet<&str> = lines[index + 1..end]
                .iter()
                .filter_map(|line| {
                    let text = line.text.trim();
                    text.strip_suffix(':')
                        .filter(|label| label.starts_with("loc_"))
                })
                .collect();
            let referenced_outside = lines.iter().enumerate().any(|(line_index, line)| {
                if (index + 1..end).contains(&line_index) {
                    return false;
                }
                goto_target(&line.text)
                    .is_some_and(|target| labels.contains(format!("loc_{target:x}").as_str()))
            });
            if !referenced_outside {
                lines.drain(index + 1..end);
            }
        }
        index += 1;
    }
}

/// Remove a trailing region emitted after the last top-level unconditional `return` when no
/// edge or label from the live prefix reaches it. This shape appears after late return
/// folding: the disassembler/CFG keeps leftover blocks, but the emitted function already
/// returned at its top level. Stop before the first label named by a live-prefix `goto`, and
/// never touch switch arm labels, so reachable shared tails remain intact.
fn drop_trailing_dead_tail_after_top_level_return(lines: &mut Vec<PseudoLine>) {
    let Some(sig) = lines.iter().position(|line| {
        let trimmed = line.text.trim_start();
        !trimmed.starts_with("//") && trimmed.trim_end().ends_with(") {")
    }) else {
        return;
    };
    let body_indent = leading_spaces(&lines[sig].text) + 4;
    let Some(return_index) = (sig + 1..lines.len()).find(|&index| {
        if leading_spaces(&lines[index].text) != body_indent {
            return false;
        }
        let trimmed = lines[index].text.trim();
        trimmed == "return;"
            || (trimmed.starts_with("return ")
                && !trimmed.starts_with("return sub_")
                && trimmed.ends_with(';'))
    }) else {
        return;
    };
    let tail_start = return_index + 1;
    if tail_start >= lines.len() {
        return;
    }
    let mut tail_end = lines.len();
    for (index, line) in lines.iter().enumerate().skip(tail_start) {
        if !line.text.trim().is_empty() && leading_spaces(&line.text) < body_indent {
            tail_end = index;
            break;
        }
    }
    if tail_end <= tail_start {
        return;
    }
    let live_labels: BTreeSet<u64> = lines[..=return_index]
        .iter()
        .filter_map(|line| goto_target(&line.text))
        .collect();
    let mut dead_end = tail_end;
    for (index, line) in lines
        .iter()
        .enumerate()
        .skip(tail_start)
        .take(tail_end - tail_start)
    {
        let trimmed = line.text.trim();
        // A switch arm cannot be reached by fallthrough past a top-level `return`; refuse
        // to interpret case layout as dead statements.
        if trimmed.starts_with("case ") || trimmed.starts_with("default:") {
            return;
        }
        if let Some(label) = trimmed.strip_suffix(':')
            && let Some(address) = label
                .strip_prefix("loc_")
                .and_then(|hex| u64::from_str_radix(hex, 16).ok())
            && live_labels.contains(&address)
        {
            dead_end = index;
            break;
        }
    }
    // Never orphan a label that the kept lines still jump to. A label earlier in the
    // discarded prefix can be the header of a loop whose back-edge lives after the first
    // live-entry label; in that case keep the whole tail untouched.
    let kept_references: BTreeSet<u64> = lines[dead_end..]
        .iter()
        .filter_map(|line| goto_target(&line.text))
        .collect();
    let removes_referenced_label = lines[tail_start..dead_end].iter().any(|line| {
        line.text
            .trim()
            .strip_suffix(':')
            .and_then(|label| label.strip_prefix("loc_"))
            .and_then(|hex| u64::from_str_radix(hex, 16).ok())
            .is_some_and(|address| kept_references.contains(&address))
    });
    if removes_referenced_label {
        return;
    }
    // The discarded prefix must be a self-contained sequence of statements/blocks. A
    // label that a live `goto` enters from inside an enclosing `do`/`if` cannot be cut
    // out of its braces without corrupting the kept block.
    let mut depth = 0i32;
    for line in &lines[tail_start..dead_end] {
        let (open, close) = brace_counts(&line.text);
        depth += open as i32;
        depth -= close as i32;
        if depth < 0 {
            return;
        }
    }
    if depth != 0 {
        return;
    }
    if dead_end > tail_start {
        lines.drain(tail_start..dead_end);
    }
}

pub(crate) fn leading_spaces(text: &str) -> usize {
    text.len() - text.trim_start().len()
}

/// A jump at the end of a region whose target label follows only closing braces is a
/// fallthrough: both the jump and the normal `}` path reach the same label. Drop it.
fn fold_jumps_over_braces(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index < lines.len() {
        let Some(target) = goto_target(&lines[index].text) else {
            index += 1;
            continue;
        };
        let mut next = index + 1;
        while next < lines.len() && lines[next].text.trim() == "}" {
            next += 1;
        }
        if next < lines.len() && lines[next].text.trim() == format!("loc_{target:x}:") {
            lines.remove(index);
            continue;
        }
        index += 1;
    }
}

/// Longest skipped region folded into a guarded block. Longer skips read better as a jump:
/// wrapping hundreds of lines would indent the rest of the function past the screen.
const MAX_FORWARD_SKIP: usize = 64;

/// Parse `if (cond) goto loc_X;` into the condition and the target address.
/// Copy a shared tail into the arm that jumps to it.
///
/// `if (a) { P; L: T } else { Q; goto L; }` is how a compiler shares code between two arms.
/// The region from `L` to the end of the first arm cannot become a loop (it closes the arm),
/// so the only way to drop the `goto` is to duplicate the tail into the second arm. Only a
/// small tail with no jump, `break`, `continue` or label is copied, and only when the label
/// has exactly one reference.
/// Copy a function's trailing block into the branch that jumps to it.
///
/// A jump to a label that sits after the body's final `return;` targets the function's
/// epilogue: the block is reachable only through that jump, so it can be copied into the
/// branch and the label dropped. `if (c) goto L;` becomes `if (c) { <epilogue>; return; }`.
///
/// Runs after `fold_dispatch_ladders`: a copy that lands inside an if/else ladder would
/// otherwise change the ladder's shape and its arms would be folded differently.
fn fold_terminal_tail_jumps(lines: &mut Vec<PseudoLine>) -> usize {
    const MAX_TAIL: usize = 20;
    let mut folded = 0usize;
    while folded < 8 {
        // The closing brace is appended after the text passes, so the body ends here.
        let close = lines.len();
        // Only the body's last block, at function level: everything after it is its tail.
        // The epilogue is the body's last block: a function-level label that follows a
        // `return;` and has no label after it.
        let mut label = None;
        for index in (0..close).rev() {
            let text = lines[index].text.trim();
            if !text.starts_with("loc_") || !text.ends_with(':') {
                continue;
            }
            if leading_spaces(&lines[index].text) != 4 {
                continue;
            }
            if index == 0 || lines[index - 1].text.trim() != "return;" {
                continue;
            }
            if lines[index + 1..].iter().any(|line| {
                let text = line.text.trim();
                text.starts_with("loc_") && text.ends_with(':')
            }) {
                continue;
            }
            label = Some(index);
            break;
        }
        let Some(label) = label else {
            break;
        };
        if lines[label - 1].text.trim() != "return;" {
            break;
        }
        let tail: Vec<(Address, String)> = lines[label + 1..close]
            .iter()
            .map(|line| (line.addr, line.text.clone()))
            .collect();
        if tail.is_empty() || tail.len() > MAX_TAIL {
            break;
        }
        let copyable = tail.iter().all(|(_, text)| {
            let trimmed = text.trim();
            // Jumps are fine: their labels live elsewhere in the same function.
            !(trimmed.starts_with("loc_") && trimmed.ends_with(':'))
                && !trimmed.ends_with("break;")
                && trimmed != "default:"
        });
        if !copyable {
            break;
        }
        let Some(address) = lines[label]
            .text
            .trim()
            .trim_end_matches(':')
            .strip_prefix("loc_")
            .and_then(|hex| u64::from_str_radix(hex, 16).ok())
        else {
            break;
        };
        let sites: Vec<usize> = (0..label)
            .filter(|index| goto_target(&lines[*index].text) == Some(address))
            .collect();
        if sites.len() != 1 {
            break;
        }
        let site = sites[0];
        let indent = leading_spaces(&lines[site].text);
        let body_indent = " ".repeat(indent + 4);
        let condition =
            conditional_goto(lines[site].text.trim()).map(|(condition, _)| condition.to_owned());
        let mut replacement: Vec<PseudoLine> = Vec::new();
        if let Some(condition) = condition.as_deref() {
            replacement.push(PseudoLine {
                addr: lines[site].addr,
                text: format!("{}if ({condition}) {{", " ".repeat(indent)),
            });
        }
        for (addr, text) in &tail {
            replacement.push(PseudoLine {
                // The copy stands for the same instructions as the original tail, so it
                // keeps their addresses instead of borrowing the jump site's.
                addr: *addr,
                text: format!("{body_indent}{}", text.trim_start()),
            });
        }
        let tail_addr = tail.last().map_or(lines[site].addr, |(addr, _)| *addr);
        let ends = tail.last().is_some_and(|(_, text)| {
            let text = text.trim();
            text.starts_with("return") || text.starts_with("goto ")
        });
        if !ends {
            replacement.push(PseudoLine {
                addr: tail_addr,
                text: format!("{body_indent}return;"),
            });
        }
        if condition.is_some() {
            replacement.push(PseudoLine {
                addr: tail_addr,
                text: format!("{}}}", " ".repeat(indent)),
            });
        }
        let added = replacement.len();
        lines.splice(site..site + 1, replacement);
        // The label and the tail moved by the copy; remove them from the end.
        let shift = added as isize - 1;
        let label = (label as isize + shift) as usize;
        for offset in (label..label + tail.len() + 1).rev() {
            lines.remove(offset);
        }
        folded += 1;
    }
    folded
}

/// Wrap a backward jump that sits inside a nested block in a `while (1)` loop.
///
/// `fold_backward_gotos_into_loops` needs the latch at the label's own indentation. A latch
/// inside an `if` (the common `if (c) goto header;` inside the loop body) cannot become a
/// `do … while`, but the whole region from the label to the end of its block can: the jump
/// becomes `continue` and the region runs under `while (1)`. The region must end the path
/// (`return`/`goto`) and must not use `break`/`continue`, which would rebind to the new loop.
fn wrap_backward_jumps_in_loops(lines: &mut Vec<PseudoLine>) -> usize {
    let mut folded = 0usize;
    let mut attempts = 0usize;
    while attempts < 8 {
        attempts += 1;
        let mut labels: BTreeMap<u64, usize> = BTreeMap::new();
        for (index, line) in lines.iter().enumerate() {
            let text = line.text.trim();
            if let Some(address) = text
                .strip_suffix(':')
                .and_then(|label| label.strip_prefix("loc_"))
                .and_then(|hex| u64::from_str_radix(hex, 16).ok())
            {
                labels.insert(address, index);
            }
        }
        let mut candidate: Option<(usize, usize, Vec<usize>)> = None;
        for (address, label) in &labels {
            // Only a function-level label: its region runs to the end of the body.
            if leading_spaces(&lines[*label].text) != 4 {
                continue;
            }
            let mut depth = 0isize;
            let mut end = lines.len();
            let mut quoted = false;
            for (offset, line) in lines.iter().enumerate().skip(*label + 1) {
                let mut escaped = false;
                for ch in line.text.chars() {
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
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth < 0 {
                                end = offset;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                if depth < 0 {
                    break;
                }
            }
            // A huge region would indent thousands of lines for one jump: not worth it.
            if end <= *label + 2 || end - *label > 200 {
                continue;
            }
            let sites: Vec<usize> = (0..lines.len())
                .filter(|index| goto_target(&lines[*index].text) == Some(*address))
                .collect();
            if sites.is_empty() || sites.iter().any(|site| *site <= *label || *site >= end) {
                continue;
            }
            let region = &lines[*label + 1..end];
            if region.iter().any(|line| {
                let text = line.text.trim();
                text.ends_with("break;") || text.ends_with("continue;")
            }) {
                continue;
            }
            let Some(last) = region
                .iter()
                .rev()
                .find(|line| !line.text.trim().is_empty())
            else {
                continue;
            };
            let text = last.text.trim();
            if !(text.starts_with("return") || text.starts_with("goto ")) {
                continue;
            }
            candidate = Some((*label, end, sites));
            break;
        }
        let Some((label, end, sites)) = candidate else {
            break;
        };
        let indent = leading_spaces(&lines[label].text);
        for site in sites.iter().rev() {
            let site_indent = leading_spaces(&lines[*site].text);
            lines[*site].text = format!("{}continue;", " ".repeat(site_indent));
        }
        for line in &mut lines[label + 1..end] {
            line.text.insert_str(0, "    ");
        }
        let addr = lines[label].addr;
        lines.insert(
            label + 1,
            PseudoLine {
                addr,
                text: format!("{}while (1) {{", " ".repeat(indent)),
            },
        );
        lines.insert(
            end + 1,
            PseudoLine {
                addr,
                text: format!("{}}}", " ".repeat(indent)),
            },
        );
        lines.remove(label);
        folded += 1;
    }
    folded
}

/// Whether the next non-empty line after `index` closes a block.
fn ends_block(lines: &[PseudoLine], index: usize) -> bool {
    lines[index + 1..]
        .iter()
        .find(|line| !line.text.trim().is_empty())
        .is_some_and(|line| line.text.trim_start().starts_with('}'))
}

fn split_shared_tail_into_branches(lines: &mut Vec<PseudoLine>) -> usize {
    const MAX_TAIL: usize = 20;
    const MAX_REFERENCES: usize = 2;
    let mut folded = 0usize;
    let mut attempts = 0usize;
    while attempts < 16 {
        attempts += 1;
        // Every jump to a label, in a deterministic order.
        let mut references: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
        for (index, line) in lines.iter().enumerate() {
            if let Some(target) = goto_target(&line.text) {
                references.entry(target).or_default().push(index);
            }
        }
        let mut candidate = None;
        for (target, sites) in &references {
            if sites.is_empty() || sites.len() > MAX_REFERENCES {
                continue;
            }
            let label_text = format!("loc_{target:x}:");
            let Some(label) = lines.iter().position(|line| line.text.trim() == label_text) else {
                continue;
            };
            if sites.iter().any(|site| *site <= label) {
                continue;
            }
            candidate = Some((*target, label, sites.clone()));
            break;
        }
        let Some((_target, label, sites)) = candidate else {
            break;
        };
        // The label's block must close before the jumps: that is what makes the region a
        // shared tail rather than a plain straight-line jump.
        let mut depth = 0isize;
        let mut end = None;
        for (offset, line) in lines.iter().enumerate().skip(label) {
            for ch in line.text.chars() {
                match ch {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth < 0 {
                            end = Some(offset);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if end.is_some() {
                break;
            }
        }
        let Some(end) = end else {
            break;
        };
        if end <= label + 1 || end - label - 1 > MAX_TAIL || sites.iter().any(|site| *site < end) {
            break;
        }
        let tail: Vec<(Address, String)> = lines[label + 1..end]
            .iter()
            .map(|line| (line.addr, line.text.clone()))
            .collect();
        let copyable = tail.iter().all(|(_, text)| {
            let trimmed = text.trim();
            !trimmed.starts_with("goto ")
                && !trimmed.starts_with("loc_")
                && !trimmed.ends_with("break;")
                && !trimmed.ends_with("continue;")
                && !trimmed.starts_with("case ")
                && trimmed != "default:"
        });
        if !copyable {
            break;
        }
        // A conditional jump only copies as `if (c) { tail }`, which needs the tail to end
        // the path itself: otherwise the arm falls through where the jump did not.
        let ends_path = tail.last().is_some_and(|(_, text)| {
            let trimmed = text.trim();
            trimmed.starts_with("return") || trimmed.starts_with("goto ")
        });
        let mut plans: Vec<(usize, Option<String>)> = Vec::new();
        let mut usable = true;
        for site in &sites {
            let text = lines[*site].text.trim();
            if text.starts_with("goto loc_") {
                // The copy falls through where the jump went: either the tail ends the path
                // itself, or the jump is the last statement of its block so both continue at
                // the same place.
                if !ends_path && !ends_block(lines, *site) {
                    usable = false;
                    break;
                }
                plans.push((*site, None));
            } else if let Some((condition, _)) = conditional_goto(text) {
                if !ends_path {
                    usable = false;
                    break;
                }
                plans.push((*site, Some(condition.to_owned())));
            } else {
                usable = false;
                break;
            }
        }
        if !usable {
            break;
        }
        // Copy into every arm that jumps here, last first so the earlier indices stay valid.
        for (site, condition) in plans.iter().rev() {
            let target_indent = leading_spaces(&lines[*site].text);
            let mut inserted: Vec<PseudoLine> = Vec::new();
            let body_indent = if let Some(condition) = condition {
                inserted.push(PseudoLine {
                    addr: lines[*site].addr,
                    text: format!("{}if ({condition}) {{", " ".repeat(target_indent)),
                });
                target_indent + 4
            } else {
                target_indent
            };
            // Keep the tail's own nesting: shift every line by the same amount.
            let base = leading_spaces(&tail[0].1);
            let shift = body_indent as isize - base as isize;
            for (addr, text) in &tail {
                let text = if shift > 0 {
                    format!("{}{text}", " ".repeat(shift as usize))
                } else if shift < 0 {
                    text.get((-shift) as usize..)
                        .unwrap_or(text.as_str())
                        .to_owned()
                } else {
                    text.clone()
                };
                inserted.push(PseudoLine {
                    // The copy stands for the same instructions as the original tail, so it
                    // keeps their addresses instead of borrowing the jump site's: a line's
                    // address is how a view maps it back to the listing.
                    addr: *addr,
                    text,
                });
            }
            if condition.is_some() {
                inserted.push(PseudoLine {
                    addr: lines[*site].addr,
                    text: format!("{}}}", " ".repeat(target_indent)),
                });
            }
            let count = inserted.len();
            lines.splice(*site..*site + 1, inserted);
            let _ = count;
        }
        // The copies went in after the label, so it has not moved. Only the label goes: the
        // tail still runs when the fall-through reaches it.
        lines.remove(label);
        folded += plans.len();
    }
    folded
}

/// Turn a guarded early exit from a `do { … } while (…);` loop into a result flag plus
/// `break`, and guard the loop's normal-exit continuation with that flag.
///
/// Some MSVC loops have two meaningful exits: the latch falls through to a success tail,
/// while a test inside the direct loop body jumps out of the loop's enclosing scopes to a
/// failure continuation. C `break` alone cannot skip that success tail, so the emitter
/// leaves a cross-scope `goto`. For this narrow shape the flag is exact:
///
/// ```c
/// while (more) { do { if (bad) goto fail; advance(); } while (more); success(); return; }
/// fail: retry();
/// ```
///
/// becomes `flag = 0; do { if (bad) { flag = 1; break; } advance(); } while (more);
/// if (flag == 0) { success(); return; } retry();`. The transformation is deliberately
/// local: a direct conditional body statement, no other `break` in the loop, a target label
/// outside the loop indentation, only closing braces between the loop and the label, and a
/// non-empty straight continuation at or deeper than the loop indent. Anything else stays
/// untouched rather than guessing multi-level control flow.
fn fold_loop_early_exit_to_flag(lines: &mut Vec<PseudoLine>) -> usize {
    let mut folded = 0;
    loop {
        let mut changed = false;
        let candidates: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter_map(|(index, line)| (line.text.trim() == "do {").then_some(index))
            .collect();
        for do_idx in candidates.into_iter().rev() {
            if fold_one_loop_early_exit(lines, do_idx) {
                folded += 1;
                changed = true;
                break;
            }
        }
        if !changed {
            break;
        }
    }
    folded
}

fn fold_one_loop_early_exit(lines: &mut Vec<PseudoLine>, do_idx: usize) -> bool {
    let loop_indent = leading_spaces(&lines[do_idx].text);
    let Some(close_idx) = matching_brace(lines, do_idx) else {
        return false;
    };
    let close = lines[close_idx].text.trim();
    if !(close.starts_with("} while") && close.ends_with(';')) {
        return false;
    }
    // A pre-existing `break` already means "normal exit to the continuation"; wrapping the
    // continuation under the flag would then suppress that path. Leave such loops alone.
    if lines[do_idx + 1..close_idx]
        .iter()
        .any(|line| line.text.contains("break;"))
    {
        return false;
    }
    let Some((condition, target)) = lines[do_idx + 1..close_idx]
        .iter()
        .filter(|line| leading_spaces(&line.text) == loop_indent + 4)
        .find_map(|line| {
            conditional_goto(&line.text).map(|(cond, target)| (cond.to_owned(), target))
        })
    else {
        return false;
    };
    // Only one goto to this label in the loop; shared targets need one flag per site and
    // are intentionally left to the conservative fallback.
    let reference = format!("goto loc_{target:x};");
    if lines[do_idx + 1..close_idx]
        .iter()
        .filter(|line| line.text.contains(&reference))
        .count()
        != 1
    {
        return false;
    }
    let goto_idx = (do_idx + 1..close_idx).find(|&index| {
        leading_spaces(&lines[index].text) == loop_indent + 4
            && conditional_goto(&lines[index].text).is_some_and(|(_, at)| at == target)
    });
    let Some(goto_idx) = goto_idx else {
        return false;
    };
    let label = format!("loc_{target:x}:");
    let Some(label_idx) =
        (close_idx + 1..lines.len()).find(|&index| lines[index].text.trim() == label)
    else {
        return false;
    };
    let label_indent = leading_spaces(&lines[label_idx].text);
    if label_indent >= loop_indent {
        return false;
    }
    // The normal-exit continuation consists of lines at the loop's indentation or deeper.
    // It ends where the enclosing blocks close; only closing braces may sit between that
    // end and the failure label.
    let cont_start = close_idx + 1;
    let mut cont_end = cont_start;
    while cont_end < label_idx {
        let trimmed = lines[cont_end].text.trim();
        if trimmed.is_empty() || leading_spaces(&lines[cont_end].text) >= loop_indent {
            cont_end += 1;
        } else {
            break;
        }
    }
    if !lines[cont_start..cont_end]
        .iter()
        .any(|line| !line.text.trim().is_empty())
    {
        return false;
    }
    if !lines[cont_end..label_idx]
        .iter()
        .all(|line| line.text.trim().is_empty() || line.text.trim() == "}")
    {
        return false;
    }
    // The flag is a fresh ordinary local so it cannot alias a recovered variable.
    let flag = next_local_name(lines);
    let Some(sig_idx) = lines.iter().position(|line| {
        let trimmed = line.text.trim();
        !trimmed.is_empty() && !trimmed.starts_with("//")
    }) else {
        return false;
    };
    let mut decl_idx = sig_idx + 1;
    while decl_idx < lines.len()
        && crate::variables::declaration_name(lines[decl_idx].text.trim()).is_some()
    {
        decl_idx += 1;
    }
    if decl_idx > do_idx {
        return false;
    }
    let still_uses_label = lines
        .iter()
        .enumerate()
        .any(|(index, line)| index != goto_idx && line.text.contains(&reference));
    let pad = " ".repeat(loop_indent);
    let goto_pad = " ".repeat(loop_indent + 4);
    let mut out: Vec<PseudoLine> = Vec::with_capacity(lines.len() + 8);
    for (index, original) in lines.iter().enumerate() {
        if index == decl_idx {
            out.push(PseudoLine {
                addr: lines[sig_idx].addr,
                text: format!("    uint32 {flag};"),
            });
        }
        if index == do_idx {
            out.push(PseudoLine {
                addr: original.addr,
                text: format!("{pad}{flag} = 0;"),
            });
            out.push(original.clone());
            continue;
        }
        if index == goto_idx {
            let addr = original.addr;
            out.push(PseudoLine {
                addr,
                text: format!("{goto_pad}if ({condition}) {{"),
            });
            out.push(PseudoLine {
                addr,
                text: format!("{goto_pad}    {flag} = 1;"),
            });
            out.push(PseudoLine {
                addr,
                text: format!("{goto_pad}    break;"),
            });
            out.push(PseudoLine {
                addr,
                text: format!("{goto_pad}}}"),
            });
            continue;
        }
        if index == cont_start {
            out.push(PseudoLine {
                addr: original.addr,
                text: format!("{pad}if ({flag} == 0) {{"),
            });
        }
        if index == cont_end {
            out.push(PseudoLine {
                addr: lines[cont_end.saturating_sub(1)].addr,
                text: format!("{pad}}}"),
            });
        }
        if index == label_idx && !still_uses_label {
            continue;
        }
        if (cont_start..cont_end).contains(&index) && !original.text.trim().is_empty() {
            let mut shifted = original.clone();
            shifted.text = format!("    {}", original.text);
            out.push(shifted);
        } else {
            out.push(original.clone());
        }
    }
    *lines = out;
    true
}

/// First unused `vN` spelling for an inserted compiler temporary.
fn next_local_name(lines: &[PseudoLine]) -> String {
    let mut highest = 0u32;
    for line in lines {
        for token in line
            .text
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        {
            if let Some(number) = token.strip_prefix('v')
                && !number.is_empty()
                && let Ok(number) = number.parse::<u32>()
            {
                highest = highest.max(number);
            }
        }
    }
    format!("v{}", highest + 1)
}

/// Replace the raw MSVC x64 variadic home-area bookkeeping in the typed view with its C
/// spelling: a `va_list` local initialized by `va_start(ap, last_fixed)` and passed as the
/// variadic cursor. The register-level L1 view stays explicit.
///
/// The recognizer is deliberately narrow:
/// - the signature ends in `...` and names its last fixed parameter;
/// - the body stores that fixed argument to a `var_*` slot and a following `var_*` slot is
///   saved before taking its address for a simple pointer local `p = &var_slot`;
/// - any copies of `p` go to `var_*` slots that are not used afterwards, so they are just
///   the outgoing stack-argument plumbing redundant with the explicit call argument;
/// - after removing those stores, `&var_slot` is the only remaining use of the slot and
///   becomes `ap`.
///
/// A body that reuses these slots or pointers for anything else is left untouched.
fn render_variadic_home_area(lines: &mut Vec<PseudoLine>) -> bool {
    let Some(sig_idx) = lines.iter().position(|line| {
        let trimmed = line.text.trim();
        !trimmed.is_empty() && !trimmed.starts_with("//")
    }) else {
        return false;
    };
    let signature = lines[sig_idx].text.trim().to_owned();
    let Some(open) = signature.find('(') else {
        return false;
    };
    let Some(close) = signature.rfind(')') else {
        return false;
    };
    let inside = &signature[open + 1..close];
    let Some((before_ellipsis, _)) = inside.rsplit_once("...") else {
        return false;
    };
    let fixed_decl = before_ellipsis.trim_end().trim_end_matches(',').trim();
    let Some(last_fixed_decl) = fixed_decl.rsplit(',').next() else {
        return false;
    };
    let Some(last_fixed) = last_fixed_decl
        .rsplit(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .find(|token| !token.is_empty())
    else {
        return false;
    };
    let last_fixed = last_fixed.to_owned();
    let simple = |text: &str| {
        !text.is_empty()
            && text
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            && !text.as_bytes()[0].is_ascii_digit()
    };
    let Some((pointer_idx, pointer_name, slot)) = lines
        .iter()
        .enumerate()
        .skip(sig_idx + 1)
        .find_map(|(index, line)| {
            let (lhs, rhs) = plain_assignment(&line.text)?;
            let slot = rhs.strip_prefix('&')?;
            (simple(lhs) && slot.starts_with("var_") && simple(slot))
                .then(|| (index, lhs.to_owned(), slot.to_owned()))
        })
    else {
        return false;
    };
    let Some(value_idx) = lines[sig_idx + 1..pointer_idx]
        .iter()
        .rposition(|line| {
            plain_assignment(&line.text)
                .is_some_and(|(lhs, rhs)| lhs == slot && simple(rhs) && lhs.starts_with("var_"))
        })
        .map(|offset| sig_idx + 1 + offset)
    else {
        return false;
    };
    // The fixed-argument home save normally sits immediately before the first variadic
    // save: `var_50 = format; var_58 = v1;`. Removing it is safe only for that exact
    // adjacent, unconsumed store.
    let fixed_store = value_idx.checked_sub(1).filter(|&index| {
        index > sig_idx
            && plain_assignment(&lines[index].text)
                .is_some_and(|(lhs, rhs)| lhs.starts_with("var_") && rhs == last_fixed)
    });
    // Copies of the pointer local to outgoing `var_*` slots are stack-argument plumbing.
    // The direct call below must spell `&slot`, otherwise those copies could be load-bearing.
    let mut outgoing_copies = Vec::new();
    for (index, line) in lines.iter().enumerate().skip(pointer_idx + 1) {
        if !token_mentions(&line.text, &pointer_name) {
            continue;
        }
        let Some((lhs, rhs)) = plain_assignment(&line.text) else {
            return false;
        };
        if !(lhs.starts_with("var_") && rhs == pointer_name) {
            return false;
        }
        // A copied slot read after this assignment is real stack-argument plumbing; stop.
        if lines
            .iter()
            .enumerate()
            .any(|(other, probe)| other > index && token_mentions(&probe.text, lhs))
        {
            return false;
        }
        outgoing_copies.push(index);
    }
    let after_pointer = pointer_idx + 1;
    if !lines[after_pointer..]
        .iter()
        .any(|line| line.text.contains(&format!("&{slot}")))
    {
        return false;
    }
    let mut removed: HashSet<usize> = outgoing_copies.into_iter().collect();
    removed.insert(value_idx);
    removed.insert(pointer_idx);
    if let Some(index) = fixed_store {
        removed.insert(index);
    }
    let mut candidate: Vec<PseudoLine> = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        if removed.contains(&index) {
            continue;
        }
        let mut rewritten = line.clone();
        if index > pointer_idx {
            rewritten.text = rewritten.text.replace(&format!("&{slot}"), "ap");
            if token_mentions(&rewritten.text, &pointer_name)
                || token_mentions(&rewritten.text, &slot)
            {
                return false;
            }
        }
        candidate.push(rewritten);
    }
    // Drop declarations that only described the removed home-area temporaries.
    let mut index = sig_idx + 1;
    while index < candidate.len() {
        let Some(name) = crate::variables::declaration_name(candidate[index].text.trim()) else {
            break;
        };
        let used = candidate
            .iter()
            .enumerate()
            .any(|(other, line)| other != index && token_mentions(&line.text, &name));
        if used {
            index += 1;
        } else {
            candidate.remove(index);
        }
    }
    let Some(first_statement) = (sig_idx + 1..candidate.len())
        .find(|&at| crate::variables::declaration_name(candidate[at].text.trim()).is_none())
    else {
        return false;
    };
    let start_addr = candidate[sig_idx].addr;
    candidate.insert(
        first_statement,
        PseudoLine {
            addr: start_addr,
            text: "    va_list ap;".to_owned(),
        },
    );
    candidate.insert(
        first_statement + 1,
        PseudoLine {
            addr: start_addr,
            text: format!("    va_start(ap, {last_fixed});"),
        },
    );
    simplify_variadic_wrapper_locals(&mut candidate, sig_idx);
    *lines = candidate;
    true
}

/// The home-area unfolding leaves the wrapper's harmless register-shuffling locals:
/// `v4 = v3;` (a pure single-use copy) and `v6 = 0;` (a write no remaining expression
/// reads). Remove only those exact pure shapes inside a recognized variadic wrapper,
/// then drop declarations left unused, so calls no longer carry dead setup variables.
fn simplify_variadic_wrapper_locals(lines: &mut Vec<PseudoLine>, sig_idx: usize) {
    let Some(va_start) = (sig_idx + 1..lines.len())
        .find(|&index| lines[index].text.trim_start().starts_with("va_start("))
    else {
        return;
    };
    let mut declared: Vec<String> = Vec::new();
    for line in &lines[sig_idx + 1..va_start] {
        if let Some(name) = crate::variables::declaration_name(line.text.trim())
            && name != "ap"
        {
            declared.push(name.to_owned());
        }
    }
    // Propagate pure single-use copies (`v4 = v3;` then one read of `v4`) when the
    // source local is untouched between the copy and that read.
    loop {
        let body_start = va_start + 1;
        let mut changed = false;
        for copy in body_start..lines.len() {
            let Some((lhs, rhs)) = plain_assignment(&lines[copy].text) else {
                continue;
            };
            if !declared.iter().any(|name| name == lhs) || !plain_identifier(rhs) {
                continue;
            }
            let uses: Vec<usize> = (body_start..lines.len())
                .filter(|&index| index != copy && token_mentions(&lines[index].text, lhs))
                .collect();
            if uses.len() != 1 || uses[0] <= copy {
                continue;
            }
            let use_index = uses[0];
            if lines[copy + 1..use_index]
                .iter()
                .any(|line| token_mentions(&line.text, rhs))
            {
                continue;
            }
            lines[use_index].text = replace_identifier(&lines[use_index].text, lhs, rhs);
            lines.remove(copy);
            changed = true;
            break;
        }
        if !changed {
            break;
        }
    }
    // A pure write whose local is never read afterwards is dead setup (`v6 = 0;`).
    loop {
        let body_start = va_start + 1;
        let mut changed = false;
        for index in body_start..lines.len() {
            let Some((lhs, rhs)) = plain_assignment(&lines[index].text) else {
                continue;
            };
            if !declared.iter().any(|name| name == lhs) {
                continue;
            }
            let pure_rhs = plain_identifier(rhs)
                || rhs
                    .strip_prefix('-')
                    .unwrap_or(rhs)
                    .strip_prefix("0x")
                    .is_some_and(|digits| {
                        !digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_hexdigit())
                    })
                || rhs.chars().all(|ch| ch.is_ascii_digit());
            if !pure_rhs {
                continue;
            }
            let read_elsewhere = (body_start..lines.len())
                .any(|other| other != index && token_mentions(&lines[other].text, lhs));
            if read_elsewhere {
                continue;
            }
            lines.remove(index);
            changed = true;
            break;
        }
        if !changed {
            break;
        }
    }
    // Drop declarations left with no remaining body mention.
    let mut index = sig_idx + 1;
    while index < lines.len() {
        if lines[index].text.trim_start().starts_with("va_start(") {
            break;
        }
        let Some(name) = crate::variables::declaration_name(lines[index].text.trim()) else {
            index += 1;
            continue;
        };
        let used = lines
            .iter()
            .enumerate()
            .any(|(other, line)| other != index && token_mentions(&line.text, &name));
        if used {
            index += 1;
        } else {
            lines.remove(index);
        }
    }
}

fn plain_identifier(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        && !text.as_bytes()[0].is_ascii_digit()
}

fn replace_identifier(text: &str, from: &str, to: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut token = String::new();
    let flush = |out: &mut String, token: &mut String| {
        if token.is_empty() {
            return;
        }
        if token == from {
            out.push_str(to);
        } else {
            out.push_str(token);
        }
        token.clear();
    };
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            token.push(ch);
        } else {
            flush(&mut out, &mut token);
            out.push(ch);
        }
    }
    flush(&mut out, &mut token);
    out
}

fn token_mentions(text: &str, name: &str) -> bool {
    text.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .any(|token| token == name)
}

/// Turn SSE/AVX instructions that stayed `__asm("…")` into ordinary C intrinsic
/// assignments in the typed view, so value recovery can name their results:
/// `pcmpeqb xmm0, xmm1` → `xmm0 = _mm_cmpeq_epi8(xmm0, xmm1);`,
/// `pcmpeqb xmm0, [rax]` → `xmm0 = _mm_cmpeq_epi8(xmm0, *(__m128*)(rax));`,
/// `pmovmskb eax, xmm0` → `eax = _mm_movemask_epi8(xmm0);`.
///
/// Only exact known forms are lowered, and an XMM value written by any asm that stays
/// unlowered is tainted until a modeled ordinary assignment overwrites it. Lowering a
/// reader of that tainted register would make value recovery use the pre-asm variable
/// (the asm write is invisible to it), silently changing the expression's meaning; such
/// readers stay `__asm`. A pure single-register memory source `[rax]` is safe to spell as
/// `*(__m128*)(rax)`; complex memory addressing, YMM/ZMM widths, flag-setting string
/// compares (`pcmpistri`), indirect jumps and side-effecting instructions stay asm.
fn lower_vector_pseudo_intrinsics(lines: &mut [PseudoLine]) -> usize {
    let mut lowered = 0usize;
    let mut tainted = 0u16;
    for line in lines.iter_mut() {
        let trimmed = line.text.trim();
        let Some(body) = trimmed
            .strip_prefix("__asm(\"")
            .and_then(|rest| rest.strip_suffix("\");"))
        else {
            // A modeled ordinary assignment to an XMM register overwrites any unknown
            // asm-produced value; later readers may be lowered again.
            if let Some((lhs, _)) = trimmed
                .strip_suffix(';')
                .and_then(|statement| statement.split_once(" = "))
                && let Some(index) = xmm_index(lhs.trim())
            {
                tainted &= !(1 << index);
            }
            continue;
        };
        if body.contains('\\') || body.contains('"') {
            continue;
        }
        if let Some((replacement, dest)) = vector_intrinsic_replacement(body, tainted) {
            if let Some(index) = dest {
                tainted &= !(1 << index);
            }
            let indent = " ".repeat(leading_spaces(&line.text));
            line.text = format!("{indent}{replacement};");
            lowered += 1;
            continue;
        }
        if let Some(index) = unlowered_xmm_destination(body) {
            tainted |= 1 << index;
        }
    }
    lowered
}

/// A conditional move leaves its destination register in an unknown blend of the old and
/// source values. Value recovery cannot name that merge, so every later use otherwise stays
/// a raw register and is reported separately. Leave the asm intact but add a post-cmov
/// self-assignment: recovery turns it into one named local (`v = rdx;`), preserving the real
/// asm boundary while all subsequent moves/stores share that single boundary value.
fn capture_conditional_move_outputs(lines: &mut Vec<PseudoLine>) -> usize {
    let mut captured = 0usize;
    let mut index = 0usize;
    while index < lines.len() {
        let body = lines[index]
            .text
            .trim()
            .strip_prefix("__asm(\"")
            .and_then(|rest| rest.strip_suffix("\");"));
        let Some(body) = body else {
            index += 1;
            continue;
        };
        let mut words = body.split_whitespace();
        let Some(mnemonic) = words.next() else {
            index += 1;
            continue;
        };
        if !mnemonic.starts_with("cmov") {
            index += 1;
            continue;
        }
        let operand_text = words.collect::<Vec<_>>().join(" ");
        let Some((destination, _source)) = operand_text.split_once(',') else {
            index += 1;
            continue;
        };
        let destination = destination.trim();
        if destination.contains(['[', ']', ' ']) || wide_register_base(destination).is_none() {
            index += 1;
            continue;
        }
        let Some(base) = wide_register_base(destination) else {
            index += 1;
            continue;
        };
        let wide = wide_register(destination).unwrap_or(destination);
        // Only materialize when the first later C mention reads the merged value. If the
        // destination is fully overwritten first, a capture would add a warning without
        // carrying any value forward.
        let mut used_later = false;
        for line in &lines[index + 1..] {
            let text = line.text.trim();
            if text.starts_with("__asm(") || !mentions_register_base(text, base) {
                continue;
            }
            used_later = match plain_assignment(text) {
                Some((lhs, rhs)) if wide_register_base(lhs) == Some(base) => {
                    mentions_register_base(rhs, base)
                }
                _ => true,
            };
            break;
        }
        if !used_later {
            index += 1;
            continue;
        }
        let indent = " ".repeat(leading_spaces(&lines[index].text));
        let addr = lines[index].addr;
        lines.insert(
            index + 1,
            PseudoLine {
                addr,
                text: format!("{indent}{wide} = {wide};"),
            },
        );
        captured += 1;
        index += 2;
    }
    captured
}

/// One-operand `mul`/`imul` produce a double-width product in RDX:RAX, and dword
/// `div`/`idiv` consume EDX:EAX and leave quotient/remainder in RAX/RDX. In typed L2 those
/// implicit outputs otherwise survive as raw-register captures (`v = rdx; ... rax ...`)
/// even though the compiler used them only for ordinary wide arithmetic. Express the
/// register forms as explicit assignments so value recovery can name both halves. Memory
/// operands, qword division and multi-operand IMUL are intentionally left as inline asm.
fn lower_wide_integer_asm(lines: &mut Vec<PseudoLine>) -> usize {
    const GPR64: [&str; 16] = [
        "rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rbp", "rsp", "r8", "r9", "r10", "r11", "r12",
        "r13", "r14", "r15",
    ];
    const GPR32: [&str; 16] = [
        "eax", "ebx", "ecx", "edx", "esi", "edi", "ebp", "esp", "r8d", "r9d", "r10d", "r11d",
        "r12d", "r13d", "r14d", "r15d",
    ];
    let mut lowered = 0usize;
    let mut index = 0usize;
    while index < lines.len() {
        let Some(body) = lines[index]
            .text
            .trim()
            .strip_prefix("__asm(\"")
            .and_then(|rest| rest.strip_suffix("\");"))
        else {
            index += 1;
            continue;
        };
        if body.contains('\\') || body.contains('"') {
            index += 1;
            continue;
        }
        let mut words = body.split_whitespace();
        let Some(mnemonic) = words.next() else {
            index += 1;
            continue;
        };
        if !matches!(mnemonic, "mul" | "imul" | "div" | "idiv") {
            index += 1;
            continue;
        }
        let operand = words.collect::<Vec<_>>().join(" ");
        if operand.is_empty() || operand.contains(',') {
            index += 1;
            continue;
        }
        let single_operand = !operand.contains(' ');
        let statements: Vec<String> = if matches!(mnemonic, "div" | "idiv") {
            let divisor64 = if GPR64.contains(&operand.as_str()) {
                Some(operand.clone())
            } else {
                operand
                    .strip_prefix("qword ptr ")
                    .and_then(memory_address_expr)
                    .map(|address| format!("*(u64*)({address})"))
            };
            if let Some(divisor) = divisor64 {
                if !has_visible_register_setup(lines, index, &["rax", "eax"])
                    || !has_visible_register_setup(lines, index, &["rdx", "edx"])
                {
                    index += 1;
                    continue;
                }
                let (intrinsic, temporary) = if mnemonic == "div" {
                    ("_udiv128", "udiv128_rem")
                } else {
                    ("_div128", "idiv128_rem")
                };
                vec![
                    format!("rax = {intrinsic}(rdx, rax, {divisor}, &{temporary});"),
                    format!("rdx = {temporary};"),
                ]
            } else if !GPR32.contains(&operand.as_str())
                || operand == "edx"
                || !has_visible_register_setup(lines, index, &["edx", "rdx"])
            {
                index += 1;
                continue;
            } else if mnemonic == "div" {
                vec![
                    "rax = (((uint64)(uint32)edx << 0x20) | (uint32)eax);".to_owned(),
                    format!("rdx = (uint64)((uint32)(rax % (uint64)(uint32){operand}));"),
                    format!("rax = (rax / (uint64)(uint32){operand});"),
                ]
            } else {
                vec![
                    "rax = (((uint64)(uint32)edx << 0x20) | (uint32)eax);".to_owned(),
                    format!("rdx = (uint64)((uint32)((int64)rax % (int64)(int32){operand}));"),
                    format!("rax = (uint64)((uint32)((int64)rax / (int64)(int32){operand}));"),
                ]
            }
        } else if single_operand && GPR64.contains(&operand.as_str()) {
            let high = if mnemonic == "mul" {
                "__umulh"
            } else {
                "__mulh"
            };
            vec![
                format!("rdx = {high}(rax, {operand});"),
                format!("rax = (rax * {operand});"),
            ]
        } else if single_operand && GPR32.contains(&operand.as_str()) {
            if mnemonic == "mul" {
                let product = format!("((uint64)(uint32)eax * (uint64)(uint32){operand})");
                vec![
                    format!("rdx = ({product} >> 0x20);"),
                    format!("rax = (uint64)((uint32)eax * (uint32){operand});"),
                ]
            } else {
                let product = format!("((int64)(int32)eax * (int64)(int32){operand})");
                vec![
                    format!("rdx = (uint64)((uint32)({product} >> 0x20));"),
                    format!("rax = (uint64)(uint32){product};"),
                ]
            }
        } else {
            index += 1;
            continue;
        };
        let indent = " ".repeat(leading_spaces(&lines[index].text));
        let addr = lines[index].addr;
        let replacement: Vec<PseudoLine> = statements
            .into_iter()
            .map(|statement| PseudoLine {
                addr,
                text: format!("{indent}{statement}"),
            })
            .collect();
        let added = replacement.len();
        lines.splice(index..=index, replacement);
        lowered += 1;
        index += added;
    }
    lowered
}

/// Memory `xchg` and `lock cmpxchg` are atomic read-modify-write operations. Their explicit
/// memory operand and register source make them directly expressible with the standard
/// MSVC interlocked intrinsics, unlike multi-output CPUID. Lower only the simple forms:
/// plain-GPR/absolute address and a 32/64-bit plain register source. Register-only forms,
/// addressing with segments/complex expressions and `cmpxchg8b/16b` stay as inline asm.
fn lower_atomic_intrinsic_asm(lines: &mut [PseudoLine]) -> usize {
    const GPR64: [&str; 16] = [
        "rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rbp", "rsp", "r8", "r9", "r10", "r11", "r12",
        "r13", "r14", "r15",
    ];
    const GPR32: [&str; 16] = [
        "eax", "ebx", "ecx", "edx", "esi", "edi", "ebp", "esp", "r8d", "r9d", "r10d", "r11d",
        "r12d", "r13d", "r14d", "r15d",
    ];
    let mut lowered = 0usize;
    for line in lines.iter_mut() {
        let Some(body) = line
            .text
            .trim()
            .strip_prefix("__asm(\"")
            .and_then(|rest| rest.strip_suffix("\");"))
        else {
            continue;
        };
        if body.contains('\\') || body.contains('"') {
            continue;
        }
        let mut words = body.split_whitespace();
        let Some(first) = words.next() else {
            continue;
        };
        let (mnemonic, operand_text) = if first == "lock" {
            let Some(mnemonic) = words.next() else {
                continue;
            };
            (mnemonic, words.collect::<Vec<_>>().join(" "))
        } else {
            (first, words.collect::<Vec<_>>().join(" "))
        };
        if !matches!(mnemonic, "cmpxchg" | "xchg") {
            continue;
        }
        let Some((destination, source)) = operand_text.split_once(',') else {
            continue;
        };
        let destination = destination.trim();
        let source = source.trim();
        let Some(address) = memory_address_expr(destination) else {
            continue;
        };
        let (width, pointer) = if GPR64.contains(&source) {
            (64, "int64*")
        } else if GPR32.contains(&source) {
            (32, "int32*")
        } else {
            continue;
        };
        let (result, intrinsic) = match (mnemonic, width) {
            ("cmpxchg", 32) => ("eax", "_InterlockedCompareExchange"),
            ("cmpxchg", 64) => ("rax", "_InterlockedCompareExchange64"),
            ("xchg", 32) => (source, "_InterlockedExchange"),
            ("xchg", 64) => (source, "_InterlockedExchange64"),
            _ => continue,
        };
        let indent = " ".repeat(leading_spaces(&line.text));
        line.text = if mnemonic == "cmpxchg" {
            format!("{indent}{result} = {intrinsic}(({pointer})({address}), {source}, {result});")
        } else {
            format!("{indent}{result} = {intrinsic}(({pointer})({address}), {source});")
        };
        lowered += 1;
    }
    lowered
}

/// Render MXCSR saves with `_mm_getcsr()`. Compiler-generated rounding-mode helpers store
/// into a local `[rsp+disp]` slot; map that slot to the structurer's `var_disp` local so no
/// raw stack register leaks into the body. The matching load is handled after value
/// recovery, where its slot has been renamed alongside the surrounding statements.
fn lower_mxcsr_intrinsics(lines: &mut [PseudoLine]) -> usize {
    let mut lowered = 0usize;
    for line in lines.iter_mut() {
        let Some(body) = line
            .text
            .trim()
            .strip_prefix("__asm(\"")
            .and_then(|rest| rest.strip_suffix("\");"))
        else {
            continue;
        };
        if body.contains('\\') || body.contains('"') {
            continue;
        }
        let Some(operand) = body.strip_prefix("stmxcsr ") else {
            continue;
        };
        let operand = operand.trim();
        let slot = operand
            .strip_prefix("[rsp+")
            .and_then(|rest| rest.strip_suffix(']'))
            .and_then(|offset| {
                offset
                    .strip_prefix("0x")
                    .and_then(|digits| u32::from_str_radix(digits, 16).ok())
            })
            .map(|offset| format!("var_{offset:x}"));
        let address = match memory_address_expr(operand) {
            Some(address) => address,
            None => continue,
        };
        let indent = " ".repeat(leading_spaces(&line.text));
        let target = slot.unwrap_or_else(|| format!("*(u32*)({address})"));
        line.text = format!("{indent}{target} = _mm_getcsr();");
        lowered += 1;
    }
    lowered
}

/// CPUID writes EAX/EBX/ECX/EDX and XGETBV writes EAX/EDX, so the ordinary assignment
/// machinery cannot name their outputs. Rewrite only sites whose accumulator/index inputs
/// are visibly initialized in the same block, using the standard MSVC intrinsics. A
/// synthetic `cpuid_regs` array carries CPUID's four results; its declaration is added
/// after value recovery (the undeclared name is opaque to that pass and stays unchanged).
fn lower_cpuid_xgetbv_intrinsics(lines: &mut Vec<PseudoLine>) -> usize {
    let mut lowered = 0usize;
    let mut index = 0usize;
    while index < lines.len() {
        let Some(body) = lines[index]
            .text
            .trim()
            .strip_prefix("__asm(\"")
            .and_then(|rest| rest.strip_suffix("\");"))
        else {
            index += 1;
            continue;
        };
        if body.contains('\\') || body.contains('"') {
            index += 1;
            continue;
        }
        let statements: Vec<String> = match body {
            "cpuid" if has_visible_register_setup(lines, index, &["eax", "rax"]) => {
                let subleaf = if has_visible_register_setup(lines, index, &["ecx", "rcx"]) {
                    "ecx".to_owned()
                } else if matches!(
                    visible_register_constant(lines, index, &["eax", "rax"]),
                    Some(0 | 1)
                ) {
                    // Basic leaves 0 and 1 ignore the ECX subleaf; pass explicit zero when
                    // the emitter folded away the setup instead of inventing a stale local.
                    "0".to_owned()
                } else {
                    index += 1;
                    continue;
                };
                vec![
                    format!("__cpuidex(cpuid_regs, eax, {subleaf});"),
                    "eax = cpuid_regs[0];".to_owned(),
                    "ebx = cpuid_regs[1];".to_owned(),
                    "ecx = cpuid_regs[2];".to_owned(),
                    "edx = cpuid_regs[3];".to_owned(),
                ]
            }
            "xgetbv" if has_visible_register_setup(lines, index, &["ecx", "rcx"]) => vec![
                "rax = _xgetbv(ecx);".to_owned(),
                "rdx = (uint32)(rax >> 0x20);".to_owned(),
                "rax = (uint32)rax;".to_owned(),
            ],
            _ => {
                index += 1;
                continue;
            }
        };
        let indent = " ".repeat(leading_spaces(&lines[index].text));
        let addr = lines[index].addr;
        let replacement: Vec<PseudoLine> = statements
            .into_iter()
            .map(|statement| PseudoLine {
                addr,
                text: format!("{indent}{statement}"),
            })
            .collect();
        let added = replacement.len();
        lines.splice(index..=index, replacement);
        lowered += 1;
        index += added;
    }
    lowered
}

/// Insert a declaration for a synthetic intrinsic result buffer after value recovery, just
/// after the declarations that recovery emitted at the top of the function.
fn declare_intrinsic_temporary(lines: &mut Vec<PseudoLine>, name: &str, declaration: &str) {
    if !lines.iter().any(|line| token_mentions(&line.text, name)) {
        return;
    }
    let Some(signature) = lines.iter().position(|line| {
        let trimmed = line.text.trim_start();
        !trimmed.starts_with("//") && line.text.trim_end().ends_with(") {")
    }) else {
        return;
    };
    let indent = " ".repeat(leading_spaces(&lines[signature].text) + 4);
    let mut insert = signature + 1;
    while insert < lines.len()
        && crate::variables::declaration_name(lines[insert].text.trim()).is_some()
    {
        insert += 1;
    }
    let addr = lines[signature].addr;
    lines.insert(
        insert,
        PseudoLine {
            addr,
            text: format!("{indent}{declaration}"),
        },
    );
}

/// Replace `ldmxcsr [rsp+disp]` after stack slots have been declared and before user/frame
/// renaming. It is a pure write of the named local into MXCSR, so it must not be represented
/// as a value-returning C call during recovery (that would falsely make the preceding EAX
/// value look like the intrinsic's return).
fn lower_ldmxcsr_intrinsics(lines: &mut [PseudoLine]) -> usize {
    let mut lowered = 0usize;
    for line in lines.iter_mut() {
        let Some(operand) = line
            .text
            .trim()
            .strip_prefix("__asm(\"ldmxcsr ")
            .and_then(|rest| rest.strip_suffix("\");"))
        else {
            continue;
        };
        let Some(slot) = operand
            .trim()
            .strip_prefix("[rsp+")
            .and_then(|rest| rest.strip_suffix(']'))
            .and_then(|offset| {
                offset
                    .strip_prefix("0x")
                    .and_then(|digits| u32::from_str_radix(digits, 16).ok())
            })
        else {
            continue;
        };
        let indent = " ".repeat(leading_spaces(&line.text));
        line.text = format!("{indent}_mm_setcsr(var_{slot:x});");
        lowered += 1;
    }
    lowered
}

/// Whether one of `names` is visibly assigned earlier in the same enclosing block (without
/// crossing a closing/else/label boundary). Implicit-input instructions must not be
/// lowered when the emitter omitted the setup: the resulting C expression would reference
/// a stale or uninitialized local.
fn has_visible_register_setup(lines: &[PseudoLine], index: usize, names: &[&str]) -> bool {
    let indent = leading_spaces(&lines[index].text);
    for line in lines[..index].iter().rev() {
        let text = line.text.trim();
        if text.is_empty() {
            continue;
        }
        let line_indent = leading_spaces(&line.text);
        if line_indent < indent {
            break;
        }
        if line_indent == indent
            && (text.starts_with('}')
                || text.starts_with("else")
                || text.starts_with("case ")
                || text.starts_with("default:"))
        {
            break;
        }
        if line_indent == indent
            && let Some((lhs, _)) = plain_assignment(text)
            && names.contains(&lhs)
        {
            return true;
        }
    }
    false
}

/// Value of the nearest visible plain assignment to one of `names` in the same block, when
/// that assignment is a literal. Used for CPUID leaves where a missing subleaf is irrelevant.
fn visible_register_constant(lines: &[PseudoLine], index: usize, names: &[&str]) -> Option<u64> {
    let indent = leading_spaces(&lines[index].text);
    for line in lines[..index].iter().rev() {
        let text = line.text.trim();
        if text.is_empty() {
            continue;
        }
        let line_indent = leading_spaces(&line.text);
        if line_indent < indent {
            break;
        }
        if line_indent == indent
            && (text.starts_with('}')
                || text.starts_with("else")
                || text.starts_with("case ")
                || text.starts_with("default:"))
        {
            break;
        }
        if line_indent == indent
            && let Some((lhs, rhs)) = plain_assignment(text)
            && names.contains(&lhs)
        {
            return parse_constant(rhs);
        }
    }
    None
}

fn xmm_index(text: &str) -> Option<u8> {
    text.strip_prefix("xmm")
        .and_then(|digits| digits.parse::<u8>().ok())
        .filter(|number| *number < 16)
}

/// Parse an iced x86 memory operand (`[r9+rax*8+0x10]`, `[rsp+0x20]`, `[0x14001ec00]`)
/// into an ordinary parenthesised C address expression. Only plain GPR base/index/scale
/// arithmetic is accepted; segments, pointers and non-address syntax stay asm.
fn memory_address_expr(operand: &str) -> Option<String> {
    let inner = operand.strip_prefix('[')?.strip_suffix(']')?;
    if inner.is_empty() || inner.contains(':') || inner.contains(' ') {
        return None;
    }
    const GPRS: [&str; 16] = [
        "rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rbp", "rsp", "r8", "r9", "r10", "r11", "r12",
        "r13", "r14", "r15",
    ];
    let mut terms: Vec<(bool, &str)> = Vec::new();
    let bytes = inner.as_bytes();
    let mut start = 0usize;
    let mut positive = true;
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'+' || bytes[index] == b'-' {
            if index == start {
                return None;
            }
            terms.push((positive, &inner[start..index]));
            positive = bytes[index] == b'+';
            start = index + 1;
        }
        index += 1;
    }
    if start == inner.len() {
        return None;
    }
    terms.push((positive, &inner[start..]));
    let number = |text: &str| {
        text.strip_prefix("0x")
            .and_then(|digits| u64::from_str_radix(digits, 16).ok())
            .or_else(|| text.parse::<u64>().ok())
    };
    let mut expression: Option<String> = None;
    for (is_positive, term) in terms {
        let part = if let Some((register, scale)) = term.split_once('*') {
            if !GPRS.contains(&register) || !matches!(scale, "1" | "2" | "4" | "8") {
                return None;
            }
            if scale == "1" {
                format!("({register} * 1)")
            } else {
                format!("({register} * {scale})")
            }
        } else if GPRS.contains(&term) || number(term).is_some() {
            term.to_owned()
        } else {
            return None;
        };
        expression = Some(match expression {
            Some(previous) if is_positive => format!("({previous} + {part})"),
            Some(previous) => format!("({previous} - {part})"),
            None if is_positive => part,
            None => format!("(-{part})"),
        });
    }
    expression
}

/// Source operand of a lowered vector intrinsic: an untainted XMM register, or a simple
/// plain-GPR memory load as a 128-bit vector value.
fn vector_source_expr(text: &str, tainted: u16) -> Option<String> {
    if let Some(index) = xmm_index(text) {
        return (tainted & (1 << index) == 0).then(|| text.to_owned());
    }
    memory_address_expr(text).map(|address| format!("*(__m128*)({address})"))
}

/// XMM register written by an asm instruction that we did not lower. Reads, compares
/// and stores leave their source XMM registers unchanged; only a register destination
/// taints the register for subsequent lowering decisions.
fn unlowered_xmm_destination(body: &str) -> Option<u8> {
    let mut words = body.split_whitespace();
    let mnemonic = words.next()?.to_ascii_lowercase();
    let operand_text = words.collect::<Vec<_>>().join(" ");
    let first = vector_operands(operand_text.trim()).into_iter().next()?;
    let index = xmm_index(first)?;
    let reads_only = mnemonic.starts_with('j')
        || mnemonic == "if"
        || mnemonic.starts_with("comis")
        || mnemonic.starts_with("ucomis")
        || mnemonic.starts_with("vcomis")
        || mnemonic.starts_with("vucomis")
        || mnemonic.starts_with("ptest")
        || mnemonic.starts_with("vptest")
        || mnemonic.starts_with("pcmpistr")
        || mnemonic.starts_with("pcmpestr");
    (!reads_only).then_some(index)
}

fn vector_intrinsic_replacement(body: &str, tainted: u16) -> Option<(String, Option<u8>)> {
    let mut words = body.split_whitespace();
    let mnemonic = words.next()?.to_ascii_lowercase();
    let operand_text = words.collect::<Vec<_>>().join(" ");
    let operands = vector_operands(operand_text.trim());
    let is_gpr32 = |text: &str| {
        matches!(
            text,
            "eax"
                | "ebx"
                | "ecx"
                | "edx"
                | "esi"
                | "edi"
                | "r8d"
                | "r9d"
                | "r10d"
                | "r11d"
                | "r12d"
                | "r13d"
                | "r14d"
                | "r15d"
        )
    };
    let is_gpr64 = |text: &str| {
        matches!(
            text,
            "rax"
                | "rbx"
                | "rcx"
                | "rdx"
                | "rsi"
                | "rdi"
                | "rbp"
                | "rsp"
                | "r8"
                | "r9"
                | "r10"
                | "r11"
                | "r12"
                | "r13"
                | "r14"
                | "r15"
        )
    };
    // Legacy SSE destination is also its first source; VEX has an explicit third operand.
    let binary = |intrinsic: &str, operands: &[&str]| -> Option<(String, Option<u8>)> {
        match operands {
            [dest, rhs] => {
                let index = xmm_index(dest)?;
                let lhs = vector_source_expr(dest, tainted)?;
                let rhs = vector_source_expr(rhs, tainted)?;
                Some((format!("{dest} = {intrinsic}({lhs}, {rhs})"), Some(index)))
            }
            [dest, lhs, rhs] => {
                let index = xmm_index(dest)?;
                // Three-operand VEX forms overwrite the destination without reading its
                // previous value, so a tainted destination is safely replaced here.
                let lhs = vector_source_expr(lhs, tainted)?;
                let rhs = vector_source_expr(rhs, tainted)?;
                Some((format!("{dest} = {intrinsic}({lhs}, {rhs})"), Some(index)))
            }
            _ => None,
        }
    };
    let shuffle = |intrinsic: &str, operands: &[&str]| -> Option<(String, Option<u8>)> {
        let [dest, src, immediate] = operands else {
            return None;
        };
        let index = xmm_index(dest)?;
        if !immediate.starts_with("0x") {
            return None;
        }
        let src = vector_source_expr(src, tainted)?;
        Some((
            format!("{dest} = {intrinsic}({src}, {immediate})"),
            Some(index),
        ))
    };
    let shift = |intrinsic: &str, operands: &[&str]| -> Option<(String, Option<u8>)> {
        let [dest, immediate] = operands else {
            return None;
        };
        let index = xmm_index(dest)?;
        if tainted & (1 << index) != 0 || !immediate.starts_with("0x") {
            return None;
        }
        Some((
            format!("{dest} = {intrinsic}({dest}, {immediate})"),
            Some(index),
        ))
    };
    let vex_shift = |intrinsic: &str, operands: &[&str]| -> Option<(String, Option<u8>)> {
        let [dest, src, immediate] = operands else {
            return None;
        };
        let index = xmm_index(dest)?;
        if !immediate.starts_with("0x") {
            return None;
        }
        let src = vector_source_expr(src, tainted)?;
        Some((
            format!("{dest} = {intrinsic}({src}, {immediate})"),
            Some(index),
        ))
    };
    // Scalar double/single operations read only the low lane of a memory operand, so a
    // memory source is loaded as f64/f32 rather than the 16-byte vector cast.
    let scalar_source = |text: &str, cast: &str| -> Option<String> {
        if xmm_index(text).is_some() {
            return vector_source_expr(text, tainted);
        }
        memory_address_expr(text).map(|address| format!("*({cast}*)({address})"))
    };
    let scalar_binary =
        |intrinsic: &str, cast: &str, operands: &[&str]| -> Option<(String, Option<u8>)> {
            match operands {
                [dest, rhs] => {
                    let index = xmm_index(dest)?;
                    let lhs = scalar_source(dest, cast)?;
                    let rhs = scalar_source(rhs, cast)?;
                    Some((format!("{dest} = {intrinsic}({lhs}, {rhs})"), Some(index)))
                }
                [dest, lhs, rhs] => {
                    let index = xmm_index(dest)?;
                    let lhs = scalar_source(lhs, cast)?;
                    let rhs = scalar_source(rhs, cast)?;
                    Some((format!("{dest} = {intrinsic}({lhs}, {rhs})"), Some(index)))
                }
                _ => None,
            }
        };
    // FMA 213: dest = dest*src2 + src3; 231: dest = src2*src3 + dest;
    // 132: dest = dest*src3 + src2. All three read the old destination.
    let fma = |intrinsic: &str,
               cast: &str,
               order: u16,
               operands: &[&str]|
     -> Option<(String, Option<u8>)> {
        let [dest, src2, src3] = operands else {
            return None;
        };
        let index = xmm_index(dest)?;
        let old = scalar_source(dest, cast)?;
        let src2 = scalar_source(src2, cast)?;
        let src3 = scalar_source(src3, cast)?;
        let call = match order {
            213 => format!("{intrinsic}({old}, {src2}, {src3})"),
            231 => format!("{intrinsic}({src2}, {src3}, {old})"),
            132 => format!("{intrinsic}({old}, {src3}, {src2})"),
            _ => return None,
        };
        Some((format!("{dest} = {call}"), Some(index)))
    };
    let vector_move = |operands: &[&str]| -> Option<(String, Option<u8>)> {
        let [dest, src] = operands else {
            return None;
        };
        if let Some(dest_index) = xmm_index(dest) {
            if let Some(src_index) = xmm_index(src) {
                if tainted & (1 << src_index) != 0 {
                    return None;
                }
                return Some((format!("{dest} = {src}"), Some(dest_index)));
            }
            let address = memory_address_expr(src)?;
            return Some((format!("{dest} = *(__m128*)({address})"), Some(dest_index)));
        }
        let source_index = xmm_index(src)?;
        if tainted & (1 << source_index) != 0 {
            return None;
        }
        let address = memory_address_expr(dest)?;
        Some((format!("*(__m128*)({address}) = {src}"), None))
    };
    match mnemonic.as_str() {
        "pcmpeqb" => binary("_mm_cmpeq_epi8", &operands),
        "pcmpeqw" => binary("_mm_cmpeq_epi16", &operands),
        "pcmpeqd" => binary("_mm_cmpeq_epi32", &operands),
        "pcmpeqq" => binary("_mm_cmpeq_epi64", &operands),
        "pcmpgtb" => binary("_mm_cmpgt_epi8", &operands),
        "pcmpgtw" => binary("_mm_cmpgt_epi16", &operands),
        "pcmpgtd" => binary("_mm_cmpgt_epi32", &operands),
        "pcmpgtq" => binary("_mm_cmpgt_epi64", &operands),
        "vpcmpeqb" | "vpcmpeqw" | "vpcmpeqd" | "vpcmpeqq" | "vpcmpgtb" | "vpcmpgtw"
        | "vpcmpgtd" | "vpcmpgtq" => {
            let intrinsic = match mnemonic.as_str() {
                "vpcmpeqb" => "_mm_cmpeq_epi8",
                "vpcmpeqw" => "_mm_cmpeq_epi16",
                "vpcmpeqd" => "_mm_cmpeq_epi32",
                "vpcmpeqq" => "_mm_cmpeq_epi64",
                "vpcmpgtb" => "_mm_cmpgt_epi8",
                "vpcmpgtw" => "_mm_cmpgt_epi16",
                "vpcmpgtd" => "_mm_cmpgt_epi32",
                _ => "_mm_cmpgt_epi64",
            };
            binary(intrinsic, &operands)
        }
        "pmovmskb" | "vpmovmskb" => {
            let [dest, src] = operands.as_slice() else {
                return None;
            };
            let index = xmm_index(src)?;
            (is_gpr32(dest) && tainted & (1 << index) == 0)
                .then(|| (format!("{dest} = _mm_movemask_epi8({src})"), None))
        }
        "pshufd" => shuffle("_mm_shuffle_epi32", &operands),
        "pshuflw" => shuffle("_mm_shufflelo_epi16", &operands),
        "pshufhw" => shuffle("_mm_shufflehi_epi16", &operands),
        "vpshufd" | "vpshuflw" | "vpshufhw" => {
            let intrinsic = match mnemonic.as_str() {
                "vpshufd" => "_mm_shuffle_epi32",
                "vpshuflw" => "_mm_shufflelo_epi16",
                _ => "_mm_shufflehi_epi16",
            };
            let [dest, src, immediate] = operands.as_slice() else {
                return None;
            };
            let index = xmm_index(dest)?;
            if tainted & (1 << index) != 0 || !immediate.starts_with("0x") {
                return None;
            }
            let src = vector_source_expr(src, tainted)?;
            Some((
                format!("{dest} = {intrinsic}({src}, {immediate})"),
                Some(index),
            ))
        }
        "punpcklbw" => binary("_mm_unpacklo_epi8", &operands),
        "punpcklwd" => binary("_mm_unpacklo_epi16", &operands),
        "punpckldq" => binary("_mm_unpacklo_epi32", &operands),
        "punpcklqdq" => binary("_mm_unpacklo_epi64", &operands),
        "punpckhbw" => binary("_mm_unpackhi_epi8", &operands),
        "punpckhwd" => binary("_mm_unpackhi_epi16", &operands),
        "punpckhdq" => binary("_mm_unpackhi_epi32", &operands),
        "punpckhqdq" => binary("_mm_unpackhi_epi64", &operands),
        "vpunpcklbw" | "vpunpcklwd" | "vpunpckldq" | "vpunpcklqdq" | "vpunpckhbw"
        | "vpunpckhwd" | "vpunpckhdq" | "vpunpckhqdq" => {
            let intrinsic = match &mnemonic[1..] {
                "punpcklbw" => "_mm_unpacklo_epi8",
                "punpcklwd" => "_mm_unpacklo_epi16",
                "punpckldq" => "_mm_unpacklo_epi32",
                "punpcklqdq" => "_mm_unpacklo_epi64",
                "punpckhbw" => "_mm_unpackhi_epi8",
                "punpckhwd" => "_mm_unpackhi_epi16",
                "punpckhdq" => "_mm_unpackhi_epi32",
                _ => "_mm_unpackhi_epi64",
            };
            binary(intrinsic, &operands)
        }
        "por" | "pand" | "pxor" | "orps" | "andps" | "xorps" | "andpd" | "orpd" | "xorpd"
        | "andnps" | "andnpd" => {
            let intrinsic = match mnemonic.as_str() {
                "por" => "_mm_or_si128",
                "pand" => "_mm_and_si128",
                "pxor" => "_mm_xor_si128",
                "orps" => "_mm_or_ps",
                "andps" => "_mm_and_ps",
                "xorps" => "_mm_xor_ps",
                "andpd" => "_mm_and_pd",
                "orpd" => "_mm_or_pd",
                "xorpd" => "_mm_xor_pd",
                "andnps" => "_mm_andnot_ps",
                _ => "_mm_andnot_pd",
            };
            binary(intrinsic, &operands)
        }
        "vpor" | "vpand" | "vpxor" | "vorps" | "vandps" | "vxorps" | "vandpd" | "vorpd"
        | "vxorpd" => {
            let intrinsic = match mnemonic.as_str() {
                "vpor" => "_mm_or_si128",
                "vpand" => "_mm_and_si128",
                "vpxor" => "_mm_xor_si128",
                "vorps" => "_mm_or_ps",
                "vandps" => "_mm_and_ps",
                "vxorps" => "_mm_xor_ps",
                "vandpd" => "_mm_and_pd",
                "vorpd" => "_mm_or_pd",
                _ => "_mm_xor_pd",
            };
            binary(intrinsic, &operands)
        }
        "pslldq" => shift("_mm_slli_si128", &operands),
        "psrldq" => shift("_mm_srli_si128", &operands),
        "psllq" => shift("_mm_slli_epi64", &operands),
        "psrlq" => shift("_mm_srli_epi64", &operands),
        "psraq" => shift("_mm_srai_epi64", &operands),
        "pslld" => shift("_mm_slli_epi32", &operands),
        "psrld" => shift("_mm_srli_epi32", &operands),
        "psrad" => shift("_mm_srai_epi32", &operands),
        "psllw" => shift("_mm_slli_epi16", &operands),
        "psrlw" => shift("_mm_srli_epi16", &operands),
        "psraw" => shift("_mm_srai_epi16", &operands),
        "vpslldq" => vex_shift("_mm_slli_si128", &operands),
        "vpsrldq" => vex_shift("_mm_srli_si128", &operands),
        "vpsllq" => vex_shift("_mm_slli_epi64", &operands),
        "vpsrlq" => vex_shift("_mm_srli_epi64", &operands),
        "vpsraq" => vex_shift("_mm_srai_epi64", &operands),
        "vpslld" => vex_shift("_mm_slli_epi32", &operands),
        "vpsrld" => vex_shift("_mm_srli_epi32", &operands),
        "vpsrad" => vex_shift("_mm_srai_epi32", &operands),
        "vpsllw" => vex_shift("_mm_slli_epi16", &operands),
        "vpsrlw" => vex_shift("_mm_srli_epi16", &operands),
        "vpsraw" => vex_shift("_mm_srai_epi16", &operands),
        "vpaddq" | "vpsubq" | "vpaddd" | "vpsubd" | "vpaddw" | "vpsubw" | "vpaddb" | "vpsubb" => {
            let intrinsic = match mnemonic.as_str() {
                "vpaddq" => "_mm_add_epi64",
                "vpsubq" => "_mm_sub_epi64",
                "vpaddd" => "_mm_add_epi32",
                "vpsubd" => "_mm_sub_epi32",
                "vpaddw" => "_mm_add_epi16",
                "vpsubw" => "_mm_sub_epi16",
                "vpaddb" => "_mm_add_epi8",
                _ => "_mm_sub_epi8",
            };
            binary(intrinsic, &operands)
        }
        "addsd" | "vaddsd" => scalar_binary("_mm_add_sd", "f64", &operands),
        "subsd" | "vsubsd" => scalar_binary("_mm_sub_sd", "f64", &operands),
        "mulsd" | "vmulsd" => scalar_binary("_mm_mul_sd", "f64", &operands),
        "divsd" | "vdivsd" => scalar_binary("_mm_div_sd", "f64", &operands),
        "addss" | "vaddss" => scalar_binary("_mm_add_ss", "f32", &operands),
        "subss" | "vsubss" => scalar_binary("_mm_sub_ss", "f32", &operands),
        "mulss" | "vmulss" => scalar_binary("_mm_mul_ss", "f32", &operands),
        "divss" | "vdivss" => scalar_binary("_mm_div_ss", "f32", &operands),
        "vfmadd132sd" => fma("_mm_fmadd_sd", "f64", 132, &operands),
        "vfmadd213sd" => fma("_mm_fmadd_sd", "f64", 213, &operands),
        "vfmadd231sd" => fma("_mm_fmadd_sd", "f64", 231, &operands),
        "vfmsub132sd" => fma("_mm_fmsub_sd", "f64", 132, &operands),
        "vfmsub213sd" => fma("_mm_fmsub_sd", "f64", 213, &operands),
        "vfmsub231sd" => fma("_mm_fmsub_sd", "f64", 231, &operands),
        "vfnmadd132sd" => fma("_mm_fnmadd_sd", "f64", 132, &operands),
        "vfnmadd213sd" => fma("_mm_fnmadd_sd", "f64", 213, &operands),
        "vfnmadd231sd" => fma("_mm_fnmadd_sd", "f64", 231, &operands),
        "vfnmsub132sd" => fma("_mm_fnmsub_sd", "f64", 132, &operands),
        "vfnmsub213sd" => fma("_mm_fnmsub_sd", "f64", 213, &operands),
        "vfnmsub231sd" => fma("_mm_fnmsub_sd", "f64", 231, &operands),
        "cvtdq2pd" | "vcvtdq2pd" => {
            let [dest, src] = operands.as_slice() else {
                return None;
            };
            let index = xmm_index(dest)?;
            let source_index = xmm_index(src)?;
            if tainted & (1 << source_index) != 0 {
                return None;
            }
            Some((format!("{dest} = _mm_cvtepi32_pd({src})"), Some(index)))
        }
        "movaps" | "movapd" | "movups" | "movupd" | "movdqa" | "movdqu" | "vmovaps" | "vmovapd"
        | "vmovups" | "vmovupd" | "vmovdqa" | "vmovdqu" => vector_move(&operands),
        "vmovq" | "movq" => {
            let [dest, src] = operands.as_slice() else {
                return None;
            };
            if let Some(index) = xmm_index(src)
                && is_gpr64(dest)
            {
                return (tainted & (1 << index) == 0)
                    .then(|| (format!("{dest} = _mm_cvtsi128_si64({src})"), None));
            }
            if let Some(index) = xmm_index(dest)
                && is_gpr64(src)
            {
                return Some((format!("{dest} = _mm_cvtsi64_si128({src})"), Some(index)));
            }
            let dest_xmm = xmm_index(dest)?;
            let src = xmm_index(src)?;
            (tainted & (1 << src) == 0)
                .then(|| (format!("{dest} = _mm_move_epi64({src})"), Some(dest_xmm)))
        }
        "vmovsd" | "movsd" => {
            let [dest, src] = operands.as_slice() else {
                return None;
            };
            let index = xmm_index(dest)?;
            let address = memory_address_expr(src)?;
            Some((format!("{dest} = *(f64*)({address})"), Some(index)))
        }
        "vmovss" | "movss" => {
            let [dest, src] = operands.as_slice() else {
                return None;
            };
            let index = xmm_index(dest)?;
            let address = memory_address_expr(src)?;
            Some((format!("{dest} = *(f32*)({address})"), Some(index)))
        }
        _ => None,
    }
}

/// Split vector instruction operands at top-level commas (brackets stay with their
/// memory expression). Returns trimmed `&str` slices.
fn vector_operands(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (index, ch) in text.char_indices() {
        match ch {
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

fn conditional_goto(text: &str) -> Option<(&str, u64)> {
    let (condition, rest) = text
        .trim()
        .strip_prefix("if (")?
        .split_once(") goto loc_")?;
    let target = rest
        .strip_suffix(';')
        .and_then(|hex| u64::from_str_radix(hex, 16).ok())?;
    Some((condition, target))
}

/// `if (cond) goto L;` skips the straight-line region up to `L`. When that region is short
/// and brace-balanced, guard it with `if (<not cond>) { ... }` instead: both forms execute
/// the region exactly when the condition is false, and the braces make the skipped code
/// visible where it belongs. Labels inside the region stay valid (C labels are function
/// scoped), so jumps into it keep working.
///
/// Candidates are collected once and applied from the bottom up, so the label lookup stays
/// linear even on the ten-thousand-line functions the flat fallback produces.
fn fold_short_forward_gotos(lines: &mut Vec<PseudoLine>) -> usize {
    let mut labels: HashMap<u64, usize> = HashMap::new();
    for (index, line) in lines.iter().enumerate() {
        if let Some(address) = line
            .text
            .trim()
            .strip_suffix(':')
            .and_then(|label| label.strip_prefix("loc_"))
            .and_then(|hex| u64::from_str_radix(hex, 16).ok())
        {
            labels.insert(address, index);
        }
    }
    let mut candidates: Vec<(usize, usize, String)> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let Some((condition, target)) = conditional_goto(&line.text) else {
            continue;
        };
        let Some(&target_index) = labels.get(&target) else {
            continue;
        };
        if target_index <= index + 1 || target_index - index - 1 > MAX_FORWARD_SKIP {
            continue;
        }
        candidates.push((index, target_index, negate(condition)));
    }
    candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.0));
    let mut insertions: Vec<usize> = Vec::new();
    let mut folded = 0usize;
    for (goto, target, condition) in candidates {
        // A fold applied below already shifted every line after its closing brace.
        let mut target = target;
        for &position in &insertions {
            if position <= target {
                target += 1;
            }
        }
        if target <= goto + 1 {
            continue;
        }
        let indent = leading_spaces(&lines[goto].text);
        if leading_spaces(&lines[target].text) != indent {
            continue;
        }
        // The skipped region must balance its own braces and never close the enclosing one.
        let mut depth = 0isize;
        for line in &lines[goto + 1..target] {
            depth += line.text.matches('{').count() as isize;
            depth -= line.text.matches('}').count() as isize;
            if depth < 0 {
                break;
            }
        }
        if depth != 0 {
            continue;
        }
        lines[goto].text = format!("{}if ({}) {{", " ".repeat(indent), condition);
        for line in &mut lines[goto + 1..target] {
            line.text.insert_str(0, "    ");
        }
        let addr = lines[target].addr;
        lines.insert(
            target,
            PseudoLine {
                addr,
                text: format!("{}}}", " ".repeat(indent)),
            },
        );
        insertions.push(target);
        folded += 1;
    }
    folded
}

/// A label whose region ends by jumping back to itself is a loop. Converting the jump into
/// `do { ... } while (cond);` shows the repetition instead of the label chase; the body is
/// executed first either way. The region must be brace-balanced, the back-edge last, and
/// free of `break`/`continue`, whose binding to the enclosing loop would change when a new
/// loop is introduced.
fn fold_backward_gotos_into_loops(lines: &mut Vec<PseudoLine>) -> usize {
    // One pass collects the labels and the last jump to each of them.
    let mut labels: HashMap<u64, usize> = HashMap::new();
    let mut jumps: HashMap<u64, (usize, Option<String>)> = HashMap::new();
    for (index, line) in lines.iter().enumerate() {
        let text = line.text.trim();
        if let Some(address) = text
            .strip_suffix(':')
            .and_then(|label| label.strip_prefix("loc_"))
            .and_then(|hex| u64::from_str_radix(hex, 16).ok())
        {
            labels.insert(address, index);
        }
        if let Some((condition, target)) = conditional_goto(text) {
            jumps.insert(target, (index, Some(condition.to_owned())));
        } else if let Some(target) = goto_target(text) {
            jumps.insert(target, (index, None));
        }
    }
    let mut candidates: Vec<(usize, usize, Option<String>)> = Vec::new();
    for (address, label) in &labels {
        if let Some((latch, condition)) = jumps.get(address)
            && *latch > *label + 1
        {
            candidates.push((*label, *latch, condition.clone()));
        }
    }
    candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.0));
    let mut insertions: Vec<usize> = Vec::new();
    let mut folded = 0usize;
    for (label, latch, condition) in candidates {
        let mut latch = latch;
        for &position in &insertions {
            if position <= latch {
                latch += 1;
            }
        }
        if latch <= label + 1 {
            continue;
        }
        let indent = leading_spaces(&lines[label].text);
        if leading_spaces(&lines[latch].text) != indent {
            continue;
        }
        let mut depth = 0isize;
        let mut usable = true;
        for line in &lines[label + 1..latch] {
            let text = line.text.trim();
            // `break`/`continue` would bind to the loop introduced below instead of their
            // original target, so a region using them keeps its labels.
            if text.ends_with("break;") || text.ends_with("continue;") {
                usable = false;
                break;
            }
            // Count braces in reading order, not per line: `} else {` nets to zero but closes
            // the block the label lives in, which would turn the region into
            // `do { … } else { … } while (1);` — not valid C. A `}` that takes the depth
            // below the label's level means the region left that block.
            let mut quoted = false;
            let mut escaped = false;
            for ch in text.chars() {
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
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth < 0 {
                            usable = false;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if !usable {
                break;
            }
        }
        if !usable || depth != 0 {
            continue;
        }
        let close = match condition {
            Some(condition) => format!("{}}} while ({condition});", " ".repeat(indent)),
            None => format!("{}}} while (1);", " ".repeat(indent)),
        };
        lines[latch].text = close;
        for line in &mut lines[label + 1..latch] {
            line.text.insert_str(0, "    ");
        }
        let addr = lines[label].addr;
        lines.insert(
            label + 1,
            PseudoLine {
                addr,
                text: format!("{}do {{", " ".repeat(indent)),
            },
        );
        insertions.push(label + 1);
        folded += 1;
    }
    folded
}

/// Turn `if (c) goto loc_<exit>;` inside a folded loop into `if (c) break;`.
///
/// `fold_backward_gotos_into_loops` builds a `do { … } while (…);` whose continuation is
/// the label right after the closing brace. A guard inside the body that jumps to that very
/// label leaves the loop, i.e. it is a `break`; the label keeps existing for any jump from
/// outside and `tidy_labels` drops it when unused. Nested loops are rejected: a `break`
/// inside them would bind to the inner loop.
fn fold_loop_exit_gotos_to_break(lines: &mut [PseudoLine]) -> usize {
    let mut folded = 0usize;
    let mut index = 0usize;
    while index < lines.len() {
        if lines[index].text.trim() != "do {" {
            index += 1;
            continue;
        }
        let mut depth = 0isize;
        let mut close = None;
        for (offset, line) in lines.iter().enumerate().skip(index) {
            for ch in line.text.chars() {
                match ch {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    _ => {}
                }
            }
            if offset > index && depth <= 0 {
                close = Some(offset);
                break;
            }
        }
        let Some(close) = close else {
            index += 1;
            continue;
        };
        let closing = lines[close].text.trim();
        if !closing.starts_with("} while (") || !closing.ends_with(");") {
            index += 1;
            continue;
        }
        // The continuation after the loop is either a label right there, or a single
        // unconditional jump that the loop-false path takes over other (already returning)
        // blocks to the real exit label.
        let mut next = close + 1;
        while next < lines.len() && lines[next].text.trim().is_empty() {
            next += 1;
        }
        let Some(next_line) = lines.get(next) else {
            index += 1;
            continue;
        };
        let label = if let Some(label) = next_line
            .text
            .trim()
            .strip_suffix(':')
            .and_then(|label| label.strip_prefix("loc_"))
            .and_then(|hex| u64::from_str_radix(hex, 16).ok())
        {
            Some(label)
        } else if next_line.text.trim().starts_with("goto loc_") {
            goto_target(&next_line.text)
        } else {
            None
        };
        let Some(label) = label else {
            index += 1;
            continue;
        };
        let mut replacements: Vec<(usize, String)> = Vec::new();
        let mut skip_until = index;
        for offset in index + 1..close {
            if offset <= skip_until {
                continue;
            }
            let line = &lines[offset];
            let text = line.text.trim();
            if text == "do {" || text.starts_with("while (") || text.starts_with("for (") {
                // A `break` in a nested loop would bind to that loop, so only skip the
                // nested loop's own range and keep looking at the outer body's statements.
                let mut depth = 0isize;
                let mut nested_close = close;
                for (inner, nested_line) in lines.iter().enumerate().skip(offset) {
                    depth += nested_line.text.matches('{').count() as isize;
                    depth -= nested_line.text.matches('}').count() as isize;
                    if inner > offset && depth <= 0 {
                        nested_close = inner;
                        break;
                    }
                }
                skip_until = nested_close;
                continue;
            }
            if let Some((condition, target)) = conditional_goto(text)
                && target == label
            {
                let indent = " ".repeat(leading_spaces(&line.text));
                replacements.push((offset, format!("{indent}if ({condition}) break;")));
            }
        }
        for (offset, text) in replacements {
            lines[offset].text = text;
            folded += 1;
        }
        index += 1;
    }
    folded
}

/// Fold an unconditional jump at the end of one sibling arm to the short straight-line
/// tail of the other arm. Both the jump and the normal `}` fallthrough leave the parent
/// at the same point, so the tail can be copied and the jump removed.
fn fold_sibling_tail_gotos(lines: &mut Vec<PseudoLine>) {
    // Label positions once; looking the target up by scanning made this quadratic.
    let mut labels: BTreeMap<String, usize> = BTreeMap::new();
    for (index, line) in lines.iter().enumerate() {
        let text = line.text.trim();
        if text.ends_with(':') && text.starts_with("loc_") {
            labels.insert(text.to_owned(), index);
        }
    }
    let mut index = 0;
    while index < lines.len() {
        let text = lines[index].text.trim();
        let conditional = text
            .split_once(") goto loc_")
            .map(|(condition, _)| condition.strip_prefix("if (").unwrap_or(condition));
        if !text.starts_with("goto loc_") && conditional.is_none() {
            index += 1;
            continue;
        }
        let Some(target) = goto_target(text) else {
            index += 1;
            continue;
        };
        let goto_indent = leading_spaces(&lines[index].text);
        let mut after = index + 1;
        while after < lines.len() && lines[after].text.trim().is_empty() {
            after += 1;
        }
        if after >= lines.len()
            || leading_spaces(&lines[after].text) >= goto_indent
            || !lines[after].text.trim().starts_with('}')
        {
            index += 1;
            continue;
        }
        let close_indent = leading_spaces(&lines[after].text);
        let label = format!("loc_{target:x}:");
        let Some(&label_index) = labels.get(&label) else {
            index += 1;
            continue;
        };
        let label_indent = leading_spaces(&lines[label_index].text);
        if label_indent <= goto_indent {
            index += 1;
            continue;
        }
        let mut tail: Vec<(Address, String)> = Vec::new();
        let mut cursor = label_index + 1;
        let mut valid = false;
        while cursor < lines.len() {
            let text = lines[cursor].text.trim();
            if text.is_empty() {
                cursor += 1;
                continue;
            }
            if leading_spaces(&lines[cursor].text) < label_indent {
                valid = lines[cursor].text.trim().starts_with('}')
                    && leading_spaces(&lines[cursor].text) >= close_indent;
                break;
            }
            if text.starts_with('}')
                || text.starts_with("if (")
                || text.starts_with("while")
                || text.starts_with("for ")
                || text.starts_with("switch")
                || text.starts_with("goto loc_")
                || text.starts_with("loc_")
            {
                break;
            }
            tail.push((lines[cursor].addr, text.to_owned()));
            cursor += 1;
        }
        if !valid || tail.is_empty() || tail.len() > 8 {
            index += 1;
            continue;
        }
        let indent = " ".repeat(goto_indent);
        let mut replacement = Vec::new();
        if let Some(condition) = conditional {
            replacement.push(PseudoLine {
                addr: lines[index].addr,
                text: format!("{indent}if ({condition}) {{"),
            });
            for (addr, body) in &tail {
                replacement.push(PseudoLine {
                    // The copy prints the same instructions as the sibling tail, so it keeps
                    // their addresses: a line is mapped back to the listing by its address.
                    addr: *addr,
                    text: format!("{indent}    {body}"),
                });
            }
            replacement.push(PseudoLine {
                addr: lines[index].addr,
                text: format!("{indent}}}"),
            });
        } else {
            for (addr, body) in &tail {
                replacement.push(PseudoLine {
                    addr: *addr,
                    text: format!("{indent}{body}"),
                });
            }
        }
        let count = replacement.len();
        lines.splice(index..=index, replacement);
        // Splices are rare, so shifting the index is cheaper than rescanning.
        let delta = count as isize - 1;
        if delta != 0 {
            for value in labels.values_mut() {
                if *value > index {
                    *value = (*value as isize + delta) as usize;
                }
            }
        }
        index += count;
    }
}

/// Flat loops still waiting for `fold_backward_gotos_into_loops`: `(header line, latch
/// line, continuation label)` for a backward conditional branch whose fallthrough is an
/// unconditional jump to the loop's continuation. Tail-copying passes must not copy that
/// continuation into a branch inside the loop; it is the `break` destination.
fn pending_loop_continuations(lines: &[PseudoLine]) -> Vec<(usize, usize, u64)> {
    let mut labels: HashMap<u64, usize> = HashMap::new();
    for (index, line) in lines.iter().enumerate() {
        let text = line.text.trim();
        if let Some(hex) = text
            .strip_suffix(':')
            .and_then(|label| label.strip_prefix("loc_"))
            && let Ok(address) = u64::from_str_radix(hex, 16)
        {
            labels.entry(address).or_insert(index);
        }
    }
    let mut loops = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let Some((_condition, header)) = conditional_goto(&line.text) else {
            continue;
        };
        let Some(&header_index) = labels.get(&header) else {
            continue;
        };
        if header_index >= index {
            continue;
        }
        let mut next = index + 1;
        while next < lines.len() && lines[next].text.trim().is_empty() {
            next += 1;
        }
        let Some(next_line) = lines.get(next) else {
            continue;
        };
        if !next_line.text.trim().starts_with("goto loc_") {
            continue;
        }
        if let Some(continuation) = goto_target(&next_line.text) {
            loops.push((header_index, index, continuation));
        }
    }
    loops
}

fn is_pending_loop_continuation(loops: &[(usize, usize, u64)], target: u64) -> bool {
    loops
        .iter()
        .any(|&(_, _, continuation)| continuation == target)
}

/// Replace jumps to a label whose straight-line tail ends in `return;` with a copy of
/// that tail. Unlike the last-label pass this works for any label and needs no epilogue:
/// the return is part of the copied block.
fn fold_return_tail_labels(lines: &mut Vec<PseudoLine>) {
    let _ = fold_return_tail_labels_filtered(lines, None);
}

fn fold_return_tail_labels_filtered(
    lines: &mut Vec<PseudoLine>,
    only: Option<&BTreeSet<u64>>,
) -> usize {
    // A label that some jump names is a second entry point into the region: the tail cannot
    // run past it, because the copied text would then include a block another jump already
    // targets (the copy would silently duplicate it).
    let mut referenced: BTreeSet<u64> = BTreeSet::new();
    for line in lines.iter() {
        if let Some(target) = goto_target(&line.text) {
            referenced.insert(target);
        }
    }
    let mut tails = BTreeMap::new();
    for (index, line) in lines.iter().enumerate() {
        let text = line.text.trim();
        let Some(label) = text.strip_suffix(':') else {
            continue;
        };
        if !label.starts_with("loc_") {
            continue;
        }
        let mut tail: Vec<(Address, String)> = Vec::new();
        let mut depth = 0usize;
        for line in &lines[index + 1..] {
            let text = line.text.trim();
            if text.is_empty() {
                continue;
            }
            if depth == 0 && text.starts_with('}') {
                break;
            }
            if text.starts_with("while")
                || text.starts_with("for ")
                || text.starts_with("switch")
                || text.starts_with("goto loc_")
            {
                tail.clear();
                break;
            }
            // An inner label only names a block inside the shared tail, so the copied body
            // does not need it and the original label still serves jumps into its block.
            // A labelled block that is itself a jump target is a different entry point: the
            // region stops there.
            if text.starts_with("loc_") && text.ends_with(':') {
                if label_address(text).is_some_and(|address| referenced.contains(&address)) {
                    tail.clear();
                    break;
                }
                continue;
            }
            if text.starts_with('}') {
                depth = depth.saturating_sub(1);
            }
            depth += text.matches('{').count();
            depth = depth.saturating_sub(
                text.matches('}')
                    .count()
                    .saturating_sub(usize::from(text.starts_with('}'))),
            );
            let terminates = depth == 0
                && (text == "return;" || text.starts_with("return ") || text.ends_with(" return;"));
            tail.push((line.addr, text.to_owned()));
            // A return ends the straight-line tail; anything after it is unreachable from
            // this label and belongs to the next block.
            if terminates {
                break;
            }
            if depth == 0 && tail.len() > 48 {
                break;
            }
        }
        if tail.len() <= 48
            && depth == 0
            // `break`/`continue` bind to the loop at the copy site, which is a different
            // loop (or none at all) when the tail leaves the branch it came from.
            && !tail
                .iter()
                .any(|(_, line)| line.ends_with("break;") || line.ends_with("continue;"))
            && tail
                .last()
                .is_some_and(|(_, line)| line.starts_with("return ") || line == "return;")
        {
            tails.insert(label.to_owned(), tail);
        }
    }
    if tails.is_empty() {
        return 0;
    }
    let loop_exits = pending_loop_continuations(lines);
    let mut output = Vec::with_capacity(lines.len());
    let mut replaced = 0usize;
    for line in lines.drain(..) {
        let text = line.text.trim();
        let Some(target) = goto_target(&line.text) else {
            output.push(line);
            continue;
        };
        if only.is_some_and(|targets| !targets.contains(&target)) {
            output.push(line);
            continue;
        }
        if is_pending_loop_continuation(&loop_exits, target) {
            output.push(line);
            continue;
        }
        let Some(tail) = tails.get(&format!("loc_{target:x}")) else {
            output.push(line);
            continue;
        };
        let indent = " ".repeat(leading_spaces(&line.text));
        let conditional = text
            .split_once(") goto loc_")
            .map(|(condition, _)| condition.strip_prefix("if (").unwrap_or(condition));
        if let Some(condition) = conditional {
            output.push(PseudoLine {
                addr: line.addr,
                text: format!("{indent}if ({condition}) {{"),
            });
            append_indented_tail(&mut output, &format!("{indent}    "), tail.as_slice());
            output.push(PseudoLine {
                addr: line.addr,
                text: format!("{indent}}}"),
            });
        } else {
            append_tail_after_jump(&mut output, line.addr, &indent, text, tail.as_slice());
        }
        replaced += 1;
    }
    *lines = output;
    replaced
}

/// Fold `x = (x + y);` into `x += y;`. Compiler-generated pseudo-code spells every
/// arithmetic update as a load and a separate write of the destination; the compound form
/// matches the original source and removes one temporary write per update.
///
/// `rax = &var_38; rax += 8;` is one step in the source: fold an accumulation into the
/// assignment that produced its input. Only adjacent statements about the same target qualify,
/// the right-hand side must be a constant and the input must be side-effect free, so no call is
/// moved across the merge. A cast to a narrower type is left alone: the register add is 64-bit
/// and folding it under the cast would change where the value wraps.
fn merge_accumulations(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index + 1 < lines.len() {
        let first = lines[index].text.trim().to_owned();
        let second = lines[index + 1].text.trim().to_owned();
        let (Some((target, value)), Some((added_to, operator, amount))) =
            (plain_assignment(&first), accumulation_step(&second))
        else {
            index += 1;
            continue;
        };
        if target != added_to || is_cast_to_narrow(value) || has_call(value) {
            index += 1;
            continue;
        }
        let indent = " ".repeat(leading_spaces(&lines[index].text));
        lines[index].text = format!("{indent}{target} = ({value} {operator} {amount});");
        lines.remove(index + 1);
        // The merged statement may now be the input of the next step.
    }
}

/// `x += 8;` -> (`x`, `+`, `8`). Only a constant amount folds.
fn accumulation_step(statement: &str) -> Option<(&str, &'static str, &str)> {
    let body = statement.strip_suffix(';')?;
    for (written, operator) in [
        (" += ", "+"),
        (" -= ", "-"),
        (" &= ", "&"),
        (" |= ", "|"),
        (" ^= ", "^"),
        (" <<= ", "<<"),
        (" >>= ", ">>"),
    ] {
        if let Some((left, right)) = body.split_once(written) {
            let right = right.trim();
            if !is_constant(right) || left.trim().is_empty() {
                return None;
            }
            return Some((left.trim(), operator, right));
        }
    }
    None
}

// Whether the expression calls a function. A cast (`(int64)x`) is not a call, so the type
/// keywords are skipped when the identifier before `(` is inspected.
fn has_call(expression: &str) -> bool {
    let bytes = expression.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte != b'(' || index == 0 {
            continue;
        }
        let name: String = expression[..index]
            .chars()
            .rev()
            .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if !name.is_empty() && !is_type_name(&name) {
            return true;
        }
    }
    false
}

/// Whether `name` names a type, so `(u32)x` is a cast.
fn is_type_name(name: &str) -> bool {
    matches!(
        name,
        "u8" | "u16"
            | "u32"
            | "u64"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "int8"
            | "int16"
            | "int32"
            | "int64"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "char"
            | "short"
            | "int"
            | "long"
            | "wchar_t"
            | "float"
            | "double"
            | "void"
            | "unsigned"
            | "signed"
            | "bool"
            | "size_t"
            | "sizeof"
    )
}
/// Whether the expression starts with a cast to a narrower integer type. Arithmetic under such
/// a cast happens in the narrow type, so a following 64-bit add cannot be folded underneath it.
fn is_cast_to_narrow(expression: &str) -> bool {
    let Some(rest) = expression.trim_start().strip_prefix('(') else {
        return false;
    };
    let Some((kind, _)) = rest.split_once(')') else {
        return false;
    };
    matches!(
        kind.trim(),
        "u8" | "u16"
            | "u32"
            | "i8"
            | "i16"
            | "i32"
            | "char"
            | "short"
            | "int8"
            | "int16"
            | "int32"
            | "uint8"
            | "uint16"
            | "uint32"
    )
}

fn fold_compound_assignments(lines: &mut [PseudoLine]) {
    for line in lines.iter_mut() {
        let Some(statement) = line.text.trim().strip_suffix(';') else {
            continue;
        };
        let Some((lhs, rhs)) = statement.split_once(" = ") else {
            continue;
        };
        let lhs = lhs.trim();
        // A register, slot or global is a plain identifier; a store through a pointer or into a
        // struct field is a place too, but then the address is evaluated twice in the
        // assignment form, so the value may not call anything.
        let memory_place = !is_identifier(lhs)
            && (lhs.starts_with('*') || lhs.contains("->") || is_data_symbol(lhs));
        if !is_identifier(lhs) && !memory_place {
            continue;
        }
        let rhs = rhs.trim();
        let Some(inner) = rhs
            .strip_prefix('(')
            .and_then(|text| text.strip_suffix(')'))
        else {
            continue;
        };
        let Some(rest) = inner.strip_prefix(lhs) else {
            continue;
        };
        if !rest.starts_with(' ') {
            continue;
        }
        let rest = rest.trim_start();
        let Some(operator) =
            ["<<", ">>", "+", "-", "*", "&", "|", "^"]
                .into_iter()
                .find(|operator| {
                    rest.strip_prefix(operator)
                        .is_some_and(|value| value.starts_with(' '))
                })
        else {
            continue;
        };
        let mut value = rest[operator.len()..].trim();
        if value.is_empty() {
            continue;
        }
        if memory_place && has_call(value) {
            continue;
        }
        // `x = (x + -0x30)` -> `x -= 0x30`; `x |= -1` sets every bit, i.e. assigns -1.
        let mut operator = operator;
        if let Some(stripped) = value.strip_prefix('-') {
            match operator {
                "+" => {
                    operator = "-";
                    value = stripped;
                }
                "-" => {
                    operator = "+";
                    value = stripped;
                }
                _ => {}
            }
        }
        let indent = " ".repeat(leading_spaces(&line.text));
        if operator == "|" && value == "-1" {
            line.text = format!("{indent}{lhs} = -1;");
            continue;
        }
        line.text = format!("{indent}{lhs} {operator}= {value};");
    }
}

/// A named global (`qword_140036648`) is a place: the absolute address is part of the name.
fn is_data_symbol(text: &str) -> bool {
    const PREFIXES: [&str; 7] = [
        "xmmword_", "qword_", "dword_", "byte_", "word_", "flt_", "dbl_",
    ];
    PREFIXES.iter().any(|prefix| {
        text.strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_hexdigit()))
    })
}

/// Rewrite `if (!(x == 0)) {` as `if ((x != 0)) {`. A negated comparison is harder to
/// read than its flipped form, and the structurer produces many of them when it inverts a
/// branch to follow the fallthrough path. Conditions joined by `&&`/`||` are left alone
/// because flipping their operators would not be equivalent.
fn simplify_negated_conditions(lines: &mut [PseudoLine]) {
    for line in lines.iter_mut() {
        let text = line.text.trim();
        let (keyword, indent) = if text.starts_with("if (") {
            ("if", leading_spaces(&line.text))
        } else if text.starts_with("while (") {
            ("while", leading_spaces(&line.text))
        } else if text.starts_with("} else if (") {
            ("} else if", leading_spaces(&line.text))
        } else {
            continue;
        };
        let rest = &text[text.find('(').unwrap_or(0) + 1..];
        let Some(condition) = rest.strip_suffix(") {") else {
            continue;
        };
        let Some(inner) = condition
            .strip_prefix("!(")
            .and_then(|inner| inner.strip_suffix(')'))
        else {
            continue;
        };
        if inner.contains("&&")
            || inner.contains("||")
            || inner.contains('?')
            || inner.contains("!(")
        {
            continue;
        }
        let negated = negate(inner);
        if negated == format!("!({inner})") {
            continue;
        }
        line.text = format!("{}{keyword} (({negated})) {{", " ".repeat(indent));
    }
}

/// Drop the extra parentheses the generator wraps around a whole condition:
/// `if ((x == 0))` becomes `if (x == 0)`. Only a wrapper that spans the entire condition
/// is removed, so operator precedence inside the condition is untouched.
fn strip_condition_parentheses(lines: &mut [PseudoLine]) {
    for line in lines.iter_mut() {
        let text = line.text.clone();
        let trimmed = text.trim();
        // `if (`, `while (`, `} else if (`, `} while (` — the condition starts right after.
        let Some(open) = ["if (", "while (", "} else if (", "} while ("]
            .iter()
            .find_map(|prefix| trimmed.starts_with(prefix).then(|| prefix.len() - 1))
        else {
            continue;
        };
        let offset = leading_spaces(&text) + open;
        let Some(close) = matching_close(&text[offset..]).map(|index| offset + index) else {
            continue;
        };
        let condition = &text[offset + 1..close];
        if !condition.starts_with('(') || matching_close(condition) != Some(condition.len() - 1) {
            continue;
        }
        let inner = &condition[1..condition.len() - 1];
        if inner.is_empty() {
            continue;
        }
        // Keep whatever follows the `)` — a block `{`, `;`, or a single statement.
        line.text = format!("{}{}{}", &text[..offset + 1], inner, &text[close..]);
    }
}

/// Byte index of the `)` matching the `(` at index 0.
fn matching_close(text: &str) -> Option<usize> {
    let mut depth = 0isize;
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

/// Remove an assignment that the very next statement overwrites without reading it:
/// `var_n8 = rdi; var_n8 = r14;` keeps only the second store. Compilers spill several
/// incoming registers to the same slot before the frame settles; those earlier stores are
/// dead and only add noise. The value being dropped must be side-effect free (no call), so
/// a discarded call is never removed.
fn drop_overwritten_assignments(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index + 1 < lines.len() {
        let Some((first_lhs, first_rhs)) = plain_assignment(&lines[index].text) else {
            index += 1;
            continue;
        };
        let Some((second_lhs, second_rhs)) = plain_assignment(&lines[index + 1].text) else {
            index += 1;
            continue;
        };
        if first_lhs != second_lhs || !is_identifier(first_lhs) {
            index += 1;
            continue;
        }
        if contains_call(first_rhs) || mentions_slot(second_rhs, first_lhs) {
            index += 1;
            continue;
        }
        lines.remove(index);
    }
}

/// Split `x = rhs;` into `(x, rhs)` for a plain assignment to an identifier.
fn plain_assignment(text: &str) -> Option<(&str, &str)> {
    let statement = text.trim().strip_suffix(';')?;
    if statement.contains(" += ")
        || statement.contains(" -= ")
        || statement.contains(" *= ")
        || statement.contains(" &= ")
        || statement.contains(" |= ")
        || statement.contains(" ^= ")
        || statement.contains(" <<= ")
        || statement.contains(" >>= ")
    {
        return None;
    }
    let (lhs, rhs) = statement.split_once(" = ")?;
    Some((lhs.trim(), rhs.trim()))
}

/// True when the expression calls a function (`sub_...(...)`, an API, `__asm(...)`).
pub(crate) fn contains_call(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte.is_ascii_alphabetic() || byte == b'_' {
            let start = index;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
            {
                index += 1;
            }
            let mut next = index;
            while next < bytes.len() && bytes[next] == b' ' {
                next += 1;
            }
            if next < bytes.len() && bytes[next] == b'(' && next > start {
                return true;
            }
            continue;
        }
        index += 1;
    }
    false
}

/// True when the text is exactly one identifier (no operators or spaces inside).
fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// Drop a register write whose register is never mentioned again in the whole function
/// (`rbp = &var_b1;` in a stub, a setup register whose call was inlined away). All spellings
/// count (`rax`/`eax`/`al`), and a function containing assembly is skipped: the text can read
/// a register without naming it (`rep movsb` uses `rsi`/`rdi`/`rcx`).
fn drop_unused_register_writes(lines: &mut Vec<PseudoLine>) {
    if lines
        .iter()
        .any(|line| line.text.trim_start().starts_with("__asm("))
    {
        return;
    }
    let mut mentions = [0usize; 16];
    for line in lines.iter() {
        for token in line
            .text
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        {
            if let Some(base) = register_base_any(token) {
                mentions[base as usize] += 1;
            }
        }
    }
    let mut index = 0;
    while index < lines.len() {
        let Some((target, _)) = plain_assignment(&lines[index].text) else {
            index += 1;
            continue;
        };
        let Some(base) = register_base_any(target) else {
            index += 1;
            continue;
        };
        // `rax`/`eax` is the return value: L1 prints a bare `return;` and the caller still
        // reads it, so a write that only looks unused at this level must stay. Argument
        // registers stay too — a call prints only the arguments it could recover, and the
        // setup line is the only record of the rest. The exception is a constant the next
        // call already spells: the printer folded the setup into the argument list, so the
        // line left behind only repeats it (`ecx = 0; call(0)` → `call(0)`).
        let folded_constant = plain_assignment(&lines[index].text).is_some_and(|(_, value)| {
            is_constant(value.trim()) && next_call_takes_constant(lines, index, value.trim())
        });
        if matches!(base, 0 | 1 | 2 | 8 | 9) {
            let used_later = lines[index + 1..]
                .iter()
                .any(|line| mentions_register_base(&line.text, base));
            if !folded_constant || used_later {
                index += 1;
                continue;
            }
        } else if mentions[base as usize] != 1 {
            index += 1;
            continue;
        }
        lines.remove(index);
    }
}

/// Whether `text` names any spelling of the register family `base`.
fn mentions_register_base(text: &str, base: u8) -> bool {
    text.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .any(|token| register_base_any(token) == Some(base))
}

/// Whether the statement after `index` is a call that already spells `value` as one of its
/// arguments. The printer folds a constant argument setup into the call, so the setup line is
/// left repeating a value the call already carries.
fn next_call_takes_constant(lines: &[PseudoLine], index: usize, value: &str) -> bool {
    let Some(line) = lines.get(index + 1) else {
        return false;
    };
    let text = line.text.trim();
    if !is_call_line(text) {
        return false;
    }
    let Some((name, _)) = text.split_once('(') else {
        return false;
    };
    let Some(arguments) = call_arguments(text, name.trim()) else {
        return false;
    };
    (0..count_arguments(arguments)).any(|slot| {
        top_level_argument(arguments, slot).is_some_and(|argument| argument.trim() == value)
    })
}

/// A `while (1)` body often starts by preparing a value the first test needs — typically the
/// address of a local used as a sentinel (`rax = &var_30; if (rcx <= rax) break;`). When that
/// value is loop-invariant the setup hoists above the loop, which lets the loop-condition
/// pass turn the `break` into a real `while` condition.
fn hoist_invariant_loop_setups(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index + 2 < lines.len() {
        if lines[index].text.trim() != "while (1) {" {
            index += 1;
            continue;
        }
        let indent = leading_spaces(&lines[index].text);
        let Some((target, value)) = plain_assignment(&lines[index + 1].text) else {
            index += 1;
            continue;
        };
        let target = target.to_owned();
        let value = value.to_owned();
        if leading_spaces(&lines[index + 1].text) != indent + 4
            || wide_register_base(&target).is_none()
            || !(value.starts_with("&var_")
                || value.starts_with("&frame_")
                || value.parse::<i64>().is_ok())
        {
            index += 1;
            continue;
        }
        let test = lines[index + 2].text.trim();
        if !(test.starts_with("if (") && test.ends_with(") break;") && mentions_slot(test, &target))
        {
            index += 1;
            continue;
        }
        // The register must survive the body unchanged until the loop tests it again: a call
        // clobbers caller-saved registers, and any write would make the hoisted value stale.
        let Some(end) = block_end(lines, index) else {
            index += 1;
            continue;
        };
        let clobbered = lines[index + 2..end].iter().any(|line| {
            let text = line.text.trim();
            text.starts_with("__asm(")
                || is_call_line(text)
                || plain_assignment(text)
                    .is_some_and(|(lhs, _)| wide_register_base(lhs) == wide_register_base(&target))
                || (text.starts_with(&format!("{target} ")) && text.contains("= "))
        });
        if clobbered {
            index += 1;
            continue;
        }
        let setup = lines.remove(index + 1);
        lines.insert(
            index,
            PseudoLine {
                addr: setup.addr,
                text: format!("{}{} = {value};", " ".repeat(indent), target),
            },
        );
        index += 2;
    }
}

/// Index of the `}` that closes the block opened on `start`'s line (which must end in `{`).
fn block_end(lines: &[PseudoLine], start: usize) -> Option<usize> {
    let opened = lines[start].text.trim().ends_with('{');
    if !opened {
        return None;
    }
    let mut depth = 0usize;
    for (offset, line) in lines[start..].iter().enumerate() {
        let text = line.text.trim();
        depth += text.matches('{').count();
        depth = depth.saturating_sub(text.matches('}').count());
        if depth == 0 {
            return Some(start + offset);
        }
    }
    None
}

/// A temporary that exists only to be stored folds into the store:
/// `ecx = (uint32)(*(u16*)(rax)); *(u32*)((r8 + 8)) = ecx;` becomes
/// `*(u32*)((r8 + 8)) = (uint32)(*(u16*)(rax));`. The register must be dead after the store,
/// otherwise the copy is kept and the value stays on its own line.
fn fold_store_value_temporaries(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index + 1 < lines.len() {
        let indent = leading_spaces(&lines[index].text);
        let Some((target, value)) = plain_assignment(&lines[index].text) else {
            index += 1;
            continue;
        };
        if wide_register_base(target).is_none()
            || mentions_slot(value, target)
            || leading_spaces(&lines[index + 1].text) != indent
        {
            index += 1;
            continue;
        }
        let store = lines[index + 1].text.trim().to_owned();
        let Some(head) = store.strip_suffix(&format!(" = {target};")) else {
            index += 1;
            continue;
        };
        // The destination may be memory (`*(u32*)(...)`) or a named stack slot.
        if !(head.starts_with("*(u") || is_stack_slot_name(head))
            || !register_dead_after(lines, index + 1, target)
        {
            index += 1;
            continue;
        }
        lines[index + 1].text = format!("{}{head} = {value};", " ".repeat(indent));
        lines.remove(index);
        index += 1;
    }
}

/// True when the register is not read again in the same straight-line run: the next mention
/// is a full write, or the run ends (`}`, `return;`, end of listing). Calls, branches and
/// assembly make the answer "still live" — they can read a register we do not print.
fn register_dead_after(lines: &[PseudoLine], at: usize, target: &str) -> bool {
    let indent = leading_spaces(&lines[at].text);
    for line in &lines[at + 1..] {
        let text = line.text.trim();
        let line_indent = leading_spaces(&line.text);
        if line_indent < indent || text == "}" || text == "return;" {
            return true;
        }
        if line_indent != indent
            || is_control_line(text)
            || is_call_line(text)
            || text.starts_with("__asm(")
        {
            return false;
        }
        if mentions_slot(text, target) {
            return plain_assignment(text).is_some_and(|(lhs, rhs)| {
                wide_register_base(lhs)
                    .is_some_and(|base| wide_register_base(target).is_some_and(|own| base == own))
                    && !reads_register(rhs, target)
            });
        }
    }
    true
}

/// `rdx = (c ? a : b); return rdx;` is a value built for the return: fold the assignment into
/// the returning line (`return (c ? a : b);`) so the temporary does not appear at all.
fn fold_assigned_returns(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index + 1 < lines.len() {
        let indent = leading_spaces(&lines[index].text);
        let Some((target, value)) = plain_assignment(&lines[index].text) else {
            index += 1;
            continue;
        };
        if wide_register_base(target).is_none()
            || leading_spaces(&lines[index + 1].text) != indent
            || lines[index + 1].text.trim() != format!("return {target};")
        {
            index += 1;
            continue;
        }
        lines[index].text = format!("{}return {value};", " ".repeat(indent));
        lines.remove(index + 1);
        index += 1;
    }
}

/// `if (c) { …; v = a; } else { …; v = b; } return v;` gives the return a shared join
/// block. The source returns from each arm, so put `return v;` at every leaf that ends in
/// an assignment to `v` and drop the shared one. Without that join the CFG matches the
/// source's separate exits. Only a trailing temporary (`v123`) is handled; any branch that
/// does not end in a plain assignment to it (or a nested complete if/else of such leaves)
/// leaves the function untouched.
fn fold_shared_return_into_branches(lines: &mut Vec<PseudoLine>) {
    let Some(close) = last_code_line(lines, 0, lines.len()) else {
        return;
    };
    if lines[close].text.trim() != "}" || leading_spaces(&lines[close].text) != 0 {
        return;
    }
    let Some(signature) = lines.iter().position(|line| {
        let text = line.text.trim();
        !text.is_empty() && !text.starts_with("//") && text.ends_with(") {")
    }) else {
        return;
    };
    let body_start = signature + 1;
    let Some(return_line) = last_code_line(lines, body_start, close) else {
        return;
    };
    let return_text = lines[return_line].text.trim();
    let Some(var) = return_text
        .strip_prefix("return ")
        .and_then(|value| value.strip_suffix(';'))
    else {
        return;
    };
    if !is_temporary_variable(var) || leading_spaces(&lines[return_line].text) != 4 {
        return;
    }
    // The last top-level statement before the return must be the complete if/else chain;
    // otherwise the return value can arrive from a path that the leaf rewrite does not see.
    let mut depth = 0isize;
    let mut last_statement = None;
    for (index, line) in lines.iter().enumerate().take(return_line).skip(body_start) {
        let text = line.text.trim();
        if depth == 0 && !text.is_empty() && !text.starts_with("//") {
            last_statement = Some(index);
        }
        let (open, close) = brace_counts(&line.text);
        depth += open as isize - close as isize;
        if depth < 0 {
            return;
        }
    }
    if depth != 0 {
        return;
    }
    let Some(open) = last_statement else {
        return;
    };
    let opening = lines[open].text.trim();
    if !opening.starts_with("if (") || !opening.ends_with(") {") {
        return;
    }
    let Some(last_before_return) = last_code_line(lines, body_start, return_line) else {
        return;
    };
    let mut leaves = Vec::new();
    let Some(chain_close) = terminal_if_else_leaves(lines, open, var, &mut leaves) else {
        return;
    };
    if chain_close != last_before_return || leaves.is_empty() {
        return;
    }
    leaves.sort_unstable();
    leaves.dedup();
    let return_addr = lines[return_line].addr;
    let mut rebuilt = Vec::with_capacity(lines.len() + leaves.len());
    for (index, line) in lines.iter().enumerate() {
        if index == return_line {
            continue;
        }
        rebuilt.push(line.clone());
        if leaves.binary_search(&index).is_ok() {
            rebuilt.push(PseudoLine {
                addr: return_addr,
                text: format!("{}return {var};", " ".repeat(leading_spaces(&line.text))),
            });
        }
    }
    *lines = rebuilt;
}

/// Identifier of a recovered temporary such as `v105` (never a named variable or argument).
fn is_temporary_variable(name: &str) -> bool {
    name.strip_prefix('v')
        .is_some_and(|digits| !digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_digit()))
}

/// Last non-empty, non-comment line index in `lines[start..end]`.
fn last_code_line(lines: &[PseudoLine], start: usize, end: usize) -> Option<usize> {
    (start..end).rev().find(|&index| {
        let text = lines[index].text.trim();
        !text.is_empty() && !text.starts_with("//")
    })
}

/// Closing line of the block opened on the line before `start`, where `}` starts at the
/// body's own brace depth. A `} else {` close counts as the branch's end even though it
/// opens the next branch.
fn branch_close_line(lines: &[PseudoLine], start: usize) -> Option<usize> {
    let mut depth = 0isize;
    for (offset, line) in lines[start..].iter().enumerate() {
        let text = line.text.trim_start();
        if depth == 0 && text.starts_with('}') {
            return Some(start + offset);
        }
        let (open, close) = brace_counts(&line.text);
        depth += open as isize - close as isize;
        if depth < 0 {
            return None;
        }
    }
    None
}

/// Validate an `if`/`else` chain and collect the assignments that terminate all of its
/// paths. Returns the chain's closing line. An `if` without an `else` is not complete.
fn terminal_if_else_leaves(
    lines: &[PseudoLine],
    open: usize,
    var: &str,
    leaves: &mut Vec<usize>,
) -> Option<usize> {
    let mut branch_line = open;
    let mut branches = 0usize;
    let mut found = Vec::new();
    loop {
        let opening = lines[branch_line].text.trim();
        let valid_opening = if branches == 0 {
            opening.starts_with("if (") && opening.ends_with(") {")
        } else {
            opening == "} else {"
                || (opening.starts_with("} else if (") && opening.ends_with(") {"))
        };
        if !valid_opening {
            return None;
        }
        branches += 1;
        let close = branch_close_line(lines, branch_line + 1)?;
        if !terminal_block_leaves(lines, branch_line + 1, close, var, &mut found) {
            return None;
        }
        let closing = lines[close].text.trim();
        if closing == "}" {
            if branches < 2 {
                return None;
            }
            leaves.extend(found);
            return Some(close);
        }
        if closing != "} else {" {
            return None;
        }
        branch_line = close;
    }
}

/// Whether every path through `lines[start..end]` leaves through an assignment to `var`.
/// Only a final plain assignment or a final complete if/else over such assignments counts.
fn terminal_block_leaves(
    lines: &[PseudoLine],
    start: usize,
    end: usize,
    var: &str,
    leaves: &mut Vec<usize>,
) -> bool {
    let Some(last) = last_code_line(lines, start, end) else {
        return false;
    };
    let text = lines[last].text.trim();
    if let Some((target, _)) = plain_assignment(text) {
        if target == var {
            leaves.push(last);
            return true;
        }
        return false;
    }
    if !text.starts_with('}') {
        return false;
    }
    // Find the start of the block's final top-level statement by walking its brace depth.
    let mut depth = 0isize;
    let mut open = None;
    for (index, line) in lines.iter().enumerate().take(last + 1).skip(start) {
        let text = line.text.trim();
        if depth == 0 && !text.is_empty() && !text.starts_with("//") {
            open = Some(index);
        }
        let (opens, closes) = brace_counts(&line.text);
        depth += opens as isize - closes as isize;
        if depth < 0 {
            return false;
        }
    }
    if depth != 0 {
        return false;
    }
    let Some(open) = open else {
        return false;
    };
    let opening = lines[open].text.trim();
    if !opening.starts_with("if (") || !opening.ends_with(") {") {
        return false;
    }
    let mut found = Vec::new();
    let Some(close) = terminal_if_else_leaves(lines, open, var, &mut found) else {
        return false;
    };
    if close != last {
        return false;
    }
    leaves.extend(found);
    true
}

/// A label whose whole block computes the return value and returns is the function's own
/// exit path, so a `goto` to it is an early return. Folding the jump into
/// `return <value>;` removes the label chase and, once nothing references the label any
/// more, the label itself.
fn fold_trivial_return_labels(lines: &mut [PseudoLine]) {
    let mut tails: BTreeMap<String, String> = BTreeMap::new();
    for index in 0..lines.len() {
        let text = lines[index].text.trim();
        let Some(label) = text.strip_suffix(':') else {
            continue;
        };
        if !label.starts_with("loc_") {
            continue;
        }
        let mut result = None;
        let mut assignment: Option<String> = None;
        for candidate in &lines[index + 1..] {
            let text = candidate.text.trim();
            if text.is_empty() {
                continue;
            }
            if text.starts_with('{') || text.starts_with('}') {
                break;
            }
            // Another entry into the same tail; the copied return still ends at the same
            // statement, so keep scanning.
            if text.starts_with("loc_") && text.ends_with(':') {
                continue;
            }
            if text == "return;" {
                result = Some(match assignment {
                    Some(rhs) => format!("return {rhs};"),
                    None => "return;".to_owned(),
                });
                break;
            }
            if let Some(value) = text
                .strip_prefix("return ")
                .and_then(|t| t.strip_suffix(';'))
            {
                result = Some(format!("return {value};"));
                break;
            }
            if assignment.is_some() {
                break;
            }
            match plain_assignment(text) {
                Some((lhs, rhs)) if lhs == "eax" || lhs == "rax" => {
                    assignment = Some(rhs.to_owned());
                }
                _ => break,
            }
        }
        if let Some(result) = result {
            tails.insert(label.to_owned(), result);
        }
    }
    if tails.is_empty() {
        return;
    }
    for line in lines.iter_mut() {
        let text = line.text.trim();
        let Some(target) = goto_target(&line.text) else {
            continue;
        };
        let Some(result) = tails.get(&format!("loc_{target:x}")) else {
            continue;
        };
        let indent = " ".repeat(leading_spaces(&line.text));
        line.text = match text.split_once(") goto loc_") {
            Some((condition, _)) => {
                let condition = condition.strip_prefix("if (").unwrap_or(condition);
                format!("{indent}if ({condition}) {result}")
            }
            None => {
                // Keep a leading `case N:` / label prefix: replacing the whole line would
                // drop the case label and make the switch body invalid C.
                let prefix = text
                    .split_once("goto loc_")
                    .map(|(prefix, _)| prefix.trim_end())
                    .unwrap_or("");
                if prefix.is_empty() {
                    format!("{indent}{result}")
                } else {
                    format!("{indent}{prefix} {result}")
                }
            }
        };
    }
}

/// `al = 1; return eax;` is how a compiled `bool` return looks: fold the constant into the
/// return so the value sits on the line that returns it (`return 1;`). Only constants are
/// folded — a byte register read would hide the width it was produced at.
fn fold_constant_byte_returns(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index + 1 < lines.len() {
        let indent = leading_spaces(&lines[index].text);
        if leading_spaces(&lines[index + 1].text) != indent
            || lines[index + 1].text.trim() != "return eax;"
        {
            index += 1;
            continue;
        }
        let text = lines[index].text.trim();
        let Some(value) = text
            .strip_prefix("al = ")
            .and_then(|rest| rest.strip_suffix(';'))
        else {
            index += 1;
            continue;
        };
        let constant = value
            .strip_prefix("0x")
            .map(|digits| i64::from_str_radix(digits, 16).is_ok())
            .unwrap_or_else(|| value.parse::<i64>().is_ok());
        if !constant {
            index += 1;
            continue;
        }
        lines[index].text = format!("{}return {value};", " ".repeat(indent));
        lines.remove(index + 1);
        index += 1;
    }
}

/// Drop a register write whose next mention in the same straight-line run is a full write to
/// the same 32/64-bit register: the value is never read. Copies like
/// `rax = var_b8; r9d = 0; r8d = 0; rax = var_b0;` are compiler register shuffling and only
/// add noise. Calls, branches, labels and assembly statements stop the scan, and an 8/16-bit
/// write (`al = 0`) does not kill the wider value.
fn drop_dead_register_writes(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index < lines.len() {
        let Some((target, value)) = plain_assignment(&lines[index].text) else {
            index += 1;
            continue;
        };
        let Some(base) = wide_register_base(target) else {
            index += 1;
            continue;
        };
        if contains_call(value) {
            index += 1;
            continue;
        }
        let indent = leading_spaces(&lines[index].text);
        let mut cursor = index + 1;
        let mut dead = false;
        while cursor < lines.len() {
            let text = lines[cursor].text.trim();
            if leading_spaces(&lines[cursor].text) != indent
                || is_control_line(text)
                || is_call_line(text)
                || text.starts_with("__asm(")
            {
                break;
            }
            if mentions_slot(text, target) {
                dead = plain_assignment(text).is_some_and(|(lhs, rhs)| {
                    wide_register_base(lhs) == Some(base) && !reads_register(rhs, target)
                });
                break;
            }
            cursor += 1;
        }
        if dead {
            lines.remove(index);
        } else {
            index += 1;
        }
    }
}

/// Base register of any spelling (`rax`/`eax`/`ax`/`al` -> 0, `r10d` -> 10).
fn register_base_any(name: &str) -> Option<u8> {
    const WIDE64: [&str; 16] = [
        "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12",
        "r13", "r14", "r15",
    ];
    const WIDE32: [&str; 16] = [
        "eax", "ecx", "edx", "ebx", "esp", "ebp", "esi", "edi", "r8d", "r9d", "r10d", "r11d",
        "r12d", "r13d", "r14d", "r15d",
    ];
    const LOW16: [&str; 8] = ["ax", "cx", "dx", "bx", "sp", "bp", "si", "di"];
    const LOW8: [&str; 8] = ["al", "cl", "dl", "bl", "spl", "bpl", "sil", "dil"];
    const HIGH8: [&str; 4] = ["ah", "ch", "dh", "bh"];
    for table in [&WIDE64[..], &WIDE32[..]] {
        if let Some(index) = table.iter().position(|entry| *entry == name) {
            return Some(index as u8);
        }
    }
    for table in [&LOW16[..], &LOW8[..]] {
        if let Some(index) = table.iter().position(|entry| *entry == name) {
            return Some(index as u8);
        }
    }
    if let Some(index) = HIGH8.iter().position(|entry| *entry == name) {
        return Some(index as u8);
    }
    let rest = name.strip_prefix('r')?;
    let digits = rest.trim_end_matches(['d', 'w', 'b']);
    if digits == rest {
        return None;
    }
    digits
        .parse::<u8>()
        .ok()
        .filter(|value| (8..=15).contains(value))
}

/// True when the text reads any spelling of the register (`rax`, `eax`, `al`, ...).
fn reads_register(text: &str, name: &str) -> bool {
    let Some(base) = register_base_any(name) else {
        return false;
    };
    text.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .any(|token| register_base_any(token) == Some(base))
}

/// Base register of a 32/64-bit spelling (`rax`/`eax` -> 0, `r10`/`r10d` -> 10).
fn wide_register_base(name: &str) -> Option<u8> {
    const BASES: [&str; 16] = [
        "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12",
        "r13", "r14", "r15",
    ];
    const BASES32: [&str; 16] = [
        "eax", "ecx", "edx", "ebx", "esp", "ebp", "esi", "edi", "r8d", "r9d", "r10d", "r11d",
        "r12d", "r13d", "r14d", "r15d",
    ];
    BASES
        .iter()
        .position(|base| *base == name)
        .or_else(|| BASES32.iter().position(|base| *base == name))
        .map(|index| index as u8)
}

/// Fold the consumers of a `sbb x, x` carry mask (`x = cond ? -1 : 0`):
/// `x = -(x)` turns the branches into `1`/`0` (a boolean), and `x &= y` selects `y`
/// (a conditional mask). Both stay one statement instead of spreading the idiom over two.
fn fold_carry_masks(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index + 1 < lines.len() {
        let Some((slot, value)) = plain_assignment(&lines[index].text) else {
            index += 1;
            continue;
        };
        let Some((condition, then, otherwise)) = parse_const_select(value) else {
            index += 1;
            continue;
        };
        if !((then == -1 && otherwise == 0) || (then == 0 && otherwise == -1)) {
            index += 1;
            continue;
        }
        let indent = " ".repeat(leading_spaces(&lines[index].text));
        let next = lines[index + 1].text.trim();
        if next == format!("{slot} = -({slot});") {
            lines[index].text = format!(
                "{indent}{slot} = ({condition} ? {} : {});",
                -then, -otherwise
            );
            lines.remove(index + 1);
            continue;
        }
        if let Some(mask) = next
            .strip_prefix(&format!("{slot} &= "))
            .and_then(|rest| rest.strip_suffix(';'))
        {
            let (then, otherwise) = if then == -1 { (mask, "0") } else { ("0", mask) };
            lines[index].text = format!("{indent}{slot} = ({condition} ? {then} : {otherwise});");
            lines.remove(index + 1);
            continue;
        }
        index += 1;
    }
}

/// Parse `((cond) ? -1 : 0)` into `(cond, -1, 0)`.
fn parse_const_select(value: &str) -> Option<(&str, i64, i64)> {
    let inner = value.strip_prefix('(')?.strip_suffix(')')?;
    let (condition, rest) = inner.rsplit_once(" ? ")?;
    let (then, otherwise) = rest.split_once(" : ")?;
    Some((
        condition.trim(),
        then.trim().parse().ok()?,
        otherwise.trim().parse().ok()?,
    ))
}

/// Fold a register round-trip that only feeds one store: `rax = &var_20; var_30 = rax;`
/// followed by another write to `rax` becomes `var_30 = &var_20;`. The value is consumed by
/// the store and the register is redefined right after, so nothing else can read it.
fn fold_store_copies(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index + 1 < lines.len() {
        let indent = leading_spaces(&lines[index].text);
        let (Some((temporary, value)), Some((slot, source))) = (
            plain_assignment(&lines[index].text),
            plain_assignment(&lines[index + 1].text),
        ) else {
            index += 1;
            continue;
        };
        if leading_spaces(&lines[index + 1].text) != indent
            || !is_identifier(temporary)
            || source != temporary
            || slot == temporary
            || mentions_slot(value, temporary)
        {
            index += 1;
            continue;
        }
        // The register must be dead after the store. Within the straight-line run that
        // starts right after it, the next mention has to be a full write; calls and
        // branches stop the scan because the value may be used implicitly.
        let mut cursor = index + 2;
        let mut dead = false;
        while cursor < lines.len() {
            let text = lines[cursor].text.trim();
            if leading_spaces(&lines[cursor].text) != indent
                || is_control_line(text)
                || is_call_line(text)
            {
                break;
            }
            if mentions_slot(text, temporary) {
                dead = plain_assignment(text).is_some_and(|(lhs, _)| lhs == temporary);
                break;
            }
            cursor += 1;
        }
        if !dead {
            index += 1;
            continue;
        }
        lines[index + 1].text = format!("{}{slot} = {value};", " ".repeat(indent));
        lines.remove(index);
    }
}

/// Inline a temporary that is written once and read exactly once by the next statement:
/// `eax = *(u32*)(rdi); if ((eax == 0))` becomes `if ((*(u32*)(rdi) == 0))`. The write
/// only names the value, so folding it into the single reader removes a register round-trip
/// and makes the condition read like source. Conditions with `&&`/`||` are skipped because
/// inlining could change when the right-hand side is evaluated.
///
/// Token frequencies are counted once instead of per candidate; a fold removes the write and
/// the read it replaces, so only that name's count changes.
/// Inline a temporary into the statement that reads it, when the temporary is written once
/// and read once in the whole function and the read is the immediately following line.
///
/// The rewrite keeps the evaluation order (the value is still computed where it was) and only
/// moves the expression text, which is what a decompiler's local-variable folding does:
/// `eax = *(u64*)(rbx); f(eax);` becomes `f(*(u64*)(rbx));`.
fn inline_adjacent_temporaries(lines: &mut Vec<PseudoLine>) {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for line in lines.iter() {
        for token in line
            .text
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .filter(|token| !token.is_empty())
        {
            *counts.entry(token.to_owned()).or_insert(0) += 1;
        }
    }
    let mut index = 0;
    while index + 1 < lines.len() {
        let statement = lines[index].text.trim();
        let Some(statement) = statement.strip_suffix(';') else {
            index += 1;
            continue;
        };
        let Some((lhs, rhs)) = statement.split_once(" = ") else {
            index += 1;
            continue;
        };
        let lhs = lhs.trim().to_owned();
        let rhs = rhs.trim().to_owned();
        // Only a register temporary can move into the next statement: a stack slot is a
        // variable of the function (`&var_30` is its address), not an expression to inline.
        let register = is_identifier(&lhs) && !lhs.starts_with("var_") && !lhs.starts_with("arg");
        if !register || rhs.is_empty() || is_frame_register(&lhs) {
            index += 1;
            continue;
        }
        if counts.get(lhs.as_str()).copied().unwrap_or(0) != 2 {
            index += 1;
            continue;
        }
        // A conditional expression reads worse inline than as a named temporary.
        if contains_token(&rhs, &lhs) || rhs.contains('?') {
            index += 1;
            continue;
        }
        let next = lines[index + 1].text.clone();
        let trimmed = next.trim();
        if trimmed.starts_with("if (")
            || trimmed.starts_with("while")
            || trimmed.starts_with("return ")
            || trimmed.starts_with("goto ")
            || trimmed.starts_with("do {")
            || trimmed.starts_with("else")
            || trimmed.starts_with('}')
            || trimmed.starts_with('{')
            || trimmed.starts_with("loc_")
            || trimmed.contains("__asm(")
        {
            index += 1;
            continue;
        }
        let Some(statement) = trimmed.strip_suffix(';') else {
            index += 1;
            continue;
        };
        if statement.is_empty()
            || assigns_to(statement, &lhs)
            || statement.contains(&format!("&{lhs}"))
        {
            index += 1;
            continue;
        }
        if statement
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .filter(|token| *token == lhs)
            .count()
            != 1
        {
            index += 1;
            continue;
        }
        let replacement = if needs_parentheses(&rhs) {
            format!("({rhs})")
        } else {
            rhs.clone()
        };
        let indent = " ".repeat(leading_spaces(&next));
        lines[index + 1].text =
            format!("{indent}{};", replace_token(statement, &lhs, &replacement));
        if let Some(count) = counts.get_mut(&lhs) {
            *count = count.saturating_sub(2);
        }
        lines.remove(index);
        continue;
    }
}

/// The frame registers carry the stack bookkeeping and are never a user temporary.
fn is_frame_register(name: &str) -> bool {
    matches!(
        name,
        "rsp" | "esp" | "sp" | "spl" | "rbp" | "ebp" | "bp" | "bpl"
    )
}

/// Whether `text` mentions `name` as a whole token.
fn contains_token(text: &str, name: &str) -> bool {
    text.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .any(|token| token == name)
}

/// Whether the statement writes `name` (`eax = …`, `eax += …`); a store through it is a read.
fn assigns_to(statement: &str, name: &str) -> bool {
    let trimmed = statement.trim_start();
    let Some(rest) = trimmed.strip_prefix(name) else {
        return false;
    };
    let rest = rest.trim_start();
    matches!(
        rest.chars().next(),
        Some('=' | '+' | '-' | '*' | '/' | '%' | '&' | '|' | '^' | '<' | '>' | '!' | '?')
    ) && !rest.starts_with("->")
}

/// The register on the left of an assignment (`rax = …`, `edx += …`), when the statement
/// starts with one. A store through memory (`*(u32*)(rax) = 0;`) does not count.
fn assigned_register_name(text: &str) -> Option<&str> {
    let trimmed = text.trim_start();
    let end = trimmed.find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))?;
    let name = &trimmed[..end];
    if !is_machine_register(name) {
        return None;
    }
    let rest = trimmed[end..].trim_start();
    matches!(
        rest.chars().next(),
        Some('=' | '+' | '-' | '*' | '/' | '%' | '&' | '|' | '^' | '<' | '>' | '!' | '?')
    )
    .then_some(name)
}

/// A substituted expression needs parentheses when it has an operator outside parentheses:
/// `a + b` must land as `(a + b) * 2`, while a cast chain like `(u32)(x)` does not.
fn needs_parentheses(expression: &str) -> bool {
    let mut depth = 0usize;
    for (position, ch) in expression.char_indices() {
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            // A leading operator is a prefix (`*(u64*)(p)`, `-1`) and binds tighter than
            // anything the surrounding statement can add.
            '+' | '-' | '*' | '/' | '%' | '&' | '|' | '^' | '<' | '>' | '?' | ':' | ','
                if depth == 0 && position > 0 =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

fn fold_single_use_temporaries(lines: &mut Vec<PseudoLine>) {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for line in lines.iter() {
        for token in line
            .text
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .filter(|token| !token.is_empty())
        {
            *counts.entry(token.to_owned()).or_insert(0) += 1;
        }
    }
    let mut index = 0;
    while index + 1 < lines.len() {
        let statement = lines[index].text.trim();
        let Some(statement) = statement.strip_suffix(';') else {
            index += 1;
            continue;
        };
        let Some((lhs, rhs)) = statement.split_once(" = ") else {
            index += 1;
            continue;
        };
        let lhs = lhs.trim().to_owned();
        let rhs = rhs.trim().to_owned();
        if !is_identifier(&lhs) || rhs.is_empty() {
            index += 1;
            continue;
        }
        if counts.get(lhs.as_str()).copied().unwrap_or(0) != 2 {
            index += 1;
            continue;
        }
        let next = lines[index + 1].text.clone();
        let trimmed = next.trim();
        let indent = " ".repeat(leading_spaces(&next));
        if let Some(rest) = trimmed.strip_prefix("if (") {
            let Some(condition) = rest.strip_suffix(") {") else {
                index += 1;
                continue;
            };
            if condition.contains("&&") || condition.contains("||") {
                index += 1;
                continue;
            }
            if condition
                .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                .filter(|token| **token == lhs)
                .count()
                != 1
            {
                index += 1;
                continue;
            }
            let condition = replace_token(condition, &lhs, &rhs);
            lines[index + 1].text = format!("{indent}if ({condition}) {{");
            if let Some(count) = counts.get_mut(&lhs) {
                *count = count.saturating_sub(2);
            }
            lines.remove(index);
            continue;
        }
        if let Some(expression) = trimmed
            .strip_prefix("return ")
            .and_then(|rest| rest.strip_suffix(';'))
        {
            // A returned expression is evaluated right after the assignment, so the
            // temporary can be inlined the same way as a condition.
            if expression.contains("&&") || expression.contains("||") {
                index += 1;
                continue;
            }
            if expression
                .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                .filter(|token| **token == lhs)
                .count()
                != 1
            {
                index += 1;
                continue;
            }
            lines[index + 1].text =
                format!("{indent}return {};", replace_token(expression, &lhs, &rhs));
            if let Some(count) = counts.get_mut(&lhs) {
                *count = count.saturating_sub(2);
            }
            lines.remove(index);
            continue;
        }
        index += 1;
    }
}

/// Replace whole identifier tokens, never substrings (`rax` inside `rax2`), and never
/// inside a quoted string literal.
pub(crate) fn replace_token(text: &str, token: &str, replacement: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut word = String::new();
    let mut quoted = false;
    let mut escaped = false;
    for ch in text.chars() {
        if quoted {
            output.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                quoted = false;
            }
            continue;
        }
        if ch == '"' {
            if word == token {
                output.push_str(replacement);
            } else {
                output.push_str(&word);
            }
            word.clear();
            quoted = true;
            output.push(ch);
            continue;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' {
            word.push(ch);
        } else {
            if word == token {
                output.push_str(replacement);
            } else {
                output.push_str(&word);
            }
            word.clear();
            output.push(ch);
        }
    }
    if word == token {
        output.push_str(replacement);
    } else {
        output.push_str(&word);
    }
    output
}

/// Drop a store to a stack slot when the slot is overwritten later in the same
/// straight-line run without being read. Compilers materialize intermediate values into
/// locals that are immediately replaced (`var_30 = 0; ... var_30 = rax;`); only the last
/// store matters. Scanning stops at the first control-flow line, so a value that may be
/// read on another path is never removed.
fn drop_dead_slot_stores(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index < lines.len() {
        let Some((slot, rhs)) = plain_assignment(&lines[index].text) else {
            index += 1;
            continue;
        };
        if !slot.starts_with("var_") || !is_identifier(slot) || mentions_slot(rhs, slot) {
            index += 1;
            continue;
        }
        if contains_call(rhs) {
            index += 1;
            continue;
        }
        let mut cursor = index + 1;
        let mut dead = false;
        while cursor < lines.len() {
            let text = lines[cursor].text.trim();
            if text.is_empty() {
                cursor += 1;
                continue;
            }
            if is_control_line(text) {
                break;
            }
            // A call can read the outgoing stack area (arguments 5+), so a slot store is
            // not dead just because no later statement names it.
            if contains_call(text) {
                break;
            }
            if mentions_slot(text, slot) {
                dead = plain_assignment(text).is_some_and(|(lhs, _)| lhs == slot);
                break;
            }
            cursor += 1;
        }
        if dead {
            lines.remove(index);
        } else {
            index += 1;
        }
    }
}

/// Lines that end a straight-line run: branches, loops, labels, calls through a raw
/// expression and closing braces.
fn is_control_line(text: &str) -> bool {
    text.starts_with("if (")
        || text.starts_with("while")
        || text.starts_with("for ")
        || text.starts_with("do {")
        || text.starts_with("switch")
        || text.starts_with("goto ")
        || text.starts_with("return")
        || text.starts_with("break;")
        || text.starts_with("continue;")
        || text.starts_with("loc_")
        || text.starts_with('}')
        || text.starts_with("(*")
}

/// Collapse `r = *(T*)(a); r -= k; *(T*)(a) = r;` into `*(T*)(a) -= k;`. The temporary
/// register only carries the loaded value back to the same slot, so the update can be
/// written against the lvalue directly, as the original source did.
fn fold_load_modify_store(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index + 2 < lines.len() {
        let first = lines[index].text.trim();
        let second = lines[index + 1].text.trim();
        let third = lines[index + 2].text.trim();
        let Some((register, ty, address)) = parse_load(first) else {
            index += 1;
            continue;
        };
        let Some((compound_register, operator, value)) = parse_compound(second) else {
            index += 1;
            continue;
        };
        let Some((store_ty, store_address, stored)) = parse_store(third) else {
            index += 1;
            continue;
        };
        if compound_register != register
            || stored != register
            || store_ty != ty
            || store_address != address
        {
            index += 1;
            continue;
        }
        // The fold drops the instruction that defined `register`. If a later statement still
        // reads it (notably `return;` returning `eax`), the value would be lost.
        if register_read_before_write(lines, index + 3, register) {
            index += 1;
            continue;
        }
        let indent = " ".repeat(leading_spaces(&lines[index].text));
        let addr = lines[index].addr;
        lines.splice(
            index..index + 3,
            [PseudoLine {
                addr,
                text: format!("{indent}*({ty})({address}) {operator}= {value};"),
            }],
        );
        index += 1;
    }
}

/// True when `register` is read on some later statement before being completely redefined.
/// `return;` counts as a read of `eax`/`rax`, since that is the value the caller receives.
fn register_read_before_write(lines: &[PseudoLine], start: usize, register: &str) -> bool {
    for line in &lines[start..] {
        let text = line.text.trim();
        if text == "return;" && matches!(register, "eax" | "rax") {
            return true;
        }
        let assignment = plain_assignment(text);
        let compound = parse_compound(text);
        let writes = assignment.is_some_and(|(lhs, _)| lhs == register)
            || compound.is_some_and(|(lhs, _, _)| lhs == register);
        if !mentions_slot(text, register) {
            if writes {
                return false;
            }
            continue;
        }
        // The register is mentioned: a write that reads it still uses the old value, a
        // plain write kills the definition, anything else reads it.
        let reads_own_value = assignment.is_some_and(|(_, rhs)| mentions_slot(rhs, register))
            || compound.is_some_and(|(_, _, value)| mentions_slot(value, register));
        return reads_own_value || !writes;
    }
    false
}

/// Parse `r = *(T)(a);` into `(r, T, a)`.
fn parse_load(text: &str) -> Option<(&str, &str, &str)> {
    let statement = text.strip_suffix(';')?;
    let (lhs, rhs) = statement.split_once(" = ")?;
    let lhs = lhs.trim();
    if !is_identifier(lhs) {
        return None;
    }
    let (ty, address) = parse_dereference(rhs.trim())?;
    Some((lhs, ty, address))
}

/// Parse `*(T)(a) = r;` into `(T, a, r)`.
fn parse_store(text: &str) -> Option<(&str, &str, &str)> {
    let statement = text.strip_suffix(';')?;
    let (lhs, rhs) = statement.split_once(" = ")?;
    let (ty, address) = parse_dereference(lhs.trim())?;
    let register = rhs.trim();
    if !is_identifier(register) {
        return None;
    }
    Some((ty, address, register))
}

/// Parse `r op= value;` into `(r, op, value)`.
fn parse_compound(text: &str) -> Option<(&str, &str, &str)> {
    let statement = text.strip_suffix(';')?;
    for operator in ["<<=", ">>=", "+=", "-=", "*=", "&=", "|=", "^="] {
        let Some(position) = statement.find(operator) else {
            continue;
        };
        if position == 0 || !statement[..position].ends_with(' ') {
            continue;
        }
        let register = statement[..position].trim();
        let value = statement[position + operator.len()..].trim();
        if is_identifier(register) && !value.is_empty() {
            return Some((register, &operator[..operator.len() - 1], value));
        }
    }
    None
}

fn parse_dereference(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix("*(")?;
    let (ty, rest) = rest.split_once(')')?;
    let rest = rest.trim();
    let address = rest.strip_prefix('(')?.strip_suffix(')')?;
    Some((ty, address))
}

/// Propagate an argument copied to a callee-saved register in the straight-line prologue:
/// `rsi = arg1;` followed by many `rsi` reads becomes direct `arg1` reads and the copy is
/// dropped. Sound only when the copy runs unconditionally (no branch/label before it) and
/// the register is never assigned again anywhere in the function; the register must be
/// callee-saved, because a call could otherwise clobber it between copy and read.
/// A slot that only ever receives one argument is that argument, not a local: `var_40 = arg4;`
/// plus later reads of `var_40` become reads of `arg4`, and the spill disappears. The rewrite
/// needs the slot to be written exactly once and never have its address taken (a call could
/// write through `&var_40`).
fn propagate_argument_spills(lines: &mut Vec<PseudoLine>) {
    let mut writes: HashMap<String, usize> = HashMap::new();
    let mut address_taken: BTreeSet<String> = BTreeSet::new();
    for line in lines.iter() {
        let text = line.text.trim();
        if let Some((lhs, _)) = text.split_once(" = ")
            && lhs.trim().starts_with("var_")
        {
            *writes.entry(lhs.trim().to_owned()).or_default() += 1;
        }
        for slot in slots_with_address(&line.text) {
            address_taken.insert(slot);
        }
    }
    let mut spills: Vec<(String, String)> = Vec::new();
    for line in lines.iter() {
        let text = line.text.trim().trim_end_matches(';');
        let Some((lhs, rhs)) = text.split_once(" = ") else {
            continue;
        };
        let slot = lhs.trim();
        let argument = rhs.trim();
        if !slot.starts_with("var_") || !argument.starts_with("arg") {
            continue;
        }
        if argument[3..].chars().all(|ch| ch.is_ascii_digit())
            && writes.get(slot) == Some(&1)
            && !address_taken.contains(slot)
        {
            spills.push((slot.to_owned(), argument.to_owned()));
        }
    }
    if spills.is_empty() {
        return;
    }
    for line in lines.iter_mut() {
        for (slot, argument) in &spills {
            line.text = replace_token(&line.text, slot, argument);
        }
    }
    // The spill line is now `argN = argN;`.
    lines.retain(|line| {
        let text = line.text.trim().trim_end_matches(';');
        let Some((lhs, rhs)) = text.split_once(" = ") else {
            return true;
        };
        lhs.trim() != rhs.trim()
    });
}

/// The `var_…` slots whose address is taken (`&var_20`) in `text`.
fn slots_with_address(text: &str) -> Vec<String> {
    let mut slots = Vec::new();
    let mut rest = text;
    while let Some(position) = rest.find("&var_") {
        let after = &rest[position + 1..];
        let length = after
            .chars()
            .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
            .count();
        if length > 4 {
            slots.push(after[..length].to_owned());
        }
        rest = &rest[position + 5..];
    }
    slots
}

fn propagate_argument_copies(lines: &mut Vec<PseudoLine>) {
    let mut copies: Vec<(usize, String, String)> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let text = line.text.trim();
        if text.starts_with('}')
            || text.starts_with("if (")
            || text.starts_with("while")
            || text.starts_with("for ")
            || text.starts_with("do {")
            || text.starts_with("switch")
            || text.starts_with("goto ")
            || text.starts_with("return")
            || text.starts_with("loc_")
        {
            break;
        }
        let Some((lhs, rhs)) = plain_assignment(text) else {
            continue;
        };
        if rhs.starts_with("arg")
            && rhs[3..].chars().all(|ch| ch.is_ascii_digit())
            && matches!(lhs, "rbx" | "rsi" | "rdi" | "r12" | "r13" | "r14" | "r15")
        {
            copies.push((index, lhs.to_owned(), rhs.to_owned()));
        }
    }
    copies.retain(|(_, register, _)| {
        lines
            .iter()
            .filter(|line| assigns_register(&line.text, register))
            .count()
            == 1
    });
    if copies.is_empty() {
        return;
    }
    for (index, register, argument) in &copies {
        for (line_index, line) in lines.iter_mut().enumerate() {
            if line_index <= *index || !line.text.contains(register.as_str()) {
                continue;
            }
            line.text = replace_token(&line.text, register, argument);
        }
    }
    for (index, _, _) in copies.into_iter().rev() {
        lines.remove(index);
    }
}

/// True when the statement writes the given register (`rsi = ...`, `rsi += ...`).
fn assigns_register(text: &str, register: &str) -> bool {
    let text = text.trim();
    let Some(rest) = text.strip_prefix(register) else {
        return false;
    };
    rest.starts_with(" = ")
        || rest.starts_with(" += ")
        || rest.starts_with(" -= ")
        || rest.starts_with(" *= ")
        || rest.starts_with(" &= ")
        || rest.starts_with(" |= ")
        || rest.starts_with(" ^= ")
        || rest.starts_with(" <<= ")
        || rest.starts_with(" >>= ")
}

/// Merge consecutive `if (c) { body }` arms that share an identical terminating body into
/// one `if (c1 || c2) { body }`. Compilers lower a short-circuit `||` chain into a series
/// of conditional jumps to the same block; without this pass the structurer duplicates the
/// body once per condition, which hides the original `||` expression.
fn merge_identical_if_arms(lines: &mut Vec<PseudoLine>) {
    let mut braces = line_braces(lines);
    let mut index = 0;
    while index < lines.len() {
        let Some((first_condition, first_close)) = standalone_if_block(lines, index, &braces)
        else {
            index += 1;
            continue;
        };
        let key = body_key(&lines[index + 1..first_close]);
        let Some(key) = key.filter(|key| !key.is_empty()) else {
            index += 1;
            continue;
        };
        if !body_terminates(&lines[index + 1..first_close]) {
            index += 1;
            continue;
        }
        let mut conditions = vec![first_condition];
        let mut last_close = first_close;
        loop {
            let mut next = last_close + 1;
            while next < lines.len() && lines[next].text.trim().is_empty() {
                next += 1;
            }
            let Some((condition, close)) = standalone_if_block(lines, next, &braces) else {
                break;
            };
            if leading_spaces(&lines[next].text) != leading_spaces(&lines[index].text) {
                break;
            }
            let body = &lines[next + 1..close];
            if body_key(body) != Some(key.clone()) || !body_terminates(body) {
                break;
            }
            conditions.push(condition);
            last_close = close;
        }
        if conditions.len() < 2 {
            index = first_close + 1;
            continue;
        }
        let indent = " ".repeat(leading_spaces(&lines[index].text));
        lines[index].text = format!("{indent}if ({}) {{", conditions.join(" || "));
        lines.drain(first_close + 1..=last_close);
        // The merge rewrote lines, so the precomputed brace counts are stale.
        braces = line_braces(lines);
        index = first_close + 1;
    }
}

/// Recognise a standalone `if (cond) {` block at `index` and return its condition plus the
/// line index of its closing brace. An `else` arm disqualifies the block.
fn standalone_if_block(
    lines: &[PseudoLine],
    index: usize,
    braces: &[isize],
) -> Option<(String, usize)> {
    let line = lines.get(index)?;
    let text = line.text.trim();
    let condition = text.strip_prefix("if (")?.strip_suffix(") {")?.to_owned();
    let mut depth = 0isize;
    for offset in 0..lines.len().saturating_sub(index) {
        depth += braces[index + offset];
        if depth == 0 {
            let text = lines[index + offset].text.trim();
            if text.starts_with("} else") || text.starts_with("else") {
                return None;
            }
            return Some((condition, index + offset));
        }
    }
    None
}

/// The condition of a block `if` line (`if (cond) {`), or `None` for anything else.
fn if_condition(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("if (")?;
    let condition = rest.strip_suffix(") {")?;
    // `if () {` is already a lint finding; never manufacture one here.
    if condition.trim().is_empty() || condition.contains(") {") {
        return None;
    }
    Some(condition)
}

/// Index of the line closing the block opened at `open`, using precomputed brace counts.
fn block_end_by_braces(braces: &[isize], open: usize) -> Option<usize> {
    let mut depth = 0isize;
    for (index, net) in braces.iter().enumerate().skip(open) {
        depth += net;
        if depth == 0 {
            return Some(index);
        }
    }
    None
}

/// An `if` whose entire body is another `if` reads as two nested blocks, but the source had one
/// condition: `if (a) { if (b) { … } }` folds into `if (a && b) { … }`. Neither arm may have an
/// `else` — otherwise the inner `else` would rebind — so only the plain nesting is folded, and
/// the body moves one indentation level out to keep the surrounding shape.
fn collapse_nested_if_wrappers(lines: &mut Vec<PseudoLine>) {
    let mut braces = line_braces(lines);
    let mut index = 0;
    while index + 1 < lines.len() {
        let outer = lines[index].text.clone();
        let outer_trimmed = outer.trim_start();
        let Some(outer_condition) = if_condition(outer_trimmed) else {
            index += 1;
            continue;
        };
        let inner = lines[index + 1].text.clone();
        let inner_trimmed = inner.trim_start();
        let Some(inner_condition) = if_condition(inner_trimmed) else {
            index += 1;
            continue;
        };
        let outer_indent = outer.len() - outer_trimmed.len();
        let inner_indent = inner.len() - inner_trimmed.len();
        if inner_indent <= outer_indent {
            index += 1;
            continue;
        }
        let Some(inner_end) = block_end_by_braces(&braces, index + 1) else {
            index += 1;
            continue;
        };
        // The inner block has to be the whole outer body, and the inner `if` must own no
        // `else`: the close right after it is the outer one.
        if lines[inner_end].text.trim() != "}" {
            index += 1;
            continue;
        }
        if lines.get(inner_end + 1).map(|line| line.text.trim()) != Some("}") {
            index += 1;
            continue;
        }
        if lines[index + 2..inner_end].iter().any(|line| {
            let text = line.text.trim();
            (text == "} else {" || text.starts_with("else"))
                && line.text.len() - line.text.trim_start().len() == inner_indent
        }) {
            index += 1;
            continue;
        }
        if inner_end == index + 2 {
            // Empty inner body: folding would only produce `if (a && b) { }`.
            index += 1;
            continue;
        }
        let merged = merge_conditions(outer_condition, inner_condition);
        lines[index].text = format!("{}if ({merged}) {{", " ".repeat(outer_indent));
        // Drop the inner header and its close, and lift the body one level.
        lines.remove(index + 1);
        lines.remove(inner_end - 1);
        let shift = inner_indent - outer_indent;
        for line in lines[index + 1..inner_end - 1].iter_mut() {
            let text = line.text.clone();
            if text.trim().is_empty() {
                continue;
            }
            let indent = text.len() - text.trim_start().len();
            if indent < shift {
                continue;
            }
            line.text = text[shift..].to_owned();
        }
        braces = line_braces(lines);
        // The merged `if` may now wrap another single `if`; retry at the same index.
    }
}

/// Join two conditions for an `if`, parenthesising a side that carries a top-level `||`.
fn merge_conditions(outer: &str, inner: &str) -> String {
    // `a && a` is just `a`; the CFG splits a repeated test into two blocks.
    if outer.trim() == inner.trim() {
        return outer.trim().to_owned();
    }
    let wrap = |condition: &str| -> String {
        if has_top_level_or(condition) {
            format!("({condition})")
        } else {
            condition.to_owned()
        }
    };
    format!("{} && {}", wrap(outer), wrap(inner))
}

/// Whether `condition` has a `||` outside any parentheses.
fn has_top_level_or(condition: &str) -> bool {
    let mut depth = 0isize;
    let bytes = condition.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            b'|' if depth == 0 && bytes.get(index + 1) == Some(&b'|') => return true,
            _ => {}
        }
        index += 1;
    }
    false
}

/// Net braces opened by each line, so a block scan does not recount them per candidate.
fn line_braces(lines: &[PseudoLine]) -> Vec<isize> {
    lines
        .iter()
        .map(|line| {
            let text = line.text.trim();
            text.matches('{').count() as isize - text.matches('}').count() as isize
        })
        .collect()
}

/// Structural fingerprint of an arm body. Label definitions are ignored so a body that
/// was emitted with a shared-block label can still match its unlabelled copies; a `goto`
/// inside the body is not merged because copying it would relocate the jump's labels.
fn body_key(body: &[PseudoLine]) -> Option<String> {
    let mut lines = Vec::with_capacity(body.len());
    for line in body {
        let text = line.text.trim();
        if text.is_empty() || (text.starts_with("loc_") && text.ends_with(':')) {
            continue;
        }
        if text.starts_with("goto loc_") {
            return None;
        }
        lines.push(text);
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

/// The copy runs at most once per path only if every path through it leaves the current
/// block; a `return` (or loop `break`/`continue`) on the last line guarantees that.
fn body_terminates(body: &[PseudoLine]) -> bool {
    let Some(last) = body.iter().rev().find(|line| !line.text.trim().is_empty()) else {
        return false;
    };
    let text = last.text.trim();
    (text.starts_with("return") && text.ends_with(';')) || text == "break;" || text == "continue;"
}

/// A jump to the last labelled tail can be turned into a copy of that short tail followed
/// by `return`; there is no later block in the function to continue into.
fn fold_last_label_tails(lines: &mut Vec<PseudoLine>) {
    let Some((label_index, target)) = lines.iter().enumerate().rev().find_map(|(index, line)| {
        let text = line.text.trim();
        let label = text.strip_suffix(':')?;
        let addr = label.strip_prefix("loc_")?;
        Some((index, u64::from_str_radix(addr, 16).ok()?))
    }) else {
        return;
    };
    let mut tail: Vec<(Address, String)> = Vec::new();
    let mut depth = 0usize;
    for line in &lines[label_index + 1..] {
        let text = line.text.trim();
        if text.is_empty() {
            continue;
        }
        if depth == 0 && text.starts_with('}') {
            break;
        }
        if text.starts_with("while")
            || text.starts_with("for ")
            || text.starts_with("switch")
            || text.starts_with("goto loc_")
            || text.starts_with("loc_")
        {
            return;
        }
        if text.starts_with('}') {
            depth = depth.saturating_sub(1);
        }
        depth += text.matches('{').count();
        depth = depth.saturating_sub(
            text.matches('}')
                .count()
                .saturating_sub(usize::from(text.starts_with('}'))),
        );
        tail.push((line.addr, text.to_owned()));
        if depth == 0 && tail.len() > 16 {
            break;
        }
    }
    if depth != 0 || tail.len() > 128 {
        return;
    }
    // `break`/`continue` bind to the loop at the copy site, not the one they came from.
    if tail
        .iter()
        .any(|(_, line)| line.ends_with("break;") || line.ends_with("continue;"))
    {
        return;
    }
    // The target exits every enclosing branch and runs the function epilogue. Copy that
    // epilogue too; otherwise a bare `return` would skip stack/cookie restoration.
    if tail.last().is_none_or(|(_, line)| line != "return;") {
        let Some(return_index) = lines.iter().rposition(|line| line.text.trim() == "return;")
        else {
            return;
        };
        let mut epilogue_start = return_index;
        while epilogue_start > 0 {
            let text = lines[epilogue_start - 1].text.trim();
            if text.starts_with('}')
                || text.starts_with("if (")
                || text.starts_with("while")
                || text.starts_with("for ")
                || text.starts_with("switch")
                || text.starts_with("goto loc_")
                || text.starts_with("loc_")
            {
                break;
            }
            epilogue_start -= 1;
        }
        let epilogue: Vec<(Address, String)> = lines[epilogue_start..=return_index]
            .iter()
            .map(|line| (line.addr, line.text.trim().to_owned()))
            .collect();
        if epilogue.len() > 32 {
            return;
        }
        tail.extend(epilogue);
    }
    let needs_return = false;
    let loop_exits = pending_loop_continuations(lines);
    let mut output = Vec::with_capacity(lines.len());
    for line in lines.drain(..) {
        let text = line.text.trim();
        let Some(jump) = goto_target(&line.text) else {
            output.push(line);
            continue;
        };
        if is_pending_loop_continuation(&loop_exits, jump) {
            output.push(line);
            continue;
        }
        if jump != target {
            output.push(line);
            continue;
        }
        let indent = " ".repeat(leading_spaces(&line.text));
        let conditional = text
            .split_once(") goto loc_")
            .map(|(condition, _)| condition.strip_prefix("if (").unwrap_or(condition));
        if let Some(condition) = conditional {
            output.push(PseudoLine {
                addr: line.addr,
                text: format!("{indent}if ({condition}) {{"),
            });
            append_indented_tail(&mut output, &format!("{indent}    "), tail.as_slice());
            if needs_return {
                output.push(PseudoLine {
                    addr: line.addr,
                    text: format!("{indent}    return;"),
                });
            }
            output.push(PseudoLine {
                addr: line.addr,
                text: format!("{indent}}}"),
            });
        } else {
            append_tail_after_jump(&mut output, line.addr, &indent, text, tail.as_slice());
            if needs_return {
                output.push(PseudoLine {
                    addr: line.addr,
                    text: format!("{indent}return;"),
                });
            }
        }
    }
    *lines = output;
}

/// Copy a straight-line tail into an unconditional jump site. A jump line may carry code
/// before `goto loc_`: in particular a switch arm `case N: goto loc_tail;` (or `default:`).
/// Replacing the whole line used to erase the case label, leaving the arm's statements at
/// switch scope where the matching selector value fell through and never executed them.
/// Keep the prefix and wrap the copied tail in a block so `case N: { … }` stays one arm.
fn append_tail_after_jump(
    output: &mut Vec<PseudoLine>,
    addr: Address,
    indent: &str,
    text: &str,
    tail: &[(Address, String)],
) {
    let prefix = text
        .split_once("goto loc_")
        .map(|(prefix, _)| prefix.trim_end())
        .unwrap_or("");
    if prefix.is_empty() {
        append_indented_tail(output, indent, tail);
        return;
    }
    let open = if prefix.ends_with('{') {
        prefix.to_owned()
    } else {
        format!("{prefix} {{")
    };
    output.push(PseudoLine {
        addr,
        text: format!("{indent}{open}"),
    });
    append_indented_tail(output, &format!("{indent}    "), tail);
    output.push(PseudoLine {
        addr,
        text: format!("{indent}}}"),
    });
}

/// Copy a balanced tail while restoring one indentation level per brace. The source lines
/// are trimmed, so nested `if`/`else` bodies would otherwise collapse to one column. Each
/// copied line keeps the address of the instruction it stands for.
fn append_indented_tail(output: &mut Vec<PseudoLine>, base: &str, tail: &[(Address, String)]) {
    let mut depth = 0usize;
    for (addr, body) in tail {
        let text = body.trim();
        if text.starts_with('}') {
            depth = depth.saturating_sub(1);
        }
        output.push(PseudoLine {
            addr: *addr,
            text: format!("{base}{}{text}", "    ".repeat(depth)),
        });
        if text.ends_with('{') {
            depth += 1;
        }
    }
}

/// Replace jumps to a label whose own block is exactly `return;` with a direct `return;`.
/// These labels are the common function epilogue after stack restores have already been
/// hidden; keeping the jump obscures an otherwise structured early exit.
fn fold_return_labels(lines: &mut [PseudoLine]) {
    let mut returns = BTreeSet::new();
    for (index, line) in lines.iter().enumerate() {
        let text = line.text.trim();
        let Some(label) = text.strip_suffix(':') else {
            continue;
        };
        if !label.starts_with("loc_") {
            continue;
        }
        // Only the statements belonging to this label's block count. A label nested inside
        // an `if` is followed by the enclosing `}` long before the next label, so scanning
        // to the next label would swallow unrelated sibling code.
        let mut depth = 0usize;
        let mut body = Vec::new();
        for candidate in &lines[index + 1..] {
            let text = candidate.text.trim();
            if text.is_empty() {
                continue;
            }
            if depth == 0
                && (text.starts_with('}') || (text.starts_with("loc_") && text.ends_with(':')))
            {
                break;
            }
            if text.starts_with('}') {
                depth = depth.saturating_sub(1);
            }
            depth += text.matches('{').count();
            depth = depth.saturating_sub(
                text.matches('}')
                    .count()
                    .saturating_sub(usize::from(text.starts_with('}'))),
            );
            body.push(text);
        }
        body.retain(|text| !text.starts_with('}'));
        if body == ["return;"] || body.is_empty() {
            returns.insert(label.to_owned());
        }
    }
    if returns.is_empty() {
        return;
    }
    for line in lines.iter_mut() {
        let text = line.text.trim();
        let Some((prefix, target)) = text
            .strip_prefix("goto loc_")
            .map(|target| ("", target))
            .or_else(|| text.split_once(") goto loc_"))
        else {
            continue;
        };
        let target = target.trim_end_matches(';');
        if !returns.contains(&format!("loc_{target}")) {
            continue;
        }
        let indent = " ".repeat(leading_spaces(&line.text));
        line.text = if prefix.is_empty() {
            format!("{indent}return;")
        } else {
            let condition = prefix.strip_prefix("if (").unwrap_or(prefix);
            format!("{indent}if ({condition}) return;")
        };
    }
}

/// Remove labels/gotos that add no control flow: a `goto` whose target label is the
/// very next line, and labels that are never referenced. Fallback output otherwise
/// contains long runs of `goto loc_x; loc_x:` pairs that hide the actual structure.
fn tidy_labels(lines: &mut Vec<PseudoLine>) {
    if lines.len() < 2 {
        return;
    }
    // Drop `goto L;` when `L:` follows: both paths reach the same line.
    let capacity = lines.len();
    let mut output = Vec::with_capacity(capacity);
    let mut iter = lines.drain(..).peekable();
    while let Some(line) = iter.next() {
        let redundant = goto_target(&line.text).is_some_and(|target| {
            iter.peek()
                .is_some_and(|next| next.text.trim() == format!("loc_{target:x}:"))
        });
        if !redundant {
            output.push(line);
        }
    }
    drop(iter);
    *lines = output;

    // Collect every jump target in one pass; a label no jump names is dead.
    let mut referenced: HashSet<u64> = HashSet::new();
    for line in lines.iter() {
        if let Some(target) = goto_target(&line.text) {
            referenced.insert(target);
        }
    }
    lines.retain(|line| match label_address(line.text.trim()) {
        Some(address) => referenced.contains(&address),
        None => true,
    });
}

/// Address of a `loc_<hex>:` definition, if the line is one.
fn label_address(text: &str) -> Option<u64> {
    text.strip_suffix(':')
        .and_then(|label| label.strip_prefix("loc_"))
        .and_then(|hex| u64::from_str_radix(hex, 16).ok())
}

fn goto_target(text: &str) -> Option<u64> {
    let text = text.trim();
    // A jump may follow a `case` label (`case 0: goto loc_…;`) or a condition, so look for the
    // keyword anywhere instead of only at the start of the line.
    let rest = if let Some(rest) = text.strip_prefix("goto loc_") {
        rest
    } else if let Some((_, rest)) = text.split_once(") goto loc_") {
        rest
    } else if let Some((_, rest)) = text.split_once("goto loc_") {
        rest
    } else {
        return None;
    };
    rest.strip_suffix(';')
        .and_then(|hex| u64::from_str_radix(hex, 16).ok())
}

fn intersect(
    order: &BTreeMap<usize, usize>,
    dom: &[Option<usize>],
    mut left: usize,
    mut right: usize,
) -> usize {
    while left != right {
        while order.get(&left).copied().unwrap_or(0) > order.get(&right).copied().unwrap_or(0) {
            left = dom[left].unwrap_or(left);
        }
        while order.get(&right).copied().unwrap_or(0) > order.get(&left).copied().unwrap_or(0) {
            right = dom[right].unwrap_or(right);
        }
    }
    left
}

/// Drop the generator's wrapping parentheses in one-line conditionals:
/// `if ((x == 0)) break;` becomes `if (x == 0) break;`, and likewise for `continue`,
/// `return ...` and `goto loc_...`.
fn strip_inline_condition_parentheses(lines: &mut [PseudoLine]) {
    for line in lines.iter_mut() {
        let text = line.text.trim();
        let Some(rest) = text.strip_prefix("if ") else {
            continue;
        };
        let Some(close) = matching_close(rest) else {
            continue;
        };
        let tail = &rest[close + 1..];
        let tail_ok = matches!(tail, " break;" | " continue;")
            || (tail.starts_with(" return ") && tail.ends_with(';'))
            || (tail.starts_with(" goto ") && tail.ends_with(';'));
        if !tail_ok {
            continue;
        }
        let condition = &rest[1..close];
        if !condition.starts_with('(') || matching_close(condition) != Some(condition.len() - 1) {
            continue;
        }
        let inner = &condition[1..condition.len() - 1];
        if inner.is_empty() {
            continue;
        }
        let indent = " ".repeat(leading_spaces(&line.text));
        line.text = format!("{indent}if ({inner}){tail}");
    }
}

/// Drop an `else` whose `if` arm always leaves the construct (`return`, `break`, `continue`
/// or `goto`): the arm after it is just the following code. Unwrapping it removes a level of
/// nesting and matches the early-exit style of the original source.
fn flatten_terminating_else(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index < lines.len() {
        if lines[index].text.trim() != "} else {" {
            index += 1;
            continue;
        }
        let else_indent = leading_spaces(&lines[index].text);
        let Some(previous) = index.checked_sub(1) else {
            index += 1;
            continue;
        };
        if leading_spaces(&lines[previous].text) != else_indent + 4
            || !terminates_arm(lines[previous].text.trim())
        {
            index += 1;
            continue;
        }
        let Some(close) = closing_brace(lines, index + 1, 1) else {
            index += 1;
            continue;
        };
        lines[index].text = format!("{}}}", " ".repeat(else_indent));
        for line in &mut lines[index + 1..close] {
            let strip = leading_spaces(&line.text).min(4);
            line.text = line.text[strip..].to_owned();
        }
        lines.remove(close);
        index += 1;
    }
}

/// Last statement of a block, as far as control flow is concerned: it never falls through.
fn terminates_arm(text: &str) -> bool {
    text == "break;"
        || text == "continue;"
        || (text.starts_with("return") && text.ends_with(';'))
        || (text.starts_with("goto ") && text.ends_with(';'))
}

/// Index of the line whose `}` brings the brace depth back to zero, starting at `start`
/// already inside `depth` open braces.
fn closing_brace(lines: &[PseudoLine], start: usize, depth: usize) -> Option<usize> {
    let mut depth = depth;
    for (offset, line) in lines[start..].iter().enumerate() {
        depth += line.text.matches('{').count();
        depth = depth.saturating_sub(line.text.matches('}').count());
        if depth == 0 {
            return Some(start + offset);
        }
    }
    None
}

/// Merge `} else { if (cond) { ... } }` into `} else if (cond) { ... }` when the nested
/// `if` is the only statement of the else arm. Sources spell an else-if chain that way and
/// the extra nesting hides the chain; the body keeps its meaning and only moves one level
/// left.
fn merge_else_if(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index + 1 < lines.len() {
        if lines[index].text.trim() != "} else {" {
            index += 1;
            continue;
        }
        let else_indent = leading_spaces(&lines[index].text);
        let nested = lines[index + 1].text.trim();
        if leading_spaces(&lines[index + 1].text) != else_indent + 4
            || !nested.starts_with("if (")
            || !nested.ends_with(") {")
        {
            index += 1;
            continue;
        }
        let Some(close) = matching_brace(lines, index + 1) else {
            index += 1;
            continue;
        };
        // The else arm must contain nothing but that `if`: its close brace is immediately
        // followed by the else arm's own close brace.
        if close + 1 >= lines.len()
            || lines[close + 1].text.trim() != "}"
            || leading_spaces(&lines[close + 1].text) != else_indent
        {
            index += 1;
            continue;
        }
        let condition = nested.strip_prefix("if ").unwrap_or(nested);
        lines[index].text = format!("{}}} else if {condition}", " ".repeat(else_indent));
        for line in &mut lines[index + 2..close] {
            let strip = leading_spaces(&line.text).min(4);
            line.text = line.text[strip..].to_owned();
        }
        lines.remove(close);
        lines.remove(index + 1);
        index += 1;
    }
}

/// Rewrite a subtract-and-compare dispatch ladder as a `switch`.
///
/// MSVC lowers a `switch` over a sparse set of ids into a chain of `sub`/`je`: every level
/// subtracts the next case value from the selector and tests the remainder for zero, so the
/// register holds a *running remainder*. The emitter prints that chain as one nested `if` per
/// case — a dialog proc reaches eleven levels — which hides the dispatch completely. A `switch`
/// shows the cases at one level. The remainder is rebuilt at the top of each case
/// (`ebx -= 0x110;`) whenever the register is still read afterwards, so the text stays exactly
/// equivalent: the body and any later reader see the same remainder the ladder left behind.
fn fold_dispatch_ladders(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index + 1 < lines.len() {
        let Some(ladder) = parse_dispatch_ladder(lines, index) else {
            index += 1;
            continue;
        };
        let indent = leading_spaces(&lines[index].text);
        // A body that jumps with `break` would rebind to the switch, so such a ladder is left
        // as it is; `continue`, `return` and `goto` mean the same thing inside a `case`.
        if ladder
            .cases
            .iter()
            .any(|case| case.body.iter().any(|line| line.text.trim() == "break;"))
            || ladder
                .default
                .as_ref()
                .is_some_and(|(_, _, body)| body.iter().any(|line| line.text.trim() == "break;"))
        {
            index += 1;
            continue;
        }
        // The remainder has to be rebuilt when a body reads the register (it expects the
        // ladder's remainder) or when the code after the switch does; a body that never looks
        // at it stays as clean as the source's `case`.
        let after_reads = lines[ladder.end + 1..]
            .iter()
            .any(|line| reads_register(&line.text, &ladder.reg));
        let body_reads = |body: &[PseudoLine]| {
            body.iter()
                .any(|line| reads_register(&line.text, &ladder.reg))
        };
        let pad = " ".repeat(indent);
        let case_pad = " ".repeat(indent + 4);
        let inner = " ".repeat(indent + 8);
        let addr = lines[index].addr;
        let mut replacement = Vec::with_capacity(ladder.cases.len() * 4 + 3);
        replacement.push(PseudoLine {
            addr,
            text: format!("{pad}switch ({}) {{", ladder.reg),
        });
        for case in &ladder.cases {
            replacement.push(PseudoLine {
                addr,
                text: format!("{case_pad}case {:#x}: {{", case.value),
            });
            if after_reads || body_reads(&case.body) {
                replacement.push(PseudoLine {
                    addr,
                    text: format!("{inner}{} -= {:#x};", ladder.reg, case.total),
                });
            }
            push_reindented(&mut replacement, &case.body, case.base, indent + 8);
            if !ends_with_jump(&case.body) {
                replacement.push(PseudoLine {
                    addr,
                    text: format!("{inner}break;"),
                });
            }
            replacement.push(PseudoLine {
                addr,
                text: format!("{case_pad}}}"),
            });
        }
        if let Some((total, base, body)) = &ladder.default
            && !body.is_empty()
        {
            replacement.push(PseudoLine {
                addr,
                text: format!("{case_pad}default: {{"),
            });
            if after_reads || body_reads(body) {
                replacement.push(PseudoLine {
                    addr,
                    text: format!("{inner}{} -= {total:#x};", ladder.reg),
                });
            }
            push_reindented(&mut replacement, body, *base, indent + 8);
            if !ends_with_jump(body) {
                replacement.push(PseudoLine {
                    addr,
                    text: format!("{inner}break;"),
                });
            }
            replacement.push(PseudoLine {
                addr,
                text: format!("{case_pad}}}"),
            });
        } else if after_reads && let Some(last) = ladder.cases.last() {
            // A ladder without a default still subtracted on every path, so a value that
            // matches no case has to leave the same remainder behind.
            replacement.push(PseudoLine {
                addr,
                text: format!("{case_pad}default: {{"),
            });
            replacement.push(PseudoLine {
                addr,
                text: format!("{inner}{} -= {:#x};", ladder.reg, last.total),
            });
            replacement.push(PseudoLine {
                addr,
                text: format!("{inner}break;"),
            });
            replacement.push(PseudoLine {
                addr,
                text: format!("{case_pad}}}"),
            });
        }
        replacement.push(PseudoLine {
            addr,
            text: format!("{pad}}}"),
        });
        lines.splice(index..=ladder.end, replacement);
        index += 1;
    }
}

struct DispatchCase {
    /// Selector value that picks this case.
    value: u64,
    /// Running subtraction applied before the case body runs.
    total: u64,
    /// Column the body's statements start at in the ladder text.
    base: usize,
    body: Vec<PseudoLine>,
}
struct DispatchLadder {
    /// Index of the last line the ladder occupies.
    end: usize,
    reg: String,
    cases: Vec<DispatchCase>,
    /// `(running subtraction, body column, body)` of the `else` arm, when there is one.
    default: Option<(u64, usize, Vec<PseudoLine>)>,
}

/// `ebx -= 0x10;` -> (`ebx`, 0x10).
fn subtract_step(text: &str) -> Option<(String, u64)> {
    let statement = text.trim().strip_suffix(';')?;
    let (name, value) = statement.split_once(" -= ")?;
    let name = name.trim();
    register_base_any(name)?;
    let value = parse_constant(value.trim())?;
    (value != 0).then(|| (name.to_owned(), value))
}

/// Index of the line that closes the block opened at `open` (`} else {` closes it too).
fn arm_close(lines: &[PseudoLine], open: usize) -> Option<usize> {
    let text = lines.get(open)?.text.trim();
    // `} else {` closes the previous arm and opens the next one: net zero braces, one block.
    let mut depth = if text.starts_with('}') {
        1
    } else {
        text.matches('{').count() as isize - text.matches('}').count() as isize
    };
    if depth <= 0 {
        return None;
    }
    for (index, line) in lines.iter().enumerate().skip(open + 1) {
        let text = line.text.trim();
        if depth == 1 && text.starts_with('}') {
            return Some(index);
        }
        depth += text.matches('{').count() as isize - text.matches('}').count() as isize;
        if depth <= 0 {
            return None;
        }
    }
    None
}

/// Append `body` shifted from `from` columns to `to` columns. The ladder nests one level per
/// case, so the bodies arrive indented deeper than the `case` block they now belong to.
fn push_reindented(out: &mut Vec<PseudoLine>, body: &[PseudoLine], from: usize, to: usize) {
    let shift = to as isize - from as isize;
    for line in body {
        let lead = leading_spaces(&line.text) as isize + shift;
        let cut = lead.max(0) as usize;
        out.push(PseudoLine {
            addr: line.addr,
            text: format!("{}{}", " ".repeat(cut), line.text.trim_start()),
        });
    }
}

/// Last statement of a body never falls out of it.
fn ends_with_jump(body: &[PseudoLine]) -> bool {
    let Some(last) = body
        .iter()
        .rev()
        .map(|line| line.text.trim())
        .find(|text| !text.is_empty() && *text != "}")
    else {
        return false;
    };
    last == "break;"
        || last == "continue;"
        || (last.starts_with("return") && last.ends_with(';'))
        || (last.starts_with("goto ") && last.ends_with(';'))
}

fn parse_dispatch_ladder(lines: &[PseudoLine], start: usize) -> Option<DispatchLadder> {
    let ladder_indent = leading_spaces(&lines[start].text);
    let (reg, _) = subtract_step(&lines[start].text)?;
    let mut cases: Vec<DispatchCase> = Vec::new();
    let mut total = 0u64;
    let mut index = start;
    // How many `else` arms the current level is nested in. A flattened ladder — the arm
    // leaves with a jump, so the next level is printed as a following statement — resets it.
    let mut depth = 0usize;
    loop {
        let (name, step) = subtract_step(&lines[index].text)?;
        if name != reg {
            return None;
        }
        if lines.get(index + 1)?.text.trim() != format!("if ({reg} == 0) {{") {
            return None;
        }
        let close = arm_close(lines, index + 1)?;
        total += step;
        cases.push(DispatchCase {
            value: total,
            total,
            base: ladder_indent + 4 * (depth + 1),
            body: lines[index + 2..close].to_vec(),
        });
        let tail = lines[close].text.trim();
        if tail == "}" {
            // A flattened ladder: the arm ends with a jump, so the emitter prints the next
            // level as a following statement instead of an `else` arm.
            let next = close + 1;
            let flattened = ends_with_jump(&cases.last()?.body)
                && leading_spaces(&lines.get(next)?.text) == ladder_indent
                && lines
                    .get(next)
                    .and_then(|line| subtract_step(&line.text))
                    .is_some_and(|(name, _)| name == reg)
                && lines
                    .get(next + 1)
                    .is_some_and(|line| line.text.trim() == format!("if ({reg} == 0) {{"));
            if flattened {
                depth = 0;
                index = next;
                continue;
            }
            return None;
        }
        if tail == "} else {" {
            let next = close + 1;
            if lines
                .get(next)
                .and_then(|line| subtract_step(&line.text))
                .is_some_and(|(name, _)| name == reg)
            {
                depth += 1;
                index = next;
                continue;
            }
            let else_close = arm_close(lines, close)?;
            // The arm has to be the last one: a following `} else if (…)` keeps the chain
            // going, so it is not the ladder's default.
            if lines[else_close].text.trim() != "}" {
                return None;
            }
            if cases.len() < 3 {
                return None;
            }
            let default_base = ladder_indent + 4 * (depth + 1);
            let end = if depth == 0 {
                // A flattened ladder closes with its own last arm.
                else_close
            } else {
                ladder_close(lines, else_close + 1, ladder_indent)?
            };
            return Some(DispatchLadder {
                end,
                reg,
                cases,
                default: Some((total, default_base, lines[close + 1..else_close].to_vec())),
            });
        }
        // `} else if (ebx == 1) { last case }`: the comparison names the last selector value
        // and there is no default arm — everything else continues after the ladder.
        let rest = tail.strip_prefix("} else if (")?.strip_suffix(") {")?;
        if let Some((name, value)) = rest.split_once(" == ") {
            if name.trim() != reg {
                return None;
            }
            let value = parse_constant(value.trim())?;
            let else_close = arm_close(lines, close)?;
            // A following `} else if (…)` keeps the chain going; that arm is not the last case.
            if lines[else_close].text.trim() != "}" {
                return None;
            }
            let body = lines[close + 1..else_close].to_vec();
            cases.push(DispatchCase {
                value: total + value,
                total,
                // The arm body sits one level below the `else if` itself.
                base: ladder_indent + 4 * (depth + 1),
                body,
            });
            if cases.len() < 3 {
                return None;
            }
            let end = if depth == 0 {
                else_close
            } else {
                ladder_close(lines, else_close + 1, ladder_indent)?
            };
            return Some(DispatchLadder {
                end,
                reg,
                cases,
                default: None,
            });
        }
        // `} else if (ebx != 1) { default }` followed by the last case body: the comparison
        // names the last selector value, and the default arm has to leave on its own or it
        // would fall into that body.
        let (name, value) = rest.split_once(" != ")?;
        if name.trim() != reg {
            return None;
        }
        let value = parse_constant(value.trim())?;
        let else_close = arm_close(lines, close)?;
        // The default arm has to end the chain; a further `} else if (…)` would keep it going
        // and the trailing statements would no longer belong to one case.
        if lines[else_close].text.trim() != "}" {
            return None;
        }
        let default_body = lines[close + 1..else_close].to_vec();
        if !ends_with_jump(&default_body) {
            return None;
        }
        // A flattened ladder has no enclosing scope to delimit the trailing body, so the
        // shape is left alone there.
        if depth == 0 {
            return None;
        }
        // The last case body lives in the *innermost* arm's scope, not the ladder's: it starts
        // at the `if`'s own column and ends where that arm closes.
        let scope = leading_spaces(&lines[close].text);
        let mut body_end = else_close + 1;
        while body_end < lines.len() && leading_spaces(&lines[body_end].text) >= scope {
            body_end += 1;
        }
        let last_body = lines[else_close + 1..body_end].to_vec();
        if last_body.is_empty() {
            return None;
        }
        // The trailing body sits in the innermost `if`'s own scope; the default arm one level
        // deeper.
        let last_base = ladder_indent + 4 * depth;
        let default_base = last_base + 4;
        cases.push(DispatchCase {
            value: total + value,
            total,
            base: last_base,
            body: last_body,
        });
        if cases.len() < 3 {
            return None;
        }
        return Some(DispatchLadder {
            end: ladder_close(lines, body_end, ladder_indent)?,
            reg,
            cases,
            default: Some((total, default_base, default_body)),
        });
    }
}

/// The `}` that closes the ladder's outermost `if`, starting at `from`. The arms' own closing
/// braces sit deeper than the ladder and belong to it as well.
fn ladder_close(lines: &[PseudoLine], from: usize, ladder_indent: usize) -> Option<usize> {
    for (index, line) in lines.iter().enumerate().skip(from) {
        let text = line.text.trim();
        let lead = leading_spaces(&line.text);
        if !text.starts_with('}') {
            return None;
        }
        if lead == ladder_indent {
            return Some(index);
        }
        if lead < ladder_indent {
            return None;
        }
    }
    None
}

/// Rewrite `while (1)` loops whose only exit test the structurer could not fold.
///
/// Compilers lower pre-tested loops and do-while loops to an unconditional loop with a
/// single `if (cond) break;`. A test as the first body statement is the loop condition:
/// `while (1) { if (c) break; body }` 闁?`while (!c) { body }`, because `continue` reaches
/// the same test in both forms. A test as the last body statement is a do-while latch:
/// `while (1) { body; if (c) break; }` 闁?`do { body } while (!c);` 闁?but only when the body
/// has no `continue`, which would reach the latch before the test in the original loop.
fn fold_constant_loops(lines: &mut Vec<PseudoLine>) {
    let mut index = 0;
    while index < lines.len() {
        if lines[index].text.trim() != "while (1) {" {
            index += 1;
            continue;
        }
        let Some(close) = matching_brace(lines, index) else {
            index += 1;
            continue;
        };
        if close <= index + 1 {
            index += 1;
            continue;
        }
        let indent = " ".repeat(leading_spaces(&lines[index].text));
        let body_indent = leading_spaces(&lines[index].text) + 4;
        let first = &lines[index + 1];
        if leading_spaces(&first.text) == body_indent
            && let Some(condition) = break_test_condition(first.text.trim())
        {
            let condition = negate(strip_wrapping_parens(condition));
            lines[index].text = format!("{indent}while ({condition}) {{");
            lines.remove(index + 1);
            index += 1;
            continue;
        }
        let last = &lines[close - 1];
        if leading_spaces(&last.text) == body_indent
            && let Some(condition) = break_test_condition(last.text.trim())
            && !lines[index + 1..close]
                .iter()
                .any(|line| line.text.trim() == "continue;")
        {
            let condition = negate(strip_wrapping_parens(condition));
            lines[index].text = format!("{indent}do {{");
            lines.remove(close);
            lines[close - 1].text = format!("{indent}}} while ({condition});");
            index += 1;
            continue;
        }
        index += 1;
    }
}

/// Index of the line closing the block opened on `start` (`{`/`}` balanced by text).
fn matching_brace(lines: &[PseudoLine], start: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (offset, line) in lines[start..].iter().enumerate() {
        let (open, close) = brace_counts(&line.text);
        depth += open;
        depth = depth.saturating_sub(close);
        if depth == 0 {
            return Some(start + offset);
        }
    }
    None
}

/// Braces in `text` outside string literals: a format string may contain `{` or `}` and
/// must not affect block matching.
fn brace_counts(text: &str) -> (usize, usize) {
    let mut open = 0;
    let mut close = 0;
    let mut quoted = false;
    let mut escaped = false;
    for ch in text.chars() {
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
            '{' => open += 1,
            '}' => close += 1,
            _ => {}
        }
    }
    (open, close)
}

/// Condition of a one-line `if (cond) break;` statement.
fn break_test_condition(text: &str) -> Option<&str> {
    let condition = text.strip_prefix("if (")?.strip_suffix(") break;")?;
    Some(condition)
}

/// Strip one pair of parentheses wrapping the whole text (`(a >= b)` 闁?`a >= b`).
fn strip_wrapping_parens(text: &str) -> &str {
    let text = text.trim();
    if text.starts_with('(') && matching_close(text) == Some(text.len() - 1) {
        &text[1..text.len() - 1]
    } else {
        text
    }
}

fn negate(condition: &str) -> String {
    let trimmed = condition.trim();
    // Flip exactly one comparison operator. Replacing them in a chain would undo the
    // earlier substitution (`==` -> `!=` -> `==`), and a conjunction needs De Morgan,
    // which the explicit `!` wrapper expresses correctly.
    if trimmed.contains("&&") || trimmed.contains("||") {
        return format!("!({trimmed})");
    }
    for (from, to) in [
        (" == ", " != "),
        (" != ", " == "),
        (" <= ", " > "),
        (" >= ", " < "),
        (" < ", " >= "),
        (" > ", " <= "),
    ] {
        if trimmed.contains(from) {
            return trimmed.replacen(from, to, 1);
        }
    }
    format!("!({trimmed})")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Expr, ExprId, LiftedInsn, RegView, Stmt, stack_layout};
    use recraft_analysis::{BasicBlock, analyze, persist};
    use tempfile::TempDir;

    /// Turn indented source lines into pseudo lines for the text passes.
    fn snippet(lines: &[&str]) -> Vec<PseudoLine> {
        lines
            .iter()
            .map(|text| PseudoLine {
                addr: Address::new(0x1000),
                text: (*text).to_owned(),
            })
            .collect()
    }

    fn joined(lines: &[PseudoLine]) -> String {
        lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn seh_frame_bookkeeping_is_collapsed_only_when_its_slots_are_private() {
        let mut lines = snippet(&[
            "    eax = 0;",
            "    var_64 = ebp;",
            "    var_60 = 0x4b26c6;",
            "    var_5c = __readfsdword(eax);",
            "    __writefsdword(eax, esp);",
            "    foo();",
        ]);
        hide_seh_frames(&mut lines);
        assert_eq!(joined(&lines), "    __seh_push(0x4b26c6);\n    foo();");

        // Reusing any of the three stack slots for a real local keeps the original five
        // statements; collapsing them would erase the local's declaration.
        let mut reused = snippet(&[
            "    edx = 0;",
            "    var_54 = ebp;",
            "    var_50 = 0x4b2680;",
            "    var_48 = __readfsdword(edx);",
            "    __writefsdword(edx, esp);",
            "    var_54 = 0;",
            "    bar(var_50);",
        ]);
        let before = joined(&reused);
        hide_seh_frames(&mut reused);
        assert_eq!(joined(&reused), before);
    }

    #[test]
    fn the_stack_guard_is_hidden_with_its_save_and_check() {
        let mut lines = snippet(&[
            "int32 f(void) {",
            "    __asm(\"mov rax, fs:[0x28]\");",
            "    var_8 = rax;",
            "    eax = 0;",
            "    rdx = var_8;",
            "    __asm(\"sub rdx, fs:[0x28]\");",
            "    __asm(\"if (jne short 0x1010 /* unmodelled flags */) goto 0x1010\");",
            "    return;",
            "}",
        ]);
        hide_stack_guard(&mut lines);
        let text = joined(&lines);
        assert!(!text.contains("fs:[0x28]"), "{text}");
        assert!(!text.contains("var_8"), "the canary slot is gone: {text}");
        assert!(text.contains("    eax = 0;\n    return;"), "{text}");
    }

    #[test]
    fn a_stack_slot_the_body_reads_keeps_the_guard() {
        let mut lines = snippet(&[
            "int32 f(void) {",
            "    __asm(\"mov rax, fs:[0x28]\");",
            "    var_8 = rax;",
            "    g = var_8;",
            "    rdx = var_8;",
            "    __asm(\"sub rdx, fs:[0x28]\");",
            "    __asm(\"if (jne short 0x1010 /* unmodelled flags */) goto 0x1010\");",
            "    return;",
            "}",
        ]);
        hide_stack_guard(&mut lines);
        assert!(
            joined(&lines).contains("fs:[0x28]"),
            "the check stays when the slot has another reader"
        );
    }

    #[test]
    fn the_corpus_output_has_no_foldable_nested_if_left() {
        // Regression fence for the fold: the pass must already be at its fixpoint on real
        // output, so running it again over every snapshot changes nothing.
        let directory =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden/corpus");
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        let mut checked = 0;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("c") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let mut lines: Vec<PseudoLine> = text
                .lines()
                .map(|line| PseudoLine {
                    addr: Address::new(0x1000),
                    text: line.to_owned(),
                })
                .collect();
            let before = joined(&lines);
            collapse_nested_if_wrappers(&mut lines);
            assert_eq!(before, joined(&lines), "{}", path.display());
            checked += 1;
        }
        assert!(checked > 20, "only {checked} snapshots read");
    }
    #[test]
    fn an_accumulation_is_not_merged_across_a_block_boundary() {
        // The two statements are adjacent but the first one belongs to a nested block, so the
        // value it produces is not the one the second statement accumulates.
        let mut lines = snippet(&[
            "    if (arg1 != 0) {",
            "        eax = 4;",
            "        if (arg2 != 0) { eax += 1; }",
            "    }",
        ]);
        merge_accumulations(&mut lines);
        let text = joined(&lines);
        assert!(text.contains("        eax = 4;"), "{text}");
        assert!(!text.contains("eax = (4 + 1)"), "{text}");
    }
    #[test]
    fn a_constant_is_not_pushed_into_a_loop_body() {
        // `eax` is 0 before the loop but 2, 4, … on later iterations, so folding the constant
        // into the body would be wrong. The block boundary has to stop the fold.
        let mut lines = snippet(&[
            "    eax = 0;",
            "    do {",
            "        edx += eax;",
            "        eax += 2;",
            "    } while (eax < esi);",
        ]);
        fold_constant_registers(&mut lines);
        let text = joined(&lines);
        assert!(text.contains("edx += eax;"), "{text}");
        assert!(text.contains("eax = 0;"), "{text}");
    }
    #[test]
    fn an_accumulation_merges_into_its_input_assignment() {
        let mut lines = snippet(&[
            "    rcx = (int64)(dword_14000003c);",
            "    rcx += 0x140000000;",
        ]);
        merge_accumulations(&mut lines);
        assert_eq!(lines.len(), 1);
        assert_eq!(
            lines[0].text.trim(),
            "rcx = ((int64)(dword_14000003c) + 0x140000000);"
        );
    }
    #[test]
    fn a_32_bit_constant_folds_into_its_zero_extended_parent() {
        // `r9d = 0` clears the upper half of r9, so a later `r9` read sees the same constant.
        let mut lines = snippet(&["    r9d = 0;", "    if (rdx > r9) {"]);
        fold_constant_registers(&mut lines);
        assert_eq!(lines.len(), 1, "{}", joined(&lines));
        assert_eq!(lines[0].text.trim(), "if (rdx > 0) {");
    }
    #[test]
    fn a_negative_32_bit_constant_does_not_reach_its_parent() {
        // `eax = -1` leaves `0xffffffff` in rax: folding the literal `-1` into a 64-bit read
        // would compare against the wrong value.
        let mut lines = snippet(&["    eax = -1;", "    if (rdx > rax) {"]);
        fold_constant_registers(&mut lines);
        assert_eq!(lines.len(), 2, "{}", joined(&lines));
        assert!(lines[1].text.contains("rax"), "{}", joined(&lines));
    }
    #[test]
    fn the_constant_assignment_survives_a_later_wide_read() {
        // Removing the write would leave the 64-bit read with whatever r15 held before.
        let mut lines = snippet(&[
            "    r15d = 0;",
            "    if (arg1->field_40 == r15b) {",
            "    }",
            "    if (*(u64*)(r14) == r15) {",
        ]);
        fold_constant_registers(&mut lines);
        assert!(joined(&lines).contains("r15d = 0;"), "{}", joined(&lines));
    }
    #[test]
    fn a_read_that_cannot_take_the_constant_does_not_stop_the_fold() {
        // `r9 = (rax - 5)` reads the constant but is not a fold site; the comparison after it
        // still is.
        let mut lines = snippet(&[
            "    eax = 7;",
            "    r9 = (rax - 5);",
            "    if (esi >= eax) {",
        ]);
        fold_constant_registers(&mut lines);
        assert!(
            joined(&lines).contains("if (esi >= 7) {"),
            "{}",
            joined(&lines)
        );
    }
    #[test]
    fn a_constant_store_through_a_register_folds_into_the_slot() {
        let mut lines = snippet(&["    esi = 0x78;", "    var_20 = esi;"]);
        fold_constant_registers(&mut lines);
        assert_eq!(lines.len(), 1, "{}", joined(&lines));
        assert_eq!(lines[0].text.trim(), "var_20 = 0x78;");
    }
    #[test]
    fn a_narrow_store_keeps_its_register_width() {
        // `var_20 = dil` is a one-byte store; folding it to `var_20 = 0` would hide that.
        let mut lines = snippet(&["    dil = 0;", "    var_20 = dil;"]);
        fold_constant_registers(&mut lines);
        assert_eq!(lines.len(), 2, "{}", joined(&lines));
        assert!(lines[1].text.contains("dil"), "{}", joined(&lines));
    }
    #[test]
    fn a_vector_block_clear_keeps_its_register() {
        let mut lines = snippet(&["    xmm0 = 0;", "    xmmword_1400342b0 = xmm0;"]);
        fold_constant_registers(&mut lines);
        assert_eq!(lines.len(), 2, "{}", joined(&lines));
        assert!(lines[1].text.contains("xmm0"), "{}", joined(&lines));
    }
    #[test]
    fn a_subtract_and_compare_ladder_becomes_a_switch() {
        let mut lines = snippet(&[
            "    ebx -= 2;",
            "    if (ebx == 0) {",
            "        eax = 0;",
            "    } else {",
            "        ebx -= 0xe;",
            "        if (ebx == 0) {",
            "            eax = 1;",
            "        } else {",
            "            ebx -= 0x100;",
            "            if (ebx == 0) {",
            "                eax = 2;",
            "            } else {",
            "                return 0;",
            "            }",
            "        }",
            "    }",
        ]);
        fold_dispatch_ladders(&mut lines);
        let text = joined(&lines);
        assert!(text.contains("switch (ebx) {"), "{text}");
        assert!(text.contains("case 0x2: {"), "{text}");
        assert!(text.contains("case 0x10: {"), "{text}");
        assert!(text.contains("case 0x110: {"), "{text}");
        assert!(text.contains("default: {"), "{text}");
        // Nothing reads ebx afterwards, so the remainder is not rebuilt.
        assert!(!text.contains("ebx -= 0x110;"), "{text}");
    }
    #[test]
    fn a_ladder_keeps_the_remainder_when_a_body_reads_it() {
        let mut lines = snippet(&[
            "    ebx -= 2;",
            "    if (ebx == 0) {",
            "        eax = 0;",
            "    } else {",
            "        ebx -= 0xe;",
            "        if (ebx == 0) {",
            "            EnableWindow(rax, ebx);",
            "        } else {",
            "            ebx -= 0x100;",
            "            if (ebx == 0) {",
            "                eax = 2;",
            "            } else {",
            "                return 0;",
            "            }",
            "        }",
            "    }",
        ]);
        fold_dispatch_ladders(&mut lines);
        let text = joined(&lines);
        assert!(text.contains("switch (ebx) {"), "{text}");
        assert!(text.contains("ebx -= 0x10;"), "{text}");
        assert!(text.contains("EnableWindow(rax, ebx);"), "{text}");
    }
    #[test]
    fn a_ladder_ending_in_a_not_equal_default_becomes_a_switch() {
        let mut lines = snippet(&[
            "    ebx -= 2;",
            "    if (ebx == 0) {",
            "        eax = 0;",
            "    } else {",
            "        ebx -= 0xe;",
            "        if (ebx == 0) {",
            "            eax = 1;",
            "        } else {",
            "            ebx -= 0x100;",
            "            if (ebx == 0) {",
            "                eax = 2;",
            "            } else if (ebx != 1) {",
            "                return 0;",
            "            }",
            "            eax = 3;",
            "        }",
            "    }",
        ]);
        fold_dispatch_ladders(&mut lines);
        let text = joined(&lines);
        assert!(text.contains("switch (ebx) {"), "{text}");
        assert!(text.contains("case 0x111: {"), "{text}");
        assert!(text.contains("eax = 3;"), "{text}");
        assert!(text.contains("default: {"), "{text}");
    }
    #[test]
    fn a_ladder_ending_in_an_equality_tail_becomes_a_switch() {
        // `} else if (ebx == 1) { … }` names the last case; nothing matches below it, so the
        // switch needs no `default`.
        let mut lines = snippet(&[
            "    ebx -= 2;",
            "    if (ebx == 0) {",
            "        eax = 0;",
            "    } else {",
            "        ebx -= 0xe;",
            "        if (ebx == 0) {",
            "            eax = 1;",
            "        } else if (ebx == 1) {",
            "            eax = 2;",
            "        }",
            "    }",
        ]);
        fold_dispatch_ladders(&mut lines);
        let text = joined(&lines);
        assert!(text.contains("switch (ebx) {"), "{text}");
        assert!(text.contains("case 0x11: {"), "{text}");
        assert!(text.contains("eax = 2;"), "{text}");
        assert!(!text.contains("default:"), "{text}");
    }
    #[test]
    fn a_ladder_whose_body_breaks_a_loop_is_kept() {
        let mut lines = snippet(&[
            "    while (1) {",
            "        ebx -= 2;",
            "        if (ebx == 0) {",
            "            break;",
            "        } else {",
            "            ebx -= 0xe;",
            "            if (ebx == 0) {",
            "                eax = 1;",
            "            } else {",
            "                ebx -= 0x100;",
            "                if (ebx == 0) {",
            "                    eax = 2;",
            "                } else {",
            "                    return 0;",
            "                }",
            "            }",
            "        }",
            "    }",
        ]);
        fold_dispatch_ladders(&mut lines);
        assert!(!joined(&lines).contains("switch ("), "{}", joined(&lines));
    }
    #[test]
    fn a_ladder_whose_default_is_followed_by_another_arm_is_kept() {
        // kernel32's `sub_180036084`: the `!=` arm is followed by more `else if` arms, so the
        // trailing statements are not one case body. Converting it would drop an arm.
        let mut lines = snippet(&[
            "    eax -= 4;",
            "    if (eax == 0) {",
            "        r12 = \"a\";",
            "    } else {",
            "        eax -= 8;",
            "        if (eax == 0) {",
            "            r12 = \"b\";",
            "        } else if (eax != 0x10) {",
            "            return 0;",
            "        } else if (rsi != 0) {",
            "            return 0;",
            "        }",
            "        r12 = \"c\";",
            "    }",
        ]);
        fold_dispatch_ladders(&mut lines);
        assert!(!joined(&lines).contains("switch ("), "{}", joined(&lines));
    }
    #[test]
    fn a_flattened_ladder_becomes_a_switch() {
        // The first arm leaves with `goto`, so the emitter prints the next level as a
        // following statement instead of an `else` arm.
        let mut lines = snippet(&[
            "    eax -= 4;",
            "    if (eax == 0) {",
            "        r12 = \"a\";",
            "        goto loc_1000;",
            "    }",
            "    eax -= 8;",
            "    if (eax == 0) {",
            "        r12 = \"b\";",
            "    } else if (eax == 0x10) {",
            "        r12 = \"c\";",
            "    }",
        ]);
        fold_dispatch_ladders(&mut lines);
        let text = joined(&lines);
        assert!(text.contains("switch (eax) {"), "{text}");
        assert!(text.contains("case 0x4: {"), "{text}");
        assert!(text.contains("case 0xc: {"), "{text}");
        assert!(text.contains("case 0x1c: {"), "{text}");
    }
    #[test]
    fn an_empty_else_arm_closes_the_if() {
        let mut lines = snippet(&[
            "    if (eax == 0) {",
            "        rsi = arg1;",
            "    } else {",
            "    }",
            "    return 0;",
        ]);
        drop_noop_statements(&mut lines);
        let text = joined(&lines);
        assert!(!text.contains("else"), "{text}");
        assert!(text.contains("    }"), "{text}");
        assert_eq!(lines.len(), 4, "{text}");
    }
    #[test]
    fn a_void_function_drops_its_trailing_return() {
        let mut lines = snippet(&[
            "void sub_1000(void) {",
            "    qword_1000 = off_2000;",
            "    return;",
            "}",
        ]);
        drop_trailing_void_return(&mut lines);
        assert!(!joined(&lines).contains("return;"), "{}", joined(&lines));
        assert_eq!(lines.len(), 3);
    }
    #[test]
    fn a_void_function_keeps_the_fallthrough_return_after_an_if() {
        let mut lines = snippet(&[
            "void sub_1000(void) {",
            "    if (c) {",
            "        work();",
            "        return;",
            "    }",
            "    return;",
            "}",
        ]);
        drop_trailing_void_return(&mut lines);
        assert!(joined(&lines).contains("    return;"), "{}", joined(&lines));
        assert_eq!(lines.len(), 7);
    }
    #[test]
    fn a_function_with_a_value_keeps_its_trailing_return() {
        let mut lines = snippet(&["int64 sub_1000(void) {", "    eax = 1;", "    return;", "}"]);
        drop_trailing_void_return(&mut lines);
        assert!(joined(&lines).contains("return;"), "{}", joined(&lines));
    }
    #[test]
    fn nested_single_if_wrappers_collapse_into_one_condition() {
        let mut lines = snippet(&[
            "void sub_1(int64 arg1) {",
            "    if (arg1 != 0) {",
            "        if (arg2 != 0) {",
            "            eax = 0;",
            "        }",
            "    }",
            "}",
        ]);
        collapse_nested_if_wrappers(&mut lines);
        let text = joined(&lines);
        assert!(text.contains("if (arg1 != 0 && arg2 != 0) {"), "{text}");
        assert!(!text.contains("if (arg2 != 0) {"), "{text}");
        assert!(text.contains("\n        eax = 0;\n"), "{text}");
    }

    #[test]
    fn nested_if_with_an_else_is_left_alone() {
        let mut lines = snippet(&[
            "void sub_1(int64 arg1) {",
            "    if (arg1 != 0) {",
            "        if (arg2 != 0) {",
            "            eax = 0;",
            "        } else {",
            "            eax = 1;",
            "        }",
            "    }",
            "}",
        ]);
        collapse_nested_if_wrappers(&mut lines);
        assert!(joined(&lines).contains("if (arg2 != 0) {"));
    }

    #[test]
    fn a_disjunction_is_parenthesised_when_merged() {
        let mut lines = snippet(&[
            "void sub_1(int64 arg1) {",
            "    if (arg1 != 0 || arg3 != 0) {",
            "        if (arg2 != 0) {",
            "            eax = 0;",
            "        }",
            "    }",
            "}",
        ]);
        collapse_nested_if_wrappers(&mut lines);
        let text = joined(&lines);
        assert!(
            text.contains("if ((arg1 != 0 || arg3 != 0) && arg2 != 0) {"),
            "{text}"
        );
    }
    #[test]
    fn conditional_sibling_tail_goto_is_folded() {
        let mut lines = vec![
            PseudoLine {
                addr: Address::new(0x1000),
                text: "    if (flag) goto loc_20;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1000),
                text: "}".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x20),
                text: "        loc_20:".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x21),
                text: "        value = 1;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x22),
                text: "    }".to_owned(),
            },
        ];
        fold_sibling_tail_gotos(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("goto loc_"), "{text}");
        assert!(text.contains("if (flag) {"), "{text}");
        assert!(text.contains("value = 1;"), "{text}");
    }

    #[test]
    fn sibling_tail_accepts_else_boundary() {
        let mut lines = vec![
            PseudoLine {
                addr: Address::new(0x1000),
                text: "    if (flag) goto loc_20;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1000),
                text: "} else {".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x20),
                text: "        loc_20:".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x21),
                text: "        value = 1;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x22),
                text: "    }".to_owned(),
            },
        ];
        fold_sibling_tail_gotos(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("goto loc_"), "{text}");
        assert!(text.contains("if (flag) {"), "{text}");
    }

    #[test]
    fn sibling_tail_goto_is_folded() {
        let mut lines = vec![
            PseudoLine {
                addr: Address::new(0x1000),
                text: "    goto loc_20;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1000),
                text: "}".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x20),
                text: "        loc_20:".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x21),
                text: "        value = 1;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x22),
                text: "    }".to_owned(),
            },
        ];
        fold_sibling_tail_gotos(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("goto loc_"), "{text}");
        assert!(text.contains("value = 1;"), "{text}");
    }

    #[test]
    fn return_tail_with_break_is_not_copied() {
        let mut lines = vec![
            test_line("    goto loc_20;"),
            test_line("loc_20:"),
            test_line("    if (flag) {"),
            test_line("        break;"),
            test_line("    }"),
            test_line("    return;"),
        ];
        fold_return_tail_labels(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        // The `break` would bind to whatever loop (if any) encloses the copy site.
        assert!(text.contains("goto loc_20;"), "{text}");
        assert_eq!(text.matches("break;").count(), 1, "{text}");
    }

    #[test]
    fn case_prefix_survives_return_label_folding() {
        let mut lines = vec![
            test_line("    switch (index) {"),
            test_line("        case 0: goto loc_20;"),
            test_line("    }"),
            test_line("loc_20:"),
            test_line("    return rax;"),
        ];
        fold_trivial_return_labels(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("case 0: return rax;"), "{text}");
        assert!(
            !text.contains("        return rax;\n        case"),
            "{text}"
        );
    }

    #[test]
    fn case_prefix_survives_copying_a_multiline_return_tail() {
        let mut lines = vec![
            test_line("void f(void) {"),
            test_line("    switch (index) {"),
            test_line("        case 0: goto loc_20;"),
            test_line("        case 1: goto loc_30;"),
            test_line("    }"),
            test_line("loc_20:"),
            test_line("    xmm1 = 0;"),
            test_line("    return sub_140006f30();"),
            test_line("loc_30:"),
            test_line("    return rax;"),
            test_line("}"),
        ];
        fold_return_tail_labels(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains(
                "        case 0: {\n            xmm1 = 0;\n            return sub_140006f30();\n        }"
            ),
            "{text}"
        );
        assert!(
            text.contains("        case 1: {\n            return rax;\n        }"),
            "{text}"
        );
        assert!(!text.contains("goto loc_"), "{text}");
    }

    #[test]
    fn last_label_tail_copy_keeps_case_prefix() {
        let mut lines = vec![
            test_line("    switch (index) {"),
            test_line("        case 46: goto loc_20;"),
            test_line("    }"),
            test_line("loc_20:"),
            test_line("    xmm2 = 0;"),
            test_line("    return;"),
        ];
        fold_last_label_tails(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains(
                "        case 46: {\n            xmm2 = 0;\n            return;\n        }"
            ),
            "{text}"
        );
        assert!(!text.contains("\n        xmm2 = 0;"), "{text}");
    }

    #[test]
    fn a_return_tail_stops_at_its_return() {
        let mut lines = vec![
            test_line("    goto loc_30;"),
            test_line("loc_30:"),
            test_line("    x = 1;"),
            test_line("    return;"),
            test_line("    y = 2;"),
            test_line("    return;"),
        ];
        fold_return_tail_labels(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        // `y` runs only when the label is entered at its own `return`; it is not part of
        // loc_30's straight-line tail.
        assert_eq!(text.matches("x = 1;").count(), 2, "{text}");
        assert_eq!(text.matches("y = 2;").count(), 1, "{text}");
    }

    #[test]
    fn a_return_tail_stops_at_a_referenced_label() {
        let mut lines = vec![
            test_line("    goto loc_20;"),
            test_line("    goto loc_30;"),
            test_line("loc_20:"),
            test_line("    x = 1;"),
            test_line("loc_30:"),
            test_line("    y = 2;"),
            test_line("    return;"),
        ];
        fold_return_tail_labels(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        // loc_20's region ends at loc_30, which some jump names, so it has no return tail
        // to copy and its jump stays; loc_30's own tail still folds.
        assert!(text.contains("goto loc_20;"), "{text}");
        assert!(!text.contains("goto loc_30;"), "{text}");
        assert_eq!(text.matches("x = 1;").count(), 1, "{text}");
        assert_eq!(text.matches("y = 2;").count(), 2, "{text}");
    }

    #[test]
    fn return_tail_label_copies_a_balanced_if() {
        let mut lines = vec![
            PseudoLine {
                addr: Address::new(0x1000),
                text: "    goto loc_20;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x20),
                text: "    loc_20:".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x21),
                text: "    if (flag) {".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x22),
                text: "        value = 1;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x23),
                text: "    }".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x24),
                text: "    return;".to_owned(),
            },
        ];
        fold_return_tail_labels(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("goto loc_"), "{text}");
        assert!(text.contains("if (flag) {"), "{text}");
        assert!(text.contains("return;"), "{text}");
    }

    #[test]
    fn orphan_label_after_return_is_removed() {
        let mut lines = vec![
            PseudoLine {
                addr: Address::new(0x1000),
                text: "    return;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1001),
                text: "    loc_1001:".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1002),
                text: "    value = 1;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1000),
                text: "}".to_owned(),
            },
        ];
        drop_unreachable_tails(&mut lines);
        assert_eq!(lines.len(), 2, "{lines:?}");
    }

    #[test]
    fn forward_goto_keeps_its_label_after_return() {
        let mut lines = vec![
            PseudoLine {
                addr: Address::new(0x1000),
                text: "    return;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1001),
                text: "    loc_1001:".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1002),
                text: "    value = 1;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1003),
                text: "    if (flag) goto loc_1001;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1000),
                text: "}".to_owned(),
            },
        ];
        drop_unreachable_tails(&mut lines);
        assert!(
            lines.iter().any(|line| line.text.trim() == "loc_1001:"),
            "{lines:?}"
        );
        assert_eq!(lines.len(), 5, "{lines:?}");
    }

    #[test]
    fn forward_goto_skips_a_dead_tail() {
        let mut lines = vec![
            PseudoLine {
                addr: Address::new(0x1000),
                text: "    return;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1001),
                text: "    dead = 1;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1002),
                text: "    loc_1002:".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1003),
                text: "    live = 2;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1004),
                text: "    if (flag) goto loc_1002;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1000),
                text: "}".to_owned(),
            },
        ];
        drop_unreachable_tails(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("dead = 1;"), "{text}");
        assert!(text.contains("loc_1002:"), "{text}");
        assert!(text.contains("live = 2;"), "{text}");
    }

    #[test]
    fn last_label_tail_copies_balanced_if_and_epilogue() {
        let mut lines = vec![
            PseudoLine {
                addr: Address::new(0x1000),
                text: "    goto loc_20;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x20),
                text: "    loc_20:".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x21),
                text: "    if (flag) {".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x22),
                text: "        value = 1;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x23),
                text: "    }".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x24),
                text: "    rbx = saved;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x25),
                text: "    return;".to_owned(),
            },
        ];
        fold_last_label_tails(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("goto loc_"), "{text}");
        assert!(text.contains("if (flag) {"), "{text}");
        assert!(text.contains("rbx = saved;"), "{text}");
    }

    #[test]
    fn last_label_tail_replaces_goto() {
        let mut lines = vec![
            PseudoLine {
                addr: Address::new(0x1000),
                text: "    goto loc_20;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x20),
                text: "    loc_20:".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x20),
                text: "    value = 1;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x21),
                text: "    return;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1000),
                text: "}".to_owned(),
            },
        ];
        fold_last_label_tails(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("goto loc_"), "{text}");
        assert!(text.contains("value = 1;"), "{text}");
        assert!(text.contains("return;"), "{text}");
    }

    #[test]
    fn unreachable_tail_after_return_is_removed() {
        let mut lines = vec![
            PseudoLine {
                addr: Address::new(0x1000),
                text: "    return;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1001),
                text: "    value = 1;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1002),
                text: "    goto loc_1000;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1000),
                text: "}".to_owned(),
            },
        ];
        drop_unreachable_tails(&mut lines);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0].text.trim(), "return;");
    }

    #[test]
    fn tidy_labels_removes_adjacent_gotos_and_orphans() {
        let mut lines = vec![
            PseudoLine {
                addr: Address::new(0x10),
                text: "    goto loc_20;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x20),
                text: "    loc_20:".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x20),
                text: "    x = 1;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x30),
                text: "    loc_30:".to_owned(),
            },
        ];
        tidy_labels(&mut lines);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "    x = 1;");
    }

    #[test]
    fn callee_saved_spills_are_hidden_only_for_unrelated_slots() {
        let mut lines = vec![
            PseudoLine {
                addr: Address::new(0x10),
                text: "    var_8 = rbx;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x14),
                text: "    var_10 = rdi;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x18),
                text: "    eax = var_10;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1c),
                text: "    rbx = var_8;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x20),
                text: "    rdi = var_10;".to_owned(),
            },
        ];
        hide_callee_saves(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("var_8"), "{text}");
        assert!(text.contains("var_10 = rdi"), "{text}");
        assert!(text.contains("rdi = var_10"), "{text}");
    }

    #[test]
    fn callee_save_with_several_restores_is_hidden() {
        let mut lines = vec![
            PseudoLine {
                addr: Address::new(0x10),
                text: "    var_8 = rbx;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x14),
                text: "    eax = 1;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x18),
                text: "    rbx = var_8;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x1c),
                text: "    return;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x20),
                text: "    rbx = var_8;".to_owned(),
            },
        ];
        hide_callee_saves(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("var_8"), "{text}");
        assert!(text.contains("eax = 1;"), "{text}");
    }

    #[test]
    fn single_reference_saves_are_kept_for_outgoing_stack_arguments() {
        // A prologue spill whose restore is not in the listing is dead bookkeeping.
        let mut lines = vec![test_line("    var_n8 = rdi;"), test_line("    eax = 1;")];
        hide_callee_saves(&mut lines);
        assert_eq!(lines.len(), 1, "a lone prologue spill is hidden");

        // The same store after a call may be a stack argument that the call reads.
        let mut lines = vec![
            test_line("    Api();"),
            test_line("    var_n8 = rdi;"),
            test_line("    eax = 1;"),
        ];
        hide_callee_saves(&mut lines);
        assert_eq!(lines.len(), 3, "a stack argument stays visible");

        let mut lines = vec![
            test_line("    var_20 = rbx;"),
            test_line("    RtlVirtualUnwind(0, var_50, rdi, rax);"),
        ];
        drop_dead_slot_stores(&mut lines);
        assert_eq!(lines.len(), 2, "a call may read the outgoing stack area");
    }

    #[test]
    fn terminating_else_arms_are_flattened() {
        let mut lines = vec![
            test_line("    if (a) {"),
            test_line("        return 1;"),
            test_line("    } else {"),
            test_line("        x = 2;"),
            test_line("    }"),
            test_line("    return x;"),
        ];
        flatten_terminating_else(&mut lines);
        let text: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            text,
            vec![
                "    if (a) {",
                "        return 1;",
                "    }",
                "    x = 2;",
                "    return x;",
            ]
        );

        // A then-arm that falls through keeps its else.
        let mut lines = vec![
            test_line("    if (a) {"),
            test_line("        x = 1;"),
            test_line("    } else {"),
            test_line("        x = 2;"),
            test_line("    }"),
        ];
        flatten_terminating_else(&mut lines);
        assert_eq!(lines.len(), 5, "{lines:?}");
    }

    #[test]
    fn single_line_conditions_lose_the_double_parentheses() {
        let mut lines = vec![
            test_line("    if ((al == 0)) return;"),
            test_line("    if ((x)) {"),
            test_line("        if ((a) && (b)) break;"),
        ];
        strip_condition_parentheses(&mut lines);
        let text: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            text,
            vec![
                "    if (al == 0) return;",
                "    if (x) {",
                "        if ((a) && (b)) break;",
            ]
        );
    }

    #[test]
    fn assigned_returns_fold_into_the_return() {
        let mut lines = vec![
            test_line("    ebx = 0x80004002;"),
            test_line("    return ebx;"),
            test_line("    rdx = ((eax == 0) ? arg1 : rdx);"),
            test_line("    return rdx;"),
            test_line("    rsi = rbp;"),
            test_line("    rsi += 1;"),
        ];
        fold_assigned_returns(&mut lines);
        let text: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            text,
            vec![
                "    return 0x80004002;",
                "    return ((eax == 0) ? arg1 : rdx);",
                "    rsi = rbp;",
                "    rsi += 1;",
            ]
        );
    }

    #[test]
    fn shared_return_is_sunk_into_both_branches() {
        let mut lines = vec![
            test_line("int32 f(void) {"),
            test_line("    if (c) {"),
            test_line("        v1 = 1;"),
            test_line("    } else {"),
            test_line("        v1 = 2;"),
            test_line("    }"),
            test_line("    return v1;"),
            test_line("}"),
        ];
        fold_shared_return_into_branches(&mut lines);
        let text: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            text,
            vec![
                "int32 f(void) {",
                "    if (c) {",
                "        v1 = 1;",
                "        return v1;",
                "    } else {",
                "        v1 = 2;",
                "        return v1;",
                "    }",
                "}",
            ]
        );
    }

    #[test]
    fn shared_return_is_sunk_through_nested_if_else_leaves() {
        let mut lines = vec![
            test_line("int32 f(void) {"),
            test_line("    if (a) {"),
            test_line("        if (b) {"),
            test_line("            v3 = 1;"),
            test_line("        } else {"),
            test_line("            v3 = 2;"),
            test_line("        }"),
            test_line("    } else {"),
            test_line("        v3 = 3;"),
            test_line("    }"),
            test_line("    return v3;"),
            test_line("}"),
        ];
        fold_shared_return_into_branches(&mut lines);
        let text: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            text,
            vec![
                "int32 f(void) {",
                "    if (a) {",
                "        if (b) {",
                "            v3 = 1;",
                "            return v3;",
                "        } else {",
                "            v3 = 2;",
                "            return v3;",
                "        }",
                "    } else {",
                "        v3 = 3;",
                "        return v3;",
                "    }",
                "}",
            ]
        );
    }

    #[test]
    fn shared_return_stays_when_a_path_does_not_end_in_the_temporary() {
        for lines in [
            vec![
                test_line("int32 f(void) {"),
                test_line("    if (c) {"),
                test_line("        v1 = 1;"),
                test_line("    }"),
                test_line("    return v1;"),
                test_line("}"),
            ],
            vec![
                test_line("int32 f(void) {"),
                test_line("    if (c) {"),
                test_line("        v1 = 1;"),
                test_line("        x();"),
                test_line("    } else {"),
                test_line("        v1 = 2;"),
                test_line("    }"),
                test_line("    return v1;"),
                test_line("}"),
            ],
        ] {
            let before: Vec<String> = lines.iter().map(|line| line.text.clone()).collect();
            let mut changed = lines;
            fold_shared_return_into_branches(&mut changed);
            let after: Vec<String> = changed.iter().map(|line| line.text.clone()).collect();
            assert_eq!(after, before);
        }
    }

    #[test]
    fn invariant_loop_setups_hoist_above_the_loop() {
        let mut lines = vec![
            test_line("    while (1) {"),
            test_line("        rax = &var_30;"),
            test_line("        if (rcx <= rax) break;"),
            test_line("        rcx -= 1;"),
            test_line("    }"),
        ];
        hoist_invariant_loop_setups(&mut lines);
        let text: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            text,
            vec![
                "    rax = &var_30;",
                "    while (1) {",
                "        if (rcx <= rax) break;",
                "        rcx -= 1;",
                "    }"
            ]
        );
    }

    #[test]
    fn unused_register_writes_are_dropped_but_not_the_return_register() {
        let mut lines = vec![
            test_line("    rbp = &var_b1;"),
            test_line("    eax = var_8;"),
            test_line("    rcx = 1;"),
            test_line("    rcx += rdx;"),
            test_line("    return;"),
        ];
        drop_unused_register_writes(&mut lines);
        let text: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            text,
            vec![
                "    eax = var_8;",
                "    rcx = 1;",
                "    rcx += rdx;",
                "    return;"
            ]
        );
    }

    #[test]
    fn store_value_temporaries_fold_into_the_store() {
        let mut lines = vec![
            test_line("    ecx = (uint32)(*(u16*)(rax));"),
            test_line("    *(u32*)((r8 + 8)) = ecx;"),
            test_line("    return;"),
        ];
        fold_store_value_temporaries(&mut lines);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(
            lines[0].text,
            "    *(u32*)((r8 + 8)) = (uint32)(*(u16*)(rax));"
        );

        // A named stack slot as the destination folds the same way.
        let mut lines = vec![
            test_line("    ecx = 0;"),
            test_line("    var_8 = ecx;"),
            test_line("    eax = var_8;"),
            test_line("    return;"),
        ];
        fold_store_value_temporaries(&mut lines);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert_eq!(lines[0].text, "    var_8 = 0;");
    }

    #[test]
    fn constant_byte_returns_fold_into_the_return() {
        let mut lines = vec![
            test_line("        al = 1;"),
            test_line("        return eax;"),
            test_line("        al = dil;"),
            test_line("        return eax;"),
        ];
        fold_constant_byte_returns(&mut lines);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert_eq!(lines[0].text, "        return 1;");
        assert_eq!(lines[1].text, "        al = dil;");
    }

    #[test]
    fn dead_register_writes_drop_before_a_full_redefinition() {
        let mut lines = vec![
            test_line("    var_8 = 1;"),
            test_line("    ecx = 0;"),
            test_line("    eax = var_8;"),
            test_line("    var_8 = ecx;"),
            test_line("    eax = var_8;"),
            test_line("    return;"),
        ];
        drop_dead_register_writes(&mut lines);
        let text: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(text.len(), 5, "{text:?}");
        assert_eq!(text[2], "    var_8 = ecx;");
    }

    #[test]
    fn carry_masks_fold_into_boolean_or_masked_value() {
        let mut lines = vec![
            test_line("    edx = ((ecx != 0) ? -1 : 0);"),
            test_line("    edx = -(edx);"),
        ];
        fold_carry_masks(&mut lines);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].text, "    edx = ((ecx != 0) ? 1 : 0);");

        let mut lines = vec![
            test_line("    rdi = ((rax != 0) ? -1 : 0);"),
            test_line("    rdi &= rcx;"),
        ];
        fold_carry_masks(&mut lines);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].text, "    rdi = ((rax != 0) ? rcx : 0);");
    }

    #[test]
    fn store_copies_fold_into_the_store() {
        let mut lines = vec![
            test_line("    rcx = &var_58;"),
            test_line("    var_30 = rcx;"),
            test_line("    rcx = &var_60;"),
        ];
        fold_store_copies(&mut lines);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0].text, "    var_30 = &var_58;");
        assert_eq!(lines[1].text, "    rcx = &var_60;");

        // A call may read the register implicitly, so the copy stays visible.
        let mut lines = vec![
            test_line("    rcx = &var_58;"),
            test_line("    var_30 = rcx;"),
            test_line("    Api();"),
            test_line("    rcx = 0;"),
        ];
        fold_store_copies(&mut lines);
        assert_eq!(lines.len(), 4, "{lines:?}");
    }

    #[test]
    fn matched_push_pop_pairs_are_hidden() {
        fn body(pushes: Vec<(u64, Reg)>, pops: Vec<(u64, Reg)>) -> BlockLift {
            BlockLift {
                statements: Vec::new(),
                condition: None,
                flow: Flow::Fallthrough,
                term: Address(0x1000),
                written: BTreeSet::new(),
                calls: BTreeSet::new(),
                pushes,
                pops,
                stack_net: None,
                stack_min: None,
                stack_pointers: Vec::new(),
                alias_writes: Vec::new(),
                arg_writes: Vec::new(),
                literals: Vec::new(),
                slots: BTreeMap::new(),
            }
        }
        let entry = body(vec![(0x10, Reg::Rbx), (0x11, Reg::Rdi)], Vec::new());
        let exit = body(Vec::new(), vec![(0x50, Reg::Rdi), (0x51, Reg::Rbx)]);
        let blocks = [
            (Address::new(0x1000), &entry),
            (Address::new(0x1040), &exit),
        ];
        let hidden = hidden_push_pop_pairs(blocks.into_iter(), Address::new(0x1060));
        assert_eq!(hidden, BTreeSet::from([0x10, 0x11, 0x50, 0x51]));

        // An unbalanced push (a stack argument) keeps everything visible.
        let entry = body(vec![(0x10, Reg::Rbx), (0x11, Reg::Rcx)], Vec::new());
        let exit = body(Vec::new(), vec![(0x50, Reg::Rbx)]);
        let blocks = [
            (Address::new(0x1000), &entry),
            (Address::new(0x1040), &exit),
        ];
        let hidden = hidden_push_pop_pairs(blocks.into_iter(), Address::new(0x1060));
        assert_eq!(hidden, BTreeSet::from([0x10, 0x50]));

        // A pop past the function end belongs to the next function.
        let entry = body(vec![(0x10, Reg::Rbx)], Vec::new());
        let exit = body(Vec::new(), vec![(0x90, Reg::Rbx)]);
        let blocks = [
            (Address::new(0x1000), &entry),
            (Address::new(0x2000), &exit),
        ];
        let hidden = hidden_push_pop_pairs(blocks.into_iter(), Address::new(0x1100));
        assert!(hidden.is_empty(), "{hidden:?}");
    }

    fn analyzed_corpus() -> Option<(Session, TempDir)> {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x64/corpus.exe");
        let bytes = std::fs::read(path).ok()?;
        let dir = TempDir::new().unwrap();
        let project = dir.path().join("l1.rcraft");
        let mut session = Session::create(&project, &bytes, &mut |_, _| {}, &|| false).unwrap();
        let result = analyze(&mut session).unwrap();
        persist(&mut session, &result).unwrap();
        Some((session, dir))
    }

    fn analyzed_x86_corpus() -> Option<(Session, TempDir)> {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/x86/corpus.exe");
        let bytes = std::fs::read(path).ok()?;
        let dir = TempDir::new().unwrap();
        let project = dir.path().join("l1-x86.rcraft");
        let mut session = Session::create(&project, &bytes, &mut |_, _| {}, &|| false).unwrap();
        let result = analyze(&mut session).unwrap();
        persist(&mut session, &result).unwrap();
        Some((session, dir))
    }

    fn function_start(session: &Session, name: &str) -> Option<Address> {
        let address = session.addr_of_name(name).ok().flatten()?;
        session
            .functions()
            .ok()?
            .iter()
            .find(|function| function.start == address)
            .map(|function| function.start)
    }

    fn render(session: &mut Session, name: &str) -> String {
        let start = function_start(session, name).unwrap_or_else(|| panic!("{name} missing"));
        pseudocode_l1(session, start).unwrap().text()
    }

    #[test]
    fn nested_loop_leaving_parent_flattens_only_that_loop() {
        let mut loops = BTreeMap::new();
        loops.insert(0, BTreeSet::from([0, 1, 2, 3, 4]));
        loops.insert(2, BTreeSet::from([2, 3]));
        let mut successors = vec![Vec::new(); 6];
        successors[1] = vec![2];
        successors[2] = vec![3];
        successors[3] = vec![2, 5]; // inner latch leaves the outer loop to block 5
        successors[4] = vec![0];
        assert_eq!(
            flat_loop_headers_of(&loops, &successors),
            BTreeSet::from([0])
        );

        // A single loop exiting normally needs no labelled body.
        let mut single = BTreeMap::new();
        single.insert(0, BTreeSet::from([0, 1]));
        let successors = vec![vec![1], vec![0, 2], vec![]];
        assert!(flat_loop_headers_of(&single, &successors).is_empty());

        // A nested loop whose exits stay inside the parent keeps the parent structured.
        let mut inner_ok = BTreeMap::new();
        inner_ok.insert(0, BTreeSet::from([0, 1, 2, 3]));
        inner_ok.insert(1, BTreeSet::from([1, 2]));
        let mut successors = vec![Vec::new(); 5];
        successors[0] = vec![1];
        successors[1] = vec![2, 3];
        successors[2] = vec![1, 3];
        successors[3] = vec![0, 4];
        assert!(flat_loop_headers_of(&inner_ok, &successors).is_empty());
    }

    #[test]
    fn string_literals_keep_their_data_address() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "corpus_banner").unwrap();
        let code = pseudocode_l2(&session, start).unwrap();
        assert!(
            code.lines
                .iter()
                .any(|line| line.text.contains("return \"ReCraft analysis corpus\";")),
            "banner literal missing:\n{}",
            code.text()
        );
        let (_, addr) = code
            .literals
            .iter()
            .find(|(text, _)| text == "\"ReCraft analysis corpus\"")
            .unwrap_or_else(|| panic!("no banner literal in {:?}", code.literals));
        let mut bytes = [0u8; 32];
        let read = session.read_at(*addr, &mut bytes).unwrap();
        assert!(
            bytes[..read].starts_with(b"ReCraft analysis corpus\0"),
            "the recorded address must be the string's start: {addr:?} in {:?}",
            code.literals
        );
    }

    #[test]
    fn branchy_becomes_if() {
        let Some((mut session, _dir)) = analyzed_corpus() else {
            return;
        };
        let text = render(&mut session, "branchy");
        assert!(text.contains("if ("), "{text}");
        assert!(text.contains('{') && text.contains('}'), "{text}");
    }

    #[test]
    fn loopy_becomes_while() {
        let Some((mut session, _dir)) = analyzed_corpus() else {
            return;
        };
        let text = render(&mut session, "loopy");
        assert!(text.contains("while ("), "{text}");
    }

    #[test]
    fn switch_replaces_the_jump_table_dispatch() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "switcher_big").unwrap();
        let text = pseudocode_l1(&session, start).unwrap().text();
        assert!(text.contains("switch (ecx)"), "{text}");
        assert!(!text.contains("__asm(\"jmp"), "dispatch left:\n{text}");
        assert!(!text.contains("rdx = 0x140000000"), "base load:\n{text}");
    }

    #[test]
    fn only_register_arithmetic_before_an_indirect_jump_is_dispatch_noise() {
        let lines = vec![
            test_line("    rax = (int64)(arg1);"),
            test_line("    rdx = 0x140000000;"),
            test_line("    ecx = *(u32*)(((rdx + (rax * 4)) + 0x1550));"),
            test_line("    rcx += rdx;"),
            test_line("    __asm(\"jmp rcx\");"),
        ];
        assert!(is_dispatch_only(&lines));
        let mut with_store = lines.clone();
        with_store.insert(1, test_line("    *(u32*)(0x140003000) = 1;"));
        assert!(!is_dispatch_only(&with_store));
        let mut with_call = lines.clone();
        with_call.insert(0, test_line("    sub_1();"));
        assert!(!is_dispatch_only(&with_call));
    }

    #[test]
    fn machine_register_spellings_are_recognised() {
        for name in ["rax", "eax", "ax", "al", "r8", "r8d", "r15b", "spl", "ip"] {
            assert!(is_machine_register(name), "{name}");
        }
        for name in ["arg1", "var_20", "r16", "eaxx", "xmm0", "dil2"] {
            assert!(!is_machine_register(name), "{name}");
        }
    }

    #[test]
    fn switch_is_structured_from_jump_table() {
        let Some((mut session, _dir)) = analyzed_corpus() else {
            return;
        };
        let text = render(&mut session, "switcher_big");
        // The selector register is traced back through the index move.
        assert!(text.contains("switch (ecx)"), "{text}");
        assert!(text.contains("case 0:"), "{text}");
        assert!(text.contains("case 19:"), "{text}");
        // Simple leaf cases are inlined; no goto fallback remains.
        assert!(text.contains("case 0: {"), "{text}");
        assert!(!text.contains("goto loc_"), "{text}");
    }

    #[test]
    fn l2_switch_selector_becomes_argument() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "switcher_big").unwrap();
        let text = pseudocode_l2(&session, start).unwrap().text();
        assert!(text.contains("switch (arg1)"), "{text}");
    }

    #[test]
    fn recursive_has_if_and_self_reference() {
        let Some((mut session, _dir)) = analyzed_corpus() else {
            return;
        };
        let text = render(&mut session, "recursive");
        assert!(text.contains("if ("), "{text}");
        assert!(text.contains("recursive"), "{text}");
    }

    #[test]
    fn l2_names_arguments_and_stack_slots() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "add_leaf").unwrap();
        let text = pseudocode_l2(&session, start).unwrap().text();
        assert!(text.contains("int64 arg1"), "{text}");
        assert!(text.contains("int64 arg2"), "{text}");
        assert!(
            text.contains("(arg1 +") && text.contains("arg2"),
            "argument reads were not renamed:\n{text}"
        );

        // `uses_helper` keeps a real stack local (its slot is written from a register, not
        // from an argument, so it cannot be folded away); the argument/loop-only test cases
        // have their spills hidden as callee-save bookkeeping.
        let nested = function_start(&session, "uses_helper").unwrap();
        let text = pseudocode_l2(&session, nested).unwrap().text();
        assert!(text.contains("var_"), "stack slots were not named:\n{text}");
    }

    #[test]
    fn l2_signature_has_return_type_and_abi() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "add_leaf").unwrap();
        let text = pseudocode_l2(&session, start).unwrap().text();
        assert!(
            text.contains("int32 add_leaf(int64 arg1, int64 arg2)"),
            "{text}"
        );
    }

    #[test]
    fn carried_argument_value_is_dropped_when_its_register_is_written() {
        let address = |value: u64| Address::new(value);
        let block = |index: usize, start: u64, edges: Vec<(usize, EdgeKind)>| BasicBlock {
            index,
            start: address(start),
            end: address(start + 0x10),
            insns: Vec::new(),
            edges,
        };
        let cfg = Cfg {
            function: address(0x1000),
            entry: 0,
            blocks: vec![
                block(0, 0x1000, vec![(1, EdgeKind::Unconditional)]),
                block(1, 0x1010, vec![(2, EdgeKind::Unconditional)]),
                block(2, 0x1020, Vec::new()),
            ],
            external: Vec::new(),
            jump_tables: BTreeMap::new(),
        };
        let lift =
            |arg_writes: Vec<(usize, Option<String>, BTreeSet<Reg>)>, written: Reg| BlockLift {
                statements: Vec::new(),
                condition: None,
                flow: Flow::Fallthrough,
                term: Address(0x1000),
                written: BTreeSet::from([written]),
                calls: BTreeSet::new(),
                pushes: Vec::new(),
                pops: Vec::new(),
                stack_net: None,
                stack_min: None,
                stack_pointers: Vec::new(),
                alias_writes: Vec::new(),
                arg_writes,
                literals: Vec::new(),
                slots: BTreeMap::new(),
            };
        // Block 0 loads rcx from rbx; block 1 overwrites rbx, so block 2 cannot trust it.
        let bodies = vec![
            lift(
                vec![(
                    0,
                    Some("*(u64*)(rbx)".to_owned()),
                    BTreeSet::from([Reg::Rbx]),
                )],
                Reg::Rcx,
            ),
            lift(Vec::new(), Reg::Rbx),
            lift(Vec::new(), Reg::Rax),
        ];
        let values = entry_arg_value_map(&cfg, &bodies);
        assert_eq!(values[1][0].as_deref(), Some("*(u64*)(rbx)"));
        assert!(values[2][0].is_none());
    }
    #[test]
    fn address_constants_name_what_they_point_at() {
        let mut functions = HashMap::new();
        functions.insert(0x140001260, "sub_140001260".to_owned());
        let mut literals = HashMap::new();
        literals.insert(0x14002b950, "\"Software\"".to_owned());
        let data = [(0x1400341f8, 0x140034800)];
        let mut lines = vec![
            test_line("    rax = 0x140001260;"),
            test_line("    rcx = 0x14002b950;"),
            test_line("    rdx = 0x1400341f8;"),
            // Neither a function nor data: the constant stays.
            test_line("    rbx = 0x2b992ddfa232;"),
        ];
        name_address_constants(&mut lines, &functions, &literals, &data);
        assert_eq!(lines[0].text, "    rax = sub_140001260;");
        assert_eq!(lines[1].text, "    rcx = \"Software\";");
        assert_eq!(lines[2].text, "    rdx = off_1400341f8;");
        assert_eq!(lines[3].text, "    rbx = 0x2b992ddfa232;");
    }
    #[test]
    fn global_data_reads_as_a_named_word() {
        let mut lines = vec![
            test_line("    eax = *(u32*)(0x140034460);"),
            test_line("    *(u64*)(0x140036648) = rax;"),
            test_line("    rcx = *(u8*)(0x140035390);"),
            // A computed address is not a global and keeps its cast.
            test_line("    rdx = *(u32*)(0x140034460 + 4);"),
        ];
        name_global_data(&mut lines);
        assert_eq!(lines[0].text, "    eax = dword_140034460;");
        assert_eq!(lines[1].text, "    qword_140036648 = rax;");
        assert_eq!(lines[2].text, "    rcx = byte_140035390;");
        assert_eq!(lines[3].text, "    rdx = *(u32*)(0x140034460 + 4);");
    }

    #[test]
    fn void_pointer_arguments_get_field_names() {
        let mut lines = vec![
            test_line("    eax = *(u32*)((arg1 + 0x10));"),
            test_line("    ecx = *(u32*)((arg1 + 0x10));"),
            test_line("    edx = *(u8*)(arg1);"),
            test_line("    esi = *(u32*)((arg2 + 0x18));"),
            test_line("    edi = *(u8*)((arg2 + 0x18));"),
        ];
        name_void_pointer_fields(&mut lines);
        assert_eq!(lines[0].text, "    eax = arg1->field_10;");
        assert_eq!(lines[1].text, "    ecx = arg1->field_10;");
        assert_eq!(lines[2].text, "    edx = arg1->field_0;");
        // Two widths at one offset keep their casts: a field name cannot say which.
        assert_eq!(lines[3].text, "    esi = *(u32*)((arg2 + 0x18));");
        assert_eq!(lines[4].text, "    edi = *(u8*)((arg2 + 0x18));");
    }
    #[test]
    fn handle_arguments_get_a_name() {
        let mut lines = vec![
            test_line("    var_28 = 0;"),
            test_line("    CloseHandle(var_28);"),
        ];
        name_handle_slots(&mut lines);
        assert_eq!(lines[0].text, "    hObject = 0;");
        assert_eq!(lines[1].text, "    CloseHandle(hObject);");

        // The more telling kind wins over the generic handle name.
        let mut lines = vec![
            test_line("    ReleaseMutex(var_30);"),
            test_line("    CloseHandle(var_30);"),
        ];
        name_handle_slots(&mut lines);
        assert_eq!(lines[0].text, "    ReleaseMutex(hMutex);");
        assert_eq!(lines[1].text, "    CloseHandle(hMutex);");

        // The argument index of the entry is used (ReleaseDC's device context is second).
        let mut lines = vec![test_line("    ReleaseDC(hwnd, var_40);")];
        name_handle_slots(&mut lines);
        assert_eq!(lines[0].text, "    ReleaseDC(hwnd, hdc);");

        // A computed argument is not a slot and keeps its text.
        let mut lines = vec![test_line("    CloseHandle(var_18 + 4);")];
        name_handle_slots(&mut lines);
        assert_eq!(lines[0].text, "    CloseHandle(var_18 + 4);");
    }
    #[test]
    fn structure_instances_get_a_name() {
        let mut lines = vec![
            test_line("    var_30 = 0;"),
            test_line("    GetClientRect(hwnd, &var_30);"),
            test_line("    edi = var_30.bottom;"),
        ];
        name_known_struct_fields(&mut lines);
        name_structure_instances(&mut lines);
        assert_eq!(lines[0].text, "    rect = 0;");
        assert_eq!(lines[1].text, "    GetClientRect(hwnd, &rect);");
        assert_eq!(lines[2].text, "    edi = rect.bottom;");

        // A name already used by the function gets a suffix.
        let mut lines = vec![
            test_line("    rect = 1;"),
            test_line("    var_40 = 0;"),
            test_line("    GetClientRect(hwnd, &var_40);"),
        ];
        name_known_struct_fields(&mut lines);
        name_structure_instances(&mut lines);
        assert_eq!(lines[1].text, "    rect2 = 0;");
        assert_eq!(lines[2].text, "    GetClientRect(hwnd, &rect2);");
        assert_eq!(lines[0].text, "    rect = 1;");
    }
    #[test]
    fn a_jump_to_the_entry_labels_the_body_not_the_header() {
        let at = |text: &str, address: u64| PseudoLine {
            addr: Address::new(address),
            text: text.to_owned(),
        };
        let mut lines = vec![
            at("// L2 structure recovery (2 blocks)", 0x1000),
            at("int32 sub_40(int64 arg1) {", 0x1000),
            at("    // entry comment", 0x1000),
            at("    eax = arg1;", 0x1000),
            at("    goto loc_1000;", 0x1010),
            at("}", 0x1010),
        ];
        materialize_missing_labels(&mut lines);
        // The label belongs to the first statement, below the header and its comment.
        assert_eq!(lines[0].text, "// L2 structure recovery (2 blocks)");
        assert_eq!(lines[1].text, "int32 sub_40(int64 arg1) {");
        assert_eq!(lines[2].text, "    // entry comment");
        assert_eq!(lines[3].text, "    loc_1000:");
        assert_eq!(lines[4].text, "    eax = arg1;");
    }
    #[test]
    fn an_argument_spilled_once_is_that_argument() {
        let mut lines = vec![
            test_line("    var_40 = arg4;"),
            test_line("    if (var_40 == 0) {"),
            test_line("        call(var_40);"),
            test_line("    }"),
        ];
        propagate_argument_spills(&mut lines);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].text, "    if (arg4 == 0) {");
        assert_eq!(lines[1].text, "        call(arg4);");

        // A slot written twice, or one whose address is taken, stays a local.
        let mut lines = vec![
            test_line("    var_20 = arg1;"),
            test_line("    var_20 = 0;"),
            test_line("    var_30 = arg2;"),
            test_line("    read(&var_30);"),
        ];
        propagate_argument_spills(&mut lines);
        assert_eq!(lines[0].text, "    var_20 = arg1;");
        assert_eq!(lines[2].text, "    var_30 = arg2;");
    }
    #[test]
    fn stack_arguments_are_typed_by_the_access_through_them() {
        let mut lines = vec![
            test_line("// L2 params: arg1=rcx"),
            test_line("int64 sub_40(int64 arg1) {"),
            test_line("    r8 = var_78;"),
            test_line("    *(u64*)(r8) = arg1;"),
            test_line("    return 0;"),
            test_line("}"),
        ];
        name_stack_arguments(&mut lines, 0x48, false);
        // var_78 is entry+0x30 (arg6) and is written through as a 64-bit pointer.
        assert!(lines[1].text.contains("int64* arg6"), "{}", lines[1].text);
        assert_eq!(lines[2].text, "    r8 = arg6;");
    }
    #[test]
    fn stack_arguments_name_the_callers_parameters() {
        let mut lines = vec![
            test_line("// L2 params: arg1=rcx"),
            test_line("int64 sub_40(int64 arg1) {"),
            test_line("    rcx = var_70;"),
            test_line("    rax = var_78;"),
            test_line("    var_30 = rax;"),
            test_line("    return rax;"),
            test_line("}"),
        ];
        // Frame 0x48: var_70 sits at entry+0x28 (arg5), var_78 at entry+0x30 (arg6).
        name_stack_arguments(&mut lines, 0x48, false);
        assert_eq!(
            lines[1].text,
            "int64 sub_40(int64 arg1, int64 arg2, int64 arg3, int64 arg4, int64 arg5, int64 arg6) {"
        );
        assert_eq!(
            lines[0].text,
            "// L2 params: arg1=rcx, arg5+=stack (through arg6)"
        );
        assert_eq!(lines[2].text, "    rcx = arg5;");
        assert_eq!(lines[3].text, "    rax = arg6;");
        // A slot inside the frame is a local and keeps its name.
        assert_eq!(lines[4].text, "    var_30 = rax;");
    }
    #[test]
    fn a_named_function_also_declares_its_stack_arguments() {
        // kernel32 exposes this: a named function can read arg5/arg6 taken from the caller stack,
        // and a signature that stops at its register parameters is invalid output.
        let mut lines = vec![
            test_line("// L2 params: arg1=rcx"),
            test_line("int64 Named(int64 arg1) {"),
            test_line("    rcx = var_70;"),
            test_line("    return rax;"),
            test_line("}"),
        ];
        name_stack_arguments(&mut lines, 0x48, false);
        assert_eq!(
            lines[1].text,
            "int64 Named(int64 arg1, int64 arg2, int64 arg3, int64 arg4, int64 arg5) {"
        );
        assert_eq!(lines[2].text, "    rcx = arg5;");
    }

    #[test]
    fn a_void_signature_gains_the_stack_arguments_it_uses() {
        let mut lines = vec![
            test_line("// L2 params: (none recovered)"),
            test_line("int64 Thunkish(void) {"),
            test_line("    rax = var_78;"),
            test_line("    return rax;"),
            test_line("}"),
        ];
        name_stack_arguments(&mut lines, 0x48, false);
        assert_eq!(
            lines[1].text,
            "int64 Thunkish(int64 arg1, int64 arg2, int64 arg3, int64 arg4, int64 arg5, int64 arg6) {"
        );
        assert_eq!(lines[2].text, "    rax = arg6;");
    }

    #[test]
    fn a_user_void_prototype_is_not_widened_by_stack_reads() {
        // notepad: `int entry_proto(void)` still reads incoming stack slots. The prototype wins,
        // so the signature keeps `(void)` and the slots are reported beside it.
        let mut lines = vec![
            test_line("int64 entry_proto(void) {"),
            test_line("    r8 = var_78;"),
            test_line("    *(u64*)(r8) = 0;"),
            test_line("}"),
        ];
        name_stack_arguments(&mut lines, 0x48, true);
        assert_eq!(
            lines[0].text,
            "// stack args (not in the prototype): var_78 (incoming #6, int64*)"
        );
        assert_eq!(lines[1].text, "int64 entry_proto(void) {");
        assert_eq!(lines[2].text, "    r8 = var_78;");
        assert!(!lines[1].text.contains("arg"), "{}", lines[1].text);
    }

    #[test]
    fn a_user_prototype_with_named_parameters_is_not_extended() {
        let mut lines = vec![
            test_line("// L2 params: a=rcx, b=rdx"),
            test_line("int32 entry_named(int32 a, int32 b) {"),
            test_line("    rcx = var_78;"),
            test_line("}"),
        ];
        name_stack_arguments(&mut lines, 0x48, true);
        assert_eq!(lines[0].text, "// L2 params: a=rcx, b=rdx");
        assert_eq!(
            lines[1].text,
            "// stack args (not in the prototype): var_78 (incoming #6, int64)"
        );
        // The named parameters are not duplicated by fabricated `arg1…arg5`.
        assert_eq!(lines[2].text, "int32 entry_named(int32 a, int32 b) {");
        assert_eq!(lines[3].text, "    rcx = var_78;");
    }

    #[test]
    fn constants_move_into_their_comparison() {
        let mut lines = vec![
            test_line("    eax = 0x111;"),
            test_line("    var_40 = arg4;"),
            test_line("    if (arg2 > eax) {"),
            test_line("        eax = 0x233;"),
            test_line("        if (ebp > eax) {"),
        ];
        fold_constant_registers(&mut lines);
        // The constant lands in the comparison and both dead assignments go away.
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].text, "    var_40 = arg4;");
        assert_eq!(lines[1].text, "    if (arg2 > 0x111) {");
        assert_eq!(lines[2].text, "        if (ebp > 0x233) {");

        // A live temporary keeps its assignment.
        let mut lines = vec![
            test_line("    rbx = 0x2b992ddfa232;"),
            test_line("    if (rax == rbx) {"),
            test_line("    }"),
            test_line("    rcx = rbx;"),
        ];
        fold_constant_registers(&mut lines);
        assert_eq!(lines[0].text, "    rbx = 0x2b992ddfa232;");
        assert_eq!(lines[1].text, "    if (rax == 0x2b992ddfa232) {");
    }
    #[test]
    fn a_constant_does_not_reach_a_later_alternative_path() {
        // `eax = 1` is on the early-return path; the store after the `}` runs only when the
        // other path was taken, so it must keep its register.
        let mut lines = vec![
            test_line("    if (rax == 0) {"),
            test_line("        eax = 1;"),
            test_line("        return;"),
            test_line("    }"),
            test_line("    *(u8*)(rax) = 0;"),
        ];
        fold_constant_registers(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("*(u8*)(rax) = 0;"), "{text}");
        assert!(text.contains("eax = 1;"), "{text}");
    }

    #[test]
    fn an_image_base_constant_reaches_an_address_inside_a_loop() {
        let mut lines = vec![
            test_line("    rdi = 0x140000000;"),
            test_line("    do {"),
            test_line("        r8d = (uint32)(*(u8*)(((rax + rdi) + 0x18380)));"),
            test_line("        rax += 1;"),
            test_line("    } while (rax < 0x20);"),
        ];
        fold_constant_registers(&mut lines);
        // The register is written once, so the nested use takes the value and the dead
        // assignment goes away.
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("r8d = (uint32)(*(u8*)(((rax + 0x140000000) + 0x18380)));"),
            "{text}"
        );
        assert!(!text.contains("rdi = "), "{text}");
    }

    #[test]
    fn two_address_constants_merge_into_one() {
        let mut lines = vec![
            test_line("    r8d = (uint32)(*(u8*)(((rax + 0x140000000) + 0x18380)));"),
            test_line("    dl = (dl ^ *(u8*)(((rcx + 0x140000000) + 0x8)));"),
        ];
        merge_address_constants(&mut lines);
        fold_literal_arithmetic(&mut lines);
        assert_eq!(
            lines[0].text,
            "    r8d = (uint32)(*(u8*)((rax + 0x140018380)));"
        );
        assert_eq!(
            lines[1].text,
            "    dl = (dl ^ *(u8*)((rcx + 0x140000008)));"
        );
    }

    #[test]
    fn a_pair_of_literals_is_evaluated() {
        let mut lines = vec![
            test_line("    sub_1400223a0(&var_1a8, *(u64*)((0 + 0x14001f9c0)));"),
            test_line("    SendMessageW(hwnd, 0x111, (rdx - 0x14), 0);"),
            test_line("    eax = (0x10 + 0x8);"),
        ];
        fold_literal_arithmetic(&mut lines);
        assert_eq!(
            lines[0].text,
            "    sub_1400223a0(&var_1a8, *(u64*)(0x14001f9c0));"
        );
        assert_eq!(lines[2].text, "    eax = 0x18;");
    }

    #[test]
    fn an_indexed_global_read_is_named() {
        let mut lines = vec![
            test_line("    v5 = (uint32)(*(u8*)((i + 0x140018380)));"),
            test_line("    *(u32*)((i + 0x1400183a0)) = v5;"),
        ];
        name_global_data(&mut lines);
        assert_eq!(lines[0].text, "    v5 = (uint32)(byte_140018380[i]);");
        assert_eq!(lines[1].text, "    dword_1400183a0[i] = v5;");
    }

    #[test]
    fn a_format_string_fixes_the_variadic_argument_count() {
        assert_eq!(format_argument_count("Enter flag: "), 0);
        assert_eq!(format_argument_count("flag{%s}"), 1);
        assert_eq!(format_argument_count("%s and %d"), 2);
        assert_eq!(format_argument_count("100%% of %u"), 1);
        // `*` takes an argument of its own for the width or the precision.
        assert_eq!(format_argument_count("%*d"), 2);
        assert_eq!(format_argument_count("%.*s"), 2);
        assert_eq!(format_argument_count("%I64x"), 1);
        assert_eq!(
            string_literal("(char*)\"[?] Hint\"").as_deref(),
            Some("[?] Hint")
        );
        assert_eq!(string_literal("rdx"), None);
    }

    #[test]
    fn a_variadic_literal_formatter_is_named_printf() {
        let lines = vec![
            test_line("    sub_140001170(\"Enter flag: \", rdx, r8, r9);"),
            test_line("    sub_140002000(\"other\");"),
        ];
        let variadic = BTreeSet::from(["sub_140001170".to_owned()]);
        let inferred = infer_library_names(&lines, &variadic);
        assert_eq!(
            inferred.get("sub_140001170").map(String::as_str),
            Some("printf")
        );
        assert!(!inferred.contains_key("sub_140002000"));
        // A wide literal is the wide-character formatter.
        let lines = vec![test_line("    sub_140001170(L\"wide\");")];
        let inferred = infer_library_names(&lines, &variadic);
        assert_eq!(
            inferred.get("sub_140001170").map(String::as_str),
            Some("wprintf")
        );
        // A non-literal first argument proves nothing about the role.
        let lines = vec![test_line("    sub_140001170(buffer);")];
        assert!(infer_library_names(&lines, &variadic).is_empty());
    }

    #[test]
    fn inferred_names_replace_whole_tokens_only() {
        let mut lines = vec![
            test_line("    v1 = sub_140001170(\"x\");"),
            test_line("    v2 = sub_1400011700;"),
        ];
        let inferred = BTreeMap::from([("sub_140001170".to_owned(), "printf".to_owned())]);
        apply_inferred_names(&mut lines, &inferred);
        assert_eq!(lines[0].text, "    v1 = printf(\"x\");");
        assert_eq!(lines[1].text, "    v2 = sub_1400011700;");
    }

    #[test]
    fn a_variadic_call_drops_its_leftover_arguments() {
        let mut lines = vec![
            test_line("    sub_140001170(\"Enter flag: \", rdx, r8, r9);"),
            test_line("    printf(\"%s: %d\", name, value);"),
            test_line("    other(\"%s %s\", left, right, extra);"),
        ];
        let variadic = BTreeSet::from([
            "sub_140001170".to_owned(),
            "printf".to_owned(),
            "other".to_owned(),
        ]);
        trim_variadic_calls(&mut lines, &variadic);
        assert_eq!(lines[0].text, "    sub_140001170(\"Enter flag: \");");
        assert_eq!(lines[1].text, "    printf(\"%s: %d\", name, value);");
        // Two conversions keep two arguments; the leftover register argument goes.
        assert_eq!(lines[2].text, "    other(\"%s %s\", left, right);");
    }

    #[test]
    fn noop_statements_are_dropped() {
        let mut lines = vec![
            test_line("    rax = rax;"),
            test_line("    var_10 = var_10;"),
            test_line("    if (eax == 0) {"),
            test_line("    }"),
            test_line("    var_20 = 1;"),
        ];
        fold_constant_registers(&mut lines);
        drop_noop_statements(&mut lines);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "    var_20 = 1;");
    }
    #[test]
    fn plain_argument_values_can_be_repeated() {
        assert!(crate::plain_argument_value("0"));
        assert!(crate::plain_argument_value("var_30"));
        assert!(crate::plain_argument_value("&var_40"));
        // A member read is a memory load too.
        assert!(!crate::plain_argument_value("arg1->field_0"));
        // A load or an arithmetic expression would be evaluated twice.
        assert!(!crate::plain_argument_value("*(u64*)((rcx + 8))"));
        assert!(!crate::plain_argument_value("(rax + 0x10)"));
        assert!(!crate::plain_argument_value(""));
    }
    #[test]
    fn cross_block_calls_take_the_sibling_arity() {
        let mut lines = vec![
            test_line("    sub_140002088(a, b, c);"),
            test_line("    sub_140002088();"),
            test_line("    sub_140003000(1, 2, 3, 4, 5);"),
            test_line("    sub_140003000();"),
        ];
        fill_cross_block_arguments(&mut lines);
        assert_eq!(lines[1].text, "    sub_140002088(rcx, rdx, r8);");
        // Five arguments place one on the stack, which the register names cannot locate.
        assert_eq!(lines[3].text, "    sub_140003000();");

        // The same evidence works for an import, unless the signature table already knows.
        let mut lines = vec![
            test_line("    SomeApi(a, b);"),
            test_line("    SomeApi();"),
            test_line("    CloseHandle(a);"),
            test_line("    CloseHandle();"),
        ];
        fill_cross_block_arguments(&mut lines);
        assert_eq!(lines[1].text, "    SomeApi(rcx, rdx);");
        assert_eq!(lines[3].text, "    CloseHandle();");
    }
    #[test]
    fn adjacent_temporaries_are_inlined_into_their_reader() {
        let mut lines = vec![
            test_line("    eax = *(u64*)(rbx);"),
            test_line("    sub_140001000(eax);"),
        ];
        inline_adjacent_temporaries(&mut lines);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "    sub_140001000(*(u64*)(rbx));");

        // A stack slot is a variable, not an expression: its address must stay intact.
        let mut lines = vec![
            test_line("    rax = 1;"),
            test_line("    var_30 = rax;"),
            test_line("    SetThreadpoolTimer(h, &var_30, 0, 0);"),
        ];
        inline_adjacent_temporaries(&mut lines);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "    var_30 = 1;");
        assert_eq!(lines[1].text, "    SetThreadpoolTimer(h, &var_30, 0, 0);");

        // A temporary read twice cannot be folded.
        let mut lines = vec![
            test_line("    eax = var_10;"),
            test_line("    f(eax, eax);"),
        ];
        inline_adjacent_temporaries(&mut lines);
        assert_eq!(lines.len(), 2);
    }
    #[test]
    fn known_import_arities_are_sorted_and_stable() {
        assert_eq!(crate::import_arity("CloseHandle"), Some(1));
        assert_eq!(crate::import_arity("GetProcessHeap"), Some(0));
        assert_eq!(crate::import_arity("RegQueryInfoKeyW"), Some(12));
        // An API the table does not know falls back to the register-setup rule.
        assert_eq!(crate::import_arity("PeekMessageW"), None);
        assert!(
            crate::IMPORT_ARITY
                .windows(2)
                .all(|pair| pair[0].0 < pair[1].0),
            "the table must stay sorted by API name"
        );
    }
    #[test]
    fn msg_arguments_name_their_fields() {
        let mut lines = vec![
            test_line("    var_40 = xmm0;"),
            test_line("    GetMessageW(&var_40, 0, 0, 0);"),
            test_line("    if (var_48 == 0x50) {"),
            test_line("        return var_50;"),
            test_line("    }"),
        ];
        name_known_struct_fields(&mut lines);
        assert_eq!(lines[2].text, "    if (var_40.message == 0x50) {");
        assert_eq!(lines[3].text, "        return var_40.wParam;");

        // A second message call must not re-prefix the fields already named.
        let mut lines = vec![
            test_line("    GetMessageW(&var_40, 0, 0, 0);"),
            test_line("    TranslateMessage(&var_40);"),
            test_line("    return var_50;"),
        ];
        name_known_struct_fields(&mut lines);
        assert_eq!(lines[2].text, "    return var_40.wParam;");
    }
    #[test]
    fn rect_arguments_name_their_fields() {
        let mut lines = vec![
            test_line("    var_30 = xmm0;"),
            test_line("    GetClientRect(hwnd, &var_30);"),
            test_line("    edi = var_3c;"),
            test_line("    edi -= var_34;"),
            test_line("    var_38 = 0;"),
            test_line("    rax = *(u64*)((var_3c + 8));"),
        ];
        name_known_struct_fields(&mut lines);
        assert_eq!(lines[1].text, "    GetClientRect(hwnd, &var_30);");
        assert_eq!(lines[2].text, "    edi = var_30.bottom;");
        assert_eq!(lines[3].text, "    edi -= var_30.top;");
        assert_eq!(lines[4].text, "    var_30.right = 0;");
        // A pointer base keeps the plain slot name: there the slot holds a pointer, not a
        // field.
        assert_eq!(lines[5].text, "    rax = *(u64*)((var_3c + 8));");
        // The wide clear before the call is not turned into a first-field store.
        assert_eq!(lines[0].text, "    var_30 = xmm0;");
    }
    #[test]
    fn tail_call_takes_adjacent_argument_setups() {
        let mut lines = vec![test_line("    rdx = rsi;"), test_line("    rcx = var_10;")];
        let arguments = take_adjacent_arguments(&mut lines, 2);
        assert_eq!(arguments, vec!["var_10".to_owned(), "rsi".to_owned()]);
        assert!(lines.is_empty());

        // A setup that is not the next ABI register stops the scan.
        let mut lines = vec![test_line("    rcx = var_10;"), test_line("    var_20 = 1;")];
        assert!(take_adjacent_arguments(&mut lines, 4).is_empty());
        assert_eq!(lines.len(), 2);
    }
    /// A loop whose header has an early exit and whose body ends at a latch: the early exit
    /// is copied into the branch (node splitting), so both exits stay structured and the
    /// loop turns into a `do … while` instead of `while (1)` + a label after the loop.
    #[test]
    fn an_early_exit_chain_is_copied_instead_of_jumping_out() {
        let address = |value: u64| Address::new(value);
        let block = |index: usize, start: u64, edges: Vec<(usize, EdgeKind)>| BasicBlock {
            index,
            start: address(start),
            end: address(start + 0x10),
            insns: Vec::new(),
            edges,
        };
        let cfg = Cfg {
            function: address(0x1000),
            entry: 0,
            blocks: vec![
                block(0, 0x1000, vec![(1, EdgeKind::Fallthrough)]),
                block(
                    1,
                    0x1010,
                    vec![(3, EdgeKind::Taken), (2, EdgeKind::Fallthrough)],
                ),
                block(
                    2,
                    0x1020,
                    vec![(1, EdgeKind::Taken), (4, EdgeKind::Fallthrough)],
                ),
                block(3, 0x1030, vec![(4, EdgeKind::Fallthrough)]),
                block(4, 0x1040, Vec::new()),
            ],
            external: Vec::new(),
            jump_tables: BTreeMap::new(),
        };
        let lift = |text: &str, condition: Option<&str>, flow: Flow| BlockLift {
            statements: vec![PseudoLine {
                addr: address(0x1000),
                text: text.to_owned(),
            }],
            condition: condition.map(str::to_owned),
            flow,
            term: Address(0x1000),
            written: BTreeSet::new(),
            calls: BTreeSet::new(),
            pushes: Vec::new(),
            pops: Vec::new(),
            stack_net: None,
            stack_min: None,
            stack_pointers: Vec::new(),
            arg_writes: Vec::new(),
            alias_writes: Vec::new(),
            literals: Vec::new(),
            slots: BTreeMap::new(),
        };
        let bodies = vec![
            lift("prologue();", None, Flow::Fallthrough),
            lift(
                "lookup();",
                Some("a == 1"),
                Flow::CondGoto {
                    cond: 0,
                    target: address(0x1030),
                },
            ),
            lift(
                "advance();",
                Some("i < n"),
                Flow::CondGoto {
                    cond: 0,
                    target: address(0x1010),
                },
            ),
            lift("found();", None, Flow::Fallthrough),
            lift("tail();", None, Flow::Return),
        ];
        let mut structurer = Structurer::new(&cfg, bodies, None, address(0x1050), HashMap::new());
        structurer.compute_rpo();
        structurer.compute_dominators();
        structurer.compute_post_dominators();
        structurer.compute_loops();
        let mut lines = Vec::new();
        structurer.emit_all(&mut lines);
        let text = joined(&lines);

        // The found chain is inside the branch, followed by the loop's `break`.
        assert!(text.contains("if (a == 1) {"), "{text}");
        let arm = text.split("if (a == 1) {").nth(1).expect("early-exit arm");
        let arm = arm.split('}').next().unwrap_or_default();
        assert!(arm.contains("found();"), "{text}");
        assert!(arm.contains("break;"), "{text}");
        // No label/jump is needed for the alternate exit.
        assert!(!text.contains("goto loc_"), "{text}");
        // The latch still leaves the loop through its own fallthrough.
        assert_eq!(text.matches("break;").count(), 2, "{text}");
    }

    #[test]
    fn a_statement_free_exit_trampoline_is_a_break() {
        let address = |value: u64| Address::new(value);
        let block = |index: usize, start: u64, edges: Vec<(usize, EdgeKind)>| BasicBlock {
            index,
            start: address(start),
            end: address(start + 0x10),
            insns: Vec::new(),
            edges,
        };
        let cfg = Cfg {
            function: address(0x1000),
            entry: 0,
            blocks: vec![
                block(0, 0x1000, vec![(3, EdgeKind::Fallthrough)]),
                block(
                    1,
                    0x1010,
                    vec![(5, EdgeKind::Taken), (2, EdgeKind::Fallthrough)],
                ),
                block(2, 0x1020, vec![(3, EdgeKind::Fallthrough)]),
                block(
                    3,
                    0x1030,
                    vec![(4, EdgeKind::Taken), (1, EdgeKind::Fallthrough)],
                ),
                block(4, 0x1040, vec![(6, EdgeKind::Fallthrough)]),
                block(5, 0x1050, vec![(6, EdgeKind::Fallthrough)]),
                block(6, 0x1060, Vec::new()),
            ],
            external: Vec::new(),
            jump_tables: BTreeMap::new(),
        };
        let lift = |text: &str, condition: Option<&str>, flow: Flow| BlockLift {
            statements: vec![PseudoLine {
                addr: address(0x1000),
                text: text.to_owned(),
            }],
            condition: condition.map(str::to_owned),
            flow,
            term: Address(0x1000),
            written: BTreeSet::new(),
            calls: BTreeSet::new(),
            pushes: Vec::new(),
            pops: Vec::new(),
            stack_net: None,
            stack_min: None,
            stack_pointers: Vec::new(),
            arg_writes: Vec::new(),
            alias_writes: Vec::new(),
            literals: Vec::new(),
            slots: BTreeMap::new(),
        };
        let mut bodies = vec![
            lift("prologue();", None, Flow::Fallthrough),
            lift(
                "compare();",
                Some("b == 2"),
                Flow::CondGoto {
                    cond: 0,
                    target: address(0x1050),
                },
            ),
            lift("advance();", None, Flow::Fallthrough),
            lift(
                "load();",
                Some("a == 1"),
                Flow::CondGoto {
                    cond: 0,
                    target: address(0x1040),
                },
            ),
            lift("exit_a();", None, Flow::Fallthrough),
            lift("exit_b();", None, Flow::Fallthrough),
            lift("tail();", None, Flow::Return),
        ];
        // The two exit trampolines carry no statements; they only route to `tail()`.
        bodies[4].statements.clear();
        bodies[5].statements.clear();
        let mut structurer = Structurer::new(
            &cfg,
            bodies,
            Some(ArgNames::default()),
            address(0x1070),
            HashMap::new(),
        );
        structurer.compute_rpo();
        structurer.compute_dominators();
        structurer.compute_post_dominators();
        structurer.compute_loops();
        let mut lines = Vec::new();
        structurer.emit_all(&mut lines);
        let text = joined(&lines);

        assert!(text.contains("if (a == 1) break;"), "{text}");
        // The inner comparison exits through the other statement-free trampoline.
        assert!(text.contains("if (b == 2) break;"), "{text}");
        assert!(text.contains("advance();"), "{text}");
        assert!(!text.contains("goto loc_"), "{text}");
        assert_eq!(text.matches("break;").count(), 2, "{text}");
    }

    #[test]
    fn infinite_do_while_is_written_as_a_while_loop() {
        let mut lines = vec![
            test_line("    do {"),
            test_line("        var_10 = 1;"),
            test_line("    } while (1);"),
        ];
        normalize_infinite_loops(&mut lines);
        assert_eq!(lines[0].text, "    while (1) {");
        assert_eq!(lines[2].text, "    }");

        // A loop with a real condition keeps its `do` form.
        let mut lines = vec![
            test_line("    do {"),
            test_line("        var_10 = 1;"),
            test_line("    } while (var_10 != 0);"),
        ];
        normalize_infinite_loops(&mut lines);
        assert_eq!(lines[0].text, "    do {");
    }
    #[test]
    fn single_use_frame_pointer_setup_is_hidden() {
        let mut lines = vec![
            test_line("int32 f(void) {"),
            test_line("    rbp = &var_100;"),
            test_line("    var_10 = 0;"),
            test_line("    return 0;"),
            test_line("}"),
        ];
        hide_frame_pointer_setups(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("rbp"), "{text}");

        // A register that is named again keeps its definition.
        let mut lines = vec![
            test_line("int32 f(void) {"),
            test_line("    rbp = &var_100;"),
            test_line("    sub_140001000(rbp);"),
            test_line("    return 0;"),
            test_line("}"),
        ];
        hide_frame_pointer_setups(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("rbp = &var_100;"), "{text}");
    }
    #[test]
    fn alias_dataflow_requires_every_path_to_agree() {
        let address = |value: u64| Address::new(value);
        let block = |index: usize, start: u64, edges: Vec<(usize, EdgeKind)>| BasicBlock {
            index,
            start: address(start),
            end: address(start + 0x10),
            insns: Vec::new(),
            edges,
        };
        let cfg = Cfg {
            function: address(0x1000),
            entry: 0,
            blocks: vec![
                block(
                    0,
                    0x1000,
                    vec![(1, EdgeKind::Taken), (2, EdgeKind::Fallthrough)],
                ),
                block(1, 0x1010, vec![(3, EdgeKind::Unconditional)]),
                block(2, 0x1020, vec![(3, EdgeKind::Unconditional)]),
                block(3, 0x1030, Vec::new()),
            ],
            external: Vec::new(),
            jump_tables: BTreeMap::new(),
        };
        // Only one arm copies arg4 into r14: the join cannot trust the alias.
        let effects = vec![
            Vec::new(),
            vec![(Reg::R14, Some(Reg::R9))],
            Vec::new(),
            Vec::new(),
        ];
        let is_argument = |reg: Reg| reg == Reg::R9;
        let aliases = entry_alias_map(&cfg, &effects, &is_argument);
        assert!(!aliases[3].contains_key(&Reg::R14));
        // Both arms copying the same argument makes it hold at the join.
        let effects = vec![
            Vec::new(),
            vec![(Reg::R14, Some(Reg::R9))],
            vec![(Reg::R14, Some(Reg::R9))],
            Vec::new(),
        ];
        let is_argument = |reg: Reg| reg == Reg::R9;
        let aliases = entry_alias_map(&cfg, &effects, &is_argument);
        assert_eq!(aliases[3].get(&Reg::R14), Some(&Reg::R9));
        // An overwrite in one arm clears the other arm's alias.
        let effects = vec![
            Vec::new(),
            vec![(Reg::R14, Some(Reg::R9))],
            vec![(Reg::R14, None)],
            Vec::new(),
        ];
        let is_argument = |reg: Reg| reg == Reg::R9;
        let aliases = entry_alias_map(&cfg, &effects, &is_argument);
        assert!(!aliases[3].contains_key(&Reg::R14));
    }

    #[test]
    fn stack_layout_resolves_a_register_restore() {
        let address = |value: u64| Address::new(value);
        let rsp = Expr::Reg(RegView::full(Reg::Rsp));
        let r11 = Expr::Reg(RegView::full(Reg::R11));
        let exprs = vec![
            rsp,
            r11,
            Expr::Const(0x50),
            Expr::Bin {
                op: recraft_ir::BinOp::Add,
                lhs: 0,
                rhs: 2,
            },
        ];
        let stmt = |reg: Reg, value: ExprId| Stmt::WriteReg {
            reg: RegView::full(reg),
            value,
        };
        let items = vec![
            LiftedInsn {
                addr: address(0x1000),
                // `lea r11, [rsp+0x50]`
                stmts: vec![stmt(Reg::R11, 3)],
                flow: Flow::Fallthrough,
            },
            LiftedInsn {
                addr: address(0x1004),
                stmts: vec![stmt(Reg::Rsp, 1)],
                flow: Flow::Fallthrough,
            },
        ];
        // The second instruction is `mov rsp, r11`; the layout must use r11's offset.
        assert_eq!(stack_layout(&exprs, &items), (Some(0x50), Some(0)));
    }
    #[test]
    fn dataflow_marks_arguments_written_on_any_path() {
        let address = |value: u64| Address::new(value);
        let block = |index: usize, start: u64, edges: Vec<(usize, EdgeKind)>| BasicBlock {
            index,
            start: address(start),
            end: address(start + 0x10),
            insns: Vec::new(),
            edges,
        };
        let cfg = Cfg {
            function: address(0x1000),
            entry: 0,
            blocks: vec![
                block(
                    0,
                    0x1000,
                    vec![(1, EdgeKind::Taken), (2, EdgeKind::Fallthrough)],
                ),
                block(1, 0x1010, vec![(3, EdgeKind::Unconditional)]),
                block(2, 0x1020, vec![(3, EdgeKind::Unconditional)]),
                block(3, 0x1030, Vec::new()),
            ],
            external: Vec::new(),
            jump_tables: BTreeMap::new(),
        };
        let mut written = vec![BTreeSet::new(); 4];
        written[1].insert(Reg::Rcx);
        let seeds = entry_written(&cfg, &written);
        // Entering the writing block still holds the original argument.
        assert!(!seeds[1].contains(&Reg::Rcx));
        // The other arm is untouched.
        assert!(!seeds[2].contains(&Reg::Rcx));
        // At the join one path has overwritten rcx: may-write unions it.
        assert!(seeds[3].contains(&Reg::Rcx));
    }

    #[test]
    fn l2_keeps_the_value_of_a_folded_counter_update() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "corpus_counter_bump").unwrap();
        let text = pseudocode_l2(&session, start).unwrap().text();
        // The increment stays visible *and* the loaded value is not lost to the caller. The
        // accumulation folds into the load (`v1 = (dword_… + 1);`), so the value that is
        // stored back and the value that is returned must be the same local.
        assert!(text.contains("dword_140003028 + 1)"), "{text}");
        let stored = text
            .lines()
            .find(|line| line.trim_start().starts_with("dword_140003028 ="))
            .expect("store");
        let value = stored
            .split_once('=')
            .expect("store value")
            .1
            .trim()
            .trim_end_matches(';');
        assert!(text.contains(&format!("return {value};")), "{text}");
    }

    #[test]
    fn l2_ignores_zeroing_idioms_and_follows_pointer_origins() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "bytes_op").unwrap();
        let text = pseudocode_l2(&session, start).unwrap().text();
        // `xor r8d, r8d` must not become a parameter, and the pointer copied through
        // `r10`/`rdx` still belongs to the first argument.
        assert!(
            text.contains("int32 bytes_op(char* arg1, int32 arg2)"),
            "{text}"
        );
        assert!(!text.contains("arg3"), "{text}");
    }

    #[test]
    fn l2_types_scalar_arguments_by_read_width() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "count_bits").unwrap();
        let text = pseudocode_l2(&session, start).unwrap().text();
        assert!(text.contains("int32 count_bits(int32 arg1)"), "{text}");
    }

    #[test]
    fn l2_pointer_parameters_show_pointer_types() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "str_probe").unwrap();
        let text = pseudocode_l2(&session, start).unwrap().text();
        assert!(text.contains("int32 str_probe(char* arg1)"), "{text}");
    }

    #[test]
    fn l2_signature_follows_a_forwarded_pointer_argument() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "call_str").unwrap();
        let text = pseudocode_l2(&session, start).unwrap().text();
        // `str_probe` accesses one byte through its argument, so its inferred `char*`
        // parameter types the caller's forwarded argument too.
        assert!(text.contains("int32 call_str(char* arg1)"), "{text}");
        assert!(text.contains("str_probe(arg1)"), "{text}");
    }

    #[test]
    fn l2_renders_struct_field_access_through_pointer_arguments() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "field_probe").unwrap();
        let text = pseudocode_l2(&session, start).unwrap().text();
        assert!(text.contains("int32 field_probe(int32* arg1)"), "{text}");
        assert!(text.contains("arg1->field_10"), "{text}");
    }

    #[test]
    fn user_prototype_is_shown_above_the_signature_and_undoes() {
        let Some((mut session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "field_probe").unwrap();
        session
            .execute(recraft_core::Command::SetPrototype {
                addr: start,
                text: Some("int field_probe(const int* values)".to_owned()),
            })
            .unwrap();
        let text = pseudocode_l2(&session, start).unwrap().text();
        assert!(
            text.contains("// prototype: int field_probe(const int* values)"),
            "{text}"
        );
        session.undo().unwrap();
        let text = pseudocode_l2(&session, start).unwrap().text();
        assert!(!text.contains("// prototype:"), "{text}");
    }

    #[test]
    fn applied_struct_type_names_fields_in_pseudocode() {
        let Some((mut session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "field_probe").unwrap();
        session
            .execute(recraft_core::Command::DefineStruct {
                def: recraft_core::StructDef {
                    name: "Probe".to_owned(),
                    size: 0x18,
                    fields: vec![recraft_core::StructField {
                        offset: 0x10,
                        name: "value".to_owned(),
                        kind: "i32".to_owned(),
                    }],
                },
            })
            .unwrap();
        session
            .execute(recraft_core::Command::ApplyType {
                func: start,
                slot: 0,
                struct_name: Some("Probe".to_owned()),
            })
            .unwrap();
        let text = pseudocode_l2(&session, start).unwrap().text();
        assert!(text.contains("arg1->value"), "{text}");
        assert!(!text.contains("field_10"), "{text}");

        // Clearing the binding restores the offset-style fallback.
        session
            .execute(recraft_core::Command::ApplyType {
                func: start,
                slot: 0,
                struct_name: None,
            })
            .unwrap();
        let text = pseudocode_l2(&session, start).unwrap().text();
        assert!(text.contains("arg1->field_10"), "{text}");
    }

    #[test]
    fn user_prototype_overrides_signature_and_argument_names() {
        let Some((mut session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "field_probe").unwrap();
        session
            .execute(recraft_core::Command::SetPrototype {
                addr: start,
                text: Some("int __stdcall field_probe(const int* values, int count)".to_owned()),
            })
            .unwrap();
        let text = pseudocode_l2(&session, start).unwrap().text();
        assert!(
            text.contains("int32 __stdcall field_probe(int32* values, int32 count)"),
            "{text}"
        );
        assert!(text.contains("values->field_10"), "{text}");
        session.undo().unwrap();
        let text = pseudocode_l2(&session, start).unwrap().text();
        assert!(!text.contains("__stdcall"), "{text}");
    }

    #[test]
    fn scaled_index_addressing_renders_array_subscript() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "array_probe").unwrap();
        let text = pseudocode_l2(&session, start).unwrap().text();
        // The index is only read through `edx`, so it is a scalar `int`.
        assert!(
            text.contains("int32 array_probe(int32* arg1, int32 arg2)"),
            "{text}"
        );
        assert!(text.contains("arg1["), "{text}");
        assert!(!text.contains("*(u32*)((arg1 +"), "{text}");
    }

    #[test]
    fn x86_prototype_maps_stack_arguments() {
        let Some((mut session, _dir)) = analyzed_x86_corpus() else {
            return;
        };
        let start = function_start(&session, "_stdcall_add@8").expect("stdcall_add");
        session
            .execute(recraft_core::Command::SetPrototype {
                addr: start,
                text: Some("int __stdcall stdcall_add(int a, int b)".to_owned()),
            })
            .unwrap();
        let text = pseudocode_l2(&session, start).unwrap().text();
        assert!(
            text.contains("int32 __stdcall stdcall_add(int32 a, int32 b)"),
            "{text}"
        );
        assert!(text.contains("return (a + b);"), "{text}");
    }

    #[test]
    fn early_exit_chains_and_guard_then_loop_are_structured() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        for name in ["early_chain", "bytes_op"] {
            let start = function_start(&session, name).unwrap();
            let text = pseudocode_l1(&session, start).unwrap().text();
            assert!(
                !text.contains("goto loc_"),
                "{name} still has a goto: {text}"
            );
        }
        let start = function_start(&session, "bytes_op").unwrap();
        let text = pseudocode_l1(&session, start).unwrap().text();
        // Single-block loops become do-while; no goto fallback remains.
        assert!(text.contains("do {"), "{text}");
        assert!(text.contains("while ("), "{text}");
    }

    #[test]
    fn single_block_loops_emit_do_while() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "count_bits").unwrap();
        let text = pseudocode_l1(&session, start).unwrap().text();
        assert!(text.contains("do {"), "{text}");
        assert!(text.contains("} while ("), "{text}");
        assert!(!text.contains("goto loc_"), "{text}");
    }

    #[test]
    fn jump_table_cases_inline_simple_leaves() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "switcher_big").unwrap();
        let text = pseudocode_l1(&session, start).unwrap().text();
        assert!(text.contains("switch ("), "{text}");
        assert!(text.contains("case 0: {"), "{text}");
        assert!(text.contains("return;"), "{text}");
        assert!(!text.contains("goto loc_"), "{text}");
    }

    #[test]
    fn complex_loop_headers_stay_structured() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "nested_loops").unwrap();
        let text = pseudocode_l1(&session, start).unwrap().text();
        assert!(!text.contains("goto loc_"), "{text}");
        // The loop's single exit test became a real condition instead of `while (1)`.
        assert!(!text.contains("while (1)"), "{text}");
        assert!(text.matches("do {").count() >= 2, "{text}");
    }

    #[test]
    fn inline_conditions_lose_their_extra_parentheses() {
        let mut lines = vec![
            test_line("    if ((eax == 0)) break;"),
            test_line("    if ((rdx != rax)) continue;"),
            test_line("    if ((al != 0)) return sub_1(7);"),
            test_line("    if ((rcx == 0)) goto loc_20;"),
            test_line("    if (a && b) break;"),
        ];
        strip_inline_condition_parentheses(&mut lines);
        assert_eq!(lines[0].text, "    if (eax == 0) break;");
        assert_eq!(lines[1].text, "    if (rdx != rax) continue;");
        assert_eq!(lines[2].text, "    if (al != 0) return sub_1(7);");
        assert_eq!(lines[3].text, "    if (rcx == 0) goto loc_20;");
        assert_eq!(lines[4].text, "    if (a && b) break;");
    }

    #[test]
    fn single_statement_else_arms_become_else_if() {
        let mut lines = vec![
            test_line("    if (a) {"),
            test_line("        x = 1;"),
            test_line("    } else {"),
            test_line("        if (b) {"),
            test_line("            x = 2;"),
            test_line("        }"),
            test_line("    }"),
        ];
        merge_else_if(&mut lines);
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[2].text, "    } else if (b) {");
        assert_eq!(lines[3].text, "        x = 2;");
        assert_eq!(lines[4].text, "    }");

        // An else arm with more than the nested `if` keeps its braces.
        let mut lines = vec![
            test_line("    } else {"),
            test_line("        if (b) {"),
            test_line("        }"),
            test_line("        y = 2;"),
            test_line("    }"),
        ];
        merge_else_if(&mut lines);
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0].text, "    } else {");
    }

    #[test]
    fn constant_loops_take_the_break_test_as_their_condition() {
        // Test first: it is the loop condition.
        let mut lines = vec![
            test_line("    while (1) {"),
            test_line("        if ((i >= n /* signed */)) break;"),
            test_line("        i += 1;"),
            test_line("    }"),
        ];
        fold_constant_loops(&mut lines);
        assert_eq!(lines[0].text, "    while (i < n /* signed */) {");
        assert_eq!(lines.len(), 3);

        // Test last: it is a do-while latch.
        let mut lines = vec![
            test_line("    while (1) {"),
            test_line("        i += 1;"),
            test_line("        if ((rdx == 0)) break;"),
            test_line("    }"),
        ];
        fold_constant_loops(&mut lines);
        assert_eq!(lines[0].text, "    do {");
        assert_eq!(lines.last().unwrap().text, "    } while (rdx != 0);");

        // A `continue` would reach the latch before the test, so the loop stays as is.
        let mut lines = vec![
            test_line("    while (1) {"),
            test_line("        continue;"),
            test_line("        if ((rdx == 0)) break;"),
            test_line("    }"),
        ];
        fold_constant_loops(&mut lines);
        assert_eq!(lines[0].text, "    while (1) {");
    }

    #[test]
    fn call_sites_show_arguments_with_a_callee_prototype() {
        let Some((mut session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "recursive").unwrap();
        let before = pseudocode_l2(&session, start).unwrap().text();
        // The call site names its argument (a local now, not the raw `rcx`).
        let argument = |text: &str| {
            text.split("recursive(")
                .nth(1)
                .and_then(|rest| rest.split(')').next())
                .unwrap_or("")
                .trim()
                .to_owned()
        };
        assert!(!argument(&before).is_empty(), "{before}");
        session
            .execute(recraft_core::Command::SetPrototype {
                addr: start,
                text: Some("int recursive(int n)".to_owned()),
            })
            .unwrap();
        let after = pseudocode_l2(&session, start).unwrap().text();
        assert!(after.contains("int recursive(int n)"), "{after}");
        assert!(!argument(&after).is_empty(), "{after}");
        assert!(!after.contains("recursive()"), "{after}");
    }

    #[test]
    fn x86_call_arguments_are_recovered_from_pushes() {
        let Some((mut session, _dir)) = analyzed_x86_corpus() else {
            return;
        };
        let start = function_start(&session, "recursive").expect("x86 recursive");
        session
            .execute(recraft_core::Command::SetPrototype {
                addr: start,
                text: Some("int __cdecl recursive(int n)".to_owned()),
            })
            .unwrap();
        let text = pseudocode_l2(&session, start).unwrap().text();
        assert!(text.contains("recursive("), "{text}");
        assert!(!text.contains("recursive()"), "{text}");
    }

    #[test]
    fn call_arguments_get_pointer_casts_from_callee_prototype() {
        let Some((mut session, _dir)) = analyzed_corpus() else {
            return;
        };
        let callee = function_start(&session, "str_probe").unwrap();
        session
            .execute(recraft_core::Command::SetPrototype {
                addr: callee,
                text: Some("int str_probe(const char* text)".to_owned()),
            })
            .unwrap();
        let caller = function_start(&session, "call_str").unwrap();
        let text = pseudocode_l2(&session, caller).unwrap().text();
        assert!(text.contains("str_probe((char*)"), "{text}");
        assert!(!text.contains("str_probe()"), "{text}");
    }

    #[test]
    fn output_is_deterministic() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "branchy").unwrap();
        let first = pseudocode_l1(&session, start).unwrap().text();
        let second = pseudocode_l1(&session, start).unwrap().text();
        assert_eq!(first, second);
    }

    fn test_line(text: &str) -> PseudoLine {
        PseudoLine {
            addr: Address::new(0x1000),
            text: text.to_owned(),
        }
    }

    #[test]
    fn negate_flips_exactly_one_comparison() {
        assert_eq!(negate("x == 0"), "x != 0");
        assert_eq!(negate("x != 0"), "x == 0");
        assert_eq!(negate("a < b"), "a >= b");
        assert_eq!(negate("a >= b"), "a < b");
        assert_eq!(negate("a <= b"), "a > b");
        assert_eq!(negate("flag"), "!(flag)");
        assert_eq!(negate("a && b"), "!(a && b)");
    }

    #[test]
    fn compound_updates_lvalue_stores_and_negations_are_folded() {
        let mut lines = vec![
            test_line("    eax = *(u32*)(rdi);"),
            test_line("    eax = (eax - 1);"),
            test_line("    *(u32*)(rdi) = eax;"),
            test_line("    rax = (rax ^ rsp);"),
        ];
        fold_compound_assignments(&mut lines);
        fold_load_modify_store(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("*(u32*)(rdi) -= 1;"), "{text}");
        assert!(text.contains("rax ^= rsp;"), "{text}");
        assert!(!text.contains("eax = (eax - 1);"), "{text}");
        assert!(!text.contains("*(u32*)(rdi) = eax;"), "{text}");

        // A later read keeps the loaded value alive: `return;` returns `eax`.
        let mut lines = vec![
            test_line("    eax = *(u32*)(rdi);"),
            test_line("    eax += 1;"),
            test_line("    *(u32*)(rdi) = eax;"),
            test_line("    return;"),
        ];
        fold_load_modify_store(&mut lines);
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert_eq!(lines[0].text, "    eax = *(u32*)(rdi);");

        let mut lines = vec![test_line("    if (!(eax == 0)) {")];
        simplify_negated_conditions(&mut lines);
        assert_eq!(lines[0].text, "    if ((eax != 0)) {");

        let mut lines = vec![
            test_line("    eax = (eax + -0x30);"),
            test_line("    ecx = (ecx | -1);"),
        ];
        fold_compound_assignments(&mut lines);
        assert_eq!(lines[0].text, "    eax -= 0x30;");
        assert_eq!(lines[1].text, "    ecx = -1;");
    }

    #[test]
    fn compound_updates_reach_pointer_and_field_stores() {
        let mut lines = vec![
            test_line("    *(u64*)(rax) = (*(u64*)(rax) | 4);"),
            test_line("    arg1->field_0 = (arg1->field_0 & eax);"),
            test_line("    qword_140035620 = (qword_140035620 + 1);"),
            // The address would be evaluated twice, so a call on the right blocks the fold.
            test_line("    *(u64*)(rbx) = (*(u64*)(rbx) | sub_140001000());"),
        ];
        fold_compound_assignments(&mut lines);
        assert_eq!(lines[0].text, "    *(u64*)(rax) |= 4;");
        assert_eq!(lines[1].text, "    arg1->field_0 &= eax;");
        assert_eq!(lines[2].text, "    qword_140035620 += 1;");
        assert_eq!(
            lines[3].text,
            "    *(u64*)(rbx) = (*(u64*)(rbx) | sub_140001000());"
        );
    }

    #[test]
    fn identical_terminating_arms_merge_into_or() {
        let mut lines = vec![
            test_line("    if ((eax != 0)) {"),
            test_line("        sub_1();"),
            test_line("        return;"),
            test_line("    }"),
            test_line("    if ((edx != 0)) {"),
            test_line("        sub_1();"),
            test_line("        return;"),
            test_line("    }"),
        ];
        merge_identical_if_arms(&mut lines);
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert_eq!(lines[0].text, "    if ((eax != 0) || (edx != 0)) {");
    }

    #[test]
    fn single_use_temporary_is_inlined_into_the_reader() {
        let mut lines = vec![
            test_line("    eax = r8d;"),
            test_line("    if ((eax == 0)) {"),
            test_line("    }"),
        ];
        fold_single_use_temporaries(&mut lines);
        assert_eq!(lines[0].text, "    if ((r8d == 0)) {");
        let mut lines = vec![test_line("    eax = 7;"), test_line("    return eax;")];
        fold_single_use_temporaries(&mut lines);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "    return 7;");
        // The same holds for an expression around the temporary, as produced by
        // `fold_return_values`.
        let mut lines = vec![
            test_line("    eax = r8d;"),
            test_line("    return (eax + 1);"),
        ];
        fold_single_use_temporaries(&mut lines);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "    return (r8d + 1);");
    }

    #[test]
    fn returns_carry_the_value_left_in_the_return_register() {
        let mut lines = vec![test_line("    eax = sub_1();"), test_line("    return;")];
        fold_return_values(&mut lines, ReturnKind::Int32);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "    return sub_1();");

        let mut lines = vec![test_line("    eax += ebx;"), test_line("    return;")];
        fold_return_values(&mut lines, ReturnKind::Int32);
        assert_eq!(lines[0].text, "    return (eax + ebx);");

        // A value computed on another path: the return still names the register.
        let mut lines = vec![
            test_line("    if (flag) {"),
            test_line("        eax = 1;"),
            test_line("    }"),
            test_line("    return;"),
        ];
        fold_return_values(&mut lines, ReturnKind::Int32);
        assert_eq!(lines.last().unwrap().text, "    return eax;");

        // A call as the last statement leaves its result in the return register.
        let mut lines = vec![test_line("    rax = sub_2(1);"), test_line("    return;")];
        fold_return_values(&mut lines, ReturnKind::Int64);
        assert_eq!(lines[0].text, "    return sub_2(1);");

        let mut lines = vec![test_line("    sub_3(rax);"), test_line("    return;")];
        fold_return_values(&mut lines, ReturnKind::Int64);
        assert_eq!(lines[0].text, "    return sub_3(rax);");

        // An intrinsic is not a call and produces no value: `return __asm(...)` is invalid C.
        let mut lines = vec![
            test_line("    __asm(\"vzeroupper\");"),
            test_line("    return;"),
        ];
        fold_return_values(&mut lines, ReturnKind::Int64);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "    __asm(\"vzeroupper\");");
        assert_eq!(lines[1].text, "    return;");
    }

    #[test]
    fn l2_returns_the_computed_value() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let start = function_start(&session, "add_leaf").unwrap();
        let text = pseudocode_l2(&session, start).unwrap().text();
        assert!(text.contains("return (arg1 + arg2);"), "{text}");
        assert!(!text.contains("return;"), "{text}");
    }

    #[test]
    fn void_and_unused_return_registers_keep_a_bare_return() {
        let mut lines = vec![test_line("    eax = 1;"), test_line("    return;")];
        fold_return_values(&mut lines, ReturnKind::Void);
        assert_eq!(lines[1].text, "    return;");

        let mut lines = vec![test_line("    return;")];
        fold_return_values(&mut lines, ReturnKind::Int32);
        assert_eq!(lines[0].text, "    return;");
    }

    #[test]
    fn condition_wrappers_are_stripped_once() {
        let mut lines = vec![
            test_line("    if ((eax == 0)) {"),
            test_line("    while ((rdx != 1)) {"),
            test_line("    if ((a) && (b)) {"),
        ];
        strip_condition_parentheses(&mut lines);
        assert_eq!(lines[0].text, "    if (eax == 0) {");
        assert_eq!(lines[1].text, "    while (rdx != 1) {");
        assert_eq!(lines[2].text, "    if ((a) && (b)) {");
    }

    #[test]
    fn overwritten_assignments_are_dropped_unless_the_value_is_read() {
        let mut lines = vec![
            test_line("    var_n8 = rdi;"),
            test_line("    var_n8 = r14;"),
            test_line("    var_n8 = r15;"),
            test_line("    rax = 1;"),
            test_line("    rax = (rax + 1);"),
            test_line("    eax = sub_1();"),
            test_line("    eax = 0;"),
        ];
        drop_overwritten_assignments(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(lines.len(), 5, "{text}");
        assert!(text.contains("var_n8 = r15;"), "{text}");
        assert!(!text.contains("var_n8 = rdi;"), "{text}");
        assert!(text.contains("(rax + 1)"), "{text}");
        assert!(text.contains("sub_1();"), "{text}");
    }

    #[test]
    fn overwritten_slot_store_is_dropped_only_without_a_read() {
        let mut lines = vec![
            test_line("    var_30 = 0;"),
            test_line("    eax = 1;"),
            test_line("    var_30 = rax;"),
        ];
        drop_dead_slot_stores(&mut lines);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0].text, "    eax = 1;");
        let mut lines = vec![
            test_line("    var_30 = 0;"),
            test_line("    eax = var_30;"),
            test_line("    var_30 = rax;"),
        ];
        drop_dead_slot_stores(&mut lines);
        assert_eq!(lines.len(), 3, "{lines:?}");
    }

    #[test]
    fn epilogue_restores_and_argument_copies_collapse() {
        let mut lines = vec![
            test_line("    rsi = arg1;"),
            test_line("    al = *(u8*)(rsi);"),
            test_line("    rsi = var_50;"),
            test_line("    r15 = *(u64*)(rsp);"),
            test_line("    return;"),
        ];
        hide_epilogue_restores(&mut lines);
        propagate_argument_spills(&mut lines);
        propagate_argument_copies(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("rsi = var_50;"), "{text}");
        assert!(!text.contains("rsi = arg1;"), "{text}");
        assert!(text.contains("*(u8*)(arg1)"), "{text}");
    }

    #[test]
    fn generated_signatures_declare_every_argument_they_use() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let starts: Vec<Address> = session
            .functions()
            .unwrap()
            .iter()
            .map(|function| function.start)
            .collect();
        for start in starts {
            let text = pseudocode_l2(&session, start).unwrap().text();
            let header = text
                .lines()
                .find(|line| line.trim_end().ends_with('{') && !line.trim_start().starts_with("//"))
                .unwrap_or_default();
            let declared = header
                .split('(')
                .nth(1)
                .unwrap_or_default()
                .split(')')
                .next()
                .unwrap_or_default()
                .split(',')
                .filter_map(|parameter| {
                    let name = parameter.trim().rsplit(' ').next()?;
                    name.strip_prefix("arg")?.parse::<usize>().ok()
                })
                .max()
                .unwrap_or(0);
            let used = text
                .lines()
                .flat_map(|line| {
                    line.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                        .filter_map(|token| {
                            token
                                .strip_prefix("arg")
                                .and_then(|digits| digits.parse::<usize>().ok())
                        })
                        .collect::<Vec<_>>()
                })
                .max()
                .unwrap_or(0);
            assert!(
                used <= declared,
                "arg{used} used but {declared} declared:\n{text}"
            );
        }
    }

    #[test]
    fn generated_labels_stay_inside_the_function() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let starts: Vec<Address> = session
            .functions()
            .unwrap()
            .iter()
            .map(|function| function.start)
            .collect();
        for start in starts {
            for text in [
                pseudocode_l1(&session, start).unwrap().text(),
                pseudocode_l2(&session, start).unwrap().text(),
            ] {
                let signature = text
                    .lines()
                    .position(|line| {
                        line.trim_end().ends_with('{') && !line.trim_start().starts_with("//")
                    })
                    .unwrap_or(0);
                for line in text.lines().take(signature) {
                    assert!(
                        !line.trim().starts_with("loc_"),
                        "label above the signature:\n{text}"
                    );
                }
            }
        }
    }
    #[test]
    fn generated_output_has_balanced_braces() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let starts: Vec<Address> = session
            .functions()
            .unwrap()
            .iter()
            .map(|function| function.start)
            .collect();
        for start in starts {
            for text in [
                pseudocode_l1(&session, start).unwrap().text(),
                pseudocode_l2(&session, start).unwrap().text(),
            ] {
                assert_eq!(
                    text.matches('{').count(),
                    text.matches('}').count(),
                    "unbalanced braces at {start:?}:\n{text}"
                );
                assert!(!text.contains("if ()"), "empty condition:\n{text}");
            }
        }
    }

    #[test]
    fn missing_labels_are_materialized_at_the_statement_address() {
        let mut lines = vec![
            PseudoLine {
                addr: Address::new(0x10),
                text: "    if (flag) goto loc_20;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x20),
                text: "    value = 1;".to_owned(),
            },
            PseudoLine {
                addr: Address::new(0x21),
                text: "    return;".to_owned(),
            },
        ];
        materialize_missing_labels(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("    loc_20:\n    value = 1;"), "{text}");
    }

    #[test]
    fn generated_gotos_always_have_a_label() {
        let Some((session, _dir)) = analyzed_corpus() else {
            return;
        };
        let starts: Vec<Address> = session
            .functions()
            .unwrap()
            .iter()
            .map(|function| function.start)
            .collect();
        for start in starts {
            let text = pseudocode_l1(&session, start).unwrap().text();
            let labels: BTreeSet<String> = text
                .lines()
                .filter_map(|line| {
                    line.trim()
                        .strip_suffix(':')
                        .filter(|label| label.starts_with("loc_"))
                        .map(str::to_owned)
                })
                .collect();
            for line in text.lines() {
                if let Some(target) = goto_target(line) {
                    assert!(
                        labels.contains(&format!("loc_{target:x}")),
                        "goto without label {target:x} in {start:?}:\n{text}"
                    );
                }
            }
        }
    }

    #[test]
    fn security_cookie_setup_and_checks_are_hidden() {
        let mut lines = vec![
            test_line("    rax = *(u64*)(0x140034400);"),
            test_line("    rax ^= rsp;"),
            test_line("    var_250 = rax;"),
            test_line("    eax = 0;"),
            test_line("    rcx = var_250;"),
            test_line("    rcx ^= rsp;"),
            test_line("    return sub_1400019f0(rcx);"),
            test_line("    if (flag) {"),
            test_line("        eax = 1;"),
            test_line("        rcx = var_250;"),
            test_line("        rcx ^= rsp;"),
            test_line("        return sub_1400019f0(rcx);"),
            test_line("    }"),
        ];
        hide_security_cookies(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("0x140034400"), "{text}");
        assert!(!text.contains("rsp"), "{text}");
        assert!(!text.contains("sub_1400019f0"), "{text}");
        assert!(text.contains("    eax = 0;\n    return;\n"), "{text}");
        assert!(text.contains("        eax = 1;\n        return;"), "{text}");
    }

    #[test]
    fn security_cookie_check_before_a_return_is_hidden_even_with_a_frame_restore() {
        let mut lines = vec![
            test_line("    rax = *(u64*)(0x140034400);"),
            test_line("    rax = (rax ^ rsp);"),
            test_line("    var_300 = rax;"),
            test_line("    esi = 0;"),
            test_line("    rcx = var_200;"),
            test_line("    rcx = (rcx ^ rsp);"),
            test_line("    sub_1400019f0(rcx);"),
            test_line("    r11 = &var_310;"),
            test_line("    return;"),
        ];
        hide_security_cookies(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("var_300"), "{text}");
        assert!(!text.contains("sub_1400019f0"), "{text}");
        assert!(!text.contains("var_200"), "{text}");
        assert!(text.contains("    esi = 0;"), "{text}");
        assert!(text.contains("    r11 = &var_310;"), "{text}");
    }

    #[test]
    fn security_cookie_check_with_a_raw_frame_load_is_hidden() {
        // L1 does not seed the register-rebuild set, so the load keeps its raw stack
        // expression instead of the `var_XX` name; the setup must not be dropped alone.
        let mut lines = vec![
            test_line("    rax = *(u64*)(0x140034400);"),
            test_line("    rax = (rax ^ rsp);"),
            test_line("    var_300 = rax;"),
            test_line("    rcx = *(u64*)((rbp + 0x200));"),
            test_line("    rcx = (rcx ^ rsp);"),
            test_line("    sub_1400019f0(rcx);"),
            test_line("    r11 = &var_310;"),
            test_line("    return;"),
        ];
        hide_security_cookies(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("0x140034400"), "{text}");
        assert!(!text.contains("0x200"), "{text}");
        assert!(!text.contains("sub_1400019f0"), "{text}");
        assert!(text.contains("    r11 = &var_310;"), "{text}");
    }

    #[test]
    fn security_cookie_setup_stays_when_the_slot_is_read_elsewhere() {
        let mut lines = vec![
            test_line("    rax = *(u64*)(0x140034400);"),
            test_line("    rax ^= rsp;"),
            test_line("    var_18 = rax;"),
            test_line("    rcx = var_18;"),
            test_line("    rcx ^= rsp;"),
            test_line("    return sub_1400019f0(rcx);"),
            test_line("    *(u64*)(rdi) = var_18;"),
        ];
        hide_security_cookies(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("var_18 = rax;"), "{text}");
        assert!(!text.contains("return sub_1400019f0(rcx);"), "{text}");
    }

    #[test]
    fn split_block_call_arguments_are_recovered_from_the_run_above() {
        let mut lines = vec![
            test_line("    rcx = *(u64*)(0x140036648);"),
            test_line("    edx = 0x464;"),
            test_line("    r9 = r14;"),
            test_line("    sub_140012340();"),
            test_line("    rcx = 0;"),
            test_line("    sub_140045678();"),
            test_line("    rcx = 7;"),
            test_line("    GetProcessHeap();"),
        ];
        let known = BTreeSet::from(["sub_140012340".to_owned(), "sub_140045678".to_owned()]);
        fill_split_call_arguments(&mut lines, &known);
        assert_eq!(
            lines[3].text, "    sub_140012340(*(u64*)(0x140036648), 0x464, r8, r14);",
            "{:?}",
            lines[3].text
        );
        assert_eq!(lines[5].text, "    sub_140045678(0);");
        // An import has no known arity, so a stray register value must not become an argument.
        assert_eq!(lines[7].text, "    GetProcessHeap();");
    }

    #[test]
    fn split_block_call_arguments_stop_at_control_flow() {
        let mut lines = vec![
            test_line("    rcx = 1;"),
            test_line("    if (flag) {"),
            test_line("        rcx = 2;"),
            test_line("    }"),
            test_line("    sub_1400aaaa();"),
            test_line("    rcx = 3;"),
            test_line("    sub_1400bbbb();"),
        ];
        let known = BTreeSet::from(["sub_1400aaaa".to_owned(), "sub_1400bbbb".to_owned()]);
        fill_split_call_arguments(&mut lines, &known);
        // The tracked `rcx` was reset by the branch, so the call keeps its empty list.
        assert_eq!(lines[4].text, "    sub_1400aaaa();");
        // `sub_1400bbbb` follows its own setup line and is filled.
        assert_eq!(lines[6].text, "    sub_1400bbbb(3);");
    }

    #[test]
    fn goto_to_a_trivial_return_label_becomes_a_return() {
        let mut lines = vec![
            test_line("    if (eax == 0) goto loc_140013a2d;"),
            test_line("    value = 1;"),
            test_line("    loc_140013a2d:"),
            test_line("    eax = 0;"),
            test_line("    loc_140013a2f:"),
            test_line("    return;"),
        ];
        fold_trivial_return_labels(&mut lines);
        tidy_labels(&mut lines);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("if (eax == 0) return 0;"), "{text}");
        assert!(!text.contains("goto loc_"), "{text}");
        assert!(!text.contains("loc_140013a2d:"), "{text}");
    }

    #[test]
    fn short_forward_skip_becomes_a_guarded_block() {
        let mut lines = vec![
            test_line("    if (eax == 0) goto loc_20;"),
            test_line("    value = 1;"),
            test_line("    if (flag) {"),
            test_line("        value = 2;"),
            test_line("    }"),
            test_line("    loc_20:"),
            test_line("    return;"),
        ];
        assert_eq!(fold_short_forward_gotos(&mut lines), 1);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("    if (eax != 0) {\n        value = 1;"),
            "{text}"
        );
        assert!(text.contains("        if (flag) {"), "{text}");
        assert!(text.contains("    }\n    loc_20:"), "{text}");
        assert!(!text.contains("goto loc_"), "{text}");
    }

    #[test]
    fn forward_skip_with_an_unbalanced_region_is_kept() {
        let mut lines = vec![
            test_line("    if (eax == 0) goto loc_20;"),
            test_line("    if (flag) {"),
            test_line("        value = 1;"),
            test_line("    loc_20:"),
            test_line("    return;"),
        ];
        assert_eq!(fold_short_forward_gotos(&mut lines), 0);
        assert!(lines[0].text.contains("goto loc_20;"));
    }

    #[test]
    fn long_forward_skip_is_kept_as_a_jump() {
        let mut lines = vec![test_line("    if (eax == 0) goto loc_40;")];
        for index in 0..(MAX_FORWARD_SKIP + 4) {
            lines.push(test_line(&format!("    value = {index};")));
        }
        lines.push(test_line("    loc_40:"));
        lines.push(test_line("    return;"));
        assert_eq!(fold_short_forward_gotos(&mut lines), 0);
        assert!(lines[0].text.contains("goto loc_40;"));
    }

    #[test]
    fn forward_skip_to_a_differently_indented_label_is_kept() {
        let mut lines = vec![
            test_line("    if (eax == 0) goto loc_20;"),
            test_line("    value = 1;"),
            test_line("        loc_20:"),
            test_line("    return;"),
        ];
        assert_eq!(fold_short_forward_gotos(&mut lines), 0);
        assert!(lines[0].text.contains("goto loc_20;"));
    }

    #[test]
    fn a_latch_inside_an_if_becomes_a_while_loop() {
        let mut lines = vec![
            test_line("    v1 = 1;"),
            test_line("    loc_20:"),
            test_line("    v1 -= 1;"),
            test_line("    if (v2 != 0) {"),
            test_line("        if (v1 != 0) goto loc_20;"),
            test_line("    }"),
            test_line("    return 0;"),
        ];
        assert_eq!(wrap_backward_jumps_in_loops(&mut lines), 1);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("while (1) {"), "{text}");
        assert!(text.contains("continue;"), "{text}");
        assert!(!text.contains("goto loc_20;"), "{text}");
        assert!(!text.contains("loc_20:"), "{text}");
    }

    #[test]
    fn a_guard_that_jumps_past_the_loop_becomes_break() {
        let mut lines = vec![
            test_line("    do {"),
            test_line("        if (a == 0) goto loc_1100;"),
            test_line("        b += 1;"),
            test_line("    } while (b != 4);"),
            test_line("    loc_1100:"),
            test_line("    return;"),
        ];
        assert_eq!(fold_loop_exit_gotos_to_break(&mut lines), 1);
        assert_eq!(lines[1].text.trim(), "if (a == 0) break;");
        // The label stays: a jump from outside the loop may still need it.
        assert_eq!(lines[4].text.trim(), "loc_1100:");
    }

    #[test]
    fn a_jump_to_a_label_after_other_code_is_not_a_break() {
        let mut lines = vec![
            test_line("    do {"),
            test_line("        if (a == 0) goto loc_1100;"),
            test_line("    } while (b != 4);"),
            test_line("    c = 1;"),
            test_line("    loc_1100:"),
            test_line("    return;"),
        ];
        assert_eq!(fold_loop_exit_gotos_to_break(&mut lines), 0);
        assert_eq!(lines[1].text.trim(), "if (a == 0) goto loc_1100;");
    }

    #[test]
    fn a_nested_loop_keeps_its_exit_jump() {
        let mut lines = vec![
            test_line("    do {"),
            test_line("        while (x != 0) {"),
            test_line("            if (a == 0) goto loc_1100;"),
            test_line("        }"),
            test_line("    } while (b != 4);"),
            test_line("    loc_1100:"),
        ];
        assert_eq!(fold_loop_exit_gotos_to_break(&mut lines), 0);
    }

    #[test]
    fn a_region_that_can_fall_through_keeps_its_jump() {
        let mut lines = vec![
            test_line("    loc_20:"),
            test_line("    v1 -= 1;"),
            test_line("    if (v2 != 0) {"),
            test_line("        if (v1 != 0) goto loc_20;"),
            test_line("    }"),
            test_line("    v3 = 1;"),
        ];
        assert_eq!(wrap_backward_jumps_in_loops(&mut lines), 0);
    }

    #[test]
    fn a_shared_tail_is_copied_into_the_arm_that_jumps_to_it() {
        let mut lines = vec![
            test_line("    if (a) {"),
            test_line("        p = 1;"),
            test_line("        loc_20:"),
            test_line("        tail = 2;"),
            test_line("    } else {"),
            test_line("        q = 3;"),
            test_line("        goto loc_20;"),
            test_line("    }"),
        ];
        assert_eq!(split_shared_tail_into_branches(&mut lines), 1);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("goto loc_20;"), "{text}");
        assert!(!text.contains("loc_20:"), "{text}");
        // The tail now runs in both arms.
        assert_eq!(text.matches("tail = 2;").count(), 2, "{text}");
    }

    #[test]
    fn a_shared_tail_with_two_references_is_copied_into_both() {
        let mut lines = vec![
            test_line("    if (a) {"),
            test_line("        loc_20:"),
            test_line("        tail = 2;"),
            test_line("    } else {"),
            test_line("        goto loc_20;"),
            test_line("    }"),
            test_line("    if (b) {"),
            test_line("        goto loc_20;"),
            test_line("    }"),
        ];
        assert_eq!(split_shared_tail_into_branches(&mut lines), 2);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("goto loc_20;"), "{text}");
        assert!(!text.contains("loc_20:"), "{text}");
        // The original tail plus one copy per reference.
        assert_eq!(text.matches("tail = 2;").count(), 3, "{text}");
    }

    #[test]
    fn a_tail_with_a_loop_control_statement_is_not_copied() {
        let mut lines = vec![
            test_line("    while (1) {"),
            test_line("        loc_20:"),
            test_line("        if (a) break;"),
            test_line("    }"),
            test_line("    goto loc_20;"),
        ];
        assert_eq!(split_shared_tail_into_branches(&mut lines), 0);
    }

    #[test]
    fn backward_conditional_jump_becomes_a_do_while() {
        let mut lines = vec![
            test_line("    loc_20:"),
            test_line("    value += 1;"),
            test_line("    if (value < 10) goto loc_20;"),
            test_line("    return;"),
        ];
        assert_eq!(fold_backward_gotos_into_loops(&mut lines), 1);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("    loc_20:\n    do {\n        value += 1;"),
            "{text}"
        );
        assert!(text.contains("    } while (value < 10);"), "{text}");
        assert!(!text.contains("goto loc_"), "{text}");
    }

    #[test]
    fn backward_unconditional_jump_becomes_an_endless_loop() {
        let mut lines = vec![
            test_line("    loc_20:"),
            test_line("    value += 1;"),
            test_line("    goto loc_20;"),
        ];
        assert_eq!(fold_backward_gotos_into_loops(&mut lines), 1);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("    do {"), "{text}");
        assert!(text.contains("    } while (1);"), "{text}");
    }

    #[test]
    fn backward_jump_region_with_break_is_kept() {
        let mut lines = vec![
            test_line("    loc_20:"),
            test_line("    if (value) break;"),
            test_line("    if (value < 10) goto loc_20;"),
        ];
        assert_eq!(fold_backward_gotos_into_loops(&mut lines), 0);
        assert!(lines[2].text.contains("goto loc_20;"));
    }

    #[test]
    fn backward_jump_out_of_an_enclosing_block_is_kept() {
        let mut lines = vec![
            test_line("    loc_20:"),
            test_line("    if (flag) {"),
            test_line("        if (value < 10) goto loc_20;"),
            test_line("    }"),
        ];
        // The region closes the enclosing `{`, so the loop body would not be contiguous.
        assert_eq!(fold_backward_gotos_into_loops(&mut lines), 0);
        assert!(lines[2].text.contains("goto loc_20;"));
    }

    #[test]
    fn backward_jump_that_crosses_an_else_arm_is_kept() {
        let mut lines = vec![
            test_line("    if (a) {"),
            test_line("        loc_20:"),
            test_line("        value += 1;"),
            test_line("    } else {"),
            test_line("        value = 0;"),
            test_line("        goto loc_20;"),
            test_line("    }"),
            test_line("    return;"),
        ];
        // `} else {` nets zero braces, but its `}` closes the block the label lives in.
        // Folding it would emit `do { … } else { … } while (1);`, which is not valid C.
        assert_eq!(fold_backward_gotos_into_loops(&mut lines), 0);
        assert!(lines[5].text.contains("goto loc_20;"));
    }

    fn slot_use(width: u8, read: bool, written: bool, addressed: bool) -> crate::SlotUse {
        crate::SlotUse {
            width,
            read,
            written,
            addressed,
            indexed: false,
            outgoing: false,
        }
    }

    /// Declare the slots one synthetic function body names.
    fn declared(
        body: &[&str],
        slots: &[(&str, crate::SlotUse)],
        area: Option<LocalArea>,
        is_64: bool,
    ) -> Vec<String> {
        let map: BTreeMap<String, crate::SlotUse> = slots
            .iter()
            .map(|(name, use_)| ((*name).to_owned(), *use_))
            .collect();
        let mut lines = vec![test_line("int32 sub_1000(void) {")];
        lines.extend(body.iter().map(|text| test_line(text)));
        lines.push(test_line("}"));
        declare_stack_slots(&mut lines, &map, area, is_64);
        lines.into_iter().map(|line| line.text).collect()
    }

    #[test]
    fn a_buffer_slot_is_a_byte_array_sized_by_the_frame() {
        // The address is taken but the slot is never read directly: it is a memory object, and
        // its size is the room the frame gives it (`fgets(&var_20, 0x100, …)`).
        let lines = declared(
            &["    v1 = fgets(&var_20, 0x100, v5);"],
            &[("var_20", slot_use(0, false, false, true))],
            Some(LocalArea {
                size: 0x120,
                rbp: None,
            }),
            true,
        );
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(
            lines[1].starts_with("    uint8 var_20[0x100];"),
            "{lines:?}"
        );
        assert!(lines[1].ends_with("// [rsp+20h]"), "{lines:?}");
    }

    #[test]
    fn indexed_byte_array_slots_render_as_subscripts() {
        let lines = declared(
            &[
                "    v13 = *(u8*)(&var_20 + v11);",
                "    v14 = *(u8*)(&var_20 + (v11 + 1));",
                "    v15 = *(u8*)(&var_200 + v11);",
            ],
            &[
                ("var_20", slot_use(0, false, false, true)),
                ("var_200", slot_use(0, false, false, true)),
            ],
            Some(LocalArea {
                size: 0x120,
                rbp: None,
            }),
            true,
        );
        let text = lines.join("\n");
        assert!(text.contains("    v13 = var_20[v11];"), "{text}");
        assert!(text.contains("    v14 = var_20[(v11 + 1)];"), "{text}");
        // The declaration itself and a different array name are left alone.
        assert!(text.contains("uint8 var_20["), "{text}");
        assert!(text.contains("v15 = *(u8*)(&var_200 + v11);"), "{text}");
    }

    #[test]
    fn a_scalar_slot_keeps_its_width_and_reports_the_frame_pointer_depth() {
        let lines = declared(
            &["    var_20 = v1;"],
            &[("var_20", slot_use(4, true, true, false))],
            Some(LocalArea {
                size: 0x30,
                rbp: Some(0x30),
            }),
            true,
        );
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(lines[1].starts_with("    uint32 var_20;"), "{lines:?}");
        assert!(lines[1].ends_with("// [rsp+20h] [rbp-10h]"), "{lines:?}");
    }

    #[test]
    fn a_stack_argument_is_not_declared_as_a_local() {
        // The body only reads the caller's slot: an incoming argument, not a local.
        let lines = declared(
            &["    v1 = var_30;"],
            &[("var_30", slot_use(8, true, false, false))],
            Some(LocalArea {
                size: 0x30,
                rbp: None,
            }),
            true,
        );
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[1].contains("v1 = var_30;"), "{lines:?}");
    }

    #[test]
    fn the_outgoing_push_area_is_not_declared() {
        let mut use_ = slot_use(4, false, true, false);
        use_.outgoing = true;
        let lines = declared(
            &["    var_0 = v1;"],
            &[("var_0", use_)],
            Some(LocalArea { size: 8, rbp: None }),
            false,
        );
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[1].contains("var_0 = v1;"), "{lines:?}");
    }

    #[test]
    fn a_function_without_a_measured_area_declares_nothing() {
        let lines = declared(
            &["    var_20 = v1;"],
            &[("var_20", slot_use(8, true, true, false))],
            None,
            true,
        );
        assert_eq!(lines.len(), 3, "{lines:?}");
    }

    #[test]
    fn x86_declarations_spell_the_stack_pointer_register() {
        let lines = declared(
            &["    var_8 = v1;"],
            &[("var_8", slot_use(4, true, true, false))],
            Some(LocalArea {
                size: 0x20,
                rbp: None,
            }),
            false,
        );
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(lines[1].starts_with("    uint32 var_8;"), "{lines:?}");
        assert!(lines[1].ends_with("// [esp+8h]"), "{lines:?}");
    }

    fn listing(texts: &[&str]) -> Pseudocode {
        Pseudocode {
            func_start: Address::new(0x1000),
            lines: texts
                .iter()
                .map(|text| PseudoLine {
                    addr: Address::new(0x1000),
                    text: (*text).to_owned(),
                })
                .collect(),
            literals: Vec::new(),
        }
    }

    #[test]
    fn local_clone_listing_is_kept_only_when_gotos_vanish_without_duplicate_labels() {
        let baseline = listing(&["void f() {", "    goto loc_10;", "loc_10:", "}"]);
        let cloned = listing(&[
            "void f() {",
            "    if (a != 0) {",
            "        x = 1;",
            "    }",
            "}",
        ]);
        assert!(cloned_listing_is_better(&baseline, &cloned));
        // A partial rewrite (still a goto) falls back to the baseline.
        let partial = listing(&["void f() {", "    goto loc_10;", "    x = 1;", "}"]);
        assert!(!cloned_listing_is_better(&baseline, &partial));
        // A clone shares its address with the original block: duplicate labels reject it.
        let duplicate = listing(&["void f() {", "loc_10:", "loc_10:", "}"]);
        assert!(!cloned_listing_is_better(&baseline, &duplicate));
        // Only accept ordinary growth, not a runaway copy.
        let mut huge = vec!["void f() {"];
        huge.extend(std::iter::repeat_n("    x = 1;", 40));
        huge.push("}");
        assert!(!cloned_listing_is_better(&baseline, &listing(&huge)));
    }

    #[test]
    fn flat_loop_exit_tail_is_not_copied_into_the_loop() {
        let mut lines = vec![
            test_line("    loc_10:"),
            test_line("    x = 1;"),
            test_line("    if (a == 0) goto loc_30;"),
            test_line("    goto loc_20;"),
            test_line("    loc_20:"),
            test_line("    if (b) goto loc_10;"),
            test_line("    goto loc_30;"),
            test_line("    loc_30:"),
            test_line("    puts(\"hint\");"),
            test_line("    return;"),
        ];
        let loops = pending_loop_continuations(&lines);
        assert!(
            loops
                .iter()
                .any(|&(_, _, continuation)| continuation == 0x30)
        );
        fold_return_tail_labels(&mut lines);
        let text = joined(&lines);
        assert_eq!(text.matches("puts(\"hint\");").count(), 1, "{text}");
        assert!(text.contains("if (a == 0) goto loc_30;"), "{text}");
    }

    #[test]
    fn nested_loop_does_not_hide_an_outer_break_after_the_loop_folds() {
        let mut lines = vec![
            test_line("    do {"),
            test_line("        if (a == 0) goto loc_30;"),
            test_line("        do {"),
            test_line("            if (b == 0) goto loc_30;"),
            test_line("        } while (c);"),
            test_line("        if (d == 0) goto loc_30;"),
            test_line("    } while (e);"),
            test_line("    goto loc_30;"),
            test_line("    loc_30:"),
            test_line("    return;"),
        ];
        assert_eq!(fold_loop_exit_gotos_to_break(&mut lines), 2);
        let joined = joined(&lines);
        assert_eq!(joined.matches("if (a == 0) break;").count(), 1, "{joined}");
        assert_eq!(joined.matches("if (d == 0) break;").count(), 1, "{joined}");
        assert_eq!(
            joined.matches("if (b == 0) goto loc_30;").count(),
            1,
            "{joined}"
        );
    }

    #[test]
    fn early_failure_exit_uses_a_flag_instead_of_a_cross_scope_goto() {
        let mut lines = vec![
            test_line("void sub_1000(void) {"),
            test_line("    uint32 v1;"),
            test_line("    uint32 v2;"),
            test_line("    if (v2 != 0) {"),
            test_line("        do {"),
            test_line("            if (v1 == 0) goto loc_30;"),
            test_line("            v1 += 1;"),
            test_line("        } while (v1 < 3);"),
            test_line("        puts(\"ok\");"),
            test_line("        return;"),
            test_line("    }"),
            test_line("loc_30:"),
            test_line("    puts(\"bad\");"),
            test_line("}"),
        ];
        assert_eq!(fold_loop_early_exit_to_flag(&mut lines), 1);
        let text = joined(&lines);
        assert!(!text.contains("goto loc_"), "{text}");
        assert!(!text.contains("loc_30:"), "{text}");
        assert!(text.contains("    uint32 v3;\n"), "{text}");
        assert!(text.contains("        v3 = 0;\n        do {"), "{text}");
        assert!(
            text.contains(
                "            if (v1 == 0) {\n                v3 = 1;\n                break;\n            }"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "        if (v3 == 0) {\n            puts(\"ok\");\n            return;\n        }\n    }\n    puts(\"bad\");"
            ),
            "{text}"
        );
    }

    #[test]
    fn early_exit_with_an_existing_break_is_left_to_the_conservative_path() {
        let mut lines = vec![
            test_line("void sub_1000(void) {"),
            test_line("    do {"),
            test_line("        if (v1 == 0) goto loc_30;"),
            test_line("        if (v1 == 1) break;"),
            test_line("        v1 += 1;"),
            test_line("    } while (v1 < 3);"),
            test_line("    puts(\"ok\");"),
            test_line("loc_30:"),
            test_line("    puts(\"bad\");"),
            test_line("}"),
        ];
        let before = joined(&lines);
        assert_eq!(fold_loop_early_exit_to_flag(&mut lines), 0);
        assert_eq!(joined(&lines), before);
    }

    #[test]
    fn variadic_home_area_is_rendered_as_va_list_and_va_start() {
        let mut lines = vec![
            test_line("int32 printf(char* format, ...) {"),
            test_line("    uint64 v1;                                    // rdx"),
            test_line("    uint64 v2;                                    // rsi"),
            test_line("    uint64 v3;                                    // rax"),
            test_line("    uint64 var_20;                                // [rsp+20h]"),
            test_line("    var_50 = format;"),
            test_line("    var_58 = v1;"),
            test_line("    v2 = &var_58;"),
            test_line("    v3 = __acrt_iob_func(1);"),
            test_line("    var_20 = v2;"),
            test_line("    return sub_140006e08(*(u64*)(v3), format, 0, &var_58);"),
            test_line("}"),
        ];
        assert!(render_variadic_home_area(&mut lines));
        let text = joined(&lines);
        assert!(
            text.contains("    va_list ap;\n    va_start(ap, format);"),
            "{text}"
        );
        assert!(text.contains("    v3 = __acrt_iob_func(1);\n"), "{text}");
        assert!(
            text.contains("return sub_140006e08(*(u64*)(v3), format, 0, ap);"),
            "{text}"
        );
        for gone in ["v1;", "v2;", "var_20;", "var_50", "var_58", "&var_58"] {
            assert!(!text.contains(gone), "{gone} survived:\n{text}");
        }
    }

    #[test]
    fn variadic_wrapper_drops_single_use_copy_and_dead_zero() {
        let mut lines = vec![
            test_line("int32 printf(char* format, ...) {"),
            test_line("    uint64 v3;                                    // rax"),
            test_line("    uint64 v4;                                    // rbx"),
            test_line("    uint64 v5;                                    // rax"),
            test_line("    uint32 v6;                                    // r9"),
            test_line("    uint64 var_20;                                // [rsp+20h]"),
            test_line("    var_50 = format;"),
            test_line("    var_58 = v1;"),
            test_line("    v2 = &var_58;"),
            test_line("    v3 = __acrt_iob_func(1);"),
            test_line("    v4 = v3;"),
            test_line("    v5 = sub_140001000();"),
            test_line("    v6 = 0;"),
            test_line("    var_20 = v2;"),
            test_line("    return sub_140006e08(*(u64*)(v5), v4, format, 0, &var_58);"),
            test_line("}"),
        ];
        assert!(render_variadic_home_area(&mut lines));
        let text = joined(&lines);
        assert!(
            text.contains(
                "    uint64 v3;                                    // rax\n    uint64 v5;                                    // rax\n    va_list ap;"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "    v3 = __acrt_iob_func(1);\n    v5 = sub_140001000();\n    return sub_140006e08(*(u64*)(v5), v3, format, 0, ap);"
            ),
            "{text}"
        );
        for gone in ["v4", "v6", "var_20", "var_50", "var_58"] {
            assert!(!text.contains(gone), "{gone} survived:\n{text}");
        }
    }

    #[test]
    fn variadic_home_area_is_left_alone_when_the_pointer_escapes() {
        let mut lines = vec![
            test_line("int32 printf(char* format, ...) {"),
            test_line("    uint64 v1; // rdx"),
            test_line("    uint64 v2; // rsi"),
            test_line("    var_50 = format;"),
            test_line("    var_58 = v1;"),
            test_line("    v2 = &var_58;"),
            test_line("    keep(v2);"),
            test_line("    return sub_140006e08(format, &var_58);"),
            test_line("}"),
        ];
        let before = joined(&lines);
        assert!(!render_variadic_home_area(&mut lines));
        assert_eq!(joined(&lines), before);
    }

    #[test]
    fn register_only_sse_operations_lower_to_intrinsics() {
        let mut lines = vec![
            test_line("        __asm(\"pcmpeqb xmm0, xmm1\");"),
            test_line("        __asm(\"pmovmskb eax, xmm0\");"),
            test_line("        __asm(\"orps xmm1, xmm2\");"),
            test_line("        __asm(\"vpand xmm3, xmm4, xmm5\");"),
            test_line("        __asm(\"pcmpgtw xmm6, xmm7\");"),
            test_line("        __asm(\"pshufd xmm8, xmm9, 0x1b\");"),
            test_line("        __asm(\"pcmpeqb xmm0, [rax]\");"),
            test_line("        __asm(\"vpand ymm0, ymm1, ymm2\");"),
            test_line("        __asm(\"pcmpistri xmm0, [r8], 0x40\");"),
            test_line("        __asm(\"jmp rcx\");"),
        ];
        assert_eq!(lower_vector_pseudo_intrinsics(&mut lines), 7);
        let text = joined(&lines);
        for expected in [
            "        xmm0 = _mm_cmpeq_epi8(xmm0, xmm1);",
            "        eax = _mm_movemask_epi8(xmm0);",
            "        xmm1 = _mm_or_ps(xmm1, xmm2);",
            "        xmm3 = _mm_and_si128(xmm4, xmm5);",
            "        xmm6 = _mm_cmpgt_epi16(xmm6, xmm7);",
            "        xmm8 = _mm_shuffle_epi32(xmm9, 0x1b);",
            "        xmm0 = _mm_cmpeq_epi8(xmm0, *(__m128*)(rax));",
        ] {
            assert!(text.contains(expected), "missing {expected}:\n{text}");
        }
        for kept in [
            "__asm(\"vpand ymm0, ymm1, ymm2\");",
            "__asm(\"pcmpistri xmm0, [r8], 0x40\");",
            "__asm(\"jmp rcx\");",
        ] {
            assert!(text.contains(kept), "changed conservative {kept}:\n{text}");
        }
    }

    #[test]
    fn unlowered_vector_asm_taints_its_destination_until_overwritten() {
        let mut lines = vec![
            test_line("        __asm(\"pshufb xmm0, xmm2\");"),
            test_line("        __asm(\"pmovmskb eax, xmm0\");"),
            test_line("        __asm(\"pcmpeqb xmm1, xmm0\");"),
            test_line("        __asm(\"pcmpeqb xmm2, [rax+rbx*3]\");"),
            test_line("        __asm(\"pmovmskb edx, xmm2\");"),
            test_line("        xmm0 = *(__m128*)(rbx);"),
            test_line("        __asm(\"pmovmskb ecx, xmm0\");"),
        ];
        // Only the final reader follows an ordinary modeled assignment to xmm0.
        assert_eq!(lower_vector_pseudo_intrinsics(&mut lines), 1);
        let text = joined(&lines);
        for kept in [
            "__asm(\"pshufb xmm0, xmm2\");",
            "__asm(\"pmovmskb eax, xmm0\");",
            "__asm(\"pcmpeqb xmm1, xmm0\");",
            "__asm(\"pcmpeqb xmm2, [rax+rbx*3]\");",
            "__asm(\"pmovmskb edx, xmm2\");",
        ] {
            assert!(
                text.contains(kept),
                "unsafe reader lowered past {kept}:\n{text}"
            );
        }
        assert!(
            text.contains("        ecx = _mm_movemask_epi8(xmm0);"),
            "{text}"
        );
    }

    #[test]
    fn vex_overwrite_and_typed_memory_sources_lower_to_intrinsics() {
        let mut lines = vec![
            test_line("        __asm(\"vpsrlq xmm3, xmm0, 0x34\");"),
            test_line("        __asm(\"vpsubq xmm3, xmm3, [0x14001ec20]\");"),
            test_line("        __asm(\"vmovdqa xmm6, [rsp+0x20]\");"),
            test_line("        __asm(\"vmovsd xmm3, [0x14001ed50]\");"),
            test_line("        __asm(\"vfmadd213sd xmm3, xmm1, [0x14001ed40]\");"),
            test_line("        __asm(\"vfmadd231sd xmm1, xmm5, xmm0\");"),
            test_line("        __asm(\"vfmsub213sd xmm5, xmm6, xmm1\");"),
            test_line("        __asm(\"vmulsd xmm1, xmm1, [r9+rax*8]\");"),
            test_line("        __asm(\"vmovdqa [rcx+0x20], xmm2\");"),
            test_line("        __asm(\"vmovq rax, xmm1\");"),
            test_line("        __asm(\"vcvtdq2pd xmm6, xmm3\");"),
            test_line("        __asm(\"movapd xmm2, xmm0\");"),
            test_line("        __asm(\"vcomisd xmm5, [0x14001ebf0]\");"),
            test_line("        __asm(\"vmovdqu ymm1, [rdx]\");"),
        ];
        assert_eq!(lower_vector_pseudo_intrinsics(&mut lines), 12);
        let text = joined(&lines);
        for expected in [
            "        xmm3 = _mm_srli_epi64(xmm0, 0x34);",
            "        xmm3 = _mm_sub_epi64(xmm3, *(__m128*)(0x14001ec20));",
            "        xmm6 = *(__m128*)((rsp + 0x20));",
            "        xmm3 = *(f64*)(0x14001ed50);",
            "        xmm3 = _mm_fmadd_sd(xmm3, xmm1, *(f64*)(0x14001ed40));",
            "        xmm1 = _mm_fmadd_sd(xmm5, xmm0, xmm1);",
            "        xmm5 = _mm_fmsub_sd(xmm5, xmm6, xmm1);",
            "        xmm1 = _mm_mul_sd(xmm1, *(f64*)((r9 + (rax * 8))));",
            "        *(__m128*)((rcx + 0x20)) = xmm2;",
            "        rax = _mm_cvtsi128_si64(xmm1);",
            "        xmm6 = _mm_cvtepi32_pd(xmm3);",
            "        xmm2 = xmm0;",
        ] {
            assert!(text.contains(expected), "missing {expected}:\n{text}");
        }
        for kept in [
            "__asm(\"vcomisd xmm5, [0x14001ebf0]\");",
            "__asm(\"vmovdqu ymm1, [rdx]\");",
        ] {
            assert!(text.contains(kept), "changed conservative {kept}:\n{text}");
        }
    }

    #[test]
    fn vex_overwrite_clears_tainted_destination_without_reading_it() {
        let mut lines = vec![
            test_line("        __asm(\"pshufb xmm0, xmm2\");"),
            test_line("        __asm(\"pmovmskb eax, xmm0\");"),
            test_line("        __asm(\"vpxor xmm0, xmm1, xmm2\");"),
            test_line("        __asm(\"pmovmskb ecx, xmm0\");"),
        ];
        assert_eq!(lower_vector_pseudo_intrinsics(&mut lines), 2);
        let text = joined(&lines);
        assert!(text.contains("__asm(\"pshufb xmm0, xmm2\");"), "{text}");
        assert!(text.contains("__asm(\"pmovmskb eax, xmm0\");"), "{text}");
        assert!(
            text.contains("        xmm0 = _mm_xor_si128(xmm1, xmm2);"),
            "{text}"
        );
        assert!(
            text.contains("        ecx = _mm_movemask_epi8(xmm0);"),
            "{text}"
        );
    }

    #[test]
    fn register_only_wide_integer_asm_is_lowered() {
        let mut lines = vec![
            test_line("    eax = 0x12345678;"),
            test_line("    r11d = ecx;"),
            test_line("    __asm(\"mul r11d\");"),
            test_line("    edx >>= 3;"),
            test_line("    __asm(\"imul r9d\");"),
            test_line("    __asm(\"imul rcx\");"),
            test_line("    __asm(\"mul r9\");"),
            test_line("    edx = 0;"),
            test_line("    __asm(\"div ecx\");"),
            test_line("    __asm(\"idiv r9d\");"),
            test_line("    __asm(\"div edx\");"),
            test_line("    __asm(\"mul qword ptr [rcx+0x10]\");"),
            test_line("    __asm(\"imul rax, rbx, 3\");"),
        ];
        assert_eq!(lower_wide_integer_asm(&mut lines), 6);
        let text = joined(&lines);
        for expected in [
            "    rdx = (((uint64)(uint32)eax * (uint64)(uint32)r11d) >> 0x20);",
            "    rax = (uint64)((uint32)eax * (uint32)r11d);",
            "    rdx = (uint64)((uint32)(((int64)(int32)eax * (int64)(int32)r9d) >> 0x20));",
            "    rax = (uint64)(uint32)((int64)(int32)eax * (int64)(int32)r9d);",
            "    rdx = __mulh(rax, rcx);",
            "    rax = (rax * rcx);",
            "    rdx = __umulh(rax, r9);",
            "    rax = (rax * r9);",
            "    rax = (((uint64)(uint32)edx << 0x20) | (uint32)eax);",
            "    rdx = (uint64)((uint32)(rax % (uint64)(uint32)ecx));",
            "    rax = (rax / (uint64)(uint32)ecx);",
            "    rdx = (uint64)((uint32)((int64)rax % (int64)(int32)r9d));",
            "    rax = (uint64)((uint32)((int64)rax / (int64)(int32)r9d));",
            "    __asm(\"div edx\");",
            "    __asm(\"mul qword ptr [rcx+0x10]\");",
            "    __asm(\"imul rax, rbx, 3\");",
        ] {
            assert!(text.contains(expected), "missing {expected}:\n{text}");
        }
        assert!(!text.contains("__asm(\"mul r11d\")"), "{text}");
        assert!(!text.contains("__asm(\"imul r9d\")"), "{text}");
        assert!(!text.contains("__asm(\"imul rcx\")"), "{text}");
        assert!(!text.contains("__asm(\"mul r9\")"), "{text}");
        assert!(!text.contains("__asm(\"div ecx\")"), "{text}");
        assert!(!text.contains("__asm(\"idiv r9d\")"), "{text}");
    }

    #[test]
    fn dword_division_without_visible_dividend_setup_is_left_alone() {
        let mut lines = vec![
            test_line("    eax = 1;"),
            test_line("    ecx = 2;"),
            test_line("    __asm(\"div ecx\");"),
        ];
        assert_eq!(lower_wide_integer_asm(&mut lines), 0);
        let text = joined(&lines);
        assert!(text.contains("    __asm(\"div ecx\");"), "{text}");
    }

    #[test]
    fn qword_division_with_visible_dividend_uses_division_intrinsics() {
        let mut lines = vec![
            test_line("    rdx = 0;"),
            test_line("    rax = 100;"),
            test_line("    __asm(\"div rcx\");"),
            test_line("    rax = 200;"),
            test_line("    __asm(\"idiv qword ptr [r9+0x10]\");"),
            test_line("    __asm(\"div rax\");"),
        ];
        assert_eq!(lower_wide_integer_asm(&mut lines), 3);
        let text = joined(&lines);
        for expected in [
            "    rax = _udiv128(rdx, rax, rcx, &udiv128_rem);",
            "    rdx = udiv128_rem;",
            "    rax = _div128(rdx, rax, *(u64*)((r9 + 0x10)), &idiv128_rem);",
            "    rdx = idiv128_rem;",
            "    rax = _udiv128(rdx, rax, rax, &udiv128_rem);",
        ] {
            assert!(text.contains(expected), "missing {expected}:\n{text}");
        }
        assert!(!text.contains("__asm(\"div rcx\")"), "{text}");
        assert!(!text.contains("__asm(\"idiv qword"), "{text}");
        assert!(!text.contains("__asm(\"div rax\")"), "{text}");

        let mut declared = vec![
            test_line("uint64 f(void) {"),
            test_line("    uint64 v1;"),
            test_line("    v1 = udiv128_rem;"),
            test_line("    v1 = idiv128_rem;"),
            test_line("}"),
        ];
        declare_intrinsic_temporary(&mut declared, "udiv128_rem", "uint64 udiv128_rem;");
        declare_intrinsic_temporary(&mut declared, "idiv128_rem", "int64 idiv128_rem;");
        let text = joined(&declared);
        assert!(
            text.contains(
                "    uint64 v1;\n    uint64 udiv128_rem;\n    int64 idiv128_rem;\n    v1 = udiv128_rem;"
            ),
            "{text}"
        );
    }

    #[test]
    fn simple_memory_atomics_lower_to_interlocked_intrinsics() {
        let mut lines = vec![
            test_line("    __asm(\"lock cmpxchg [r9], ecx\");"),
            test_line("    __asm(\"lock cmpxchg [0x140023b38], rcx\");"),
            test_line("    __asm(\"lock cmpxchg [r9+0x4], r8d\");"),
            test_line("    __asm(\"xchg [rcx+0x14], eax\");"),
            test_line("    __asm(\"xchg [r10], rdx\");"),
            test_line("    __asm(\"lock cmpxchg [r9], cl\");"),
            test_line("    __asm(\"lock cmpxchg fs:[r9], ecx\");"),
            test_line("    __asm(\"lock xadd [r9], ecx\");"),
            test_line("    __asm(\"xchg eax, ecx\");"),
        ];
        assert_eq!(lower_atomic_intrinsic_asm(&mut lines), 5);
        let text = joined(&lines);
        for expected in [
            "    eax = _InterlockedCompareExchange((int32*)(r9), ecx, eax);",
            "    rax = _InterlockedCompareExchange64((int64*)(0x140023b38), rcx, rax);",
            "    eax = _InterlockedCompareExchange((int32*)((r9 + 0x4)), r8d, eax);",
            "    eax = _InterlockedExchange((int32*)((rcx + 0x14)), eax);",
            "    rdx = _InterlockedExchange64((int64*)(r10), rdx);",
            "    __asm(\"lock cmpxchg [r9], cl\");",
            "    __asm(\"lock cmpxchg fs:[r9], ecx\");",
            "    __asm(\"lock xadd [r9], ecx\");",
            "    __asm(\"xchg eax, ecx\");",
        ] {
            assert!(
                text.lines().any(|line| line == expected),
                "missing {expected}:\n{text}"
            );
        }
        assert!(
            !text.contains("__asm(\"lock cmpxchg [r9], ecx\")"),
            "{text}"
        );
        assert!(!text.contains("__asm(\"xchg [r10], rdx\")"), "{text}");
    }

    #[test]
    fn mxcsr_save_and_restore_use_intrinsics_without_changing_stack_slots() {
        let mut lines = vec![
            test_line("    __asm(\"stmxcsr [rsp+0x10]\");"),
            test_line("    __asm(\"ldmxcsr [rsp+0x10]\");"),
            test_line("    __asm(\"stmxcsr [rcx+0x20]\");"),
        ];
        assert_eq!(lower_mxcsr_intrinsics(&mut lines), 2);
        let text = joined(&lines);
        assert!(text.contains("    var_10 = _mm_getcsr();"), "{text}");
        assert!(
            text.contains("    *(u32*)((rcx + 0x20)) = _mm_getcsr();"),
            "{text}"
        );
        assert!(
            text.contains("    __asm(\"ldmxcsr [rsp+0x10]\");"),
            "{text}"
        );
        assert_eq!(lower_ldmxcsr_intrinsics(&mut lines), 1);
        let text = joined(&lines);
        assert!(text.contains("    _mm_setcsr(var_10);"), "{text}");
        assert!(!text.contains("__asm(\"ldmxcsr"), "{text}");
    }

    #[test]
    fn cpuid_and_xgetbv_with_visible_setup_lower_to_intrinsics() {
        let mut lines = vec![
            test_line("    eax = 1;"),
            test_line("    ecx = 0;"),
            test_line("    __asm(\"cpuid\");"),
            test_line("    __asm(\"cpuid\");"),
            test_line("    __asm(\"xgetbv\");"),
        ];
        assert_eq!(lower_cpuid_xgetbv_intrinsics(&mut lines), 3);
        let text = joined(&lines);
        assert!(
            text.contains("    __cpuidex(cpuid_regs, eax, ecx);"),
            "{text}"
        );
        for expected in [
            "    eax = cpuid_regs[0];",
            "    ebx = cpuid_regs[1];",
            "    ecx = cpuid_regs[2];",
            "    edx = cpuid_regs[3];",
            "    rax = _xgetbv(ecx);",
            "    rdx = (uint32)(rax >> 0x20);",
            "    rax = (uint32)rax;",
        ] {
            assert!(text.contains(expected), "missing {expected}:\n{text}");
        }
        assert!(!text.contains("__asm(\"cpuid\")"), "{text}");
        assert!(!text.contains("__asm(\"xgetbv\")"), "{text}");

        let mut bare = vec![test_line("    __asm(\"cpuid\");")];
        assert_eq!(lower_cpuid_xgetbv_intrinsics(&mut bare), 0);
        assert!(joined(&bare).contains("__asm(\"cpuid\")"));

        let mut basic_leaf = vec![
            test_line("    eax = 1;"),
            test_line("    __asm(\"cpuid\");"),
        ];
        assert_eq!(lower_cpuid_xgetbv_intrinsics(&mut basic_leaf), 1);
        assert!(
            joined(&basic_leaf).contains("    __cpuidex(cpuid_regs, eax, 0);"),
            "{}",
            joined(&basic_leaf)
        );
        let mut indexed_leaf = vec![
            test_line("    eax = 7;"),
            test_line("    __asm(\"cpuid\");"),
        ];
        assert_eq!(lower_cpuid_xgetbv_intrinsics(&mut indexed_leaf), 0);
        assert!(joined(&indexed_leaf).contains("__asm(\"cpuid\")"));

        let mut declared = vec![
            test_line("uint32 f(void) {"),
            test_line("    uint32 v1;"),
            test_line("    v1 = cpuid_regs[0];"),
            test_line("}"),
        ];
        declare_intrinsic_temporary(&mut declared, "cpuid_regs", "uint32 cpuid_regs[4];");
        assert!(
            joined(&declared)
                .contains("    uint32 v1;\n    uint32 cpuid_regs[4];\n    v1 = cpuid_regs[0];"),
            "{}",
            joined(&declared)
        );
    }

    #[test]
    fn conditional_move_output_is_captured_once_for_later_uses() {
        let mut lines = vec![
            test_line("    r9 = 0x1111;"),
            test_line("    rdx = (r9 + 2);"),
            test_line("    __asm(\"cmovne rdx, r9\");"),
            test_line("    *(u8*)(rdx) = 1;"),
            test_line("    rdx += 1;"),
            test_line("    __asm(\"cmovns edi, eax\");"),
            test_line("    r8 = rdi;"),
            test_line("    __asm(\"cmove r10, r11\");"),
            test_line("    __asm(\"cmove r12, r13\");"),
            test_line("    r12 = 0;"),
        ];
        assert_eq!(capture_conditional_move_outputs(&mut lines), 2);
        let text = joined(&lines);
        assert!(
            text.contains("    __asm(\"cmovne rdx, r9\");\n    rdx = rdx;\n    *(u8*)(rdx) = 1;"),
            "{text}"
        );
        assert!(
            text.contains("    __asm(\"cmovns edi, eax\");\n    rdi = rdi;\n    r8 = rdi;"),
            "{text}"
        );
        assert!(!text.contains("r10 = r10"), "{text}");
        assert!(!text.contains("r12 = r12"), "{text}");
    }

    #[test]
    fn trailing_dead_tail_after_top_level_return_is_dropped() {
        let mut lines = vec![
            test_line("void f(void) {"),
            test_line("    x = 1;"),
            test_line("    return;"),
            test_line("    do {"),
            test_line("        y += 1;"),
            test_line("    } while (y != 0);"),
            test_line("    loc_10:"),
            test_line("    z = 2;"),
            test_line("    return;"),
            test_line("}"),
        ];
        drop_trailing_dead_tail_after_top_level_return(&mut lines);
        let text = joined(&lines);
        assert!(text.contains("    x = 1;\n    return;"), "{text}");
        assert!(!text.contains("y += 1"), "{text}");
        assert!(!text.contains("z = 2"), "{text}");
        assert!(text.ends_with("}"), "{text}");
    }

    #[test]
    fn trailing_tail_keeps_live_label_and_its_enclosing_loop() {
        let mut lines = vec![
            test_line("void f(void) {"),
            test_line("    if (x) goto loc_30;"),
            test_line("    return;"),
            test_line("    do {"),
            test_line("        y = 1;"),
            test_line("        loc_30:"),
            test_line("        z = 2;"),
            test_line("    } while (x);"),
            test_line("}"),
        ];
        let before = joined(&lines);
        drop_trailing_dead_tail_after_top_level_return(&mut lines);
        assert_eq!(joined(&lines), before);
    }

    #[test]
    fn trailing_tail_stops_at_a_live_label_outside_the_dead_prefix() {
        let mut lines = vec![
            test_line("void f(void) {"),
            test_line("    if (x) goto loc_30;"),
            test_line("    return;"),
            test_line("    dead();"),
            test_line("    loc_30:"),
            test_line("    live();"),
            test_line("    return;"),
            test_line("}"),
        ];
        drop_trailing_dead_tail_after_top_level_return(&mut lines);
        let text = joined(&lines);
        assert!(!text.contains("dead();"), "{text}");
        assert!(text.contains("loc_30:\n    live();\n    return;"), "{text}");
    }

    #[test]
    fn trailing_tail_does_not_orphan_a_label_referenced_by_kept_code() {
        let mut lines = vec![
            test_line("void f(void) {"),
            test_line("    if (x) goto loc_40;"),
            test_line("    return;"),
            test_line("    dead1();"),
            test_line("    loc_20:"),
            test_line("    loop_body();"),
            test_line("    loc_40:"),
            test_line("    live();"),
            test_line("    if (y) goto loc_20;"),
            test_line("}"),
        ];
        let before = joined(&lines);
        drop_trailing_dead_tail_after_top_level_return(&mut lines);
        assert_eq!(joined(&lines), before);
    }

    #[test]
    fn identifier_replacement_skips_comments_and_quoted_literals() {
        assert_eq!(
            replace_identifier_code(
                "    v1 = v2 + v10; // v1 'v1' \"v1\" /* v1 */",
                "v1",
                "count"
            ),
            "    count = v2 + v10; // v1 'v1' \"v1\" /* v1 */"
        );
        assert_eq!(
            replace_identifier_code("    v1 = '\\''; v1++; /* v1 */", "v1", "n"),
            "    n = '\\''; n++; /* v1 */"
        );
        // Identifiers after non-ASCII text (CJK comment) still round-trip.
        assert_eq!(
            replace_identifier_code("    x = 1; // 中文 v1", "v1", "count"),
            "    x = 1; // 中文 v1"
        );
        assert_eq!(
            replace_identifier_code("    var_20.field = 1;", "var_20", "buffer"),
            "    buffer.field = 1;"
        );
        // Unicode identifiers are one token: an ASCII suffix inside a Chinese
        // variable name must not be replaced by another alias pass.
        assert_eq!(
            replace_identifier_code("    计数v1 = v1;", "v1", "count"),
            "    计数v1 = count;"
        );
        let mut line = "    v1 = v2;".to_owned();
        line = replace_identifier_code(&line, "v1", "计v2");
        line = replace_identifier_code(&line, "v2", "总数");
        assert_eq!(line, "    计v2 = 总数;");
    }
}
