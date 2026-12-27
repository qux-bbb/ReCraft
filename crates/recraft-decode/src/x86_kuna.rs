// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! x86/x86-64 adapter: Kuna SLEIGH structured decode → neutral instruction.
//!
//! This is the production x86 backend. Both the 32-bit and 64-bit `.sla` files are
//! compiled from the vendored Ghidra specifications (see `vendor/kuna/README.md`).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use kuna_base::address::Address as SleighAddress;
use kuna_base::error::KunaResult;
use kuna_base::space::AddrSpace;
use kuna_num::opcodes::OpCode;
use kuna_num::pcoderaw::VarnodeData;
use kuna_sleigh::globalcontext::ContextInternal;
use kuna_sleigh::kuna_operandpieces::{PieceKind, StructuredAssembly};
use kuna_sleigh::loadimage::LoadImage;
use kuna_sleigh::sleigh::Sleigh;
use kuna_sleigh::translate::{PcodeEmit, Translate};
use recraft_common::Address;

use crate::{DecodedInsn, DecodedOperand, FlowKind, Mode};

/// x86 instructions are at most 15 bytes.
const MAX_X86_INSN_LEN: usize = 15;

const X86_64_SLA: &[u8] =
    include_bytes!("../../../vendor/kuna/specs/Ghidra/Processors/x86/data/languages/x86-64.sla");
const X86_32_SLA: &[u8] =
    include_bytes!("../../../vendor/kuna/specs/Ghidra/Processors/x86/data/languages/x86.sla");

struct DecodeImage {
    base: Rc<Cell<u64>>,
    bytes: Rc<RefCell<[u8; MAX_X86_INSN_LEN]>>,
}

impl LoadImage for DecodeImage {
    fn get_file_name(&self) -> &str {
        "recraft-x86-64-kuna"
    }

    fn get_arch_type(&self) -> Vec<u8> {
        Vec::new()
    }

    fn adjust_vma(&mut self, _adjust: i64) {}

    fn load_fill(&mut self, out: &mut [u8], addr: &SleighAddress) -> KunaResult<()> {
        let offset = addr.get_offset().wrapping_sub(self.base.get()) as usize;
        let bytes = self.bytes.borrow();
        for (index, byte) in out.iter_mut().enumerate() {
            *byte = bytes.get(offset + index).copied().unwrap_or(0);
        }
        Ok(())
    }
}

/// Register read/write effects derived from Kuna p-code.
#[derive(Clone, Default)]
struct PcodeEffects {
    reads: BTreeSet<String>,
    writes: BTreeSet<String>,
}

/// Cache key for p-code register effects.
///
/// Displacements, immediates and branch targets do not change which registers p-code
/// reads or writes, so they are normalized to shapes. Mode, mnemonic, segment override
/// and REP/LOCK kinds are kept because they can change the effect set.
#[derive(Clone, PartialEq, Eq, Hash)]
struct PcodeEffectKey {
    mode: Mode,
    mnemonic: String,
    /// Leading legacy/REX/VEX/EVEX prefix bytes. This captures address-size and
    /// operand-size overrides that can change implicit registers even when the printed
    /// operands (for example on string instructions) are empty.
    prefix: Vec<u8>,
    rep: u8,
    lock: bool,
    segment: Option<String>,
    operands: Vec<PcodeOperandShape>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum PcodeOperandShape {
    Register {
        name: String,
        size: u8,
    },
    Immediate,
    Memory {
        base: Option<String>,
        index: Option<String>,
        scale: u8,
        size: u8,
    },
    NearBranch,
    Shift {
        kind: String,
        amount: u8,
    },
    Condition(u8),
    Raw(String),
}

impl PcodeEffectKey {
    fn new(
        mode: Mode,
        insn: &DecodedInsn,
        rep: u8,
        lock: bool,
        segment: Option<&str>,
        bytes: &[u8],
    ) -> Self {
        let operands = insn
            .operands
            .iter()
            .map(|operand| match operand {
                DecodedOperand::Register { name, size } => PcodeOperandShape::Register {
                    name: name.clone(),
                    size: *size,
                },
                DecodedOperand::Immediate(_) => PcodeOperandShape::Immediate,
                DecodedOperand::Memory {
                    base,
                    index,
                    scale,
                    size,
                    ..
                } => PcodeOperandShape::Memory {
                    base: base.clone(),
                    index: index.clone(),
                    scale: *scale,
                    size: *size,
                },
                DecodedOperand::NearBranch(_) => PcodeOperandShape::NearBranch,
                DecodedOperand::Shift { kind, amount } => PcodeOperandShape::Shift {
                    kind: kind.as_str().to_owned(),
                    amount: *amount,
                },
                DecodedOperand::Condition(code) => PcodeOperandShape::Condition(*code),
                DecodedOperand::Raw(text) => PcodeOperandShape::Raw(text.clone()),
            })
            .collect();
        Self {
            mode,
            mnemonic: insn.mnemonic.clone(),
            prefix: pcode_prefix_signature(bytes, mode),
            rep,
            lock,
            segment: segment.map(str::to_owned),
            operands,
        }
    }
}

const PCODE_EFFECT_CACHE_LIMIT: usize = 16_384;

thread_local! {
    static PCODE_EFFECT_CACHE: RefCell<HashMap<PcodeEffectKey, PcodeEffects>> =
        RefCell::new(HashMap::new());
}

#[cfg(test)]
fn clear_pcode_effect_cache() {
    PCODE_EFFECT_CACHE.with(|cache| cache.borrow_mut().clear());
}

fn rep_prefix_kind(raw_mnemonic: &str) -> u8 {
    if raw_mnemonic.ends_with(".repne") {
        3
    } else if raw_mnemonic.ends_with(".repe") {
        2
    } else if raw_mnemonic.ends_with(".rep") {
        1
    } else {
        0
    }
}

fn pcode_prefix_signature(bytes: &[u8], mode: Mode) -> Vec<u8> {
    let mut signature = Vec::new();
    let mut index = 0usize;
    while let Some(&byte) = bytes.get(index) {
        let legacy = matches!(
            byte,
            0x26 | 0x2e | 0x36 | 0x3e | 0x64 | 0x65 | 0x66 | 0x67 | 0xf0 | 0xf2 | 0xf3
        );
        let rex = mode == Mode::X64 && (0x40..=0x4f).contains(&byte);
        if !legacy && !rex {
            break;
        }
        signature.push(byte);
        index += 1;
    }
    if mode == Mode::X64 {
        let vex_len = match bytes.get(index) {
            Some(0xc5) => Some(2),
            Some(0xc4) => Some(3),
            Some(0x62) => Some(4),
            _ => None,
        };
        if let Some(length) = vex_len
            && let Some(prefix) = bytes.get(index..index + length)
        {
            signature.extend_from_slice(prefix);
        }
    }
    signature
}

/// Collects the register varnodes touched by one instruction's p-code.
///
/// The neutral model reports general registers and FS/GS segment registers, matching
/// what the old iced-backed `InstructionInfoFactory` path exposed. Flag registers,
/// instruction pointers, Kuna's internal segment-base registers and the p-code temporary
/// space are filtered; p-code's explicit 32-bit zero-extensions are folded back into
/// their parent GPR writes.
struct PcodeEffectEmitter<'a> {
    sleigh: &'a Sleigh,
    mode: Mode,
    effects: PcodeEffects,
    /// Register varnodes already written by an earlier p-code op in this instruction.
    written_raw: BTreeSet<String>,
}

