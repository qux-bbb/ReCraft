// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! A small x86 instruction view shared by the iced and Kuna decoders.
//!
//! The established x86 lifter only needs operands, memory, immediates and flow. This
//! trait exposes exactly that surface, so the same lifter can run on iced's `Insn`
//! (default) and on the opt-in Kuna adapter (`RECRAFT_X86_BACKEND=kuna`).

use std::collections::HashMap;
use std::sync::OnceLock;

use recraft_common::Address;
use recraft_decode::{DecodedOperand, FlowKind, Insn, Mode, iced_x86, x86_kuna::X86KunaInsn};

/// Instruction metadata required by the x86 lifter.
pub(crate) trait X86InsnView {
    fn addr(&self) -> Address;
    fn asm(&self) -> String;
    fn mode(&self) -> Mode;
    fn mnemonic(&self) -> iced_x86::Mnemonic;
    fn op_count(&self) -> u32;
    fn op_kind(&self, index: u32) -> iced_x86::OpKind;
    fn op_register(&self, index: u32) -> iced_x86::Register;
    fn memory_segment(&self) -> iced_x86::Register;
    fn memory_base(&self) -> iced_x86::Register;
    fn memory_index(&self) -> iced_x86::Register;
    fn memory_index_scale(&self) -> u32;
    fn memory_displacement64(&self) -> u64;
    fn memory_size_bytes(&self) -> Option<u8>;
    fn segment_prefix(&self) -> iced_x86::Register;
    fn has_rep_prefix(&self) -> bool;
    fn is_ip_rel_memory_operand(&self) -> bool;
    fn flow(&self) -> FlowKind;
    fn branch_target(&self) -> Option<Address>;
    fn immediate_value(&self, index: u32) -> Option<u64>;
}

impl X86InsnView for Insn {
    fn addr(&self) -> Address {
        Insn::addr(self)
    }

    fn asm(&self) -> String {
        Insn::asm(self)
    }

    fn mode(&self) -> Mode {
        Insn::mode(self)
    }

    fn mnemonic(&self) -> iced_x86::Mnemonic {
        Insn::mnemonic(self)
    }

    fn op_count(&self) -> u32 {
        Insn::op_count(self)
    }

    fn op_kind(&self, index: u32) -> iced_x86::OpKind {
        Insn::op_kind(self, index)
    }

    fn op_register(&self, index: u32) -> iced_x86::Register {
        Insn::op_register(self, index)
    }

    fn memory_segment(&self) -> iced_x86::Register {
        Insn::memory_segment(self)
    }

    fn memory_base(&self) -> iced_x86::Register {
        Insn::memory_base(self)
    }

    fn memory_index(&self) -> iced_x86::Register {
        Insn::memory_index(self)
    }

    fn memory_index_scale(&self) -> u32 {
        Insn::memory_index_scale(self)
    }

    fn memory_displacement64(&self) -> u64 {
        Insn::memory_displacement64(self)
    }

    fn memory_size_bytes(&self) -> Option<u8> {
        let size = self.memory_size().size();
        matches!(size, 1 | 2 | 4 | 8 | 16).then_some(size as u8)
    }

    fn segment_prefix(&self) -> iced_x86::Register {
        self.instruction().segment_prefix()
    }

    fn has_rep_prefix(&self) -> bool {
        self.instruction().has_rep_prefix()
    }

    fn is_ip_rel_memory_operand(&self) -> bool {
        Insn::is_ip_rel_memory_operand(self)
    }

    fn flow(&self) -> FlowKind {
        Insn::flow(self)
    }

    fn branch_target(&self) -> Option<Address> {
        Insn::branch_target(self)
    }

    fn immediate_value(&self, index: u32) -> Option<u64> {
        use iced_x86::OpKind;
        Some(match self.op_kind(index) {
            OpKind::Immediate8 => u64::from(self.immediate8()),
            OpKind::Immediate8to16 => self.immediate8to16() as i64 as u64,
            OpKind::Immediate8to32 => self.immediate8to32() as i64 as u64,
            OpKind::Immediate8to64 => self.immediate8to64() as u64,
            OpKind::Immediate16 => u64::from(self.immediate16()),
            OpKind::Immediate32 => u64::from(self.immediate32()),
            OpKind::Immediate32to64 => self.immediate32to64() as u64,
            OpKind::Immediate64 => self.immediate64(),
            _ => return None,
        })
    }
}

/// Kuna-decoded x86-64 instruction wrapper consumed by [`crate::Lifter::lift_kuna`].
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
        Mode::X64
    }

    fn mnemonic(&self) -> iced_x86::Mnemonic {
        mnemonic_by_name(&self.0.decoded.mnemonic)
    }

    fn op_count(&self) -> u32 {
        u32::try_from(self.0.decoded.operands.len()).unwrap_or(u32::MAX)
    }

    fn op_kind(&self, index: u32) -> iced_x86::OpKind {
        use iced_x86::OpKind;
        match self.0.decoded.operands.get(index as usize) {
            Some(DecodedOperand::Register { .. }) => OpKind::Register,
            Some(DecodedOperand::Memory { .. }) => OpKind::Memory,
            Some(DecodedOperand::Immediate(_)) => OpKind::Immediate64,
            Some(DecodedOperand::NearBranch(_)) => OpKind::NearBranch64,
            // Raw/other operands are opaque; returning Register with a None register
            // makes read_operand/write_operand fall back to an intrinsic.
            _ => OpKind::Register,
        }
    }

    fn op_register(&self, index: u32) -> iced_x86::Register {
        match self.0.decoded.operands.get(index as usize) {
            Some(DecodedOperand::Register { name, .. }) => register_by_name(name),
            _ => iced_x86::Register::None,
        }
    }

    fn memory_segment(&self) -> iced_x86::Register {
        segment_register(self.0.segment_prefix.as_deref())
    }

    fn memory_base(&self) -> iced_x86::Register {
        match memory_operand(&self.0) {
            Some(DecodedOperand::Memory {
                base: Some(base), ..
            }) => register_by_name(base),
            _ => iced_x86::Register::None,
        }
    }

    fn memory_index(&self) -> iced_x86::Register {
        match memory_operand(&self.0) {
            Some(DecodedOperand::Memory {
                index: Some(index), ..
            }) => register_by_name(index),
            _ => iced_x86::Register::None,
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

    fn segment_prefix(&self) -> iced_x86::Register {
        segment_register(self.0.segment_prefix.as_deref())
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
            Some(DecodedOperand::Immediate(value)) => Some(*value as u64),
            _ => None,
        }
    }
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
    let body = kuna_asm_body(&inner.display_body);
    if !body.is_empty() {
        text.push(' ');
        text.push_str(&body);
    }
    text
}

