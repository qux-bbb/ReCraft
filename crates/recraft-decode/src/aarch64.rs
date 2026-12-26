// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! AArch64 decoding into the neutral instruction model (ADR-015).
//!
//! The decoder is the pure-Rust SLEIGH runtime vendored from Noelo-Lab/kuna under
//! `vendor/kuna` (Apache-2.0). The AArch64 language specification is compiled once to
//! an embedded `.sla`; decoding a word never invokes a C compiler, a C library or an
//! external process. SLEIGH also reports typed operand pieces, so conditions and
//! register shifts that the old Capstone adapter dropped are preserved for the UI and
//! the A64 lifter.
//!
//! A64 instructions are fixed-width (4 bytes), so a decode that succeeds always consumes
//! four bytes. One SLEIGH engine is kept per thread because loading the `.sla` is the
//! expensive part; the image window is rewired to the current instruction before each
//! decode.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use kuna_base::address::Address as SleighAddress;
use kuna_base::error::KunaResult;
use kuna_base::space::AddrSpace;
use kuna_sleigh::globalcontext::ContextInternal;
use kuna_sleigh::kuna_operandpieces::{OperandPiece, PieceKind, StructuredAssembly};
use kuna_sleigh::loadimage::LoadImage;
use kuna_sleigh::sleigh::Sleigh;
use recraft_common::Address;

use crate::neutral::DecodedOperand;
use crate::{DecodedInsn, FlowKind, ShiftKind};

/// Length of one A64 instruction in bytes.
pub const AARCH64_INSN_LEN: u8 = 4;

/// The AArch64 SLEIGH language, compiled by Kuna v1.1025's Rust `slacomp`.
const AARCH64_SLA: &[u8] = include_bytes!(
    "../../../vendor/kuna/specs/Ghidra/Processors/AARCH64/data/languages/AARCH64.sla"
);

/// A one-instruction window handed to SLEIGH's `LoadImage`.
struct DecodeImage {
    base: Rc<Cell<u64>>,
    bytes: Rc<RefCell<[u8; AARCH64_INSN_LEN as usize]>>,
}

impl LoadImage for DecodeImage {
    fn get_file_name(&self) -> &str {
        "recraft-aarch64"
    }

    fn get_arch_type(&self) -> Vec<u8> {
        Vec::new()
    }

    fn adjust_vma(&mut self, _adjust: i64) {}

    fn load_fill(&mut self, out: &mut [u8], addr: &SleighAddress) -> KunaResult<()> {
        let offset = addr.get_offset().wrapping_sub(self.base.get()) as usize;
        let bytes = self.bytes.borrow();
        for (i, byte) in out.iter_mut().enumerate() {
            *byte = bytes.get(offset + i).copied().unwrap_or(0);
        }
        Ok(())
    }
}

struct A64Engine {
    sleigh: Sleigh,
    space: Rc<AddrSpace>,
    base: Rc<Cell<u64>>,
    bytes: Rc<RefCell<[u8; AARCH64_INSN_LEN as usize]>>,
}

impl A64Engine {
    fn new() -> Option<Self> {
        let base = Rc::new(Cell::new(0));
        let bytes = Rc::new(RefCell::new([0u8; AARCH64_INSN_LEN as usize]));
        let image = DecodeImage {
            base: Rc::clone(&base),
            bytes: Rc::clone(&bytes),
        };
        let mut sleigh = Sleigh::new(Box::new(image), Box::new(ContextInternal::new()));
        sleigh.initialize_from_sla(AARCH64_SLA).ok()?;
        let space = Rc::clone(sleigh.base().manager().get_default_code_space()?);
        Some(Self {
            sleigh,
            space,
            base,
            bytes,
        })
    }

    /// Decode the four bytes in `word` as if they lived at `addr`.
    fn decode_word(
        &mut self,
        word: [u8; AARCH64_INSN_LEN as usize],
        addr: u64,
    ) -> Option<StructuredAssembly> {
        self.base.set(addr);
        *self.bytes.borrow_mut() = word;
        let address = SleighAddress::new(Rc::clone(&self.space), addr);
        self.sleigh.print_assembly_structured(&address).ok()
    }
}