impl<'a> PcodeEffectEmitter<'a> {
    fn new(sleigh: &'a Sleigh, mode: Mode) -> Self {
        Self {
            sleigh,
            mode,
            effects: PcodeEffects::default(),
            written_raw: BTreeSet::new(),
        }
    }

    fn finish(self) -> PcodeEffects {
        self.effects
    }

    fn note(&mut self, varnode: &VarnodeData, write: bool) {
        let Some(space) = varnode.space.as_ref() else {
            return;
        };
        if space.get_name() != "register" {
            return;
        }
        let raw = self
            .sleigh
            .base()
            .get_register_name(space, varnode.offset, varnode.size as i32);
        if raw.is_empty() {
            return;
        }
        let raw_name = String::from_utf8_lossy(&raw).to_ascii_lowercase();
        if is_ignored_pcode_register(&raw_name) {
            return;
        }
        if !write && self.written_raw.contains(&raw_name) {
            // The p-code sequence wrote this exact varnode earlier in the same
            // instruction; this read is an internal dependency (for example the
            // EAX input of the ZEXT that writes RAX after `mov eax, ebx`).
            return;
        }
        let mut name = raw_name.clone();
        if let Some(segment) = raw_name.strip_suffix("_offset") {
            name = segment.to_owned();
        } else if let Some((base, _)) = raw_name.split_once('_')
            && ["xmm", "ymm", "zmm"]
                .iter()
                .any(|prefix| base.starts_with(prefix))
        {
            // SLEIGH models vector registers as per-lane subregisters in p-code.
            // The neutral model names the architectural vector register as a whole.
            name = base.to_owned();
        }
        if write {
            if self.mode == Mode::X64 && varnode.size == 4 && is_x86_register_name(&name) {
                name = parent_register(&name);
            }
            self.written_raw.insert(raw_name);
            self.effects.writes.insert(name);
        } else {
            self.effects.reads.insert(name);
        }
    }
}

impl PcodeEmit for PcodeEffectEmitter<'_> {
    fn dump(
        &mut self,
        _addr: &SleighAddress,
        _opcode: OpCode,
        outvar: Option<&VarnodeData>,
        vars: &[VarnodeData],
    ) {
        for varnode in vars {
            self.note(varnode, false);
        }
        if let Some(outvar) = outvar {
            self.note(outvar, true);
        }
    }
}

fn is_ignored_pcode_register(name: &str) -> bool {
    matches!(
        name,
        "cf" | "f1"
            | "pf"
            | "f3"
            | "af"
            | "f5"
            | "zf"
            | "sf"
            | "tf"
            | "if"
            | "df"
            | "of"
            | "iopl"
            | "nt"
            | "f15"
            | "rf"
            | "vm"
            | "ac"
            | "vif"
            | "vip"
            | "id"
            | "rflags"
            | "eflags"
            | "flags"
            | "rip"
            | "eip"
            | "ip"
    )
}

struct X86Engine {
    sleigh: Sleigh,
    space: Rc<AddrSpace>,
    base: Rc<Cell<u64>>,
    bytes: Rc<RefCell<[u8; MAX_X86_INSN_LEN]>>,
}

impl X86Engine {
    fn new_x86_64() -> Option<Self> {
        Self::new(
            X86_64_SLA,
            &[
                ("addrsize", 2),
                ("opsize", 1),
                ("rexprefix", 0),
                ("longMode", 1),
            ],
        )
    }

    fn new_x86_32() -> Option<Self> {
        // Ghidra's x86.pspec context defaults for 32-bit protected mode.
        Self::new(X86_32_SLA, &[("addrsize", 1), ("opsize", 1)])
    }

    fn new(sla: &'static [u8], context_defaults: &[(&str, u32)]) -> Option<Self> {
        let base = Rc::new(Cell::new(0));
        let bytes = Rc::new(RefCell::new([0u8; MAX_X86_INSN_LEN]));
        let image = DecodeImage {
            base: Rc::clone(&base),
            bytes: Rc::clone(&bytes),
        };
        let mut sleigh = Sleigh::new(Box::new(image), Box::new(ContextInternal::new()));
        sleigh.initialize_from_sla(sla).ok()?;
        for (name, value) in context_defaults {
            sleigh.set_context_default(name, *value);
        }
        let space = Rc::clone(sleigh.base().manager().get_default_code_space()?);
        Some(Self {
            sleigh,
            space,
            base,
            bytes,
        })
    }

    fn decode(&mut self, bytes: [u8; MAX_X86_INSN_LEN], addr: u64) -> Option<StructuredAssembly> {
        self.base.set(addr);
        *self.bytes.borrow_mut() = bytes;
        let address = SleighAddress::new(Rc::clone(&self.space), addr);
        self.sleigh.print_assembly_structured(&address).ok()
    }

    fn pcode_effects(
        &self,
        bytes: [u8; MAX_X86_INSN_LEN],
        addr: u64,
        mode: Mode,
        expected_length: i32,
    ) -> Option<PcodeEffects> {
        self.base.set(addr);
        *self.bytes.borrow_mut() = bytes;
        let address = SleighAddress::new(Rc::clone(&self.space), addr);
        // `one_instruction` commits context transitions. The disassembly cache is keyed
        // by address, so keep this decorator side-effect-free for later arbitrary decodes.
        let snapshot = self.sleigh.kuna_context_snapshot();
        let (pcode_result, pcode) = {
            let mut emitter = PcodeEffectEmitter::new(&self.sleigh, mode);
            let result = self.sleigh.one_instruction(&mut emitter, &address);
            (result, emitter.finish())
        };
        self.sleigh.kuna_restore_context(&snapshot);
        pcode_result
            .ok()
            .filter(|length| *length > 0 && *length == expected_length)
            .map(|_| pcode)
    }
}

thread_local! {
    static X86_64: RefCell<Option<X86Engine>> = const { RefCell::new(None) };
    static X86_32: RefCell<Option<X86Engine>> = const { RefCell::new(None) };
}

fn decode_assembly(bytes: &[u8], addr: Address, mode: Mode) -> Option<StructuredAssembly> {
    if bytes.is_empty() {
        return None;
    }
    let mut image = [0u8; MAX_X86_INSN_LEN];
    let available = bytes.len().min(MAX_X86_INSN_LEN);
    image[..available].copy_from_slice(&bytes[..available]);
    let assembly = match mode {
        Mode::X64 => X86_64.with(|slot| decode_with_slot(slot, X86Engine::new_x86_64, image, addr)),
        Mode::X86 => X86_32.with(|slot| decode_with_slot(slot, X86Engine::new_x86_32, image, addr)),
    }?;
    let length = usize::try_from(assembly.length).ok()?;
    if length == 0 || length > available {
        return None;
    }
    Some(assembly)
}

fn decode_with_slot(
    slot: &RefCell<Option<X86Engine>>,
    init: fn() -> Option<X86Engine>,
    image: [u8; MAX_X86_INSN_LEN],
    addr: Address,
) -> Option<StructuredAssembly> {
    let mut slot = slot.borrow_mut();
    if slot.is_none() {
        *slot = init();
    }
    slot.as_mut()?.decode(image, addr.get())
}

