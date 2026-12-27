// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Instruction decoding and the unified instruction model.
//!
//! x86/x86-64 use the pure-Rust SLEIGH runtime ([`kuna_sleigh`], Apache-2.0, vendored
//! under `vendor/kuna`); AArch64 uses yaxpeax-arm. Both feed the same [`DecodedInsn`]
//! shape for the analysis, IR and UI layers.
//!
//! Part of ReCraft. See `docs/DESIGN.md` (§5) for the architecture.

#![forbid(unsafe_code)]

pub mod aarch64;
pub mod neutral;
pub mod x86_format;
pub mod x86_kuna;

pub use aarch64::decode_aarch64;
pub use neutral::{DecodedInsn, DecodedOperand, ShiftKind, condition_name};
pub use x86_format::{Formatter, Symbols};

/// Decoding mode / bitness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// 32-bit protected mode (`x86`).
    X86,
    /// 64-bit long mode (`x86-64`).
    X64,
}

impl Mode {
    #[inline]
    pub const fn bitness(self) -> u32 {
        match self {
            Mode::X86 => 32,
            Mode::X64 => 64,
        }
    }

    #[inline]
    pub const fn pointer_size(self) -> usize {
        match self {
            Mode::X86 => 4,
            Mode::X64 => 8,
        }
    }

    #[inline]
    pub const fn is_64(self) -> bool {
        matches!(self, Mode::X64)
    }

    #[inline]
    pub const fn from_is_64(is_64: bool) -> Self {
        if is_64 { Mode::X64 } else { Mode::X86 }
    }
}

/// Control-flow classification of one instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FlowKind {
    /// Falls through to the next instruction.
    Next,
    /// `jmp rel` (direct branch).
    UnconditionalBranch,
    /// `jmp reg/mem` (computed branch).
    IndirectBranch,
    /// `jcc rel` (conditional branch).
    ConditionalBranch,
    /// `call rel` (direct call).
    Call,
    /// `call reg/mem` (computed call).
    IndirectCall,
    /// `ret` / `retn` / `retf` / `iret`.
    Return,
    /// `int` / `int3` / `syscall` / `sysenter`.
    Interrupt,
    /// `ud2`, `hlt`, and other trap/exception instructions.
    Trap,
    /// Bytes that do not decode to a valid instruction.
    Invalid,
}

impl FlowKind {
    /// Whether execution can continue at the next address after this instruction.
    #[inline]
    pub const fn may_fall_through(self) -> bool {
        matches!(
            self,
            FlowKind::Next
                | FlowKind::ConditionalBranch
                | FlowKind::Call
                | FlowKind::IndirectCall
                | FlowKind::Interrupt
        )
    }

    /// Whether this instruction transfers control to another address.
    #[inline]
    pub const fn is_branch(self) -> bool {
        matches!(
            self,
            FlowKind::UnconditionalBranch
                | FlowKind::IndirectBranch
                | FlowKind::ConditionalBranch
                | FlowKind::Call
                | FlowKind::IndirectCall
                | FlowKind::Return
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_reports_pointer_width() {
        assert_eq!(Mode::X86.pointer_size(), 4);
        assert_eq!(Mode::X64.pointer_size(), 8);
        assert!(Mode::from_is_64(true).is_64());
    }

    #[test]
    fn flow_fallthrough_matches_control_transfer() {
        assert!(FlowKind::ConditionalBranch.may_fall_through());
        assert!(!FlowKind::UnconditionalBranch.may_fall_through());
        assert!(FlowKind::Call.is_branch());
    }
}
