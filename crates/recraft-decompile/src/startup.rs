// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! `main` detection.
//!
//! A statically linked MSVC program carries no `main` symbol, but its CRT startup calls it in a
//! fixed shape: `argc`, `argv` and `envp` are loaded into `ecx`/`rdx`/`r8`, the call's return
//! and matching that shape names `main` the way a signature database would — the difference is
//! that this needs no bytes from a particular CRT build.

use recraft_common::Address;
use recraft_core::Session;
use recraft_decode::{DecodedInsn, DecodedOperand};

const MAX_HOPS: usize = 3;
/// How many instructions to scan inside the startup function.
const MAX_SCAN: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// Console program: the startup passes `argc`/`argv`/`envp`.
    Main,
    /// GUI program: the startup passes `hInstance`/`hPrevInstance`/`lpCmdLine`/`nShowCmd`.
    WinMain,
    /// DLL: the startup passes `hinstDLL`/`fdwReason`/`lpvReserved`.
    DllMain,
}

impl EntryKind {
    pub fn name(self) -> &'static str {
        match self {
            EntryKind::Main => "main",
            EntryKind::WinMain => "WinMain",
            EntryKind::DllMain => "DllMain",
        }
    }
}

///
/// (`mainCRTStartup` → `__scrt_common_main_seh`), so the search starts by following those
/// jumps and then looks for the `argc`/`argv`/`envp` call.
pub fn find_entry(session: &mut Session) -> Option<(Address, EntryKind)> {
    let mut start = session.entry_point();
    for _ in 0..MAX_HOPS {
        let Some(next) = tail_jump(session, start) else {
            break;
        };
        start = next;
    }
    candidate_in(session, start).or_else(|| {
        recraft_analysis::find_delphi_main(session, session.entry_point())
            .map(|main| (main, EntryKind::Main))
    })
}

/// The target of a function's last instruction, when that instruction is a `jmp` (tail call).
fn tail_jump(session: &mut Session, start: Address) -> Option<Address> {
    let end = function_end(session, start)?;
    let mut address = start;
    let mut last = None;
    while address < end {
        let Some(insn) = session.decoded_at(address).ok().flatten() else {
            break;
        };
        address = Address::new(address.get().saturating_add(u64::from(insn.len)));
        last = Some(insn);
    }
    let insn = last?;
    if insn.mnemonic != "jmp" {
        return None;
    }
    insn.branch_target
}

/// The end address of the function starting at `start`.
fn function_end(session: &Session, start: Address) -> Option<Address> {
    session
        .functions()
        .ok()?
        .into_iter()
        .find(|function| function.start == start)
        .map(|function| function.end)
}

fn candidate_in(session: &mut Session, start: Address) -> Option<(Address, EntryKind)> {
    // The startup is usually a known function; when discovery missed it (a stub the
    // analyzer folded away), scan a bounded window instead.
    let end = function_end(session, start)
        .unwrap_or_else(|| Address::new(start.get().saturating_add(0x1000)));
    let mut instructions = Vec::new();
    let mut address = start;
    while address < end && instructions.len() < MAX_SCAN {
        let Some(insn) = session.decoded_at(address).ok().flatten() else {
            break;
        };
        address = Address::new(address.get().saturating_add(u64::from(insn.len)));
        instructions.push(insn);
    }
    for index in 1..instructions.len().saturating_sub(2) {
        let call = &instructions[index];
        if call.mnemonic != "call" {
            continue;
        }
        let Some(target) = call.branch_target else {
            continue;
        };
        // The return value is saved and the exit path runs immediately after: that is the
        // startup calling the program's entry.
        if !saves_return(&instructions[index + 1]) {
            continue;
        }
        if instructions[index + 2].mnemonic != "call" {
            continue;
        }
        let Some(kind) = classify(&instructions[..index]) else {
            continue;
        };
        return Some((target, kind));
    }
    // A DLL startup (`_DllMainCRTStartup`) calls `DllMain` instead: the BOOL result is
    // tested right after the call rather than saved.
    for index in 1..instructions.len().saturating_sub(1) {
        let call = &instructions[index];
        if call.mnemonic != "call" {
            continue;
        }
        let Some(target) = call.branch_target else {
            continue;
        };
        let after = &instructions[index + 1..(index + 5).min(instructions.len())];
        if !after.iter().any(tests_return) {
            continue;
        }
        if !sets_third_argument(&instructions[..index]) {
            continue;
        }
        return Some((target, EntryKind::DllMain));
    }
    None
}

/// Whether the argument setup before the call matches a console or a GUI entry.
fn classify(before: &[DecodedInsn]) -> Option<EntryKind> {
    let window = &before[before.len().saturating_sub(8)..];
    let mut writes_ecx = false;
    let mut writes_rcx = false;
    let mut writes_r9 = false;
    for insn in window {
        if !writes_first_operand(insn) {
            continue;
        }
        match first_register_name(insn) {
            Some("ecx") => writes_ecx = true,
            Some("rcx") => writes_rcx = true,
            Some("r9" | "r9d") => writes_r9 = true,
            _ => {}
        }
    }
    // `main(argc, argv, envp)`: `argc` is a 32-bit `ecx` load.
    if writes_ecx && !writes_rcx {
        return Some(EntryKind::Main);
    }
    // `WinMain(hInstance, hPrevInstance, lpCmdLine, nShowCmd)`: a 64-bit `rcx` and a fourth
    // argument in `r9`.
    if writes_rcx && writes_r9 {
        return Some(EntryKind::WinMain);
    }
    None
}

