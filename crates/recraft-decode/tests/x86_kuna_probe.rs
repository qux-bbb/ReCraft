// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Kuna x86 decoder integration checks.

use recraft_common::Address;
use recraft_decode::Mode;
use recraft_decode::x86_kuna::decode_x86_full;

const SAMPLE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8b, 0x45, 0x08, 0x48, 0x01, 0xc8, 0x74,
    0x05, 0xe8, 0x10, 0x00, 0x00, 0x00, 0xc9, 0xc3, 0x0f, 0xb6, 0xc0, 0x66, 0x0f, 0xef, 0xc0, 0x48,
    0x8d, 0x04, 0x8d, 0x10, 0x00, 0x00, 0x00, 0xc7, 0x04, 0x8b, 0x01, 0x00, 0x00, 0x00,
];

#[test]
fn x86_64_sample_decodes_with_lengths_and_display_text() {
    let expected = [
        (1usize, "push", "rbp"),
        (3, "mov", "rbp,rsp"),
        (4, "sub", "rsp,0x20"),
        (4, "mov", "rax,qword ptr [rbp + 0x8]"),
        (3, "add", "rax,rcx"),
        (2, "jz", "0x1016"),
        (5, "call", "0x1026"),
        (1, "leave", ""),
        (1, "ret", ""),
        (3, "movzx", "eax,al"),
        (4, "pxor", "xmm0, xmm0"),
        (8, "lea", "rax,[0x10 + rcx*0x4]"),
        (7, "mov", "dword ptr [rbx + rcx*0x4],0x1"),
    ];
    let mut offset = 0usize;
    for (length, mnemonic, body) in expected {
        let addr = Address::new(0x1000 + offset as u64);
        let insn = decode_x86_full(&SAMPLE[offset..], addr, Mode::X64).expect("Kuna decode");
        assert_eq!(insn.decoded.len as usize, length, "length at +{offset:#x}");
        assert_eq!(insn.display_mnemonic, mnemonic, "mnemonic at +{offset:#x}");
        assert_eq!(insn.display_body, body, "body at +{offset:#x}");
        offset += length;
    }
    assert_eq!(offset, SAMPLE.len());
}

#[test]
fn x86_64_flow_and_branch_targets_are_classified() {
    let jz = decode_x86_full(&SAMPLE[15..], Address::new(0x100f), Mode::X64).expect("jz");
    assert_eq!(jz.decoded.mnemonic, "je");
    assert_eq!(jz.decoded.branch_target, Some(Address::new(0x1016)));
    assert_eq!(jz.decoded.flow, recraft_decode::FlowKind::ConditionalBranch);
    let call = decode_x86_full(&SAMPLE[17..], Address::new(0x1011), Mode::X64).expect("call");
    assert_eq!(call.decoded.branch_target, Some(Address::new(0x1026)));
    assert_eq!(call.decoded.flow, recraft_decode::FlowKind::Call);
}

#[test]
fn x86_32_spec_decodes_a_32bit_sequence() {
    let bytes = [0x55, 0x89, 0xe5, 0x83, 0xec, 0x10, 0x8d, 0x41, 0x01, 0xc3];
    let expected = [
        (1usize, "push", "ebp"),
        (2, "mov", "ebp,esp"),
        (3, "sub", "esp,0x10"),
        (3, "lea", "eax,[ecx + 0x1]"),
        (1, "ret", ""),
    ];
    let mut offset = 0usize;
    for (length, mnemonic, body) in expected {
        let addr = Address::new(0x401000 + offset as u64);
        let insn = decode_x86_full(&bytes[offset..], addr, Mode::X86).expect("Kuna x86 decode");
        assert_eq!(insn.mode, Mode::X86);
        assert_eq!(insn.decoded.len as usize, length, "length at +{offset:#x}");
        assert_eq!(insn.decoded.mnemonic, mnemonic, "mnemonic at +{offset:#x}");
        assert_eq!(insn.display_body, body, "body at +{offset:#x}");
        offset += length;
    }
    assert_eq!(offset, bytes.len());
}