fn decode_pcode_effects_uncached(
    bytes: &[u8],
    addr: Address,
    mode: Mode,
    expected_length: i32,
) -> Option<PcodeEffects> {
    if bytes.is_empty() {
        return None;
    }
    let mut image = [0u8; MAX_X86_INSN_LEN];
    let available = bytes.len().min(MAX_X86_INSN_LEN);
    image[..available].copy_from_slice(&bytes[..available]);
    match mode {
        Mode::X64 => X86_64.with(|slot| {
            pcode_with_slot(
                slot,
                X86Engine::new_x86_64,
                image,
                addr,
                mode,
                expected_length,
            )
        }),
        Mode::X86 => X86_32.with(|slot| {
            pcode_with_slot(
                slot,
                X86Engine::new_x86_32,
                image,
                addr,
                mode,
                expected_length,
            )
        }),
    }
}

fn pcode_with_slot(
    slot: &RefCell<Option<X86Engine>>,
    init: fn() -> Option<X86Engine>,
    image: [u8; MAX_X86_INSN_LEN],
    addr: Address,
    mode: Mode,
    expected_length: i32,
) -> Option<PcodeEffects> {
    let mut slot = slot.borrow_mut();
    if slot.is_none() {
        *slot = init();
    }
    slot.as_ref()?
        .pcode_effects(image, addr.get(), mode, expected_length)
}

fn cached_pcode_effects(
    key: &PcodeEffectKey,
    compute: impl FnOnce() -> Option<PcodeEffects>,
) -> Option<PcodeEffects> {
    if let Some(effects) = PCODE_EFFECT_CACHE.with(|cache| cache.borrow().get(key).cloned()) {
        return Some(effects);
    }
    let effects = compute()?;
    PCODE_EFFECT_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= PCODE_EFFECT_CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(key.clone(), effects.clone());
    });
    Some(effects)
}

/// One Kuna-decoded x86 instruction, including Kuna's own display text.
#[derive(Clone)]
pub struct X86KunaInsn {
    pub decoded: DecodedInsn,
    pub mode: Mode,
    /// Kuna's mnemonic, lower-cased for ReCraft's listing.
    pub display_mnemonic: String,
    /// Kuna's operand text, lower-cased for ReCraft's listing.
    pub display_body: String,
    /// x86 segment override printed by Kuna (`es`, `cs`, `ss`, `ds`, `fs`, `gs`).
    pub segment_prefix: Option<String>,
    /// Kuna spells REP/REPE/REPNE as a `.rep`/`.repe`/`.repne` mnemonic suffix.
    pub has_rep_prefix: bool,
    /// Kuna spells a LOCK prefix as a `.lock` mnemonic suffix.
    pub has_lock_prefix: bool,
    /// The raw encoded bytes (the first `decoded.len` entries are valid).
    pub raw: [u8; MAX_X86_INSN_LEN],
}

/// Decode one x86/x86-64 instruction with Kuna and keep Kuna's original display text.
///
/// Used by the x86 neutral decoder and listing formatter.
/// Returns `None` when SLEIGH cannot initialize or the decoded length exceeds the
/// supplied bytes.
pub fn decode_x86_full(bytes: &[u8], addr: Address, mode: Mode) -> Option<X86KunaInsn> {
    let assembly = decode_assembly(bytes, addr, mode)?;
    let raw_mnemonic = assembly.mnemonic.to_ascii_lowercase();
    let display_body = assembly.body.to_ascii_lowercase();
    let has_rep_prefix = [".rep", ".repe", ".repne"]
        .iter()
        .any(|suffix| raw_mnemonic.ends_with(suffix));
    let has_lock_prefix = raw_mnemonic.ends_with(".lock");
    let segment_prefix = [
        ("es:", "es"),
        ("cs:", "cs"),
        ("ss:", "ss"),
        ("ds:", "ds"),
        ("fs:", "fs"),
        ("gs:", "gs"),
    ]
    .into_iter()
    .find_map(|(needle, register)| display_body.contains(needle).then_some(register))
    .map(str::to_owned);
    let mut raw = [0u8; MAX_X86_INSN_LEN];
    let available = bytes.len().min(MAX_X86_INSN_LEN);
    raw[..available].copy_from_slice(&bytes[..available]);

    // Parse the structured operands first: their shape (together with the prefix and
    // mode) is all p-code register effects depend on. Reusing an effect entry avoids the
    // second SLEIGH translation for repeated instruction shapes.
    let empty_effects = PcodeEffects::default();
    let mut decoded = decode_structured(&assembly, Some(&empty_effects), addr);
    let key = PcodeEffectKey::new(
        mode,
        &decoded,
        rep_prefix_kind(&raw_mnemonic),
        has_lock_prefix,
        segment_prefix.as_deref(),
        bytes,
    );
    let pcode = cached_pcode_effects(&key, || {
        decode_pcode_effects_uncached(bytes, addr, mode, i32::from(decoded.len))
    });
    if let Some(pcode) = pcode {
        apply_pcode_effects(&mut decoded, &pcode);
    } else {
        let (reads, writes) = fallback_effects(&raw_mnemonic, &decoded.operands);
        decoded.reads = reads;
        decoded.writes = writes;
    }

    Some(X86KunaInsn {
        decoded,
        mode,
        display_mnemonic: raw_mnemonic,
        display_body,
        segment_prefix,
        has_rep_prefix,
        has_lock_prefix,
        raw,
    })
}

/// Decode one x86-64 instruction with Kuna, keeping its display text.
pub fn decode_x86_64_full(bytes: &[u8], addr: Address) -> Option<X86KunaInsn> {
    decode_x86_full(bytes, addr, Mode::X64)
}

/// Decode one x86/x86-64 instruction into the neutral model using Kuna SLEIGH.
pub fn decode_x86(bytes: &[u8], addr: Address, mode: Mode) -> Option<DecodedInsn> {
    decode_x86_full(bytes, addr, mode).map(|insn| insn.decoded)
}

/// Decode one x86-64 instruction into the neutral model using Kuna SLEIGH.
pub fn decode_x86_64(bytes: &[u8], addr: Address) -> Option<DecodedInsn> {
    decode_x86_full(bytes, addr, Mode::X64).map(|insn| insn.decoded)
}

struct OperandGroup {
    text: String,
    first_span: usize,
    address: Option<u64>,
    register: Option<(String, u8)>,
    constant: Option<i64>,
}

/// SLEIGH gives each operand a root-operand number. Group the typed pieces by it,
/// then restore print order from their body spans. Punctuation (`operand: None`)
/// is not part of any group.
fn operand_groups(assembly: &StructuredAssembly) -> Vec<OperandGroup> {
    let mut groups: BTreeMap<u32, OperandGroup> = BTreeMap::new();
    for piece in &assembly.pieces {
        let Some(index) = piece.operand else {
            continue;
        };
        let group = groups.entry(index).or_insert_with(|| OperandGroup {
            text: String::new(),
            first_span: piece.span.start,
            address: None,
            register: None,
            constant: None,
        });
        group.first_span = group.first_span.min(piece.span.start);
        group.text.push_str(assembly.text(piece));
        match &piece.kind {
            PieceKind::Address { offset, .. } => group.address = Some(*offset),
            PieceKind::Register { name, size, .. } => {
                group.register = Some((name.to_ascii_lowercase(), *size as u8));
            }
            PieceKind::Constant { value, .. } => group.constant = Some(*value),
            _ => {}
        }
    }
    let mut groups: Vec<OperandGroup> = groups.into_values().collect();
    groups.sort_by_key(|group| group.first_span);
    groups
}

