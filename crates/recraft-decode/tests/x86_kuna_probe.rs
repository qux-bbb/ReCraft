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
use std::time::Instant;

use kuna_base::address::Address;
use kuna_base::error::KunaResult;
use kuna_base::space::AddrSpace;
use kuna_num::opcodes::OpCode;
use kuna_num::pcoderaw::VarnodeData;
use kuna_sleigh::globalcontext::ContextInternal;
use kuna_sleigh::kuna_operandpieces::{PieceKind, StructuredAssembly};
use kuna_sleigh::loadimage::LoadImage;
use kuna_sleigh::sleigh::Sleigh;
use kuna_sleigh::translate::{PcodeEmit, Translate};
use recraft_decode::iced_x86::{Decoder, DecoderOptions, FlowControl};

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
    engine_at(bytes, configure_x86_64, BASE)
}

fn engine_at(bytes: &[u8], configure_x86_64: bool, base: u64) -> (Sleigh, Rc<AddrSpace>) {
    let spec = std::fs::read(spec_path()).expect("read vendored x86-64.sla");
    let mut sleigh = Sleigh::new(
        Box::new(ProbeImage {
            base,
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
    at_base(space, BASE, offset)
}

fn at_base(space: &Rc<AddrSpace>, base: u64, offset: usize) -> Address {
    Address::new(Rc::clone(space), base + offset as u64)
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

const CORPUS_TEXT: &[u8] = include_bytes!("fixtures/x86-corpus-text.bin");
const CORPUS_TEXT_VA: u64 = 0x1_4000_1000;

fn kuna_flow_class(assembly: &StructuredAssembly) -> &'static str {
    let mnemonic = assembly.mnemonic.as_str();
    match mnemonic {
        "CALL" if assembly.body.starts_with("0x") => "call",
        "CALL" => "indirect_call",
        "JMP" if assembly.body.starts_with("0x") => "jump",
        "JMP" => "indirect_jump",
        _ if mnemonic.starts_with("RET") || mnemonic.starts_with("IRET") => "return",
        _ if mnemonic.starts_with('J') || mnemonic.starts_with("LOOP") => "conditional",
        _ => "next",
    }
}

fn iced_flow_class(flow: FlowControl) -> Option<&'static str> {
    Some(match flow {
        FlowControl::Next => "next",
        FlowControl::UnconditionalBranch => "jump",
        FlowControl::IndirectBranch => "indirect_jump",
        FlowControl::ConditionalBranch => "conditional",
        FlowControl::Call => "call",
        FlowControl::IndirectCall => "indirect_call",
        FlowControl::Return => "return",
        _ => return None,
    })
}

/// Linear 64-bit sweep of `corpus.exe`'s `.text` (1,503 bytes, x64/cmake corpus).
///
/// iced-x86 is the current production decoder and therefore the oracle here: both
/// decoders start at the same virtual address, and every instruction must have the
/// same length. This is the basic invariant a Kuna x86 adapter would need before
/// branch targets, operands and lifting can even be compared.
#[test]
fn kuna_and_iced_agree_on_instruction_lengths_in_the_x64_corpus_text() {
    let (sleigh, space) = engine_at(CORPUS_TEXT, true, CORPUS_TEXT_VA);
    let mut decoder = Decoder::with_ip(64, CORPUS_TEXT, CORPUS_TEXT_VA, DecoderOptions::NONE);
    let mut offset = 0usize;
    let mut instructions = 0usize;
    let mut pcode_failures = Vec::new();
    let mut mismatch = None;
    let mut flow_mismatches = Vec::new();
    let mut flow_checked = 0usize;
    while offset < CORPUS_TEXT.len() {
        decoder.set_position(offset).expect("set decoder position");
        decoder.set_ip(CORPUS_TEXT_VA + offset as u64);
        let iced = decoder.decode();
        if iced.is_invalid() {
            // The section tail is alignment/padding (or data), not a decodable
            // instruction stream. The invariant is only claimed for the prefix both
            // decoders can sweep from the section start.
            break;
        }
        let length = iced.len();
        let address = at_base(&space, CORPUS_TEXT_VA, offset);
        let kuna = match sleigh.print_assembly_structured(&address) {
            Ok(assembly) => assembly,
            Err(error) => {
                mismatch = Some(format!("kuna error at +{offset:#x}: {error:?}"));
                break;
            }
        };
        if kuna.length as usize != length {
            mismatch = Some(format!(
                "length mismatch at +{offset:#x}: iced {length} {:?}, kuna {} {}",
                iced.mnemonic(),
                kuna.length,
                kuna.mnemonic
            ));
            break;
        }
        if let Some(iced_class) = iced_flow_class(iced.flow_control()) {
            let kuna_class = kuna_flow_class(&kuna);
            flow_checked += 1;
            if iced_class != kuna_class {
                if flow_mismatches.len() < 8 {
                    flow_mismatches.push(format!(
                        "flow at +{offset:#x}: iced {iced_class} {:?}, kuna {kuna_class} {} {}",
                        iced.mnemonic(),
                        kuna.mnemonic,
                        kuna.body
                    ));
                }
            } else if matches!(iced_class, "call" | "jump" | "conditional") {
                let kuna_target = kuna.pieces.iter().find_map(|piece| match &piece.kind {
                    PieceKind::Address { offset, .. } => Some(*offset),
                    _ => None,
                });
                let iced_target = iced.near_branch_target();
                if kuna_target != Some(iced_target) && flow_mismatches.len() < 8 {
                    flow_mismatches.push(format!(
                        "target at +{offset:#x}: iced {iced_target:#x}, kuna {kuna_target:?} ({} {})",
                        kuna.mnemonic, kuna.body
                    ));
                }
            }
        }
        let mut operations = Ops::default();
        match sleigh.one_instruction(&mut operations, &address) {
            Ok(pcode_length) if pcode_length as usize == length => {}
            Ok(pcode_length) => pcode_failures.push(format!(
                "p-code length {pcode_length} != {length} at +{offset:#x} ({})",
                kuna.mnemonic
            )),
            Err(error) => pcode_failures.push(format!(
                "p-code error at +{offset:#x} ({}): {error:?}",
                kuna.mnemonic
            )),
        }
        instructions += 1;
        offset += length;
    }
    assert!(mismatch.is_none(), "{}", mismatch.unwrap_or_default());
    assert!(offset > 1000, "sweep stopped too early at +{offset:#x}");
    assert!(
        instructions > 100,
        "only {instructions} instructions measured"
    );
    assert!(
        flow_mismatches.is_empty(),
        "flow mismatches (checked {flow_checked}): {flow_mismatches:?}"
    );
    println!("shadow sweep: {instructions} instructions, {offset} bytes");
    println!("flow/target checked: {flow_checked} instructions");
    assert!(
        pcode_failures.is_empty(),
        "{} p-code failures: {:?}",
        pcode_failures.len(),
        &pcode_failures[..pcode_failures.len().min(6)]
    );
}

/// Rough throughput comparison for the spike (not a CI gate).
///
/// iced-x86's `decode()` is compared with Kuna's structured decode
/// (`print_assembly_structured`, which also builds the text and operand pieces)
/// and with Kuna's p-code emission on the same 596 instruction boundaries.
/// Run in release:
///
/// ```text
/// cargo test -p recraft-decode --release --test x86_kuna_probe \
///     bench_kuna_vs_iced_decode -- --ignored --nocapture
/// ```
#[test]
#[ignore = "release-mode spike benchmark"]
fn bench_kuna_vs_iced_decode() {
    let (sleigh, space) = engine_at(CORPUS_TEXT, true, CORPUS_TEXT_VA);
    let mut decoder = Decoder::with_ip(64, CORPUS_TEXT, CORPUS_TEXT_VA, DecoderOptions::NONE);
    let mut boundaries = Vec::new();
    let mut offset = 0usize;
    while offset < CORPUS_TEXT.len() {
        decoder.set_position(offset).expect("set decoder position");
        decoder.set_ip(CORPUS_TEXT_VA + offset as u64);
        let instruction = decoder.decode();
        if instruction.is_invalid() {
            break;
        }
        boundaries.push((offset, instruction.len()));
        offset += instruction.len();
    }
    assert!(boundaries.len() > 500);

    // Warm up the SLEIGH caches and the iced lookup tables before timing.
    for &(offset, _) in &boundaries {
        let _ = sleigh
            .print_assembly_structured(&at_base(&space, CORPUS_TEXT_VA, offset))
            .expect("warm up Kuna decode");
    }
    let mut operations = Ops::default();
    let iterations = 200usize;

    let start = Instant::now();
    for _ in 0..iterations {
        let mut decoder = Decoder::with_ip(64, CORPUS_TEXT, CORPUS_TEXT_VA, DecoderOptions::NONE);
        for &(offset, length) in &boundaries {
            decoder.set_position(offset).expect("set decoder position");
            decoder.set_ip(CORPUS_TEXT_VA + offset as u64);
            let instruction = decoder.decode();
            assert_eq!(instruction.len(), length);
        }
    }
    let iced = start.elapsed();

    let start = Instant::now();
    for _ in 0..iterations {
        for &(offset, _) in &boundaries {
            let assembly = sleigh
                .print_assembly_structured(&at_base(&space, CORPUS_TEXT_VA, offset))
                .expect("Kuna decode");
            assert!(assembly.length > 0);
        }
    }
    let kuna = start.elapsed();

    let start = Instant::now();
    for _ in 0..iterations {
        for &(offset, _) in &boundaries {
            operations.count = 0;
            operations.opcodes.clear();
            let address = at_base(&space, CORPUS_TEXT_VA, offset);
            sleigh
                .one_instruction(&mut operations, &address)
                .expect("Kuna p-code");
        }
    }
    let pcode = start.elapsed();

    let decoded = boundaries.len() * iterations;
    println!(
        "shadow bench: {decoded} instructions ({} boundaries x {iterations})",
        boundaries.len()
    );
    println!(
        "  iced decode: {iced:?} ({:.0} ns/insn)",
        iced.as_nanos() as f64 / decoded as f64
    );
    println!(
        "  kuna structured decode: {kuna:?} ({:.0} ns/insn, {:.1}x iced)",
        kuna.as_nanos() as f64 / decoded as f64,
        kuna.as_nanos() as f64 / iced.as_nanos() as f64
    );
    println!(
        "  kuna pcode: {pcode:?} ({:.0} ns/insn, {:.1}x iced)",
        pcode.as_nanos() as f64 / decoded as f64,
        pcode.as_nanos() as f64 / iced.as_nanos() as f64
    );
}
