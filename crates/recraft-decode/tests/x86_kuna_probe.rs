// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Feasibility probe for using Kuna's Rust SLEIGH runtime as an x86-64 decoder.
//!
//! This is deliberately standalone: it does not change the production `decode()`
//! path (iced-x86) or add an x86 neutral adapter. It answers the first questions
//! of the spike:
//!
//! - can the vendored x86-64 SLEIGH spec be loaded and decode instructions?
//! - which context defaults are needed for 64-bit decode?
//! - can the same engine emit p-code for an instruction?

use std::path::PathBuf;
use std::rc::Rc;

use kuna_base::address::Address;
use kuna_base::error::KunaResult;
use kuna_base::space::AddrSpace;
use kuna_num::opcodes::OpCode;
use kuna_num::pcoderaw::VarnodeData;
use kuna_sleigh::globalcontext::ContextInternal;
use kuna_sleigh::loadimage::LoadImage;
use kuna_sleigh::sleigh::Sleigh;
use kuna_sleigh::translate::{PcodeEmit, Translate};

const BASE: u64 = 0x1000;

/// The instruction sequence from the hand-written probe:
///
/// `push rbp; mov rbp, rsp; sub rsp, 0x20; mov rax, [rbp+8]; add rax, rcx;
///  jz +5; call +0x10; leave; ret; movzx eax, al; pxor xmm0, xmm0;
///  lea rax, [rcx*4+0x10]; mov dword ptr [rbx+rcx*4], 1`
const SAMPLE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8b, 0x45, 0x08, 0x48, 0x01, 0xc8, 0x74,
    0x05, 0xe8, 0x10, 0x00, 0x00, 0x00, 0xc9, 0xc3, 0x0f, 0xb6, 0xc0, 0x66, 0x0f, 0xef, 0xc0, 0x48,
    0x8d, 0x04, 0x8d, 0x10, 0x00, 0x00, 0x00, 0xc7, 0x04, 0x8b, 0x01, 0x00, 0x00, 0x00,
];

struct ProbeImage {
    base: u64,
    bytes: Vec<u8>,
}

impl LoadImage for ProbeImage {
    fn get_file_name(&self) -> &str {
        "x86-kuna-probe"
    }

    fn get_arch_type(&self) -> Vec<u8> {
        Vec::new()
    }

    fn adjust_vma(&mut self, _adjust: i64) {}

    fn load_fill(&mut self, out: &mut [u8], addr: &Address) -> KunaResult<()> {
        let offset = addr.get_offset().wrapping_sub(self.base) as usize;
        for (index, byte) in out.iter_mut().enumerate() {
            *byte = self.bytes.get(offset + index).copied().unwrap_or(0);
        }
        Ok(())
    }
}

fn spec_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../vendor/kuna/specs/Ghidra/Processors/x86/data/languages/x86-64.sla")
}

/// Load the spec and optionally apply the x86-64 context defaults from
/// `x86-64.pspec`: `longMode=1, addrsize=2, opsize=1, rexprefix=0`.
fn engine(bytes: &[u8], configure_x86_64: bool) -> (Sleigh, Rc<AddrSpace>) {
    let spec = std::fs::read(spec_path()).expect("read vendored x86-64.sla");
    let mut sleigh = Sleigh::new(
        Box::new(ProbeImage {
            base: BASE,
            bytes: bytes.to_vec(),
        }),
        Box::new(ContextInternal::new()),
    );
    sleigh
        .initialize_from_sla(&spec)
        .expect("initialize x86-64.sla");
    if configure_x86_64 {
        sleigh.set_context_default("addrsize", 2);
        sleigh.set_context_default("opsize", 1);
        sleigh.set_context_default("rexprefix", 0);
        sleigh.set_context_default("longMode", 1);
    }
    let space = Rc::clone(
        sleigh
            .base()
            .manager()
            .get_default_code_space()
            .expect("default code space"),
    );
    (sleigh, space)
}

fn at(space: &Rc<AddrSpace>, offset: usize) -> Address {
    Address::new(Rc::clone(space), BASE + offset as u64)
}

/// Raw structured decode of the sample: `(length, mnemonic, body)`.
const EXPECTED: &[(i32, &str, &str)] = &[
    (1, "PUSH", "RBP"),
    (3, "MOV", "RBP,RSP"),
    (4, "SUB", "RSP,0x20"),
    (4, "MOV", "RAX,qword ptr [RBP + 0x8]"),
    (3, "ADD", "RAX,RCX"),
    (2, "JZ", "0x1016"),
    (5, "CALL", "0x1026"),
    (1, "LEAVE", ""),
    (1, "RET", ""),
    (3, "MOVZX", "EAX,AL"),
    (4, "PXOR", "XMM0, XMM0"),
    (8, "LEA", "RAX,[0x10 + RCX*0x4]"),
    (7, "MOV", "dword ptr [RBX + RCX*0x4],0x1"),
];

#[test]
fn x86_64_spec_decodes_the_probe_sequence_in_long_mode() {
    let (sleigh, space) = engine(SAMPLE, true);
    let mut offset = 0usize;
    for &(length, mnemonic, body) in EXPECTED {
        let assembly = sleigh
            .print_assembly_structured(&at(&space, offset))
            .expect("decode sample instruction");
        assert_eq!(assembly.length, length, "{mnemonic} {body}");
        assert_eq!(assembly.mnemonic, mnemonic, "at offset {offset}");
        assert_eq!(assembly.body, body, "at offset {offset}");
        offset += length as usize;
    }
    assert_eq!(offset, SAMPLE.len());
}

#[test]
fn the_pspec_context_defaults_are_required_for_64_bit_decode() {
    // Without the context, the same SLA is in 16-bit/compatibility mode: `0x55`
    // is `PUSH BP`, not `PUSH RBP`.
    let (sleigh, space) = engine(&SAMPLE[..1], false);
    let assembly = sleigh
        .print_assembly_structured(&at(&space, 0))
        .expect("decode without context");
    assert_eq!(assembly.body, "BP", "16-bit default unexpectedly changed");

    let (sleigh, space) = engine(&SAMPLE[..1], true);
    let assembly = sleigh
        .print_assembly_structured(&at(&space, 0))
        .expect("decode with context");
    assert_eq!(assembly.body, "RBP", "x86-64 context defaults not applied");
}

#[derive(Default)]
struct Ops {
    count: usize,
    opcodes: Vec<OpCode>,
}

impl PcodeEmit for Ops {
    fn dump(
        &mut self,
        _addr: &Address,
        opcode: OpCode,
        _outvar: Option<&VarnodeData>,
        _vars: &[VarnodeData],
    ) {
        self.count += 1;
        self.opcodes.push(opcode);
    }
}

#[test]
fn the_same_x86_64_engine_can_emit_raw_pcode() {
    let (sleigh, space) = engine(SAMPLE, true);
    let mut operations = Ops::default();
    let length = sleigh
        .one_instruction(&mut operations, &at(&space, 8))
        .expect("lift mov rax, [rbp+8]");
    assert_eq!(length, 4);
    assert!(
        operations.count > 0,
        "SLEIGH produced no p-code for a memory load"
    );
    assert!(
        operations.opcodes.contains(&OpCode::CPUI_LOAD),
        "expected a LOAD p-code op, got {:?}",
        operations.opcodes
    );

    let mut operations = Ops::default();
    let length = sleigh
        .one_instruction(&mut operations, &at(&space, 12))
        .expect("lift add rax, rcx");
    assert_eq!(length, 3);
    assert!(operations.count > 0, "SLEIGH produced no p-code for ADD");
}
