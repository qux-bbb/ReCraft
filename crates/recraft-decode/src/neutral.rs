// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Backend-neutral instruction description (ADR-015).
//!
//! Registers are names (`"rcx"`, `"x0"`), so x86's Kuna adapter and the AArch64 decoder
//! fill the same struct for analysis, CFG and rendering.

use recraft_common::Address;

use crate::FlowKind;

/// The kind of shift or extend applied to a register operand.
///
/// The names are the architectural spellings, lower-case; `amount` is the encoded immediate
/// (the shift count, not the scale multiplier).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShiftKind {
    Lsl,
    Lsr,
    Asr,
    Ror,
    Uxtb,
    Uxth,
    Uxtw,
    Uxtx,
    Sxtb,
    Sxth,
    Sxtw,
    Sxtx,
}

impl ShiftKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lsl => "lsl",
            Self::Lsr => "lsr",
            Self::Asr => "asr",
            Self::Ror => "ror",
            Self::Uxtb => "uxtb",
            Self::Uxth => "uxth",
            Self::Uxtw => "uxtw",
            Self::Uxtx => "uxtx",
            Self::Sxtb => "sxtb",
            Self::Sxth => "sxth",
            Self::Sxtw => "sxtw",
            Self::Sxtx => "sxtx",
        }
    }
}

/// Architectural condition-code name for an A64 condition code (`eq` = 0).
pub fn condition_name(code: u8) -> &'static str {
    match code & 0xf {
        0 => "eq",
        1 => "ne",
        2 => "hs",
        3 => "lo",
        4 => "mi",
        5 => "pl",
        6 => "vs",
        7 => "vc",
        8 => "hi",
        9 => "ls",
        10 => "ge",
        11 => "lt",
        12 => "gt",
        13 => "le",
        14 => "al",
        _ => "nv",
    }
}

/// One operand of a decoded instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedOperand {
    /// A register operand, by name and width in bytes.
    Register { name: String, size: u8 },
    /// An immediate value (already sign-extended by the decoder).
    Immediate(i64),
    /// A memory operand: `base + index * scale + disp`, `size` bytes wide.
    Memory {
        base: Option<String>,
        index: Option<String>,
        scale: u8,
        disp: i64,
        size: u8,
        /// A64 pre-index write-back (`[x1, #0x10]!`). The effective address includes
        /// `disp`; afterwards the base register is set to it. Post-index write-back is
        /// carried by the separate immediate operand that follows the memory operand.
        writeback: bool,
    },
    /// A direct branch target (relative call/jump).
    NearBranch(Address),
    /// A shift/extend modifier that follows a register operand (A64 `add x0, x1, x2, lsl #1`).
    Shift { kind: ShiftKind, amount: u8 },
    /// An A64 condition code (`eq` = 0, `ne` = 1, …), when the backend exposes it.
    Condition(u8),
    /// Backend text this model does not classify yet; shown verbatim and ignored by lifters.
    Raw(String),
}

/// A decoded instruction as any backend can describe it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedInsn {
    pub addr: Address,
    /// Instruction length in bytes.
    pub len: u8,
    /// Backend mnemonic, lower-case (`"mov"`, `"add"`, `"b.eq"`).
    pub mnemonic: String,
    pub flow: FlowKind,
    /// Direct branch target, when the instruction transfers control to a constant address.
    pub branch_target: Option<Address>,
    pub operands: Vec<DecodedOperand>,
    /// Registers the instruction reads (explicit and implicit), de-duplicated.
    pub reads: Vec<String>,
    /// Registers the instruction writes (explicit and implicit), de-duplicated.
    pub writes: Vec<String>,
}

impl DecodedInsn {
    /// Address of the following instruction (instruction end).
    pub fn next_addr(&self) -> Address {
        Address::new(self.addr.get().saturating_add(u64::from(self.len)))
    }

    /// The direct (base/index-free or RIP-relative) memory target.
    pub fn direct_memory_address(&self) -> Option<u64> {
        self.operands.iter().find_map(|operand| match operand {
            DecodedOperand::Memory {
                base,
                index: None,
                disp,
                ..
            } if matches!(base.as_deref(), None | Some("rip")) => Some(*disp as u64),
            _ => None,
        })
    }

    /// Indexed absolute/RIP-relative memory, i.e. `[table + index*scale]`.
    pub fn indexed_table_address(&self) -> Option<(u64, u32)> {
        self.operands.iter().find_map(|operand| match operand {
            DecodedOperand::Memory {
                base,
                index: Some(_),
                scale,
                disp,
                ..
            } if matches!(base.as_deref(), None | Some("rip")) => {
                Some((*disp as u64, u32::from(*scale)))
            }
            _ => None,
        })
    }

    /// Width of the first memory operand, in bytes.
    pub fn memory_operand_size(&self) -> Option<u8> {
        self.operands.iter().find_map(|operand| match operand {
            DecodedOperand::Memory { size, .. } => Some(*size),
            _ => None,
        })
    }

    /// Addresses this instruction's operands name as data: a direct/RIP-relative
    /// memory target, an indexed table base, or a wide immediate.
    pub fn data_operand_addresses(&self) -> Vec<u64> {
        let mut addresses = Vec::new();
        if let Some(target) = self.direct_memory_address() {
            addresses.push(target);
        } else if let Some((table, _)) = self.indexed_table_address() {
            addresses.push(table);
        }
        for operand in &self.operands {
            if let DecodedOperand::Immediate(value) = operand {
                let value = *value as u64;
                if value >= 0x1_0000 {
                    addresses.push(value);
                }
            }
        }
        addresses
    }

