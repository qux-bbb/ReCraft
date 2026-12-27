// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Experimental x86-64 adapter: Kuna SLEIGH structured decode → neutral instruction.
//!
//! **Spike only**. Nothing in `decode()`/`SessionView` calls this module yet; the
//! production x86 path remains iced-x86. The goal is to measure how much of the
//! neutral `DecodedInsn` shape can be reconstructed from Kuna's structured assembly
//! before committing to a larger migration. The x86-64 `.sla` is compiled from the
//! vendored Ghidra specifications (see `vendor/kuna/README.md`).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use kuna_base::address::Address as SleighAddress;
use kuna_base::error::KunaResult;
use kuna_base::space::AddrSpace;
use kuna_sleigh::globalcontext::ContextInternal;
use kuna_sleigh::kuna_operandpieces::{PieceKind, StructuredAssembly};
use kuna_sleigh::loadimage::LoadImage;
use kuna_sleigh::sleigh::Sleigh;
use kuna_sleigh::translate::Translate;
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
/// Used by the opt-in x86 listing mode (`RECRAFT_X86_BACKEND=kuna`).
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
    Some(X86KunaInsn {
        decoded: decode_structured(&assembly, addr),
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
///
/// This is an experimental decoder used behind the opt-in x86 backend switch;
/// the default production path remains iced-x86.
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

fn decode_structured(assembly: &StructuredAssembly, addr: Address) -> DecodedInsn {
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
    let (reads, writes) = effects(&raw_mnemonic, &operands);
    DecodedInsn {
        addr,
        len: assembly.length as u8,
        mnemonic: canonical_mnemonic(&raw_mnemonic),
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

fn effects(mnemonic: &str, operands: &[DecodedOperand]) -> (Vec<String>, Vec<String>) {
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
