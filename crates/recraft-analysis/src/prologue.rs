// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Fallback function-start discovery for images without an exact function table.
//!
//! PE32 has no `.pdata`, and a stripped image may have neither symbols nor unwind
//! data. In that case the only evidence left for a function that is never called
//! directly (a thread start routine passed as an immediate, a callback stored in
//! code, dead code kept by the linker) is its prologue. This pass walks the code
//! regions no seed covers, and accepts a start only when
//!
//! 1. a plausible prologue begins there (`push` of a callee-saved register, a
//!    frameless `sub esp, imm`, or the hotpatch `mov edi, edi`),
//! 2. it follows a `ret`/`jmp` or alignment padding (never the middle of an
//!    instruction run), and
//! 3. a trial walk of its control-flow graph decodes into a real instruction run —
//!    either it reaches a `ret`, or (packed stubs and thread routines can never
//!    return) it is long enough that a desynchronised data blob is implausible.
//!
//! The third condition is what keeps jump tables and other data inside `.text`
//! from turning into phantom functions: random bytes decode to a `ret` only when
//! the walk actually forms a straight line, not just when one byte equals `0xC3`.

use std::collections::{BTreeMap, HashMap};

use recraft_common::Address;
use recraft_core::Session;
use recraft_decode::{DecodedInsn, DecodedOperand, FlowKind};

use super::{AnalysisOptions, ImportTags, Known, scan_function};

/// Instructions a trial walk may decode before it rejects a candidate. Real
/// functions in a prologue-less binary are far below this; the cap only bounds
/// the work for a candidate inside a data blob.
const TRIAL_INSTRUCTION_BUDGET: usize = 4096;

/// Shortest accepted trial that reaches a `ret`.
const MIN_TRIAL_INSTRUCTIONS: usize = 4;
/// Shortest accepted trial that does not: a routine whose only exits are tail
/// jumps or calls that never return still leaves plenty of instructions behind.
const MIN_NORETURN_INSTRUCTIONS: usize = 8;

/// Longest straight-line leaf body accepted for a data-pointer-only function start.
const MAX_LEAF_INSTRUCTIONS: usize = 16;

/// Max prologue-recovered functions per image. A pathological binary (a huge
/// `.text` full of padding-like data) must not turn analysis into a delay.
const MAX_PROLOGUE_FUNCTIONS: usize = 4096;

/// Bytes one discovery pass may sweep. Every byte of a gap is decoded at most
/// once, so this bounds the pass at a few seconds of debug-build work even for a
/// 1 GiB image with a stripped, enormous `.text`.
const MAX_PROLOGUE_SWEEP_BYTES: u64 = 8 * 1024 * 1024;

/// A function start recovered by the prologue fallback.
pub(super) struct PrologueCandidate {
    pub start: Address,
    pub end: Address,
}

/// Find uncovered code ranges in executable segments and try to start a function
/// in each. `known` is the coverage collected by the main scan (every seed there
/// has already been walked).
pub(super) fn discover_prologue_starts(
    session: &mut Session,
    segments: &[recraft_core::Segment],
    known: &BTreeMap<u64, Known>,
) -> recraft_common::Result<Vec<PrologueCandidate>> {
    let covered = covered_ranges(known);
    let mut found = Vec::new();
    let mut budget = MAX_PROLOGUE_SWEEP_BYTES;

    for segment in segments {
        if budget == 0 {
            break;
        }
        if !segment.perm.is_executable() || segment.file_size == 0 {
            continue;
        }
        let start = segment.range.start.get();
        let end = start.saturating_add(segment.file_size.min(segment.len()));
        if end <= start {
            continue;
        }
        let mut cursor = start;
        for &(covered_start, covered_end) in &covered {
            if covered_end <= start || covered_start >= end {
                continue;
            }
            let gap_end = covered_start.min(end);
            if gap_end > cursor {
                scan_gap(session, segments, cursor, gap_end, &mut budget, &mut found)?;
            }
            cursor = cursor.max(covered_end.min(end));
            if cursor >= end {
                break;
            }
        }
        if cursor < end {
            scan_gap(session, segments, cursor, end, &mut budget, &mut found)?;
        }
        if found.len() >= MAX_PROLOGUE_FUNCTIONS {
            found.truncate(MAX_PROLOGUE_FUNCTIONS);
            break;
        }
    }
    Ok(found)
}

