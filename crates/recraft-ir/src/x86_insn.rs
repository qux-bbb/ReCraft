// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! A small x86 instruction view for the lifter.
//!
//! The lifter only needs operands, memory, immediates and flow. This module defines
//! ReCraft's own classification for those facts and lets the Kuna adapter fill it directly,
//! so the IR does not depend on a disassembler crate's enums.

use recraft_common::Address;
use recraft_decode::{DecodedOperand, FlowKind, Mode, x86_kuna::X86KunaInsn};

use crate::reg::{RegView, from_name};

macro_rules! define_mnemonics {
    ($($name:ident => $text:literal),* $(,)?) => {
        /// Mnemonics the x86 lifter classifies. Anything else is opaque to the lifter.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub(crate) enum Mnemonic {
            Invalid,
            $($name),*
        }

        impl Mnemonic {
            pub(crate) fn from_name(name: &str) -> Self {
                match name {
                    $($text => Self::$name,)*
                    _ => Self::Invalid,
                }
            }
        }
    };
}

define_mnemonics! {
    Add => "add",
    Addsd => "addsd",
    Addss => "addss",
    And => "and",
    Bsf => "bsf",
    Bsr => "bsr",
    Bt => "bt",
    Btc => "btc",
    Btr => "btr",
    Bts => "bts",
    Call => "call",
    Cdq => "cdq",
    Cdqe => "cdqe",
    Cmova => "cmova",
    Cmovae => "cmovae",
    Cmovb => "cmovb",
    Cmovbe => "cmovbe",
    Cmove => "cmove",
    Cmovg => "cmovg",
    Cmovge => "cmovge",
    Cmovl => "cmovl",
    Cmovle => "cmovle",
    Cmovne => "cmovne",
    Cmovno => "cmovno",
    Cmovnp => "cmovnp",
    Cmovns => "cmovns",
    Cmovo => "cmovo",
    Cmovp => "cmovp",
    Cmovs => "cmovs",
    Cmp => "cmp",
    Cmpxchg => "cmpxchg",
    Cqo => "cqo",
    Cvtsi2sd => "cvtsi2sd",
    Cvtsi2ss => "cvtsi2ss",
    Cvttsd2si => "cvttsd2si",
    Cvttss2si => "cvttss2si",
    Cwd => "cwd",
    Dec => "dec",
    Divsd => "divsd",
    Divss => "divss",
    Endbr32 => "endbr32",
    Endbr64 => "endbr64",
    Imul => "imul",
    Inc => "inc",
    Int => "int",
    Int3 => "int3",
    Iret => "iret",
    Ja => "ja",
    Jae => "jae",
    Jb => "jb",
    Jbe => "jbe",
    Je => "je",
    Jg => "jg",
    Jge => "jge",
    Jl => "jl",
    Jle => "jle",
    Jmp => "jmp",
    Jne => "jne",
    Jno => "jno",
    Jnp => "jnp",
    Jns => "jns",
    Jo => "jo",
    Jp => "jp",
    Js => "js",
    Lea => "lea",
    Leave => "leave",
    Mov => "mov",
    Movaps => "movaps",
    Movd => "movd",
    Movdqa => "movdqa",
    Movdqu => "movdqu",
    Movq => "movq",
    Movsb => "movsb",
    Movsd => "movsd",
    Movsq => "movsq",
    Movss => "movss",
    Movsw => "movsw",
    Movsx => "movsx",
    Movsxd => "movsxd",
    Movups => "movups",
    Movzx => "movzx",
    Mulsd => "mulsd",
    Mulss => "mulss",
    Neg => "neg",
    Nop => "nop",
    Not => "not",
    Or => "or",
    Paddb => "paddb",
    Paddd => "paddd",
    Paddq => "paddq",
    Paddw => "paddw",
    Pand => "pand",
    Pmulld => "pmulld",
    Pmullw => "pmullw",
    Pmuludq => "pmuludq",
    Pop => "pop",
    Popcnt => "popcnt",
    Por => "por",
    Prefetchnta => "prefetchnta",
    Prefetcht0 => "prefetcht0",
    Prefetcht1 => "prefetcht1",
    Prefetcht2 => "prefetcht2",
    Prefetchw => "prefetchw",
    Pslldq => "pslldq",
    Psrldq => "psrldq",
    Psubb => "psubb",
    Psubd => "psubd",
    Psubq => "psubq",
    Psubw => "psubw",
    Push => "push",
    Pxor => "pxor",
    Rdtsc => "rdtsc",
    Ret => "ret",
    Retf => "retf",
    Rol => "rol",
    Ror => "ror",
    Sar => "sar",
    Sbb => "sbb",
    Seta => "seta",
    Setae => "setae",
    Setb => "setb",
    Setbe => "setbe",
    Sete => "sete",
    Setg => "setg",
    Setge => "setge",
    Setl => "setl",
    Setle => "setle",
    Setne => "setne",
    Setno => "setno",
    Setnp => "setnp",
    Setns => "setns",
    Seto => "seto",
    Setp => "setp",
    Sets => "sets",
    Shl => "shl",
    Shr => "shr",
    Stosb => "stosb",
    Sub => "sub",
    Subsd => "subsd",
    Subss => "subss",
    Test => "test",
    Xadd => "xadd",
    Xor => "xor",
    Xorpd => "xorpd",
    Xorps => "xorps",
}

