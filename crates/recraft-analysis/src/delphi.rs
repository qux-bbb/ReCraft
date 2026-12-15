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
use recraft_core::{Format, Session};
use recraft_decode::Insn;
use recraft_decode::iced_x86::{Mnemonic, OpKind, Register};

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

    let mut previous: Option<Insn> = None;
    let mut address = entry;
    for _ in 0..MAX_STUB_INSTRUCTIONS {
        let insn = session.insn_at(address).ok().flatten()?;
        if insn.is_invalid() {
            return None;
        }
        if insn.mnemonic() == Mnemonic::Call
            && previous.is_some_and(is_init_table_load)
            && previous.is_some_and(|load| load.next_addr() == insn.addr())
        {
            let continuation = insn.next_addr();
            let in_code = segments
                .iter()
                .any(|segment| segment.perm.is_executable() && segment.contains(continuation));
            if in_code && opens_with_seh_frame(session, continuation, &segments) {
                return Some(continuation);
            }
        }
        previous = Some(insn);
        let next = insn.next_addr();
        if next <= address {
            break;
        }
        address = next;
    }
    None
}

/// `mov eax, imm32`: the compiler loads the address of `TInitTable` before calling InitExe.
fn is_init_table_load(insn: Insn) -> bool {
    insn.mnemonic() == Mnemonic::Mov
        && insn.op_count() >= 2
        && insn.op_kind(0) == OpKind::Register
        && insn.op_register(0) == Register::EAX
        && matches!(
            insn.op_kind(1),
            OpKind::Immediate32 | OpKind::Immediate32to64
        )
        && insn.instruction().immediate(1) != 0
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
        let Some(insn) = session.insn_at(address).ok().flatten() else {
            break;
        };
        if insn.is_invalid() {
            break;
        }
        match insn.mnemonic() {
            Mnemonic::Push => {
                if insn.op_count() > 0 && insn.op_kind(0) == OpKind::Register {
                    saw_saved_frame |= insn.op_register(0) == Register::EBP;
                } else if insn.memory_segment() == Register::FS {
                    saw_fs_push = true;
                } else if let Some(target) = pushed_immediate(&insn) {
                    saw_handler |= segments.iter().any(|segment| {
                        segment.perm.is_executable()
                            && target >= segment.range.start.get()
                            && target < segment.range.end.get()
                    });
                }
            }
            Mnemonic::Mov
                if insn.op_count() >= 2
                    && insn.op_kind(0) == OpKind::Memory
                    && insn.memory_segment() == Register::FS
                    && insn.op_kind(1) == OpKind::Register
                    && insn.op_register(1) == Register::ESP =>
            {
                saw_fs_install = true;
            }
            _ => {}
        }
        if saw_saved_frame && saw_handler && saw_fs_push && saw_fs_install {
            return true;
        }
        let next = insn.next_addr();
        if next <= address {
            break;
        }
        address = next;
    }
    false
}

fn pushed_immediate(insn: &Insn) -> Option<u64> {
    match insn.op_kind(0) {
        OpKind::Immediate8to32 => Some(u64::from(insn.immediate8to32() as u32)),
        OpKind::Immediate32 => Some(u64::from(insn.immediate32())),
        OpKind::Immediate32to64 => Some(insn.immediate32to64() as u64),
        OpKind::Immediate64 => Some(insn.immediate64()),
        _ => None,
    }
}