fn kuna_asm_body(body: &str) -> String {
    let mut body = body.to_owned();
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
    body = body
        .replace(" + ", "+")
        .replace(" - ", "-")
        .replace(" * ", "*");
    for scale in ["1", "2", "4", "8"] {
        body = body.replace(&format!("*0x{scale}"), &format!("*{scale}"));
    }
    body.replace(',', ", ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn segment_register(prefix: Option<&str>) -> iced_x86::Register {
    match prefix {
        Some(prefix) => register_by_name(prefix),
        None => iced_x86::Register::None,
    }
}

fn register_by_name(name: &str) -> iced_x86::Register {
    use iced_x86::Register;
    static REGISTERS: OnceLock<HashMap<String, Register>> = OnceLock::new();
    let registers = REGISTERS.get_or_init(|| {
        Register::values()
            .map(|register| (format!("{register:?}").to_ascii_lowercase(), register))
            .collect()
    });
    registers.get(name).copied().unwrap_or(Register::None)
}

fn mnemonic_by_name(name: &str) -> iced_x86::Mnemonic {
    use iced_x86::Mnemonic;
    static MNEMONICS: OnceLock<HashMap<String, Mnemonic>> = OnceLock::new();
    let mnemonics = MNEMONICS.get_or_init(|| {
        Mnemonic::values()
            .map(|mnemonic| (format!("{mnemonic:?}").to_ascii_lowercase(), mnemonic))
            .collect()
    });
    mnemonics.get(name).copied().unwrap_or(Mnemonic::INVALID)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Lifter;
    use recraft_common::Address;

    const SAMPLE: &[u8] = &[
        0x55, 0x48, 0x89, 0xe5, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8b, 0x45, 0x08, 0x48, 0x01, 0xc8,
        0x74, 0x05, 0xe8, 0x10, 0x00, 0x00, 0x00, 0xc9, 0xc3, 0x0f, 0xb6, 0xc0, 0x66, 0x0f, 0xef,
        0xc0, 0x48, 0x8d, 0x04, 0x8d, 0x10, 0x00, 0x00, 0x00, 0xc7, 0x04, 0x8b, 0x01, 0x00, 0x00,
        0x00,
    ];

    fn lift_both(
        bytes: &[u8],
        addr: Address,
        iced_lifter: &mut Lifter,
        kuna_lifter: &mut Lifter,
    ) -> (crate::LiftedInsn, crate::LiftedInsn) {
        let iced = recraft_decode::decode(bytes, addr, Mode::X64).expect("iced decode");
        let kuna = recraft_decode::x86_kuna::decode_x86_64_full(bytes, addr).expect("Kuna decode");
        (
            iced_lifter.lift(&iced),
            kuna_lifter.lift_kuna(&KunaInsn::new(kuna)),
        )
    }

    #[test]
    fn kuna_lifter_matches_iced_on_the_probe_sequence() {
        let mut iced_lifter = Lifter::new();
        let mut kuna_lifter = Lifter::new();
        let mut offset = 0usize;
        let mut count = 0usize;
        while offset < SAMPLE.len() {
            let addr = Address::new(0x1000 + offset as u64);
            let (iced_item, kuna_item) =
                lift_both(&SAMPLE[offset..], addr, &mut iced_lifter, &mut kuna_lifter);
            let iced = recraft_decode::decode(&SAMPLE[offset..], addr, Mode::X64).unwrap();
            assert_eq!(
                kuna_item,
                iced_item,
                "lift mismatch at +{offset:#x}: iced asm {}",
                iced.asm()
            );
            offset += iced.len() as usize;
            count += 1;
        }
        assert_eq!(count, 13);
        assert_eq!(kuna_lifter.into_exprs(), iced_lifter.into_exprs());
    }

    #[test]
    fn kuna_lifter_matches_iced_for_fs_segment_accesses() {
        let mut iced_lifter = Lifter::new();
        let mut kuna_lifter = Lifter::new();
        for bytes in [&[0x64, 0x8b, 0x00][..], &[0x64, 0x89, 0x20][..]] {
            let (iced_item, kuna_item) = lift_both(
                bytes,
                Address::new(0x1000),
                &mut iced_lifter,
                &mut kuna_lifter,
            );
            assert_eq!(kuna_item, iced_item, "FS access mismatch");
        }
        assert_eq!(kuna_lifter.into_exprs(), iced_lifter.into_exprs());
    }
}