thread_local! {
    /// One engine per thread: initializing SLEIGH parses the whole AArch64 `.sla`, and a
    /// `Sleigh` is neither `Sync` nor cheap to construct. Decode is on the hot path of
    /// analysis, disassembly and lifting, so reuse matters.
    static A64: RefCell<Option<A64Engine>> = const { RefCell::new(None) };
}

/// Decode one AArch64 instruction at `addr`.
pub fn decode_aarch64(bytes: &[u8], addr: Address) -> Option<DecodedInsn> {
    let word: [u8; AARCH64_INSN_LEN as usize] = bytes
        .get(..usize::from(AARCH64_INSN_LEN))?
        .try_into()
        .ok()?;
    A64.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = A64Engine::new();
        }
        let engine = slot.as_mut()?;
        let assembly = engine.decode_word(word, addr.get())?;
        if assembly.length != i32::from(AARCH64_INSN_LEN) {
            return None;
        }
        Some(decode_structured(&assembly, addr))
    })
}

fn decode_structured(assembly: &StructuredAssembly, addr: Address) -> DecodedInsn {
    let mnemonic = assembly.mnemonic.to_ascii_lowercase();
    let flow = aarch64_flow(&mnemonic);
    let mut operands = Vec::new();
    for (start, end) in split_operand_ranges(&assembly.body) {
        if let Some(operand) = parse_operand(assembly, start, end, &mnemonic, flow) {
            operands.push(operand);
        }
    }
    let branch_target = operands.iter().find_map(|operand| match operand {
        DecodedOperand::NearBranch(target) => Some(*target),
        _ => None,
    });
    let (reads, writes) = register_effects(&mnemonic, flow, &operands);
    DecodedInsn {
        addr,
        len: AARCH64_INSN_LEN,
        mnemonic,
        flow,
        branch_target,
        operands,
        reads,
        writes,
    }
}

/// Split an assembly operand body on top-level commas, returning trimmed byte ranges.
/// Commas inside `[...]` (memory) or `{...}` (lists) do not split an operand.
fn split_operand_ranges(body: &str) -> Vec<(usize, usize)> {
    fn push_trimmed(body: &str, start: usize, end: usize, out: &mut Vec<(usize, usize)>) {
        let slice = &body[start..end];
        let trimmed = slice.trim();
        if trimmed.is_empty() {
            return;
        }
        let leading = slice.len() - slice.trim_start().len();
        let start = start + leading;
        out.push((start, start + trimmed.len()));
    }

    let mut out = Vec::new();
    if body.trim().is_empty() {
        return out;
    }
    let mut depth = 0i32;
    let mut start = 0usize;
    for (index, ch) in body.char_indices() {
        match ch {
            '[' | '{' | '(' => depth += 1,
            ']' | '}' | ')' => depth -= 1,
            ',' if depth == 0 => {
                push_trimmed(body, start, index, &mut out);
                start = index + ch.len_utf8();
            }
            _ => {}
        }
    }
    push_trimmed(body, start, body.len(), &mut out);
    out
}

/// A piece of the printed body that lies wholly inside the operand range.
fn operand_pieces<'a>(
    assembly: &'a StructuredAssembly,
    start: usize,
    end: usize,
) -> impl Iterator<Item = &'a OperandPiece> + 'a {
    assembly
        .pieces
        .iter()
        .filter(move |piece| piece.span.start >= start && piece.span.end <= end)
}