/// Operand classes the lifter distinguishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpKind {
    Register,
    Memory,
    Immediate64,
    NearBranch64,
    Other,
}

/// Instruction metadata required by the x86 lifter.
pub(crate) trait X86InsnView {
    fn addr(&self) -> Address;
    fn asm(&self) -> String;
    fn mode(&self) -> Mode;
    fn mnemonic(&self) -> Mnemonic;
    fn op_count(&self) -> u32;
    fn op_kind(&self, index: u32) -> OpKind;
    fn op_register(&self, index: u32) -> Option<RegView>;
    fn memory_segment(&self) -> Option<&str>;
    fn memory_base(&self) -> Option<&str>;
    fn memory_index(&self) -> Option<&str>;
    fn memory_index_scale(&self) -> u32;
    fn memory_displacement64(&self) -> u64;
    fn memory_size_bytes(&self) -> Option<u8>;
    fn segment_prefix(&self) -> Option<&str>;
    fn has_rep_prefix(&self) -> bool;
    fn is_ip_rel_memory_operand(&self) -> bool;
    fn flow(&self) -> FlowKind;
    fn branch_target(&self) -> Option<Address>;
    fn immediate_value(&self, index: u32) -> Option<u64>;
}

/// Kuna-decoded x86/x86-64 instruction wrapper consumed by [`crate::Lifter::lift_kuna`].
pub struct KunaInsn(pub X86KunaInsn);

impl KunaInsn {
    pub fn new(inner: X86KunaInsn) -> Self {
        Self(inner)
    }

    fn len(&self) -> u8 {
        self.0.decoded.len
    }

    pub fn next_addr(&self) -> Address {
        Address::new(
            self.0
                .decoded
                .addr
                .get()
                .wrapping_add(u64::from(self.len())),
        )
    }
}

impl X86InsnView for KunaInsn {
    fn addr(&self) -> Address {
        self.0.decoded.addr
    }

    fn asm(&self) -> String {
        kuna_asm_text(&self.0)
    }

    fn mode(&self) -> Mode {
        self.0.mode
    }

    fn mnemonic(&self) -> Mnemonic {
        Mnemonic::from_name(&self.0.decoded.mnemonic)
    }

    fn op_count(&self) -> u32 {
        u32::try_from(self.0.decoded.operands.len()).unwrap_or(u32::MAX)
    }

    fn op_kind(&self, index: u32) -> OpKind {
        match self.0.decoded.operands.get(index as usize) {
            Some(DecodedOperand::Register { .. }) => OpKind::Register,
            Some(DecodedOperand::Memory { .. }) => OpKind::Memory,
            Some(DecodedOperand::Immediate(_)) => OpKind::Immediate64,
            Some(DecodedOperand::NearBranch(_)) => OpKind::NearBranch64,
            _ => OpKind::Other,
        }
    }

    fn op_register(&self, index: u32) -> Option<RegView> {
        match self.0.decoded.operands.get(index as usize) {
            Some(DecodedOperand::Register { name, .. }) => from_name(name),
            _ => None,
        }
    }

    fn memory_segment(&self) -> Option<&str> {
        self.0.segment_prefix.as_deref()
    }

    fn memory_base(&self) -> Option<&str> {
        match memory_operand(&self.0) {
            Some(DecodedOperand::Memory {
                base: Some(base), ..
            }) => Some(base.as_str()),
            _ => None,
        }
    }

    fn memory_index(&self) -> Option<&str> {
        match memory_operand(&self.0) {
            Some(DecodedOperand::Memory {
                index: Some(index), ..
            }) => Some(index.as_str()),
            _ => None,
        }
    }

    fn memory_index_scale(&self) -> u32 {
        match memory_operand(&self.0) {
            Some(DecodedOperand::Memory { scale, .. }) => u32::from(*scale),
            _ => 1,
        }
    }