fn apply_pcode_effects(insn: &mut DecodedInsn, pcode: &PcodeEffects) {
    if insn.mnemonic == "nop" {
        insn.reads.clear();
        insn.writes.clear();
        return;
    }
    let mut reads = pcode.reads.clone();
    remove_zero_idiom_reads(&insn.mnemonic, &insn.operands, &mut reads);
    insn.reads = reads.into_iter().collect();
    insn.writes = pcode.writes.iter().cloned().collect();
}

fn decode_structured(
    assembly: &StructuredAssembly,
    pcode: Option<&PcodeEffects>,
    addr: Address,
) -> DecodedInsn {
    let raw_mnemonic = assembly.mnemonic.to_ascii_lowercase();
    let groups = operand_groups(assembly);
    let mut operands: Vec<DecodedOperand> = groups.iter().map(parse_operand).collect();
    infer_missing_memory_size(&raw_mnemonic, &mut operands);
    let flow = classify_flow(&raw_mnemonic, &operands);
    let branch_target = if matches!(
        flow,
        FlowKind::ConditionalBranch
            | FlowKind::UnconditionalBranch
            | FlowKind::Call
            | FlowKind::IndirectCall
            | FlowKind::IndirectBranch
    ) {
        operands.iter().find_map(|operand| match operand {
            DecodedOperand::NearBranch(target) => Some(*target),
            _ => None,
        })
    } else {
        None
    };
    let mnemonic = canonical_mnemonic(&raw_mnemonic);
    let (reads, writes) = if mnemonic == "nop" {
        (Vec::new(), Vec::new())
    } else if let Some(pcode) = pcode {
        let mut reads = pcode.reads.clone();
        remove_zero_idiom_reads(&mnemonic, &operands, &mut reads);
        (
            reads.into_iter().collect(),
            pcode.writes.iter().cloned().collect(),
        )
    } else {
        // p-code translation should cover every valid instruction; keep the old
        // operand-shaped fallback only for the rare decoder/translator disagreement.
        fallback_effects(&raw_mnemonic, &operands)
    };
    DecodedInsn {
        addr,
        len: assembly.length as u8,
        mnemonic,
        flow,
        branch_target,
        operands,
        reads,
        writes,
    }
}

/// Some x86 SLEIGH constructors (for example `bts [rcx], eax`) print no size keyword
/// for a memory destination, even though iced records the memory width. When there is
/// exactly one unsized memory operand and a sized register operand, the register width
/// is the memory width for these register/memory forms. `lea` is excluded because its
/// effective address has no memory access width.
fn infer_missing_memory_size(mnemonic: &str, operands: &mut [DecodedOperand]) {
    if mnemonic == "lea" {
        return;
    }
    let unsized_memories = operands
        .iter()
        .filter(|operand| matches!(operand, DecodedOperand::Memory { size: 0, .. }))
        .count();
    if unsized_memories != 1 {
        return;
    }
    let Some(size) = operands.iter().find_map(|operand| match operand {
        DecodedOperand::Register { size, .. } if matches!(*size, 1 | 2 | 4 | 8 | 16) => Some(*size),
        _ => None,
    }) else {
        return;
    };
    for operand in operands {
        if let DecodedOperand::Memory {
            size: memory_size, ..
        } = operand
            && *memory_size == 0
        {
            *memory_size = size;
        }
    }
}

fn parse_operand(group: &OperandGroup) -> DecodedOperand {
    let text = group.text.trim();
    if text.contains('[') {
        return parse_memory(text, group.address.is_some());
    }
    if let Some(address) = group.address {
        return DecodedOperand::NearBranch(Address::new(address));
    }
    if let Some((name, size)) = &group.register
        && group.constant.is_none()
        && !name.is_empty()
        && text
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    {
        // Register names are printed upper-case by SLEIGH; the neutral model uses
        // iced's lower-case spelling.
        return DecodedOperand::Register {
            name: normalize_register_name(text),
            size: *size,
        };
    }
    if let Some(value) = group.constant {
        return DecodedOperand::Immediate(value);
    }
    DecodedOperand::Raw(text.to_owned())
}

fn parse_memory(text: &str, has_address_piece: bool) -> DecodedOperand {
    let lower = text.to_ascii_lowercase();
    let size = if lower.contains("zmmword") {
        64
    } else if lower.contains("ymmword") {
        32
    } else if lower.contains("xmmword") || lower.contains("oword") {
        16
    } else if lower.contains("tbyte") {
        10
    } else if lower.contains("fword") {
        6
    } else if lower.contains("qword") {
        8
    } else if lower.contains("dword") {
        4
    } else if lower.contains("word") {
        2
    } else if lower.contains("byte") {
        1
    } else {
        0
    };
    let inside = text
        .split_once('[')
        .and_then(|(_, rest)| rest.rsplit_once(']'))
        .map(|(inside, _)| inside)
        .unwrap_or("");
    let mut base = None;
    let mut index = None;
    let mut scale = 1u8;
    let mut disp = 0i64;
    let mut sign = 1i64;
    let mut term = String::new();
    let mut terms = Vec::new();
    for ch in inside.chars() {
        if ch == '+' || ch == '-' {
            if !term.trim().is_empty() {
                terms.push((sign, term.trim().to_owned()));
                term.clear();
            }
            sign = if ch == '-' { -1 } else { 1 };
        } else {
            term.push(ch);
        }
    }
    if !term.trim().is_empty() {
        terms.push((sign, term.trim().to_owned()));
    }
    if terms.is_empty() {
        return DecodedOperand::Raw(text.to_owned());
    }
    for (term_sign, term) in terms {
        if let Some((register, amount)) = term.split_once('*') {
            let Some(amount) = parse_integer(amount.trim()) else {
                return DecodedOperand::Raw(text.to_owned());
            };
            index = Some(register.trim().to_ascii_lowercase());
            scale = u8::try_from(amount)
                .ok()
                .filter(|value| *value > 0)
                .unwrap_or(1);
        } else if let Some(value) = parse_integer(&term) {
            disp = disp.wrapping_add(term_sign.wrapping_mul(value));
        } else {
            let register = term.to_ascii_lowercase();
            if !is_x86_register_name(&register) {
                return DecodedOperand::Raw(text.to_owned());
            }
            if base.is_none() {
                base = Some(register);
            } else if index.is_none() {
                index = Some(register);
                scale = 1;
            } else {
                return DecodedOperand::Raw(text.to_owned());
            }
        }
    }
    if base.is_none() && has_address_piece {
        // Ghidra's x86-64 printer folds a RIP-relative base into the absolute
        // displacement. iced's neutral memory operand keeps `base: Some("rip")`
        // with that same displacement; restore the base so the shapes agree.
        base = Some("rip".to_owned());
    }
    DecodedOperand::Memory {
        base,
        index,
        scale,
        disp,
        size,
        writeback: false,
    }
}