fn parse_operand(
    assembly: &StructuredAssembly,
    start: usize,
    end: usize,
    mnemonic: &str,
    flow: FlowKind,
) -> Option<DecodedOperand> {
    let raw = assembly.body.get(start..end)?.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with('[') {
        return Some(parse_memory(raw));
    }
    if let Some((kind, amount)) = parse_shift(raw) {
        // movk/movz/movn already carry their lane shift as a third immediate in the old
        // `DecodedInsn` shape, and the lifter (and its tests) read it from there.
        if matches!(mnemonic, "movk" | "movz" | "movn") && kind == ShiftKind::Lsl {
            return Some(DecodedOperand::Immediate(i64::from(amount)));
        }
        return Some(DecodedOperand::Shift { kind, amount });
    }
    if has_condition_operand(mnemonic)
        && let Some(code) = condition_code(&raw.to_ascii_lowercase())
    {
        return Some(DecodedOperand::Condition(code));
    }

    let mut pieces = operand_pieces(assembly, start, end);
    let mut address = None;
    let mut constant = None;
    let mut register = None;
    for piece in pieces.by_ref() {
        match &piece.kind {
            PieceKind::Address { offset, .. } => address = Some(*offset),
            PieceKind::Constant { value, .. } => constant = Some(*value),
            PieceKind::Register { name, size, .. } => {
                register = Some((name.clone(), *size as u8));
            }
            _ => {}
        }
    }
    if let Some(target) = address {
        if matches!(
            flow,
            FlowKind::UnconditionalBranch | FlowKind::ConditionalBranch | FlowKind::Call
        ) {
            return Some(DecodedOperand::NearBranch(Address::new(target)));
        }
        // adr/adrp name a PC-relative address as an immediate; the lifter models it as a
        // constant (adrp keeps only the 4 KiB page base).
        return Some(DecodedOperand::Immediate(target as i64));
    }
    if let Some(value) = constant {
        return Some(DecodedOperand::Immediate(value));
    }
    if let Some((name, size)) = register {
        // Keep a lane/aspect suffix on vector registers (`v0.16b`) or a non-register token
        // in the printed text: it belongs to the disassembly even when the lifter does
        // not model the SIMD operation.
        let printed = raw.to_ascii_lowercase();
        let name = if printed == name { name } else { printed };
        return Some(DecodedOperand::Register { name, size });
    }
    if let Some(value) = parse_number(raw) {
        if matches!(
            flow,
            FlowKind::UnconditionalBranch | FlowKind::ConditionalBranch | FlowKind::Call
        ) {
            return Some(DecodedOperand::NearBranch(Address::new(value as u64)));
        }
        return Some(DecodedOperand::Immediate(value));
    }
    Some(DecodedOperand::Raw(raw.to_owned()))
}

/// Parse `[base, index, LSL #amount]` (the same shape SLEIGH prints) into a memory operand.
/// A trailing `!` (pre-index write-back) and a separate post-index immediate operand are
/// left to the normal operand loop / existing `DecodedInsn` shape.
fn parse_memory(raw: &str) -> DecodedOperand {
    let inside = raw
        .strip_prefix('[')
        .and_then(|rest| rest.split(']').next())
        .unwrap_or("");
    let mut parts = inside
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty());
    let base = parts.next().map(str::to_ascii_lowercase);
    let mut index = None;
    let mut scale = 1u8;
    let mut disp = 0i64;
    for part in parts {
        if part.starts_with('#') {
            if let Some(value) = parse_number(part) {
                disp = value;
            }
            continue;
        }
        if let Some((kind, amount)) = parse_shift(part) {
            if matches!(
                kind,
                ShiftKind::Lsl
                    | ShiftKind::Uxtb
                    | ShiftKind::Uxth
                    | ShiftKind::Uxtw
                    | ShiftKind::Uxtx
                    | ShiftKind::Sxtb
                    | ShiftKind::Sxth
                    | ShiftKind::Sxtw
                    | ShiftKind::Sxtx
            ) {
                scale = 1u8.checked_shl(u32::from(amount)).unwrap_or(1);
            }
            continue;
        }
        index = Some(part.to_ascii_lowercase());
    }
    DecodedOperand::Memory {
        base,
        index,
        scale,
        disp,
        size: 8,
        writeback: raw.trim_end().ends_with('!'),
    }
}

/// Parse a shift/extend modifier (`lsl #1`, `uxtw #0x3`), accepting decimal or hex amounts.
fn parse_shift(raw: &str) -> Option<(ShiftKind, u8)> {
    let mut words = raw.split_whitespace();
    let name = words.next()?.to_ascii_lowercase();
    let kind = match name.as_str() {
        "lsl" => ShiftKind::Lsl,
        "lsr" => ShiftKind::Lsr,
        "asr" => ShiftKind::Asr,
        "ror" => ShiftKind::Ror,
        "uxtb" => ShiftKind::Uxtb,
        "uxth" => ShiftKind::Uxth,
        "uxtw" => ShiftKind::Uxtw,
        "uxtx" => ShiftKind::Uxtx,
        "sxtb" => ShiftKind::Sxtb,
        "sxth" => ShiftKind::Sxth,
        "sxtw" => ShiftKind::Sxtw,
        "sxtx" => ShiftKind::Sxtx,
        _ => return None,
    };
    // Kuna's structured printer emits `LSL ` without an amount when the shift is zero
    // (for example `[x10, x7, LSL ]`); treat the missing operand as #0.
    let amount = match words.next() {
        Some(amount) => {
            let amount = amount.trim_start_matches('#');
            u8::try_from(parse_number(amount)?).ok()?
        }
        None => 0,
    };
    Some((kind, amount))
}