    fn memory_displacement64(&self) -> u64 {
        match memory_operand(&self.0) {
            Some(DecodedOperand::Memory { disp, .. }) => *disp as u64,
            _ => 0,
        }
    }

    fn memory_size_bytes(&self) -> Option<u8> {
        match memory_operand(&self.0) {
            Some(DecodedOperand::Memory { size, .. }) if matches!(*size, 1 | 2 | 4 | 8 | 16) => {
                Some(*size)
            }
            _ => None,
        }
    }

    fn segment_prefix(&self) -> Option<&str> {
        self.0.segment_prefix.as_deref()
    }

    fn has_rep_prefix(&self) -> bool {
        self.0.has_rep_prefix
    }

    fn is_ip_rel_memory_operand(&self) -> bool {
        matches!(
            memory_operand(&self.0),
            Some(DecodedOperand::Memory {
                base: Some(base), ..
            }) if base == "rip"
        )
    }

    fn flow(&self) -> FlowKind {
        self.0.decoded.flow
    }

    fn branch_target(&self) -> Option<Address> {
        self.0.decoded.branch_target
    }

    fn immediate_value(&self, index: u32) -> Option<u64> {
        match self.0.decoded.operands.get(index as usize) {
            Some(DecodedOperand::Immediate(value)) => Some(kuna_immediate_value(&self.0, *value)),
            _ => None,
        }
    }
}

/// Recover the sign extension iced records in its `Immediate8to32`/`Immediate8to16`
/// operand kinds. Kuna's SLEIGH constants for 32/16-bit destinations are printed as
/// unsigned bit patterns (`or r9d, -1` becomes `0xffffffff`), which changes the
/// decompiler's simplification even though the low bits are the same.
///
/// A sign-extended immediate is the final byte of the instruction (imm8) rather than
/// its final four/two bytes (imm32/imm16). Checking the encoding lets us recover the
/// iced-style value without changing ordinary `mov r32, 0xffffffff` forms.
fn kuna_immediate_value(inner: &X86KunaInsn, value: i64) -> u64 {
    let value = value as u64;
    let width = match inner.decoded.operands.first() {
        Some(DecodedOperand::Register { size, .. }) | Some(DecodedOperand::Memory { size, .. }) => {
            *size
        }
        _ => 0,
    };
    let len = usize::from(inner.decoded.len).min(inner.raw.len());
    let raw = &inner.raw[..len];
    if width == 4 && value > 0x7fff_ffff && value <= 0xffff_ffff {
        let whole = raw
            .get(len.saturating_sub(4)..)
            .filter(|tail| tail.len() == 4)
            .map(|tail| u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]));
        if whole != Some(value as u32) && raw.last() == Some(&(value as u8)) {
            return (value as u32 as i32 as i64) as u64;
        }
    } else if width == 2 && value > 0x7fff && value <= 0xffff {
        let whole = raw
            .get(len.saturating_sub(2)..)
            .filter(|tail| tail.len() == 2)
            .map(|tail| u16::from_le_bytes([tail[0], tail[1]]));
        if whole != Some(value as u16) && raw.last() == Some(&(value as u8)) {
            return (value as u16 as i16 as i64) as u64;
        }
    }
    value
}

fn memory_operand(inner: &X86KunaInsn) -> Option<&DecodedOperand> {
    inner
        .decoded
        .operands
        .iter()
        .find(|operand| matches!(operand, DecodedOperand::Memory { .. }))
}

/// Render Kuna's listing text in the same canonical assembly syntax as
/// `Insn::asm()` (the default iced Formatter). Downstream decompiler passes
/// pattern-match intrinsic strings such as `lock cmpxchg [0x...], rcx`.
fn kuna_asm_text(inner: &X86KunaInsn) -> String {
    let mut text = String::new();
    if inner.has_lock_prefix {
        text.push_str("lock ");
    }
    if inner.has_rep_prefix {
        text.push_str("rep ");
    }
    text.push_str(&inner.decoded.mnemonic);
    // iced's default Formatter writes `je short ...` for an 8-bit relative branch;
    // Kuna's text omits `short`. This only affects unmodelled-flag intrinsics.
    let direct_branch = inner
        .decoded
        .operands
        .iter()
        .any(|operand| matches!(operand, DecodedOperand::NearBranch(_)));
    if direct_branch && inner.decoded.len == 2 && inner.decoded.mnemonic.starts_with('j') {
        text.push_str(" short");
    }
    let has_register_operand = inner
        .decoded
        .operands
        .iter()
        .any(|operand| matches!(operand, DecodedOperand::Register { .. }));
    let omit_memory_size =
        has_register_operand || matches!(inner.decoded.mnemonic.as_str(), "fnstcw" | "fldcw");
    let mut body = kuna_asm_body(&inner.display_body, omit_memory_size);
    if inner.mode == Mode::X86 {
        body = normalize_x86_32_displacements(&body);
    }
    body = normalize_x87_asm(&inner.decoded.mnemonic, body, has_register_operand);
    if inner.decoded.mnemonic.starts_with("stos") && !body.is_empty() && !body.starts_with('[') {
        body = format!("[{body}]");
    }
    if !body.is_empty() {
        text.push(' ');
        text.push_str(&body);
    }
    text
}

