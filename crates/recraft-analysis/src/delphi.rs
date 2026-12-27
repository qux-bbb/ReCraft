// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Delphi entry-point recognition.
//!
//! Delphi compiles the project's `main` block inline after the startup call:
//!
//! ```text
//!   mov eax, offset InitTable
//!   call @InitExe
//! main:
//!   xor eax, eax
//!   push ebp
//!   push offset handler
//!   push dword ptr fs:[eax]
//!   mov fs:[eax], esp
//!   ...
//! ```
//!
//! The `call` returns into the project's main block, which is not a separately linked
//! function. Without splitting there, `start` is one huge function and no `main` exists in
//! the function list. The recognizer is deliberately narrow (PE32, startup `mov eax, imm32`
//! immediately followed by the call, and an SEH frame at the continuation).

use recraft_common::Address;
use recraft_core::{Format, Session, SessionView};
use recraft_decode::x86_kuna::X86KunaInsn;
use recraft_decode::{DecodedInsn, DecodedOperand, FlowKind};

/// Instructions inspected in the entry stub before giving up on the startup call.
const MAX_STUB_INSTRUCTIONS: usize = 96;
/// Instructions inspected for the SEH frame that opens the inline main block.
const MAX_FRAME_INSTRUCTIONS: usize = 20;

/// Return the address of Delphi's inline project-main block, when the entry stub matches.
pub fn find_delphi_main(session: &mut Session, entry: Address) -> Option<Address> {
    if session.format() != Format::Pe || session.mode().is_64() {
        return None;
    }
    let segments = session.segments().to_vec();
    if !segments
        .iter()
        .any(|segment| segment.perm.is_executable() && segment.contains(entry))
    {
        return None;
    }

    let mut previous: Option<X86KunaInsn> = None;
    let mut address = entry;
    for _ in 0..MAX_STUB_INSTRUCTIONS {
        let insn = session.x86_kuna_insn_at(address).ok().flatten()?;
        if insn.decoded.flow == FlowKind::Invalid {
            return None;
        }
        if insn.decoded.mnemonic == "call"
            && previous.as_ref().is_some_and(is_init_table_load)
            && previous
                .as_ref()
                .is_some_and(|load| next_addr(&load.decoded) == insn.decoded.addr)
        {
            let continuation = next_addr(&insn.decoded);
            let in_code = segments
                .iter()
                .any(|segment| segment.perm.is_executable() && segment.contains(continuation));
            if in_code && opens_with_seh_frame(session, continuation, &segments) {
                return Some(continuation);
            }
        }
        let next = next_addr(&insn.decoded);
        previous = Some(insn);
        if next <= address {
            break;
        }
        address = next;
    }
    None
}

fn next_addr(insn: &DecodedInsn) -> Address {
    Address::new(insn.addr.get().saturating_add(u64::from(insn.len)))
}

/// `mov eax, imm32`: the compiler loads the address of `TInitTable` before calling InitExe.
fn is_init_table_load(insn: &X86KunaInsn) -> bool {
    let decoded = &insn.decoded;
    decoded.mnemonic == "mov"
        && matches!(
            decoded.operands.first(),
            Some(DecodedOperand::Register { name, .. }) if name == "eax"
        )
        && matches!(
            decoded.operands.get(1),
            Some(DecodedOperand::Immediate(value)) if *value != 0
        )
}

/// The inline main block opens with the SEH frame the compiler emits for its outermost
/// `try`/`finally`. Requiring it keeps the recognizer from splitting ordinary CRT startup
/// calls that merely continue with more stub code.
fn opens_with_seh_frame(
    session: &mut Session,
    start: Address,
    segments: &[recraft_core::Segment],
) -> bool {
    let mut saw_saved_frame = false;
    let mut saw_handler = false;
    let mut saw_fs_push = false;
    let mut saw_fs_install = false;
    let mut address = start;
    for _ in 0..MAX_FRAME_INSTRUCTIONS {
        let Some(insn) = session.x86_kuna_insn_at(address).ok().flatten() else {
            break;
        };
        let decoded = &insn.decoded;
        if decoded.flow == FlowKind::Invalid {
            break;
        }
        match decoded.mnemonic.as_str() {
            "push" => match decoded.operands.first() {
                Some(DecodedOperand::Register { name, .. }) => {
                    saw_saved_frame |= name == "ebp";
                }
                Some(DecodedOperand::Memory { .. })
                    if insn.segment_prefix.as_deref() == Some("fs") =>
                {
                    saw_fs_push = true;
                }
                Some(DecodedOperand::Immediate(target)) => {
                    let target = *target as u64;
                    saw_handler |= segments.iter().any(|segment| {
                        segment.perm.is_executable()
                            && target >= segment.range.start.get()
                            && target < segment.range.end.get()
                    });
                }
                _ => {}
            },
            "mov"
                if decoded.operands.len() >= 2
                    && matches!(
                        decoded.operands.first(),
                        Some(DecodedOperand::Memory { .. })
                    )
                    && insn.segment_prefix.as_deref() == Some("fs")
                    && matches!(
                        decoded.operands.get(1),
                        Some(DecodedOperand::Register { name, .. }) if name == "esp"
                    ) =>
            {
                saw_fs_install = true;
            }
            _ => {}
        }
        if saw_saved_frame && saw_handler && saw_fs_push && saw_fs_install {
            return true;
        }
        let next = next_addr(decoded);
        if next <= address {
            break;
        }
        address = next;
    }
    false
}