fn parse_integer(text: &str) -> Option<i64> {
    let text = text.trim().trim_start_matches('#');
    if let Some(rest) = text.strip_prefix("-0x") {
        return i64::try_from(u64::from_str_radix(rest, 16).ok()?)
            .ok()
            .and_then(i64::checked_neg);
    }
    if let Some(rest) = text.strip_prefix("0x") {
        return u64::from_str_radix(rest, 16).ok().map(|value| value as i64);
    }
    if let Some(rest) = text.strip_prefix('-') {
        return rest.parse::<i64>().ok().and_then(i64::checked_neg);
    }
    text.parse::<i64>().ok()
}

fn normalize_register_name(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    // Kuna/Ghidra prints the low byte of r8-r15 as `r8b`; iced uses `r8l`.
    if let Some(rest) = name.strip_prefix('r')
        && let Some(number) = rest.strip_suffix('b')
        && matches!(number.parse::<u8>(), Ok(8..=15))
    {
        return format!("r{number}l");
    }
    name
}

fn is_x86_register_name(name: &str) -> bool {
    const NAMED: &[&str] = &[
        "rax", "eax", "ax", "al", "ah", "rbx", "ebx", "bx", "bl", "bh", "rcx", "ecx", "cx", "cl",
        "ch", "rdx", "edx", "dx", "dl", "dh", "rsi", "esi", "si", "sil", "rdi", "edi", "di", "dil",
        "rbp", "ebp", "bp", "bpl", "rsp", "esp", "sp", "spl", "rip", "eip", "ip",
    ];
    if NAMED.contains(&name) {
        return true;
    }
    let rest = name.strip_prefix('r').unwrap_or("");
    if let Some(first) = rest.chars().next()
        && first.is_ascii_digit()
    {
        let number = rest.trim_end_matches(['d', 'w', 'b', 'l']);
        if matches!(number.parse::<u8>(), Ok(8..=15)) {
            return true;
        }
    }
    for prefix in ["xmm", "ymm", "zmm"] {
        if let Some(number) = name.strip_prefix(prefix)
            && number.parse::<u8>().is_ok_and(|n| n < 32)
        {
            return true;
        }
    }
    matches!(name, "xmm" | "ymm" | "zmm")
}

fn canonical_mnemonic(mnemonic: &str) -> String {
    // Ghidra prints LOCK/REP prefixes as part of the mnemonic (`CMPXCHG.LOCK`,
    // `STOSQ.REP`); iced keeps the mnemonic and reports prefixes separately.
    let mut mnemonic = mnemonic;
    for suffix in [".lock", ".rep", ".repe", ".repne"] {
        if let Some(stripped) = mnemonic.strip_suffix(suffix) {
            mnemonic = stripped;
        }
    }
    if mnemonic == "sal" {
        return "shl".to_owned();
    }
    if mnemonic == "retn" {
        return "ret".to_owned();
    }
    let (prefix, condition) = if let Some(condition) = mnemonic.strip_prefix("cmov") {
        ("cmov", condition)
    } else if let Some(condition) = mnemonic.strip_prefix("set") {
        ("set", condition)
    } else if let Some(condition) = mnemonic.strip_prefix('j') {
        ("j", condition)
    } else {
        ("", "")
    };
    if !prefix.is_empty()
        && let Some(condition) = canonical_condition(condition)
    {
        return format!("{prefix}{condition}");
    }
    mnemonic.to_owned()
}

fn canonical_condition(condition: &str) -> Option<&'static str> {
    Some(match condition {
        "e" | "z" => "e",
        "ne" | "nz" => "ne",
        "b" | "c" | "nae" => "b",
        "ae" | "nb" | "nc" => "ae",
        "be" | "na" => "be",
        "a" | "nbe" => "a",
        "l" | "nge" => "l",
        "ge" | "nl" => "ge",
        "le" | "ng" => "le",
        "g" | "nle" => "g",
        "s" => "s",
        "ns" => "ns",
        "o" => "o",
        "no" => "no",
        "p" | "pe" => "p",
        "np" | "po" => "np",
        _ => return None,
    })
}

fn classify_flow(mnemonic: &str, operands: &[DecodedOperand]) -> FlowKind {
    let direct = operands
        .iter()
        .any(|operand| matches!(operand, DecodedOperand::NearBranch(_)));
    if mnemonic.starts_with("ret") || mnemonic.starts_with("iret") {
        FlowKind::Return
    } else if mnemonic.starts_with("call") {
        if direct {
            FlowKind::Call
        } else {
            FlowKind::IndirectCall
        }
    } else if mnemonic == "jmp" {
        if direct {
            FlowKind::UnconditionalBranch
        } else {
            FlowKind::IndirectBranch
        }
    } else if mnemonic.starts_with('j') || mnemonic.starts_with("loop") {
        FlowKind::ConditionalBranch
    } else if mnemonic.starts_with("int")
        || matches!(mnemonic, "syscall" | "sysenter" | "sysexit" | "sysret")
    {
        FlowKind::Interrupt
    } else if matches!(mnemonic, "ud2" | "hlt") {
        FlowKind::Trap
    } else {
        FlowKind::Next
    }
}

fn parent_register(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    let parent = match name.as_str() {
        "eax" | "ax" | "al" | "ah" => "rax",
        "ebx" | "bx" | "bl" | "bh" => "rbx",
        "ecx" | "cx" | "cl" | "ch" => "rcx",
        "edx" | "dx" | "dl" | "dh" => "rdx",
        "esi" | "si" | "sil" => "rsi",
        "edi" | "di" | "dil" => "rdi",
        "ebp" | "bp" | "bpl" => "rbp",
        "esp" | "sp" | "spl" => "rsp",
        "eip" | "ip" => "rip",
        other => other,
    };
    if parent == name
        && let Some(rest) = name.strip_prefix('r')
        && rest.ends_with(['d', 'w', 'b', 'l'])
        && matches!(
            rest.trim_end_matches(['d', 'w', 'b', 'l']).parse::<u8>(),
            Ok(8..=15)
        )
    {
        return format!("r{}", rest.trim_end_matches(['d', 'w', 'b', 'l']));
    }
    parent.to_owned()
}

fn written_register_name(name: &str, size: u8) -> String {
    let name = name.to_ascii_lowercase();
    if size == 4 && is_x86_register_name(&name) {
        // 32-bit GPR writes zero-extend the full register; iced's used-register
        // info reports the parent (`movzx eax,al` writes `rax`). 8/16-bit writes
        // remain the exact sub-register (iced reports `al`/`ch`).
        parent_register(&name)
    } else {
        name
    }
}

fn register_32(name: &str) -> String {
    let parent = parent_register(name);
    match parent.as_str() {
        "rax" => "eax",
        "rbx" => "ebx",
        "rcx" => "ecx",
        "rdx" => "edx",
        "rsi" => "esi",
        "rdi" => "edi",
        "rbp" => "ebp",
        "rsp" => "esp",
        "rip" => "eip",
        "r8" => "r8d",
        "r9" => "r9d",
        "r10" => "r10d",
        "r11" => "r11d",
        "r12" => "r12d",
        "r13" => "r13d",
        "r14" => "r14d",
        "r15" => "r15d",
        other => other,
    }
    .to_owned()
}