fn parse_number(text: &str) -> Option<i64> {
    let text = text.trim().trim_start_matches('#');
    if let Some(rest) = text.strip_prefix("-0x") {
        let magnitude = u64::from_str_radix(rest, 16).ok()?;
        return i64::try_from(magnitude).ok().and_then(i64::checked_neg);
    }
    if let Some(rest) = text.strip_prefix("0x") {
        return Some(u64::from_str_radix(rest, 16).ok()? as i64);
    }
    if let Some(rest) = text.strip_prefix('-') {
        return rest.parse::<i64>().ok().and_then(i64::checked_neg);
    }
    Some(text.parse::<u64>().ok()? as i64)
}

fn condition_code(name: &str) -> Option<u8> {
    Some(match name {
        "eq" => 0,
        "ne" => 1,
        "hs" | "cs" => 2,
        "lo" | "cc" => 3,
        "mi" => 4,
        "pl" => 5,
        "vs" => 6,
        "vc" => 7,
        "hi" => 8,
        "ls" => 9,
        "ge" => 10,
        "lt" => 11,
        "gt" => 12,
        "le" => 13,
        "al" => 14,
        "nv" => 15,
        _ => return None,
    })
}

fn has_condition_operand(mnemonic: &str) -> bool {
    matches!(
        mnemonic,
        "csel"
            | "csinc"
            | "csinv"
            | "csneg"
            | "cset"
            | "csetm"
            | "cinc"
            | "cinv"
            | "cneg"
            | "ccmp"
            | "ccmn"
    )
}

fn push_unique(names: &mut Vec<String>, name: &str) {
    if !names.iter().any(|existing| existing == name) {
        names.push(name.to_owned());
    }
}

/// The registers an instruction reads and writes for the neutral view.
///
/// This is a deliberately small effect model for the analysis/UI consumers (the A64
/// lifter itself works from operands): the destination is the first register (the first
/// two for a load-pair), stores and compares have none, memory base/index registers are
/// reads, and `bl` writes the link register. It is not a substitute for the SLEIGH
/// p-code, which preserves the exact semantics.
fn register_effects(
    mnemonic: &str,
    flow: FlowKind,
    operands: &[DecodedOperand],
) -> (Vec<String>, Vec<String>) {
    let store = mnemonic.starts_with("st");
    let compare = matches!(mnemonic, "cmp" | "cmn" | "tst");
    let control = matches!(
        flow,
        FlowKind::UnconditionalBranch
            | FlowKind::ConditionalBranch
            | FlowKind::Call
            | FlowKind::IndirectBranch
            | FlowKind::IndirectCall
            | FlowKind::Return
    );
    let destination_count = if matches!(mnemonic, "ldp" | "ldpsw") {
        2
    } else if store || compare || control {
        0
    } else {
        1
    };
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    let mut register_ordinal = 0usize;
    for operand in operands {
        match operand {
            DecodedOperand::Register { name, .. } => {
                if register_ordinal < destination_count {
                    push_unique(&mut writes, name);
                } else {
                    push_unique(&mut reads, name);
                }
                register_ordinal += 1;
            }
            DecodedOperand::Memory { base, index, .. } => {
                if let Some(base) = base {
                    push_unique(&mut reads, base);
                }
                if let Some(index) = index {
                    push_unique(&mut reads, index);
                }
            }
            _ => {}
        }
    }
    if flow == FlowKind::Call {
        push_unique(&mut writes, "x30");
    }
    if flow == FlowKind::Return {
        push_unique(&mut reads, "x30");
    }
    if matches!(flow, FlowKind::ConditionalBranch) || has_condition_operand(mnemonic) {
        push_unique(&mut reads, "nzcv");
    }
    (reads, writes)
}