fn kuna_asm_body(body: &str, omit_size_keyword: bool) -> String {
    let mut body = body.to_owned();
    if omit_size_keyword {
        for size in [
            "zmmword ptr ",
            "ymmword ptr ",
            "xmmword ptr ",
            "oword ptr ",
            "tbyte ptr ",
            "fword ptr ",
            "qword ptr ",
            "dword ptr ",
            "word ptr ",
            "byte ptr ",
        ] {
            body = body.replace(size, "");
        }
    }
    body = body
        .replace(" + ", "+")
        .replace(" - ", "-")
        .replace(" * ", "*");
    for scale in ["1", "2", "4", "8"] {
        body = body.replace(&format!("*0x{scale}"), &format!("*{scale}"));
    }
    body = body
        .replace("*1+", "+")
        .replace("*1-", "-")
        .replace("*1]", "]")
        .replace("+-", "-");
    body.replace(',', ", ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// iced sign-extends a 32-bit memory displacement when it is added to a base/index;
/// Kuna prints the encoded 32-bit value (`+0xffffff00`). Convert the additive terms
/// inside `[...]` so x86-32 `__asm` text matches (`-0x100`).
fn normalize_x86_32_displacements(body: &str) -> String {
    let bytes = body.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut in_brackets = false;
    let mut saw_register = false;
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'[' {
            in_brackets = true;
            saw_register = false;
            out.push(byte);
            index += 1;
            continue;
        }
        if byte == b']' {
            in_brackets = false;
            out.push(byte);
            index += 1;
            continue;
        }
        if in_brackets
            && matches!(byte, b'+' | b'-')
            && bytes.get(index + 1..index + 3) == Some(b"0x")
        {
            let mut end = index + 3;
            while end < bytes.len() && bytes[end].is_ascii_hexdigit() {
                end += 1;
            }
            let value = std::str::from_utf8(&bytes[index + 3..end])
                .ok()
                .and_then(|digits| u64::from_str_radix(digits, 16).ok());
            if let Some(value) = value
                && byte == b'+'
                && saw_register
                && value > 0x7fff_ffff
                && value <= 0xffff_ffff
            {
                out.push(b'-');
                out.extend_from_slice(format!("0x{:x}", 0x1_0000_0000u64 - value).as_bytes());
                index = end;
                continue;
            }
            out.extend_from_slice(&bytes[index..end]);
            index = end;
            continue;
        }
        if in_brackets && byte.is_ascii_alphabetic() {
            saw_register = true;
        }
        out.push(byte);
        index += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| body.to_owned())
}

/// Kuna's x87 printer uses `float ptr`/`st0` and sometimes omits iced's explicit
/// `st` operand. Normalize the small set of x87 forms the golden corpus covers.
fn normalize_x87_asm(mnemonic: &str, mut body: String, has_register_operand: bool) -> String {
    if !mnemonic.starts_with('f') {
        return body;
    }
    body = body
        .replace("float ptr ", "dword ptr ")
        .replace("double ptr ", "qword ptr ");
    match mnemonic {
        "fld" if !has_register_operand && !body.is_empty() => {
            body = format!("st, {body}");
        }
        "fistp" if !has_register_operand && !body.is_empty() => {
            body.push_str(", st");
        }
        "fadd" | "fsub" | "fsubr" | "fmul" | "fdiv" | "fdivr" if body.starts_with("st0") => {
            body = body.replacen("st0", "st", 1);
            for register in 0..8 {
                body = body.replace(&format!("st{register}"), &format!("st({register})"));
            }
        }
        _ => {}
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Lifter;
    use crate::expr::{Flow, Stmt};
    use recraft_common::Address;

    const SAMPLE: &[u8] = &[
        0x55, 0x48, 0x89, 0xe5, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8b, 0x45, 0x08, 0x48, 0x01, 0xc8,
        0x74, 0x05, 0xe8, 0x10, 0x00, 0x00, 0x00, 0xc9, 0xc3, 0x0f, 0xb6, 0xc0, 0x66, 0x0f, 0xef,
        0xc0, 0x48, 0x8d, 0x04, 0x8d, 0x10, 0x00, 0x00, 0x00, 0xc7, 0x04, 0x8b, 0x01, 0x00, 0x00,
        0x00,
    ];

    fn kuna(bytes: &[u8], addr: Address, mode: Mode) -> KunaInsn {
        KunaInsn::new(
            recraft_decode::x86_kuna::decode_x86_full(bytes, addr, mode).expect("Kuna decode"),
        )
    }

    #[test]
    fn kuna_lifter_lifts_the_probe_sequence() {
        let mut lifter = Lifter::new();
        let mut offset = 0usize;
        let mut count = 0usize;
        while offset < SAMPLE.len() {
            let addr = Address::new(0x1000 + offset as u64);
            let insn = kuna(&SAMPLE[offset..], addr, Mode::X64);
            let len = usize::from(insn.0.decoded.len);
            let item = lifter.lift_kuna(&insn);
            assert_eq!(item.addr, addr);
            offset += len;
            count += 1;
        }
        assert_eq!(count, 13);
        assert!(!lifter.exprs().is_empty());
    }

    #[test]
    fn fs_segment_accesses_use_the_segment_aware_intrinsics() {
        let mut lifter = Lifter::new();
        let load = lifter.lift_kuna(&kuna(&[0x64, 0x8b, 0x00], Address::new(0x1000), Mode::X64));
        assert!(
            load.stmts
                .iter()
                .any(|stmt| matches!(stmt, Stmt::WriteReg { .. })),
            "FS load must write its destination"
        );
        let mut lifter = Lifter::new();
        let store = lifter.lift_kuna(&kuna(&[0x64, 0x89, 0x20], Address::new(0x1000), Mode::X64));
        assert!(
            store.stmts.iter().any(|stmt| matches!(
                stmt,
                Stmt::PseudoCall { name, .. } if name == "__writefsdword"
            )),
            "FS store must use the segment-aware intrinsic: {:?}",
            store.stmts
        );
    }

    #[test]
    fn kuna_lifter_recovers_sign_extended_immediates() {
        for (bytes, label, expected) in [
            (&[0x41, 0x83, 0xc9, 0xff][..], "or r9d, imm8 -1", u64::MAX),
            (&[0x83, 0xe1, 0xf8][..], "and ecx, imm8 -8", (-8i64) as u64),
            (
                &[0x41, 0x81, 0xc9, 0xff, 0xff, 0xff, 0xff][..],
                "or r9d, imm32 0xffffffff",
                0xffff_ffff,
            ),
            (
                &[0xb8, 0xff, 0xff, 0xff, 0xff][..],
                "mov eax, 0xffffffff",
                0xffff_ffff,
            ),
            (&[0x48, 0x83, 0xc8, 0xff][..], "or rax, imm8 -1", u64::MAX),
        ] {
            let addr = Address::new(0x1000);
            let insn = kuna(bytes, addr, Mode::X64);
            assert_eq!(
                insn.immediate_value(1),
                Some(expected),
                "immediate mismatch for {label}"
            );
            let mut lifter = Lifter::new();
            let item = lifter.lift_kuna(&insn);
            assert_eq!(item.flow, Flow::Fallthrough, "lift mismatch for {label}");
        }
    }

    #[test]
    fn kuna_asm_text_uses_the_canonical_spelling() {
        for (bytes, expected) in [
            (&[0x74, 0x05][..], "je short 0x1007"),
            (&[0xff, 0xe0][..], "jmp rax"),
            (&[0x48, 0xf7, 0x31][..], "div qword ptr [rcx]"),
        ] {
            let insn = kuna(bytes, Address::new(0x1000), Mode::X64);
            assert_eq!(insn.asm(), expected);
        }
    }

    #[test]
    fn kuna_lifter_infers_unsized_bts_memory_width() {
        let insn = kuna(&[0x0f, 0xab, 0x01], Address::new(0x1000), Mode::X64);
        let mut lifter = Lifter::new();
        let item = lifter.lift_kuna(&insn);
        assert!(
            !item
                .stmts
                .iter()
                .any(|stmt| matches!(stmt, Stmt::Intrinsic { .. })),
            "bts [rcx], eax should lift without falling back to assembly: {:?}",
            item.stmts
        );
    }
}