    /// Operands rendered in either syntax (registers as named by the backend, immediates as
    /// `#0x…`, direct targets as absolute addresses).
    pub fn operand_text(&self) -> String {
        self.operands
            .iter()
            .map(|operand| match operand {
                DecodedOperand::Register { name, .. } => name.clone(),
                DecodedOperand::Immediate(value) if *value < 0 => {
                    format!("#-0x{:x}", value.unsigned_abs())
                }
                DecodedOperand::Immediate(value) => format!("#0x{value:x}"),
                DecodedOperand::Memory {
                    base,
                    index,
                    scale,
                    disp,
                    writeback,
                    ..
                } => {
                    let mut text = String::from("[");
                    if let Some(base) = base {
                        text.push_str(base);
                    }
                    if let Some(index) = index {
                        text.push_str(&format!(", {index}"));
                        if *scale > 1 {
                            text.push_str(&format!(", lsl #{}", scale.trailing_zeros()));
                        }
                    }
                    if *disp != 0 {
                        if *disp < 0 {
                            text.push_str(&format!(", #-{:#x}", disp.unsigned_abs()));
                        } else {
                            text.push_str(&format!(", #{disp:#x}"));
                        }
                    }
                    text.push(']');
                    if *writeback {
                        text.push('!');
                    }
                    text
                }
                DecodedOperand::NearBranch(target) => format!("{:#x}", target.get()),
                DecodedOperand::Shift { kind, amount } => {
                    format!("{} #{amount:#x}", kind.as_str())
                }
                DecodedOperand::Condition(code) => condition_name(*code).to_owned(),
                DecodedOperand::Raw(text) => text.clone(),
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Mode, x86_kuna::decode_x86};

    fn neutral(bytes: &[u8]) -> DecodedInsn {
        decode_x86(bytes, Address::new(0x1000), Mode::X64).expect("decodes")
    }

    #[test]
    fn a_register_write_names_its_source_and_destination() {
        // mov rcx, [rsp+8]
        let insn = neutral(&[0x48, 0x8b, 0x4c, 0x24, 0x08]);
        assert_eq!(insn.addr, Address::new(0x1000));
        assert_eq!(insn.len, 5);
        assert_eq!(insn.mnemonic, "mov");
        assert!(insn.writes.iter().any(|name| name == "rcx"));
        assert!(insn.reads.iter().any(|name| name == "rsp"));
        assert!(matches!(
            insn.operands.as_slice(),
            [
                DecodedOperand::Register { .. },
                DecodedOperand::Memory { disp: 8, .. }
            ]
        ));
    }

    #[test]
    fn a_relative_call_exposes_its_target() {
        // call rel32 +0x10
        let insn = neutral(&[0xe8, 0x00, 0x00, 0x00, 0x00]);
        assert_eq!(insn.flow, FlowKind::Call);
        assert_eq!(insn.branch_target, Some(Address::new(0x1005)));
        assert!(insn.writes.iter().any(|name| name == "rsp"));
    }

    #[test]
    fn an_implicit_register_is_reported() {
        // div rcx reads rax and rdx and writes both.
        let insn = neutral(&[0x48, 0xf7, 0xf1]);
        assert_eq!(insn.mnemonic, "div");
        for name in ["rax", "rdx"] {
            assert!(insn.reads.iter().any(|read| read == name), "{name}");
            assert!(insn.writes.iter().any(|write| write == name), "{name}");
        }
    }

    #[test]
    fn an_indirect_jump_has_no_branch_target() {
        // jmp rax
        let insn = neutral(&[0xff, 0xe0]);
        assert_eq!(insn.flow, FlowKind::IndirectBranch);
        assert_eq!(insn.branch_target, None);
        assert!(insn.reads.iter().any(|name| name == "rax"));
    }

    #[test]
    fn every_operand_of_a_mixed_instruction_is_described() {
        // add qword ptr [rbx+rcx*4+0x10], 1
        let insn = neutral(&[0x48, 0x83, 0x44, 0x8b, 0x10, 0x01]);
        assert_eq!(insn.mnemonic, "add");
        assert_eq!(insn.operands.len(), 2);
        assert!(matches!(
            insn.operands[0],
            DecodedOperand::Memory {
                scale: 4,
                disp: 0x10,
                size: 8,
                ..
            }
        ));
        assert!(matches!(insn.operands[1], DecodedOperand::Immediate(1)));
    }

    #[test]
    fn direct_and_indexed_memory_queries_work() {
        let direct = neutral(&[0x48, 0x8b, 0x05, 0x00, 0x10, 0x00, 0x00]);
        assert_eq!(direct.direct_memory_address(), Some(0x2007));
        assert!(!direct.data_operand_addresses().is_empty());

        let indexed = neutral(&[0x48, 0x8b, 0x04, 0xcd, 0x00, 0x20, 0x40, 0x00]);
        assert_eq!(indexed.indexed_table_address(), Some((0x402000, 8)));
    }

    #[test]
    fn the_most_negative_immediate_and_displacement_render() {
        // Go/ARM64 code contains i64::MIN constants (for example `-0x8000000000000000`);
        // rendering must not negate it in signed arithmetic.
        let insn = DecodedInsn {
            addr: Address::new(0x1000),
            len: 4,
            mnemonic: "x".to_owned(),
            flow: FlowKind::Next,
            branch_target: None,
            operands: vec![
                DecodedOperand::Immediate(i64::MIN),
                DecodedOperand::Memory {
                    base: Some("x1".to_owned()),
                    index: None,
                    scale: 1,
                    disp: i64::MIN,
                    size: 8,
                    writeback: false,
                },
            ],
            reads: Vec::new(),
            writes: Vec::new(),
        };
        assert_eq!(
            insn.operand_text(),
            "#-0x8000000000000000, [x1, #-0x8000000000000000]"
        );
    }
}