/// Merge the known function ranges into a sorted, non-overlapping coverage list.
fn covered_ranges(known: &BTreeMap<u64, Known>) -> Vec<(u64, u64)> {
    let mut ranges: Vec<(u64, u64)> = known
        .iter()
        .filter_map(|(&start, record)| {
            let end = record.end?;
            (end.get() > start).then_some((start, end.get()))
        })
        .collect();
    ranges.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        match merged.last_mut() {
            Some((_, last_end)) if start <= *last_end => *last_end = (*last_end).max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

/// Linear sweep over one uncovered range. A candidate is tried only at an
/// instruction boundary that follows a `ret`/`jmp` or alignment padding (or at
/// the very start of the range), so instruction operands that happen to begin
/// with `push ebp` are not mistaken for functions.
fn scan_gap(
    session: &mut Session,
    segments: &[recraft_core::Segment],
    mut addr: u64,
    gap_end: u64,
    budget: &mut u64,
    found: &mut Vec<PrologueCandidate>,
) -> recraft_common::Result<()> {
    let mut expect_start = true;
    while addr < gap_end && found.len() < MAX_PROLOGUE_FUNCTIONS && *budget > 0 {
        let Some(insn) = session.decoded_at(Address::new(addr))? else {
            *budget = budget.saturating_sub(1);
            addr += 1;
            expect_start = false;
            continue;
        };
        let next = addr.saturating_add(u64::from(insn.len).max(1));
        *budget = budget.saturating_sub(next - addr);
        if insn.flow == FlowKind::Invalid {
            addr = next;
            expect_start = false;
            continue;
        }
        let padding = is_padding(&insn);
        if expect_start && !padding {
            if let Some(end) = try_candidate(session, segments, addr, gap_end)? {
                found.push(PrologueCandidate {
                    start: Address::new(addr),
                    end,
                });
                // The trial walk already covered the whole function; continue at
                // its end so alignment padding is walked as padding, not code.
                addr = end.get().max(next);
                expect_start = true;
                continue;
            }
            expect_start = false;
        }
        if matches!(
            insn.flow,
            FlowKind::Return | FlowKind::UnconditionalBranch | FlowKind::IndirectBranch
        ) {
            expect_start = true;
        }
        addr = next;
    }
    Ok(())
}

fn try_candidate(
    session: &mut Session,
    segments: &[recraft_core::Segment],
    addr: u64,
    gap_end: u64,
) -> recraft_common::Result<Option<Address>> {
    let Some(insn) = session.decoded_at(Address::new(addr))? else {
        return Ok(None);
    };
    if !looks_like_prologue(&insn) {
        return Ok(None);
    }
    let iat: HashMap<u64, (String, String)> = HashMap::new();
    let plt: HashMap<u64, (String, String)> = HashMap::new();
    let tags = ImportTags {
        iat: &iat,
        plt: &plt,
    };
    let mut instructions = 0u64;
    let output = scan_function(
        session,
        Address::new(addr),
        Some(Address::new(gap_end)),
        segments,
        &tags,
        &mut instructions,
        &AnalysisOptions::default(),
        TRIAL_INSTRUCTION_BUDGET,
    )?;
    if output.max_end <= Address::new(addr) {
        return Ok(None);
    }
    let minimum = if output.returns > 0 {
        MIN_TRIAL_INSTRUCTIONS
    } else {
        MIN_NORETURN_INSTRUCTIONS
    };
    if output.instructions < minimum {
        return Ok(None);
    }
    Ok(Some(output.max_end.min(Address::new(gap_end))))
}

/// Whether the instruction can open a function body. Deliberately narrow: a
/// random opcode inside an operand must not qualify.
pub(super) fn looks_like_prologue(insn: &DecodedInsn) -> bool {
    match insn.mnemonic.as_str() {
        "push" => is_callee_saved_push(insn),
        // Frameless function that only reserves locals (`sub esp, 0x28`).
        "sub" => {
            is_stack_pointer(operand_register_name(insn, 0))
                && insn.operands.len() > 1
                && matches!(insn.operands.get(1), Some(DecodedOperand::Immediate(_)))
        }
        // Stack realignment / VLA prologue (`lea esp, [esp-0x10]`).
        "lea" => {
            insn.operands.len() > 1
                && is_stack_pointer(operand_register_name(insn, 0))
                && is_stack_pointer(memory_base_name(insn))
        }
        // MSVC hotpatch entry (`mov edi, edi`).
        "mov" => {
            insn.operands.len() == 2
                && operand_register_name(insn, 0) == Some("edi")
                && operand_register_name(insn, 1) == Some("edi")
        }
        _ => false,
    }
}

fn operand_register_name(insn: &DecodedInsn, index: usize) -> Option<&str> {
    match insn.operands.get(index)? {
        DecodedOperand::Register { name, .. } => Some(name),
        _ => None,
    }
}

fn memory_base_name(insn: &DecodedInsn) -> Option<&str> {
    match insn
        .operands
        .iter()
        .find(|operand| matches!(operand, DecodedOperand::Memory { .. }))?
    {
        DecodedOperand::Memory { base, .. } => base.as_deref(),
        _ => None,
    }
}

fn is_callee_saved_push(insn: &DecodedInsn) -> bool {
    matches!(
        operand_register_name(insn, 0),
        Some(
            "ebp"
                | "ebx"
                | "esi"
                | "edi"
                | "rbp"
                | "rbx"
                | "rsi"
                | "rdi"
                | "r12"
                | "r13"
                | "r14"
                | "r15"
        )
    )
}

/// A tiny leaf function (`mov eax, [esp+4]; inc eax; ret`) has no prologue, but a
/// data-pointer table can still point at it. Accept only a short straight-line body that
/// decodes cleanly to a `ret`; string bytes and pointer tables either branch, hit an
/// I/O/BCD/segment opcode, or simply never reach a return within the window.
pub(super) fn looks_like_leaf(session: &mut Session, start: Address) -> bool {
    let mut address = start;
    for _ in 0..MAX_LEAF_INSTRUCTIONS {
        let Some(insn) = session.decoded_at(address).ok().flatten() else {
            return false;
        };
        if insn.flow == FlowKind::Invalid || is_data_decode_marker(&insn.mnemonic) {
            return false;
        }
        match insn.flow {
            FlowKind::Return => return true,
            FlowKind::Next => {}
            _ => return false,
        }
        let next = Address::new(address.get().saturating_add(u64::from(insn.len)));
        if next <= address {
            return false;
        }
        address = next;
    }
    false
}

/// Bounded CFG trial for a pointer-only target with a non-standard prologue. Real Delphi
/// helper bodies (for example one that starts `mov ecx,[eax-4]; test cl,7; push ebx`)
/// reach a `ret` through valid instructions; string/table bytes either hit an invalid or
/// data-marker instruction or fail to return in the small budget.
pub(super) fn looks_like_pointer_function(
    session: &mut Session,
    segments: &[recraft_core::Segment],
    start: Address,
) -> bool {
    // A delayed-import/wrapper thunk (`push eax; push edx; push ecx; push offset …; jmp
    // helper`) carries its arguments in pushes and then leaves before a `ret`. Its first
    // control-flow instruction is enough; everything else goes through the bounded walk.
    let mut address = start;
    let mut saw_push = false;
    for _ in 0..8 {
        let Some(insn) = session.decoded_at(address).ok().flatten() else {
            return false;
        };
        if insn.flow == FlowKind::Invalid || is_data_decode_marker(&insn.mnemonic) {
            return false;
        }
        if insn.mnemonic == "push" {
            saw_push = true;
        }
        match insn.flow {
            FlowKind::Next => {}
            // A push wrapper ends by jumping to the shared helper (delayed imports).
            FlowKind::UnconditionalBranch | FlowKind::Return => return saw_push,
            // A short push wrapper can also call a shared helper and return its value
            // (`push ecx; mov [esp], dl; mov eax, esp; …; call helper; pop edx; ret`).
            FlowKind::Call | FlowKind::IndirectCall if saw_push => return true,
            _ => break,
        }
        let next = Address::new(address.get().saturating_add(u64::from(insn.len)));
        if next <= address {
            return false;
        }
        address = next;
    }

    let iat: HashMap<u64, (String, String)> = HashMap::new();
    let plt: HashMap<u64, (String, String)> = HashMap::new();
    let tags = ImportTags {
        iat: &iat,
        plt: &plt,
    };
    let mut instructions = 0u64;
    let Ok(output) = scan_function(
        session,
        start,
        Some(Address::new(start.get().saturating_add(0x1000))),
        segments,
        &tags,
        &mut instructions,
        &AnalysisOptions::default(),
        256,
    ) else {
        return false;
    };
    output.instructions >= 2
        && output.instructions <= 512
        && output.returns > 0
        && output.invalid_instructions == 0
        && output.data_like_instructions == 0
        && output.max_end > start
}

/// Opcodes that practically never start ordinary compiler-emitted leaf code, but appear
/// immediately when ASCII, pointer tables or resource bytes are decoded as instructions.
pub(super) fn is_data_decode_marker(mnemonic: &str) -> bool {
    matches!(
        mnemonic,
        "in" | "out"
            | "insb"
            | "insw"
            | "insd"
            | "outsb"
            | "outsw"
            | "outsd"
            | "daa"
            | "das"
            | "aaa"
            | "aas"
            | "aam"
            | "aad"
            | "bound"
            | "arpl"
            | "popad"
            | "pushad"
            | "hlt"
            | "int"
            | "into"
            | "iretd"
            | "retf"
            | "cli"
            | "sti"
    )
}

fn is_stack_pointer(register: Option<&str>) -> bool {
    matches!(register, Some("esp" | "rsp"))
}

/// Compiler padding between functions: no-op alignment and `int3` fill. MSVC/GCC
/// align with multi-byte nops that iced decodes as instructions rather than
/// `nop` (`lea esi, [esi]`, `xchg ax, ax`), so those count too.
pub(super) fn is_padding(insn: &DecodedInsn) -> bool {
    match insn.mnemonic.as_str() {
        "nop" | "int3" => true,
        "xchg" => matches!(
            (insn.operands.first(), insn.operands.get(1)),
            (
                Some(DecodedOperand::Register { name: first, .. }),
                Some(DecodedOperand::Register { name: second, .. })
            ) if first == second
        ),
        "lea" => {
            let [
                DecodedOperand::Register {
                    name: destination, ..
                },
                DecodedOperand::Memory {
                    base: Some(base),
                    index: None,
                    disp: 0,
                    ..
                },
            ] = insn.operands.as_slice()
            else {
                return false;
            };
            destination == base
        }
        _ => false,
    }
}