/// Remove the architecturally special zero-idiom read that p-code still models explicitly
/// (`xor eax, eax` writes a constant zero without depending on the old value).
fn remove_zero_idiom_reads(
    mnemonic: &str,
    operands: &[DecodedOperand],
    reads: &mut BTreeSet<String>,
) {
    if !matches!(
        mnemonic,
        "xor"
            | "sub"
            | "pxor"
            | "xorps"
            | "xorpd"
            | "vxorps"
            | "vxorpd"
            | "vpxor"
            | "vpxord"
            | "vpxorq"
    ) {
        return;
    }
    let (
        Some(DecodedOperand::Register { name: first, .. }),
        Some(DecodedOperand::Register { name: second, .. }),
    ) = (operands.first(), operands.get(1))
    else {
        return;
    };
    if first.eq_ignore_ascii_case(second) {
        reads.remove(&first.to_ascii_lowercase());
    }
}

/// Operand-shaped effect extraction retained only for the rare case where Kuna's
/// disassembler accepts an instruction but its p-code translator rejects it.
fn fallback_effects(mnemonic: &str, operands: &[DecodedOperand]) -> (Vec<String>, Vec<String>) {
    let mut reads = BTreeSet::new();
    let mut writes = BTreeSet::new();
    if mnemonic == "nop" {
        return (Vec::new(), Vec::new());
    }
    let is_cmp_or_test = matches!(mnemonic, "cmp" | "test");
    let is_push = mnemonic == "push";
    let is_pop = mnemonic == "pop";
    let is_call = mnemonic.starts_with("call");
    let is_jmp = mnemonic == "jmp";
    let is_return = mnemonic.starts_with("ret") || mnemonic.starts_with("iret");
    let is_leave = mnemonic == "leave";
    let is_implicit_destination =
        matches!(mnemonic, "mul" | "div" | "idiv") || (mnemonic == "imul" && operands.len() == 1);
    let is_move_like = matches!(
        mnemonic,
        "mov"
            | "movzx"
            | "movsx"
            | "movsxd"
            | "lea"
            | "movbe"
            | "movnti"
            | "movd"
            | "movq"
            | "movdqa"
            | "movdqu"
            | "movaps"
            | "movups"
            | "movapd"
            | "movupd"
            | "movss"
            | "movsd"
    ) || is_pop
        || mnemonic.starts_with("set")
        || mnemonic.starts_with("cvt");
    let dest_register = operands.first().and_then(|operand| match operand {
        DecodedOperand::Register { name, size } => Some((name.clone(), *size)),
        _ => None,
    });
    let dest_is_written = dest_register.is_some()
        && !is_cmp_or_test
        && !is_push
        && !is_call
        && !is_jmp
        && !is_return
        && !is_leave
        && !is_implicit_destination;
    if dest_is_written {
        let (name, size) = dest_register.as_ref().expect("checked above");
        writes.insert(written_register_name(name, *size));
    }
    let lea32 = mnemonic == "lea" && matches!(dest_register, Some((_, 4)));
    for operand in operands {
        if let DecodedOperand::Memory { base, index, .. } = operand {
            if let Some(base) = base
                && base != "rip"
            {
                reads.insert(if lea32 {
                    register_32(base)
                } else {
                    base.clone()
                });
            }
            if let Some(index) = index
                && index != "rip"
            {
                reads.insert(if lea32 {
                    register_32(index)
                } else {
                    index.clone()
                });
            }
        }
    }
    let zero_idiom = matches!(
        (operands.first(), operands.get(1)),
        (
            Some(DecodedOperand::Register { name: first, .. }),
            Some(DecodedOperand::Register { name: second, .. })
        ) if first.eq_ignore_ascii_case(second)
    ) && matches!(
        mnemonic,
        "xor"
            | "sub"
            | "pxor"
            | "xorps"
            | "xorpd"
            | "vxorps"
            | "vxorpd"
            | "vpxor"
            | "vpxord"
            | "vpxorq"
    );
    for (index, operand) in operands.iter().enumerate() {
        let DecodedOperand::Register { name, .. } = operand else {
            continue;
        };
        if zero_idiom && index < 2 {
            continue;
        }
        let is_destination = index == 0 && dest_is_written;
        if is_destination
            && (is_move_like || zero_idiom || (mnemonic == "imul" && operands.len() >= 3))
        {
            continue;
        }
        if is_destination || (!is_destination && index > 0) {
            reads.insert(name.clone());
        } else if index == 0 {
            // One-operand/implicit-destination instructions (`push`, `call reg`,
            // `mul reg`, unary ops) read their explicit register operand.
            reads.insert(name.clone());
        }
    }
    if is_push || is_pop || is_call || is_return {
        reads.insert("rsp".to_owned());
        writes.insert("rsp".to_owned());
    }
    if is_leave {
        reads.insert("rbp".to_owned());
        writes.insert("rbp".to_owned());
        writes.insert("rsp".to_owned());
    }
    if matches!(mnemonic, "mul" | "div" | "idiv") {
        let size = match operands.first() {
            Some(DecodedOperand::Register { size, .. })
            | Some(DecodedOperand::Memory { size, .. }) => *size,
            _ => 8,
        };
        let (accumulator, extension) = match size {
            1 => ("al", "ah"),
            2 => ("ax", "dx"),
            4 => ("eax", "edx"),
            _ => ("rax", "rdx"),
        };
        reads.insert(accumulator.to_owned());
        writes.insert(accumulator.to_owned());
        writes.insert(extension.to_owned());
        if mnemonic != "mul" {
            reads.insert(extension.to_owned());
        }
    }
    if mnemonic.starts_with("iret") {
        writes.insert("ss".to_owned());
    }
    (reads.into_iter().collect(), writes.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Emit<'a> {
        sleigh: &'a Sleigh,
        lines: Vec<String>,
    }

    impl Emit<'_> {
        fn show(&self, varnode: &VarnodeData) -> String {
            let space = varnode
                .space
                .as_ref()
                .map(|space| space.get_name())
                .unwrap_or("none");
            let name = varnode
                .space
                .as_ref()
                .filter(|space| space.get_name() == "register")
                .map(|space| {
                    String::from_utf8_lossy(&self.sleigh.base().get_register_name(
                        space,
                        varnode.offset,
                        varnode.size as i32,
                    ))
                    .into_owned()
                })
                .unwrap_or_default();
            format!("{space}:{}:{}[{name}]", varnode.offset, varnode.size)
        }
    }

    impl PcodeEmit for Emit<'_> {
        fn dump(
            &mut self,
            _addr: &SleighAddress,
            opcode: OpCode,
            outvar: Option<&VarnodeData>,
            vars: &[VarnodeData],
        ) {
            let out = outvar
                .map(|varnode| self.show(varnode))
                .unwrap_or_else(|| "-".to_owned());
            let inputs = vars
                .iter()
                .map(|varnode| self.show(varnode))
                .collect::<Vec<_>>()
                .join(", ");
            self.lines.push(format!("  {opcode:?} {out} <- [{inputs}]"));
        }
    }

    #[test]
    fn pcode_emitter_produces_operations_for_samples() {
        let samples: &[(&str, Mode, &[u8])] = &[
            ("mov eax, ebx", Mode::X64, &[0x89, 0xd8]),
            ("xor eax, eax", Mode::X64, &[0x31, 0xc0]),
            ("push rbp", Mode::X64, &[0x55]),
            ("pop rbp", Mode::X64, &[0x5d]),
            ("call rel32", Mode::X64, &[0xe8, 0, 0, 0, 0]),
            ("ret", Mode::X64, &[0xc3]),
            ("add rax, rcx", Mode::X64, &[0x48, 0x01, 0xc8]),
            ("mul rcx", Mode::X64, &[0x48, 0xf7, 0xe1]),
            ("div rcx", Mode::X64, &[0x48, 0xf7, 0xf1]),
            ("cmpxchg [rcx], rax", Mode::X64, &[0x48, 0x0f, 0xb1, 0x01]),
            ("rep movsb", Mode::X64, &[0xf3, 0xa4]),
            ("rdtsc", Mode::X64, &[0x0f, 0x31]),
            ("cpuid", Mode::X64, &[0x0f, 0xa2]),
            (
                "lock xadd [rcx], rax",
                Mode::X64,
                &[0xf0, 0x48, 0x0f, 0xc1, 0x01],
            ),
            (
                "lea rax, [rbx+rcx*4+8]",
                Mode::X64,
                &[0x48, 0x8d, 0x44, 0x8b, 0x08],
            ),
            ("lea eax, [rcx+1]", Mode::X64, &[0x8d, 0x41, 0x01]),
            ("mov eax, [rbx]", Mode::X64, &[0x8b, 0x03]),
            ("mov [rax], rbx", Mode::X64, &[0x48, 0x89, 0x18]),
            ("movsx eax, bl", Mode::X64, &[0x0f, 0xbe, 0xc3]),
            ("movzx eax, bl", Mode::X64, &[0x0f, 0xb6, 0xc3]),
            ("cdqe", Mode::X64, &[0x48, 0x98]),
            ("sbb rax, rcx", Mode::X64, &[0x48, 0x19, 0xc8]),
            ("test eax, eax", Mode::X64, &[0x85, 0xc0]),
            ("jmp rax", Mode::X64, &[0xff, 0xe0]),
            ("iretd", Mode::X64, &[0xcf]),
            ("mov eax, fs:[eax]", Mode::X86, &[0x64, 0x8b, 0x00]),
        ];
        for (label, mode, bytes) in samples {
            let engine = match mode {
                Mode::X64 => X86Engine::new_x86_64().expect("x64 engine"),
                Mode::X86 => X86Engine::new_x86_32().expect("x86 engine"),
            };
            let mut image = [0u8; MAX_X86_INSN_LEN];
            image[..bytes.len()].copy_from_slice(bytes);
            engine.base.set(0x1000);
            *engine.bytes.borrow_mut() = image;
            let address = SleighAddress::new(Rc::clone(&engine.space), 0x1000);
            let snapshot = engine.sleigh.kuna_context_snapshot();
            let mut emit = Emit {
                sleigh: &engine.sleigh,
                lines: Vec::new(),
            };
            let length = engine
                .sleigh
                .one_instruction(&mut emit, &address)
                .expect("p-code translation");
            engine.sleigh.kuna_restore_context(&snapshot);
            assert_eq!(length as usize, bytes.len(), "{label}: p-code length");
            assert!(!emit.lines.is_empty(), "{label}: produced no p-code");
        }
    }

    #[test]
    fn pcode_effects_match_expected_registers() {
        clear_pcode_effect_cache();
        let samples: &[(&str, Mode, &[u8])] = &[
            ("mov eax, ebx", Mode::X64, &[0x89, 0xd8]),
            ("xor eax, eax", Mode::X64, &[0x31, 0xc0]),
            ("push rbp", Mode::X64, &[0x55]),
            ("pop rbp", Mode::X64, &[0x5d]),
            ("call rel32", Mode::X64, &[0xe8, 0, 0, 0, 0]),
            ("ret", Mode::X64, &[0xc3]),
            ("add rax, rcx", Mode::X64, &[0x48, 0x01, 0xc8]),
            ("mul rcx", Mode::X64, &[0x48, 0xf7, 0xe1]),
            ("div rcx", Mode::X64, &[0x48, 0xf7, 0xf1]),
            ("cmpxchg [rcx], rax", Mode::X64, &[0x48, 0x0f, 0xb1, 0x01]),
            ("rep movsb", Mode::X64, &[0xf3, 0xa4]),
            ("rdtsc", Mode::X64, &[0x0f, 0x31]),
            ("cpuid", Mode::X64, &[0x0f, 0xa2]),
            (
                "lock xadd [rcx], rax",
                Mode::X64,
                &[0xf0, 0x48, 0x0f, 0xc1, 0x01],
            ),
            (
                "lea rax, [rbx+rcx*4+8]",
                Mode::X64,
                &[0x48, 0x8d, 0x44, 0x8b, 0x08],
            ),
            ("mov eax, [rbx]", Mode::X64, &[0x8b, 0x03]),
            ("mov [rax], rbx", Mode::X64, &[0x48, 0x89, 0x18]),
            ("movsx eax, bl", Mode::X64, &[0x0f, 0xbe, 0xc3]),
            ("movzx eax, bl", Mode::X64, &[0x0f, 0xb6, 0xc3]),
            ("cdqe", Mode::X64, &[0x48, 0x98]),
            ("sbb rax, rcx", Mode::X64, &[0x48, 0x19, 0xc8]),
            ("test eax, eax", Mode::X64, &[0x85, 0xc0]),
            ("jmp rax", Mode::X64, &[0xff, 0xe0]),
            ("mov eax, fs:[rax]", Mode::X64, &[0x64, 0x8b, 0x00]),
            ("mov ax, bx", Mode::X64, &[0x66, 0x89, 0xd8]),
            ("mov al, bl", Mode::X64, &[0x88, 0xd8]),
            ("pxor xmm0, xmm0", Mode::X64, &[0x66, 0x0f, 0xef, 0xc0]),
            ("add eax, ecx", Mode::X64, &[0x01, 0xc8]),
            ("sub eax, eax", Mode::X64, &[0x29, 0xc0]),
            ("xchg eax, ebx", Mode::X64, &[0x93]),
            ("leave", Mode::X64, &[0xc9]),
            ("mov esp, eax", Mode::X64, &[0x89, 0xc4]),
            ("x86 mov eax, fs:[eax]", Mode::X86, &[0x64, 0x8b, 0x00]),
            ("x86 push ebp", Mode::X86, &[0x55]),
            ("x86 add eax, ecx", Mode::X86, &[0x01, 0xc8]),
        ];
        for (label, mode, bytes) in samples {
            let insn = decode_x86_full(bytes, Address::new(0x1000), *mode).expect("decode");
            let (reads, writes): (&[&str], &[&str]) = match *label {
                "mov eax, ebx" => (&["ebx"], &["rax"]),
                "xor eax, eax" | "sub eax, eax" => (&[], &["rax"]),
                "pxor xmm0, xmm0" => (&[], &["xmm0"]),
                "push rbp" => (&["rbp", "rsp"], &["rsp"]),
                "pop rbp" => (&["rsp"], &["rbp", "rsp"]),
                "call rel32" | "ret" => (&["rsp"], &["rsp"]),
                "add rax, rcx" | "sbb rax, rcx" => (&["rax", "rcx"], &["rax"]),
                "mul rcx" => (&["rax", "rcx"], &["rax", "rdx"]),
                "div rcx" => (&["rax", "rcx", "rdx"], &["rax", "rdx"]),
                "cmpxchg [rcx], rax" | "lock xadd [rcx], rax" => (&["rax", "rcx"], &["rax"]),
                "rep movsb" => (&["rcx", "rdi", "rsi"], &["rcx", "rdi", "rsi"]),
                "rdtsc" => (&[], &["rax", "rdx"]),
                "cpuid" => (&["eax"], &["rax", "rbx", "rcx", "rdx"]),
                "lea rax, [rbx+rcx*4+8]" => (&["rbx", "rcx"], &["rax"]),
                "lea eax, [rcx+1]" => (&["rcx"], &["rax"]),
                "mov eax, [rbx]" => (&["rbx"], &["rax"]),
                "mov [rax], rbx" => (&["rax", "rbx"], &[]),
                "movsx eax, bl" | "movzx eax, bl" => (&["bl"], &["rax"]),
                "cdqe" => (&["eax"], &["rax"]),
                "test eax, eax" => (&["eax"], &[]),
                "jmp rax" => (&["rax"], &[]),
                "iretd" => (&["rsp"], &["cs", "rsp"]),
                "mov eax, fs:[rax]" => (&["fs", "rax"], &["rax"]),
                "mov ax, bx" => (&["bx"], &["ax"]),
                "mov al, bl" => (&["bl"], &["al"]),
                "add eax, ecx" => (&["eax", "ecx"], &["rax"]),
                "xchg eax, ebx" => (&["eax", "ebx"], &["rax", "rbx"]),
                "leave" => (&["rbp"], &["rbp", "rsp"]),
                "mov esp, eax" => (&["eax"], &["rsp"]),
                "x86 mov eax, fs:[eax]" => (&["eax", "fs"], &["eax"]),
                "x86 push ebp" => (&["ebp", "esp"], &["esp"]),
                "x86 add eax, ecx" => (&["eax", "ecx"], &["eax"]),
                other => panic!("missing expected effects for {other}"),
            };
            let actual_reads: Vec<&str> = insn.decoded.reads.iter().map(String::as_str).collect();
            let actual_writes: Vec<&str> = insn.decoded.writes.iter().map(String::as_str).collect();
            assert_eq!(actual_reads, reads, "{label}: reads");
            assert_eq!(actual_writes, writes, "{label}: writes");
        }
    }

    #[test]
    fn pcode_covers_the_corpus_fixture_and_cache_matches_fresh() {
        let bytes = include_bytes!("../tests/fixtures/x86-corpus-text.bin");
        clear_pcode_effect_cache();
        let mut offset = 0usize;
        let mut count = 0usize;
        while offset < bytes.len() {
            let addr = Address::new(0x1_4000_1000 + offset as u64);
            let Some(assembly) = decode_assembly(&bytes[offset..], addr, Mode::X64) else {
                break;
            };
            let Some(len) = usize::try_from(assembly.length).ok() else {
                break;
            };
            if len == 0 {
                break;
            }
            let insn = decode_x86_full(&bytes[offset..], addr, Mode::X64).expect("decode");
            let fresh = decode_pcode_effects_uncached(
                &bytes[offset..],
                addr,
                Mode::X64,
                i32::from(insn.decoded.len),
            );
            let fresh =
                fresh.unwrap_or_else(|| panic!("p-code missing at {addr}: {}", assembly.mnemonic));
            let (expected_reads, expected_writes) = if insn.decoded.mnemonic == "nop" {
                (Vec::new(), Vec::new())
            } else {
                let mut reads = fresh.reads.clone();
                remove_zero_idiom_reads(&insn.decoded.mnemonic, &insn.decoded.operands, &mut reads);
                (
                    reads.into_iter().collect::<Vec<_>>(),
                    fresh.writes.iter().cloned().collect::<Vec<_>>(),
                )
            };
            assert_eq!(insn.decoded.reads, expected_reads, "cached reads at {addr}");
            assert_eq!(
                insn.decoded.writes, expected_writes,
                "cached writes at {addr}"
            );
            offset += len;
            count += 1;
        }
        assert_eq!(count, 596);
    }

    fn assert_pcode_cache_matches_fresh(label: &str, bytes: &[u8], addr: Address, mode: Mode) {
        let insn = decode_x86_full(bytes, addr, mode).expect("decode");
        let fresh = decode_pcode_effects_uncached(bytes, addr, mode, i32::from(insn.decoded.len))
            .unwrap_or_else(|| panic!("{label}: p-code missing"));
        let (expected_reads, expected_writes) = if insn.decoded.mnemonic == "nop" {
            (Vec::new(), Vec::new())
        } else {
            let mut reads = fresh.reads.clone();
            remove_zero_idiom_reads(&insn.decoded.mnemonic, &insn.decoded.operands, &mut reads);
            (
                reads.into_iter().collect::<Vec<_>>(),
                fresh.writes.iter().cloned().collect::<Vec<_>>(),
            )
        };
        assert_eq!(insn.decoded.reads, expected_reads, "{label}: reads");
        assert_eq!(insn.decoded.writes, expected_writes, "{label}: writes");
    }

    #[test]
    fn pcode_cache_distinguishes_prefixes_and_modes() {
        clear_pcode_effect_cache();
        let cases: &[(&str, Mode, u64, &[u8])] = &[
            ("mov eax, [rax]", Mode::X64, 0x1000, &[0x8b, 0x00]),
            ("mov eax, fs:[rax]", Mode::X64, 0x1000, &[0x64, 0x8b, 0x00]),
            ("mov eax, [rax+8]", Mode::X64, 0x1000, &[0x8b, 0x40, 0x08]),
            (
                "mov eax, [rax+0x1234]",
                Mode::X64,
                0x2000,
                &[0x8b, 0x80, 0x34, 0x12, 0x00, 0x00],
            ),
            (
                "call rel32 targets differ",
                Mode::X64,
                0x1000,
                &[0xe8, 0x10, 0, 0, 0],
            ),
            (
                "call rel32 targets differ again",
                Mode::X64,
                0x5000,
                &[0xe8, 0x00, 0x10, 0x00, 0x00],
            ),
            ("movsb", Mode::X64, 0x1000, &[0xa4]),
            ("rep movsb", Mode::X64, 0x1000, &[0xf3, 0xa4]),
            ("movsb addr32", Mode::X64, 0x1000, &[0x67, 0xa4]),
            ("mov eax, 1", Mode::X64, 0x1000, &[0xb8, 1, 0, 0, 0]),
            ("mov eax, 2", Mode::X64, 0x2000, &[0xb8, 2, 0, 0, 0]),
            ("xor eax, eax", Mode::X64, 0x1000, &[0x31, 0xc0]),
            ("xor eax, ebx", Mode::X64, 0x1000, &[0x31, 0xd8]),
            ("x86 mov eax, [eax]", Mode::X86, 0x1000, &[0x8b, 0x00]),
            ("x64 mov eax, [rax] again", Mode::X64, 0x3000, &[0x8b, 0x00]),
        ];
        for &(label, mode, addr, bytes) in cases {
            assert_pcode_cache_matches_fresh(label, bytes, Address::new(addr), mode);
        }
    }
}