/// Control-flow kind of an A64 mnemonic.
fn aarch64_flow(mnemonic: &str) -> FlowKind {
    match mnemonic {
        "b" | "b.al" => FlowKind::UnconditionalBranch,
        "bl" => FlowKind::Call,
        "br" => FlowKind::IndirectBranch,
        "blr" => FlowKind::IndirectCall,
        "ret" | "retaa" | "retab" => FlowKind::Return,
        "cbz" | "cbnz" | "tbz" | "tbnz" => FlowKind::ConditionalBranch,
        _ if mnemonic.starts_with("b.") => FlowKind::ConditionalBranch,
        _ => FlowKind::Next,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(word: u32) -> DecodedInsn {
        decode_aarch64(&word.to_le_bytes(), Address::new(0x1000)).expect("decodes")
    }

    #[test]
    fn a_return_is_recognised() {
        // ret
        let insn = decode(0xd65f_03c0);
        assert_eq!(insn.mnemonic, "ret");
        assert_eq!(insn.flow, FlowKind::Return);
        assert_eq!(insn.len, 4);
    }

    #[test]
    fn an_add_carries_its_register_and_immediate_operands() {
        // add x0, x0, #1
        let insn = decode(0x9100_0400);
        assert_eq!(insn.mnemonic, "add");
        assert_eq!(
            insn.operands,
            vec![
                DecodedOperand::Register {
                    name: "x0".to_owned(),
                    size: 8
                },
                DecodedOperand::Register {
                    name: "x0".to_owned(),
                    size: 8
                },
                DecodedOperand::Immediate(1),
            ]
        );
        assert!(insn.writes.iter().any(|name| name == "x0"));
        assert!(insn.reads.iter().any(|name| name == "x0"));
    }

    #[test]
    fn a_branch_exposes_its_target() {
        // b +0x10
        let insn = decode(0x1400_0004);
        assert_eq!(insn.mnemonic, "b");
        assert_eq!(insn.flow, FlowKind::UnconditionalBranch);
        assert_eq!(insn.branch_target, Some(Address::new(0x1010)));
    }

    #[test]
    fn a_bl_is_a_call() {
        // bl +0x20
        let insn = decode(0x9400_0008);
        assert_eq!(insn.mnemonic, "bl");
        assert_eq!(insn.flow, FlowKind::Call);
        assert_eq!(insn.branch_target, Some(Address::new(0x1020)));
    }

    #[test]
    fn a_conditional_branch_is_not_unconditional() {
        // b.eq +0x8 (imm19 = 2)
        let insn = decode(0x5400_0040);
        assert_eq!(insn.mnemonic, "b.eq");
        assert_eq!(insn.flow, FlowKind::ConditionalBranch);
        assert_eq!(insn.branch_target, Some(Address::new(0x1008)));
    }

    #[test]
    fn an_indirect_branch_has_no_static_target() {
        // br x1
        let insn = decode(0xd61f_0020);
        assert_eq!(insn.mnemonic, "br");
        assert_eq!(insn.flow, FlowKind::IndirectBranch);
        assert_eq!(insn.branch_target, None);
    }

    #[test]
    fn a_movk_keeps_its_lane_and_shift() {
        // movk x6, #0x38e3, lsl #32 (hw = 2): the immediate and the shift are separate
        // operands, otherwise the lifter would shift every lane by the same amount.
        let insn = decode(0xf2c7_1c66);
        assert_eq!(insn.mnemonic, "movk");
        assert_eq!(
            insn.operand_text(),
            "x6, #0x38e3, #0x20",
            "{}",
            insn.operand_text()
        );
    }

    #[test]
    fn the_stack_pointer_is_spelled_sp() {
        // sub x29, sp, #8
        let insn = decode(0xd10023fd);
        let text = insn.operand_text();
        assert!(text.contains("sp"), "{text}");
        assert!(!text.contains("xsp"), "{text}");
    }

    #[test]
    fn a_load_exposes_its_memory_operand() {
        // ldr x0, [x1, #0x18]
        let insn = decode(0xf9400c20);
        assert_eq!(insn.mnemonic, "ldr");
        assert!(
            insn.operands.iter().any(|operand| matches!(
                operand,
                DecodedOperand::Memory {
                    base: Some(base),
                    disp: 0x18,
                    ..
                } if base == "x1"
            )),
            "{:?}",
            insn.operands
        );
    }

    #[test]
    fn a_pre_index_load_keeps_its_writeback_marker() {
        // ldr x0, [x1, #8]!
        let insn = decode(0xf840_8c20);
        assert!(
            insn.operands.iter().any(|operand| matches!(
                operand,
                DecodedOperand::Memory {
                    base: Some(base),
                    disp: 8,
                    writeback: true,
                    ..
                } if base == "x1"
            )),
            "{:?}",
            insn.operands
        );
        assert_eq!(insn.operand_text(), "x0, [x1, #0x8]!");
    }

    #[test]
    fn a_short_slice_is_not_decoded() {
        assert!(decode_aarch64(&[0x1f, 0x20], Address::new(0x1000)).is_none());
    }

    #[test]
    fn an_undefined_instruction_is_still_decoded() {
        // udf #0 — Capstone used to reject this and the adapter faked it by encoding.
        let insn = decode(0x0000_0000);
        assert_eq!(insn.mnemonic, "udf");
        assert_eq!(insn.flow, FlowKind::Next);
        assert_eq!(insn.operands, vec![DecodedOperand::Immediate(0)]);
    }

    #[test]
    fn a_register_shift_is_preserved() {
        // add x0, x0, x1, lsl #1
        let insn = decode(0x8b01_0400);
        assert_eq!(insn.mnemonic, "add");
        assert_eq!(
            insn.operands.last(),
            Some(&DecodedOperand::Shift {
                kind: ShiftKind::Lsl,
                amount: 1
            })
        );
        assert!(
            insn.operand_text().ends_with("lsl #0x1"),
            "{}",
            insn.operand_text()
        );
    }

    #[test]
    fn a_scaled_index_memory_operand_keeps_its_shift() {
        // ldr x0, [x1, x1, lsl #3]
        let insn = decode(0xf861_7820);
        assert_eq!(insn.mnemonic, "ldr");
        assert!(
            insn.operands.iter().any(|operand| matches!(
                operand,
                DecodedOperand::Memory {
                    base: Some(base),
                    index: Some(index),
                    scale: 8,
                    ..
                } if base == "x1" && index == "x1"
            )),
            "{:?}",
            insn.operands
        );
        assert!(
            insn.operand_text().ends_with("[x1, x1, lsl #3]"),
            "{}",
            insn.operand_text()
        );
    }

    #[test]
    fn a_zero_shift_printed_without_an_amount_keeps_the_index() {
        // Real Go/ARM64 code contains `strb w9, [x10, x7, LSL]`: Kuna's structured
        // printer omits the zero amount. The index register must not be overwritten by
        // the shift spelling.
        let insn = decode(0x3827_6949);
        assert_eq!(insn.operand_text(), "w9, [x10, x7]");
        assert!(
            insn.operands.iter().any(|operand| matches!(
                operand,
                DecodedOperand::Memory {
                    base: Some(base),
                    index: Some(index),
                    scale: 1,
                    ..
                } if base == "x10" && index == "x7"
            )),
            "{:?}",
            insn.operands
        );
    }

    #[test]
    fn condition_codes_are_operands_not_lost_text() {
        // cset w0, ne — the old Capstone adapter lost the condition entirely.
        let insn = decode(0x1a9f_07e0);
        assert_eq!(insn.mnemonic, "cset");
        assert_eq!(
            insn.operands,
            vec![
                DecodedOperand::Register {
                    name: "w0".to_owned(),
                    size: 4
                },
                DecodedOperand::Condition(1),
            ]
        );
        assert!(insn.reads.iter().any(|name| name == "nzcv"));
        assert_eq!(insn.operand_text(), "w0, ne");

        // csel x0, x1, x1, eq
        let insn = decode(0x9a81_0020);
        assert_eq!(insn.mnemonic, "csel");
        assert_eq!(insn.operands.last(), Some(&DecodedOperand::Condition(0)));
        assert!(insn.operand_text().ends_with(", eq"));
    }
}