/// Whether the instruction writes its first operand (a rough "this sets the register" test).
fn first_register_name(insn: &DecodedInsn) -> Option<&str> {
    match insn.operands.first()? {
        DecodedOperand::Register { name, .. } => Some(name),
        _ => None,
    }
}

fn writes_first_operand(insn: &DecodedInsn) -> bool {
    matches!(
        insn.mnemonic.as_str(),
        "mov" | "movzx" | "movsx" | "lea" | "xor" | "add" | "sub" | "and" | "or" | "movsxd"
    ) && first_register_name(insn).is_some()
}

/// Whether the instruction tests the call's return value (`test eax, eax`).
fn tests_return(insn: &DecodedInsn) -> bool {
    insn.mnemonic == "test" && insn.operands.len() >= 2 && first_register_name(insn) == Some("eax")
}

/// Whether the third argument (`r8`) is set shortly before the call.
fn sets_third_argument(before: &[DecodedInsn]) -> bool {
    let window = &before[before.len().saturating_sub(8)..];
    window
        .iter()
        .any(|insn| writes_first_operand(insn) && first_register_name(insn) == Some("r8"))
}

/// Whether the instruction saves the call's return value (`mov r32, eax`).
fn saves_return(insn: &DecodedInsn) -> bool {
    if insn.mnemonic != "mov" || insn.operands.len() < 2 {
        return false;
    }
    if !matches!(
        insn.operands.get(1),
        Some(DecodedOperand::Register { name, .. }) if name == "eax"
    ) {
        return false;
    }
    matches!(
        insn.operands.first(),
        Some(DecodedOperand::Register { size: 4, .. })
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use recraft_core::Session;

    fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    /// Minimal PE32 whose entry stub calls InitExe and falls into the Delphi inline main
    /// block (`xor eax,eax; push ebp; push handler; push fs:[eax]; mov fs:[eax],esp`).
    fn delphi_pe32() -> Vec<u8> {
        const TEXT_RAW: usize = 0x400;
        let mut text = vec![0xccu8; 0x40];
        text[..0x1c].copy_from_slice(&[
            0x55, 0x8b, 0xec, 0xb8, 0x80, 0x10, 0x40, 0x00, 0xe8, 0x23, 0x00, 0x00, 0x00, 0x33,
            0xc0, 0x55, 0x68, 0x30, 0x10, 0x40, 0x00, 0x64, 0xff, 0x30, 0x64, 0x89, 0x20, 0xc3,
        ]);
        text[0x30] = 0xc3;
        let mut bytes = vec![0u8; TEXT_RAW + text.len()];
        bytes[..2].copy_from_slice(b"MZ");
        put_u32(&mut bytes, 0x3c, 0x80);
        bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
        put_u16(&mut bytes, 0x84, 0x014c);
        put_u16(&mut bytes, 0x86, 1);
        put_u16(&mut bytes, 0x94, 224);
        put_u16(&mut bytes, 0x96, 0x0102);
        let optional = 0x98;
        put_u16(&mut bytes, optional, 0x10b);
        put_u32(&mut bytes, optional + 16, 0x1000);
        put_u32(&mut bytes, optional + 28, 0x0040_0000);
        put_u32(&mut bytes, optional + 32, 0x1000);
        put_u32(&mut bytes, optional + 36, 0x200);
        put_u32(&mut bytes, optional + 56, 0x2000);
        put_u32(&mut bytes, optional + 60, TEXT_RAW as u32);
        put_u16(&mut bytes, optional + 68, 3);
        put_u32(&mut bytes, optional + 92, 16);
        let section = optional + 224;
        bytes[section..section + 5].copy_from_slice(b".text");
        put_u32(&mut bytes, section + 8, text.len() as u32);
        put_u32(&mut bytes, section + 12, 0x1000);
        put_u32(&mut bytes, section + 16, text.len() as u32);
        put_u32(&mut bytes, section + 20, TEXT_RAW as u32);
        put_u32(&mut bytes, section + 36, 0x6000_0020);
        bytes[TEXT_RAW..].copy_from_slice(&text);
        bytes
    }

    #[test]
    fn delphi_inline_main_is_found_and_named() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("delphi.rcraft");
        let bytes = delphi_pe32();
        let mut session = Session::create(&project, &bytes, &mut |_, _| {}, &|| false).unwrap();
        let result = recraft_analysis::analyze(&mut session).unwrap();
        recraft_analysis::persist(&mut session, &result).unwrap();
        let main = Address::new(0x40100d);
        assert_eq!(find_entry(&mut session), Some((main, EntryKind::Main)));
        let report = crate::signature::apply_builtin(&mut session, false).unwrap();
        assert!(
            report
                .renamed
                .iter()
                .any(|(addr, name)| *addr == main && name == "main"),
            "renamed: {:?}",
            report.renamed
        );
        assert_eq!(session.addr_of_name("main").unwrap(), Some(main));
    }
}
