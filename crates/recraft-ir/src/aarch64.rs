// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! AArch64 → IR lifter (W5).
//!
//! The first slice covers the integer core that Go and C startup code are made of:
//! `mov`, `add`/`sub`/`and`/`orr`/`eor`, `ldr`/`str` with a base and a constant offset,
//! `adr`/`adrp`, `movz`/`movk`/`movn`, `cmp`, and the branch forms (`b`, `b.<cond>`,
//! `cbz`/`cbnz`, `bl`, `ret`). Anything else becomes [`Stmt::Intrinsic`] with the original
//! assembly text, and the value environment is cleared because the instruction's effects
//! are unknown.
//!
//! The structurer is still x86-shaped, so this lifter produces IR only; turning it into
//! pseudo-C needs the neutral CFG work that follows.

use std::collections::{BTreeMap, BTreeSet};

use recraft_common::Address;
use recraft_decode::{DecodedInsn, DecodedOperand, ShiftKind};

use crate::expr::{BinOp, CondKind, Expr, ExprId, Flow, Lifted, LiftedInsn, Stmt};
use crate::reg::{Reg, RegView};

/// Lifts AArch64 instructions into the shared IR arena.
#[derive(Debug, Default)]
pub struct A64Lifter {
    exprs: Vec<Expr>,
    /// Latest value written to each register.
    env: BTreeMap<Reg, ExprId>,
    /// Operands of the last `cmp`/`cmn`/`tst`: the next conditional branch compares them
    /// directly, so `b.ls` reads as an unsigned `<=` instead of `(a - b) <= 0`.
    cond: Option<(ExprId, ExprId)>,
    /// Base registers written (or clobbered by a call / unmodelled instruction) in this
    /// region. A later read of one is not an incoming argument.
    written: BTreeSet<Reg>,
    /// AAPCS64 integer argument registers (`x0`–`x7`) read before anything wrote them.
    /// Used by the A64 signature recovery; bit N is `xN`.
    arg_mask: u16,
}

impl A64Lifter {
    pub fn new() -> Self {
        Self::default()
    }

    /// AAPCS64 integer argument registers read before their first write in this region.
    /// Bit N is `xN`; floating-point (`v0`–`v7`) arguments are not tracked yet.
    pub fn arg_register_mask(&self) -> u16 {
        self.arg_mask
    }

    /// Base registers written or clobbered anywhere in the lifted region. An argument
    /// register in this set must not be printed as its incoming `argN` throughout the body:
    /// a loop can reach a read after a previous iteration overwrote it.
    pub fn written_registers(&self) -> &BTreeSet<Reg> {
        &self.written
    }

    /// Lift a straight-line region. Returns the lifted region and how many instructions
    /// produced IR (the rest are `Intrinsic`).
    pub fn lift_region(&mut self, insns: &[DecodedInsn]) -> (Lifted, usize) {
        let start = insns.first().map_or(Address::new(0), |insn| insn.addr);
        let mut lifted = Lifted {
            start,
            exprs: Vec::new(),
            insns: Vec::new(),
        };
        let mut ok = 0usize;
        for insn in insns {
            let mut stmts = Vec::new();
            let flow = self.lift_one(insn, &mut stmts);
            if flow.is_some() {
                ok += 1;
            } else {
                // Unknown effects: drop every cached value, keep the assembly text.
                self.env.clear();
                self.cond = None;
                // An unmodelled instruction may clobber any caller-saved register. For the
                // incoming-argument heuristic it is safer to treat x0–x18 as written.
                self.clobber_caller_saved();
                stmts.push(Stmt::Intrinsic {
                    text: format!("{} {}", insn.mnemonic, insn.operand_text())
                        .trim()
                        .to_owned(),
                });
            }
            lifted.insns.push(LiftedInsn {
                addr: insn.addr,
                stmts,
                flow: flow.unwrap_or(Flow::Fallthrough),
            });
        }
        lifted.exprs = std::mem::take(&mut self.exprs);
        (lifted, ok)
    }

    fn lift_one(&mut self, insn: &DecodedInsn, stmts: &mut Vec<Stmt>) -> Option<Flow> {
        let ops = &insn.operands;
        match insn.mnemonic.as_str() {
            "mov" => {
                let dest = Self::view(ops.first()?)?;
                // mov xD, xzr, #imm and mov xD, xzr, xM are the orr alias: the decoder
                // keeps the alias spelling but reports all three operands.
                let value = if ops.len() >= 3 {
                    let lhs = self.read(ops.get(1)?)?;
                    let rhs = self.read(ops.get(2)?)?;
                    self.push(Expr::Bin {
                        op: BinOp::Or,
                        lhs,
                        rhs,
                    })
                } else {
                    self.read(ops.get(1)?)?
                };
                self.write(dest, value, stmts);
                Some(Flow::Fallthrough)
            }
            "movz" | "movn" => {
                let dest = Self::view(ops.first()?)?;
                let mut value = self.imm(ops.get(1)?)?;
                if let Some(DecodedOperand::Immediate(shift)) = ops.get(2)
                    && *shift != 0
                {
                    let shift = self.constant(*shift as u64);
                    value = self.push(Expr::Bin {
                        op: BinOp::Shl,
                        lhs: value,
                        rhs: shift,
                    });
                }
                if insn.mnemonic == "movn" {
                    let not = self.push(Expr::Un {
                        op: crate::expr::UnOp::Not,
                        arg: value,
                    });
                    value = not;
                }
                self.write(dest, value, stmts);
                Some(Flow::Fallthrough)
            }
            "movk" => {
                // `movk` replaces the 16-bit lane selected by `hw`, i.e. shifts by `0/16/32/48`.
                let dest = Self::view(ops.first()?)?;
                let imm = self.imm(ops.get(1)?)?;
                let shifted = match ops.get(2) {
                    Some(DecodedOperand::Immediate(shift)) if *shift != 0 => {
                        let shift = self.constant(*shift as u64);
                        self.push(Expr::Bin {
                            op: BinOp::Shl,
                            lhs: imm,
                            rhs: shift,
                        })
                    }
                    _ => imm,
                };
                let previous = self.reg(dest);
                let value = self.push(Expr::Bin {
                    op: BinOp::Or,
                    lhs: previous,
                    rhs: shifted,
                });
                self.write(dest, value, stmts);
                Some(Flow::Fallthrough)
            }
            "add" | "sub" | "and" | "orr" | "eor" => {
                let dest = Self::view(ops.first()?)?;
                let lhs = self.read(ops.get(1)?)?;
                let rhs = self.read(ops.get(2)?)?;
                let rhs = self.apply_shift(rhs, ops.get(3));
                let op = match insn.mnemonic.as_str() {
                    "add" => BinOp::Add,
                    "sub" => BinOp::Sub,
                    "and" => BinOp::And,
                    "orr" => BinOp::Or,
                    _ => BinOp::Xor,
                };
                let value = self.push(Expr::Bin { op, lhs, rhs });
                self.write(dest, value, stmts);
                Some(Flow::Fallthrough)
            }
            // The register width gives the access width: `ldr w0`/`str w0` are four
            // bytes even though the memory operand in the neutral model carries no
            // separate width (the x86-shaped adapter used to force 8 here).
            "ldr" | "ldur" | "ldar" | "ldaxr" | "ldxr" => {
                let size = match ops.first() {
                    Some(DecodedOperand::Register { size, .. }) => *size,
                    _ => 8,
                };
                self.lift_load(ops, size, false, stmts)
            }
            "ldarb" | "ldaxrb" | "ldxrb" => self.lift_load(ops, 1, false, stmts),
            "ldarh" | "ldaxrh" | "ldxrh" => self.lift_load(ops, 2, false, stmts),
            "ldrb" => self.lift_load(ops, 1, false, stmts),
            "ldrsb" => self.lift_load(ops, 1, true, stmts),
            "ldrh" | "ldurh" => self.lift_load(ops, 2, false, stmts),
            "ldrsh" => self.lift_load(ops, 2, true, stmts),
            "ldrsw" => self.lift_load(ops, 4, true, stmts),
            "str" | "stur" | "stlr" => {
                let size = match ops.first() {
                    Some(DecodedOperand::Register { size, .. }) => *size,
                    _ => 8,
                };
                self.lift_store(ops, size, stmts)
            }
            "stlrb" => self.lift_store(ops, 1, stmts),
            "stlrh" => self.lift_store(ops, 2, stmts),
            "stxr" | "stlxr" => {
                let size = match ops.get(1) {
                    Some(DecodedOperand::Register { size, .. }) => *size,
                    _ => 8,
                };
                self.lift_store_exclusive(ops, size, stmts)
            }
            "stxrb" | "stlxrb" => self.lift_store_exclusive(ops, 1, stmts),
            "stxrh" | "stlxrh" => self.lift_store_exclusive(ops, 2, stmts),
            _ if insn.mnemonic.starts_with("ldadd") => {
                // Atomic add (e.g. `ldaddal w0, w1, [x3]`): old = *addr; *addr = old + src;
                // Ws (first operand) is the addend, Wt (second) receives the old value.
                let size = if insn.mnemonic.ends_with('b') {
                    1
                } else if insn.mnemonic.ends_with('h') {
                    2
                } else {
                    match ops.first() {
                        Some(DecodedOperand::Register { size, .. }) => *size,
                        _ => 8,
                    }
                };
                let addend = self.read(ops.first()?)?;
                let dest = Self::view(ops.get(1)?)?;
                let memory = ops.get(2)?;
                let addr = self.address(memory)?;
                let old = self.push(Expr::Load { addr, size });
                let new = self.push(Expr::Bin {
                    op: BinOp::Add,
                    lhs: old,
                    rhs: addend,
                });
                stmts.push(Stmt::Store {
                    addr,
                    value: new,
                    size,
                });
                self.write(dest, old, stmts);
                self.apply_memory_writeback(memory, ops.get(3), addr, stmts)?;
                Some(Flow::Fallthrough)
            }
            "strb" => self.lift_store(ops, 1, stmts),
            "strh" | "sturh" => self.lift_store(ops, 2, stmts),
            "nop" => Some(Flow::Fallthrough),
            "neg" => {
                let dest = Self::view(ops.first()?)?;
                let arg = self.read(ops.get(1)?)?;
                let value = self.push(Expr::Un {
                    op: crate::expr::UnOp::Neg,
                    arg,
                });
                self.write(dest, value, stmts);
                Some(Flow::Fallthrough)
            }
            "mul" => {
                let dest = Self::view(ops.first()?)?;
                let lhs = self.read(ops.get(1)?)?;
                let rhs = self.read(ops.get(2)?)?;
                let value = self.push(Expr::Bin {
                    op: BinOp::Mul,
                    lhs,
                    rhs,
                });
                self.write(dest, value, stmts);
                Some(Flow::Fallthrough)
            }
            "subs" => {
                // `subs xD, xA, xB` computes xA - xB and sets N/Z/C/V; a following
                // b.cond compares xA with xB, exactly like the cmp alias.
                let dest = Self::view(ops.first()?)?;
                let lhs = self.read(ops.get(1)?)?;
                let rhs = self.read(ops.get(2)?)?;
                let rhs = self.apply_shift(rhs, ops.get(3));
                let value = self.push(Expr::Bin {
                    op: BinOp::Sub,
                    lhs,
                    rhs,
                });
                self.write(dest, value, stmts);
                self.cond = Some((lhs, rhs));
                Some(Flow::Fallthrough)
            }
            "negs" => {
                // Alias of `subs xD, xzr, xM`.
                let dest = Self::view(ops.first()?)?;
                let rhs = self.read(ops.get(1)?)?;
                let zero = self.constant(0);
                let value = self.push(Expr::Bin {
                    op: BinOp::Sub,
                    lhs: zero,
                    rhs,
                });
                self.write(dest, value, stmts);
                self.cond = Some((zero, rhs));
                Some(Flow::Fallthrough)
            }
            "lsl" | "lsr" | "asr" => {
                let dest = Self::view(ops.first()?)?;
                let lhs = self.read(ops.get(1)?)?;
                let rhs = self.read(ops.get(2)?)?;
                let op = match insn.mnemonic.as_str() {
                    "lsl" => BinOp::Shl,
                    "lsr" => BinOp::Shr,
                    _ => BinOp::Sar,
                };
                let value = self.push(Expr::Bin { op, lhs, rhs });
                self.write(dest, value, stmts);
                Some(Flow::Fallthrough)
            }
            "cset" => {
                // `cset xD, cond` is an alias of `csinc xD, xzr, xzr, !cond`, and the decoder
                // reports the alias with the csinc operands (`xD, xzr, xzr, cond`), so the
                // condition code is the last operand when the second one is a register.
                let dest = Self::view(ops.first()?)?;
                let code = Self::code(ops.get(1)?).or_else(|| Self::code(ops.get(3)?))?;
                let (lhs, rhs) = self.cond?;
                let kind = cond_kind_from_code(code)?;
                let cond = self.push(Expr::Cmp { kind, lhs, rhs });
                let one = self.constant(1);
                let zero = self.constant(0);
                let value = self.push(Expr::Select {
                    cond,
                    then: one,
                    otherwise: zero,
                });
                self.write(dest, value, stmts);
                Some(Flow::Fallthrough)
            }
            "csel" => {
                let dest = Self::view(ops.first()?)?;
                let then = self.read(ops.get(1)?)?;
                let otherwise = self.read(ops.get(2)?)?;
                let (lhs, rhs) = self.cond?;
                let kind = cond_kind_from_code(Self::code(ops.get(3)?)?)?;
                let cond = self.push(Expr::Cmp { kind, lhs, rhs });
                let value = self.push(Expr::Select {
                    cond,
                    then,
                    otherwise,
                });
                self.write(dest, value, stmts);
                Some(Flow::Fallthrough)
            }
            "cmp" | "cmn" | "tst" => {
                self.seed_compare_condition(insn)?;
                Some(Flow::Fallthrough)
            }
            "stp" | "ldp" => {
                // Store/load pair: the two values sit at base and base + size. Pre/post
                // index write-back updates the base register after the pair.
                let size = match ops.first() {
                    Some(DecodedOperand::Register { size, .. }) => *size,
                    _ => 8,
                };
                let base = self.address(ops.get(2)?)?;
                let eight = self.constant(u64::from(size));
                let upper = self.push(Expr::Bin {
                    op: BinOp::Add,
                    lhs: base,
                    rhs: eight,
                });
                if insn.mnemonic == "stp" {
                    let first = self.read(ops.first()?)?;
                    let second = self.read(ops.get(1)?)?;
                    stmts.push(Stmt::Store {
                        addr: base,
                        value: first,
                        size,
                    });
                    stmts.push(Stmt::Store {
                        addr: upper,
                        value: second,
                        size,
                    });
                } else {
                    let first = Self::view(ops.first()?)?;
                    let second = Self::view(ops.get(1)?)?;
                    let value = self.push(Expr::Load { addr: base, size });
                    self.write(first, value, stmts);
                    let value = self.push(Expr::Load { addr: upper, size });
                    self.write(second, value, stmts);
                }
                self.apply_memory_writeback(ops.get(2)?, ops.get(3), base, stmts)?;
                Some(Flow::Fallthrough)
            }
            "adr" | "adrp" => {
                let dest = Self::view(ops.first()?)?;
                // The operand is PC-relative; `adrp` keeps only the 4 KiB page base.
                let value = match ops.get(1)? {
                    DecodedOperand::NearBranch(target) => {
                        let base = if insn.mnemonic == "adrp" {
                            target.get() & !0xfff
                        } else {
                            target.get()
                        };
                        self.constant(base)
                    }
                    other => self.imm(other)?,
                };
                self.write(dest, value, stmts);
                Some(Flow::Fallthrough)
            }
            "b" => Some(Flow::Goto(insn.branch_target?)),
            "ret" => Some(Flow::Return),
            "bl" => {
                let target = insn.branch_target?;
                let args = self.call_args();
                stmts.push(Stmt::Call { target, args });
                // The call result arrives in x0 and x0–x18 may be clobbered; those reads
                // are not incoming function arguments.
                self.clobber_caller_saved();
                Some(Flow::Fallthrough)
            }
            "blr" => {
                // Indirect call: the target is a register expression, the result is
                // unknown (it arrives in x0), and the caller-saved state is clobbered.
                let target = self.read(ops.first()?)?;
                stmts.push(Stmt::CallIndirect { target });
                self.clobber_caller_saved();
                Some(Flow::Fallthrough)
            }
            "cbz" | "cbnz" => {
                let value = self.read(ops.first()?)?;
                let zero = self.constant(0);
                let kind = if insn.mnemonic == "cbz" {
                    CondKind::Eq
                } else {
                    CondKind::Ne
                };
                let cond = self.push(Expr::Cmp {
                    kind,
                    lhs: value,
                    rhs: zero,
                });
                Some(Flow::CondGoto {
                    cond,
                    target: insn.branch_target?,
                })
            }
            "tbz" | "tbnz" => {
                // `tbnz xN, #bit, target`: branch when bit `bit` of the register is set.
                let value = self.read(ops.first()?)?;
                let Some(DecodedOperand::Immediate(bit)) = ops.get(1) else {
                    return None;
                };
                let shift = self.constant(*bit as u64);
                let shifted = self.push(Expr::Bin {
                    op: BinOp::Shr,
                    lhs: value,
                    rhs: shift,
                });
                let one = self.constant(1);
                let masked = self.push(Expr::Bin {
                    op: BinOp::And,
                    lhs: shifted,
                    rhs: one,
                });
                let zero = self.constant(0);
                let kind = if insn.mnemonic == "tbz" {
                    CondKind::Eq
                } else {
                    CondKind::Ne
                };
                let cond = self.push(Expr::Cmp {
                    kind,
                    lhs: masked,
                    rhs: zero,
                });
                Some(Flow::CondGoto {
                    cond,
                    target: insn.branch_target?,
                })
            }
            "ubfx" | "sbfx" => {
                // `ubfx`/`sbfx xD, xN, #lsb, #width`: bits [lsb, lsb+width) of the source.
                let dest = Self::view(ops.first()?)?;
                let source = self.read(ops.get(1)?)?;
                let (Some(DecodedOperand::Immediate(lsb)), Some(DecodedOperand::Immediate(width))) =
                    (ops.get(2), ops.get(3))
                else {
                    return None;
                };
                let mask = if *width >= 64 {
                    u64::MAX
                } else {
                    (1u64 << width) - 1
                };
                let shift = self.constant(*lsb as u64);
                let shifted = self.push(Expr::Bin {
                    op: BinOp::Shr,
                    lhs: source,
                    rhs: shift,
                });
                let mask = self.constant(mask);
                let value = self.push(Expr::Bin {
                    op: BinOp::And,
                    lhs: shifted,
                    rhs: mask,
                });
                let value = if insn.mnemonic == "sbfx" && *width < 64 {
                    // Sign-extend the `width`-bit field: xor/subtract the sign bit.
                    let sign_bit = self.constant(1u64 << (width - 1));
                    let xored = self.push(Expr::Bin {
                        op: BinOp::Xor,
                        lhs: value,
                        rhs: sign_bit,
                    });
                    self.push(Expr::Bin {
                        op: BinOp::Sub,
                        lhs: xored,
                        rhs: sign_bit,
                    })
                } else {
                    value
                };
                self.write(dest, value, stmts);
                Some(Flow::Fallthrough)
            }
            "uxtb" | "uxth" | "uxtw" | "sxtb" | "sxth" | "sxtw" => {
                // Sign/zero-extension aliases of UBFM/SBFM. `sxtw x0, w19` narrows to the
                // source width and then widens to the destination width.
                let dest = Self::view(ops.first()?)?;
                let value = self.read(ops.get(1)?)?;
                let signed = matches!(insn.mnemonic.as_str(), "sxtb" | "sxth" | "sxtw");
                let from = match insn.mnemonic.as_str() {
                    "uxtb" | "sxtb" => 1,
                    "uxth" | "sxth" => 2,
                    _ => 4,
                };
                let to = dest.width;
                let value = if from < to {
                    let narrowed = self.push(Expr::Cast {
                        arg: value,
                        width: from,
                        signed,
                    });
                    self.push(Expr::Cast {
                        arg: narrowed,
                        width: to,
                        signed,
                    })
                } else {
                    value
                };
                self.write(dest, value, stmts);
                Some(Flow::Fallthrough)
            }
            "csinc" => {
                // `csinc xD, xA, xB, cond`: `cond ? xA : xB + 1`.
                let dest = Self::view(ops.first()?)?;
                let then = self.read(ops.get(1)?)?;
                let otherwise = self.read(ops.get(2)?)?;
                let (lhs, rhs) = self.cond?;
                let kind = cond_kind_from_code(Self::code(ops.get(3)?)?)?;
                let cond = self.push(Expr::Cmp { kind, lhs, rhs });
                let one = self.constant(1);
                let incremented = self.push(Expr::Bin {
                    op: BinOp::Add,
                    lhs: otherwise,
                    rhs: one,
                });
                let value = self.push(Expr::Select {
                    cond,
                    then,
                    otherwise: incremented,
                });
                self.write(dest, value, stmts);
                Some(Flow::Fallthrough)
            }
            _ if insn.mnemonic.starts_with("b.") => {
                let (lhs, rhs) = self.cond?;
                let kind = condition_kind(&insn.mnemonic[2..])?;
                let cmp = self.push(Expr::Cmp { kind, lhs, rhs });
                Some(Flow::CondGoto {
                    cond: cmp,
                    target: insn.branch_target?,
                })
            }
            _ => None,
        }
    }

    /// Load size bytes into the destination register, optionally sign-extending.
    fn lift_load(
        &mut self,
        ops: &[DecodedOperand],
        size: u8,
        signed: bool,
        stmts: &mut Vec<Stmt>,
    ) -> Option<Flow> {
        let dest = Self::view(ops.first()?)?;
        let memory = ops.get(1)?;
        let addr = self.address(memory)?;
        let mut value = self.push(Expr::Load { addr, size });
        if signed && size < 8 {
            value = self.push(Expr::Cast {
                arg: value,
                width: 8,
                signed: true,
            });
        }
        self.write(dest, value, stmts);
        self.apply_memory_writeback(memory, ops.get(2), addr, stmts)?;
        Some(Flow::Fallthrough)
    }

    /// Store the low size bytes of the first operand at the second.
    fn lift_store(
        &mut self,
        ops: &[DecodedOperand],
        size: u8,
        stmts: &mut Vec<Stmt>,
    ) -> Option<Flow> {
        let value = self.read(ops.first()?)?;
        let memory = ops.get(1)?;
        let addr = self.address(memory)?;
        stmts.push(Stmt::Store { addr, value, size });
        self.apply_memory_writeback(memory, ops.get(2), addr, stmts)?;
        Some(Flow::Fallthrough)
    }

    /// `stxr`/`stlxr`: store the value (second operand) to memory (third operand) and write
    /// the status register (first operand) with zero (success). The exclusive monitor is
    /// not modelled beyond the success status.
    fn lift_store_exclusive(
        &mut self,
        ops: &[DecodedOperand],
        size: u8,
        stmts: &mut Vec<Stmt>,
    ) -> Option<Flow> {
        let status = Self::view(ops.first()?)?;
        let value = self.read(ops.get(1)?)?;
        let memory = ops.get(2)?;
        let addr = self.address(memory)?;
        stmts.push(Stmt::Store { addr, value, size });
        self.apply_memory_writeback(memory, ops.get(3), addr, stmts)?;
        let zero = self.constant(0);
        self.write(status, zero, stmts);
        Some(Flow::Fallthrough)
    }

    /// Apply an A64 pre/post-index write-back. Pre-index (`[x1, #8]!`) sets the base to the
    /// effective address; post-index (`[x1], #8`) adds the trailing immediate to the base.
    fn apply_memory_writeback(
        &mut self,
        memory: &DecodedOperand,
        trailing: Option<&DecodedOperand>,
        effective_address: ExprId,
        stmts: &mut Vec<Stmt>,
    ) -> Option<()> {
        let DecodedOperand::Memory {
            base: Some(base),
            writeback,
            ..
        } = memory
        else {
            return Some(());
        };
        let view = Self::view(&DecodedOperand::Register {
            name: base.clone(),
            size: 8,
        })?;
        if *writeback {
            self.write(view, effective_address, stmts);
        } else if let Some(DecodedOperand::Immediate(offset)) = trailing {
            let old = self.reg(view);
            let offset = self.constant(*offset as u64);
            let value = self.push(Expr::Bin {
                op: BinOp::Add,
                lhs: old,
                rhs: offset,
            });
            self.write(view, value, stmts);
        }
        Some(())
    }

    /// The raw condition code of a cset/csel operand.
    fn code(operand: &DecodedOperand) -> Option<u8> {
        match operand {
            DecodedOperand::Immediate(code) => u8::try_from(*code).ok(),
            DecodedOperand::Condition(code) => Some(*code),
            _ => None,
        }
    }

    /// Record the comparison a following `b.cond`/`cset` sees, from a non-writing
    /// `cmp`/`cmn`/`tst` instruction. This is also used to seed a block whose predecessor
    /// sets the flags and ends with a conditional branch; the operand registers are read
    /// fresh here, which is sound because the branch itself does not write them.
    pub fn seed_condition_from(&mut self, insn: &DecodedInsn) -> bool {
        matches!(insn.mnemonic.as_str(), "cmp" | "cmn" | "tst")
            && self.seed_compare_condition(insn).is_some()
    }

    fn seed_compare_condition(&mut self, insn: &DecodedInsn) -> Option<()> {
        let ops = &insn.operands;
        let lhs = self.read(ops.first()?)?;
        let rhs = self.read(ops.get(1)?)?;
        let rhs = self.apply_shift(rhs, ops.get(2));
        self.cond = match insn.mnemonic.as_str() {
            "cmp" => Some((lhs, rhs)),
            "cmn" => {
                let value = self.push(Expr::Bin {
                    op: BinOp::Add,
                    lhs,
                    rhs,
                });
                Some((value, self.constant(0)))
            }
            _ => {
                let value = self.push(Expr::Bin {
                    op: BinOp::And,
                    lhs,
                    rhs,
                });
                Some((value, self.constant(0)))
            }
        };
        Some(())
    }

    /// Apply an A64 register shift modifier (`lsl #1`, `lsr #3`, …) to an operand.
    /// Extend modifiers (uxtw/sxtw/…) need width-aware extension and stay unmodelled for
    /// now, as they were with the Capstone adapter.
    fn apply_shift(&mut self, value: ExprId, shift: Option<&DecodedOperand>) -> ExprId {
        let Some(DecodedOperand::Shift { kind, amount }) = shift else {
            return value;
        };
        if *amount == 0 {
            return value;
        }
        let op = match kind {
            ShiftKind::Lsl => BinOp::Shl,
            ShiftKind::Lsr => BinOp::Shr,
            ShiftKind::Asr => BinOp::Sar,
            _ => return value,
        };
        let rhs = self.constant(u64::from(*amount));
        self.push(Expr::Bin {
            op,
            lhs: value,
            rhs,
        })
    }
    /// A64 integer-argument registers `x0`–`x7`, as far as they hold known values.
    fn call_args(&mut self) -> Vec<ExprId> {
        // AAPCS64 passes arguments in x0–x7; stop at the first register whose value is
        // unknown so a call does not print eight invented arguments.
        let mut args = Vec::new();
        for number in 0..8u16 {
            let view = Reg::aarch64(number, 8, false);
            match self.env.get(&view.base) {
                Some(value) => args.push(*value),
                None => break,
            }
        }
        args
    }

    // ---- operand plumbing -------------------------------------------------------

    /// Parse a register operand name (`x5`, `w3`, `sp`, `xzr`) into a view.
    fn view(operand: &DecodedOperand) -> Option<RegView> {
        let DecodedOperand::Register { name, size } = operand else {
            return None;
        };
        let width = if *size == 4 { 4 } else { 8 };
        Some(match name.as_str() {
            "sp" | "wsp" | "xsp" => Reg::aarch64(31, width, true),
            "xzr" | "wzr" => Reg::aarch64(31, width, false),
            other => {
                let digits: String = other.chars().filter(|c| c.is_ascii_digit()).collect();
                let number: u16 = digits.parse().ok()?;
                Reg::aarch64(number, width, false)
            }
        })
    }

    fn reg(&mut self, view: RegView) -> ExprId {
        if let Some(value) = self.env.get(&view.base) {
            return *value;
        }
        if !self.written.contains(&view.base)
            && let Some(name) = view.base.name64().strip_prefix('x')
            && let Ok(number) = name.parse::<u16>()
            && number < 8
        {
            self.arg_mask |= 1 << number;
        }
        self.push(Expr::Reg(view))
    }

    /// Mark the AAPCS64 caller-saved integer registers as no longer holding incoming values.
    fn clobber_caller_saved(&mut self) {
        // Any cached expression may mention a caller-saved register (for example
        // `x19 = x0`); after a call none of those values can be trusted.
        self.env.clear();
        for number in 0..=18u16 {
            self.written.insert(Reg::aarch64(number, 8, false).base);
        }
    }

    /// Read an operand: a register value, an immediate or a memory address.
    fn read(&mut self, operand: &DecodedOperand) -> Option<ExprId> {
        match operand {
            DecodedOperand::Register { .. } => {
                let view = Self::view(operand)?;
                Some(self.reg(view))
            }
            DecodedOperand::Immediate(value) => Some(self.constant(*value as u64)),
            _ => None,
        }
    }

    fn imm(&mut self, operand: &DecodedOperand) -> Option<ExprId> {
        match operand {
            DecodedOperand::Immediate(value) => Some(self.constant(*value as u64)),
            _ => None,
        }
    }

    fn address(&mut self, operand: &DecodedOperand) -> Option<ExprId> {
        let DecodedOperand::Memory {
            base,
            index,
            scale,
            disp,
            ..
        } = operand
        else {
            return None;
        };
        let base = base.as_ref()?;
        let view = Self::view(&DecodedOperand::Register {
            name: base.clone(),
            size: 8,
        })?;
        let mut address = self.reg(view);
        // `[xN, xM, lsl #s]`: the index register is shifted by `log2(scale)`.
        if let Some(index) = index {
            let index_view = Self::view(&DecodedOperand::Register {
                name: index.clone(),
                size: 8,
            })?;
            let mut index = self.reg(index_view);
            if *scale > 1 {
                let shift = self.constant(u64::from(scale.trailing_zeros()));
                index = self.push(Expr::Bin {
                    op: BinOp::Shl,
                    lhs: index,
                    rhs: shift,
                });
            }
            address = self.push(Expr::Bin {
                op: BinOp::Add,
                lhs: address,
                rhs: index,
            });
        }
        if *disp == 0 {
            return Some(address);
        }
        // Negative displacements subtract, so the printed address reads sp - 0xc0
        // instead of sp + 0xffffffffffffff40.
        if *disp > 0 {
            let offset = self.constant(*disp as u64);
            Some(self.push(Expr::Bin {
                op: BinOp::Add,
                lhs: address,
                rhs: offset,
            }))
        } else {
            let offset = self.constant((-*disp) as u64);
            Some(self.push(Expr::Bin {
                op: BinOp::Sub,
                lhs: address,
                rhs: offset,
            }))
        }
    }

    fn write(&mut self, view: RegView, value: ExprId, stmts: &mut Vec<Stmt>) {
        self.written.insert(view.base);
        stmts.push(Stmt::WriteReg { reg: view, value });
        if view.base != Reg::A64Zr {
            // A cached value that mentions the register just overwritten is now stale
            // (e.g. `x29 = sp` after `sp` changes). Drop those entries before recording
            // the new value.
            let exprs = &self.exprs;
            self.env.retain(|register, cached| {
                *register == view.base || !expr_reads_register(exprs, *cached, view.base)
            });
            // A self-referential value (`sp = sp - 0x10`) cannot be cached: substituting
            // it into a later read would subtract the new sp a second time.
            if view.width == 8 && !expr_reads_register(exprs, value, view.base) {
                self.env.insert(view.base, value);
            } else {
                self.env.remove(&view.base);
            }
        }
    }

    fn push(&mut self, expr: Expr) -> ExprId {
        self.exprs.push(expr);
        (self.exprs.len() - 1) as ExprId
    }

    fn constant(&mut self, value: u64) -> ExprId {
        self.push(Expr::Const(value))
    }
}

/// Whether `expr` (transitively) reads the base register `base`.
fn expr_reads_register(exprs: &[Expr], expr: ExprId, base: Reg) -> bool {
    let recurse = |child: ExprId| expr_reads_register(exprs, child, base);
    match &exprs[expr as usize] {
        Expr::Const(_) | Expr::Temp(_) | Expr::UnknownCond(_) => false,
        Expr::Reg(view) => view.base == base,
        Expr::Load { addr, .. } | Expr::LoadFloat { addr, .. } => recurse(*addr),
        Expr::Bin { lhs, rhs, .. } | Expr::Cmp { lhs, rhs, .. } => recurse(*lhs) || recurse(*rhs),
        Expr::Un { arg, .. } | Expr::Cast { arg, .. } => recurse(*arg),
        Expr::Select {
            cond,
            then,
            otherwise,
        } => recurse(*cond) || recurse(*then) || recurse(*otherwise),
        Expr::Builtin { arg, .. } => arg.is_some_and(recurse),
    }
}

/// Map an A64 condition code (eq = 0, ne = 1, ...) to the comparison kind it tests.
fn cond_kind_from_code(code: u8) -> Option<CondKind> {
    Some(match code {
        0 => CondKind::Eq,
        1 => CondKind::Ne,
        2 => CondKind::UnsignedGe,
        3 => CondKind::UnsignedLt,
        4 => CondKind::SignedLt,
        5 => CondKind::SignedGe,
        8 => CondKind::UnsignedGt,
        9 => CondKind::UnsignedLe,
        10 => CondKind::SignedGe,
        11 => CondKind::SignedLt,
        12 => CondKind::SignedGt,
        13 => CondKind::SignedLe,
        _ => return None,
    })
}
/// Map an A64 condition suffix to the comparison kind it tests.
fn condition_kind(suffix: &str) -> Option<CondKind> {
    Some(match suffix {
        "eq" => CondKind::Eq,
        "ne" => CondKind::Ne,
        "hi" => CondKind::UnsignedGt,
        "hs" => CondKind::UnsignedGe,
        "cs" => CondKind::UnsignedGe,
        "lo" => CondKind::UnsignedLt,
        "cc" => CondKind::UnsignedLt,
        "ls" => CondKind::UnsignedLe,
        "gt" => CondKind::SignedGt,
        "ge" => CondKind::SignedGe,
        "lt" => CondKind::SignedLt,
        "le" => CondKind::SignedLe,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use recraft_decode::decode_aarch64;

    fn decode(words: &[u32]) -> Vec<DecodedInsn> {
        words
            .iter()
            .enumerate()
            .filter_map(|(index, word)| {
                let addr = Address::new(0x1000 + (index as u64) * 4);
                decode_aarch64(&word.to_le_bytes(), addr)
            })
            .collect()
    }

    fn lift(words: &[u32]) -> (Lifted, usize) {
        A64Lifter::new().lift_region(&decode(words))
    }

    /// One synthetic instruction: encodings for `tbz`/`ubfx` are easy to get wrong, and this
    /// exercises the lifter's operand handling directly.
    fn synthetic(
        mnemonic: &str,
        operands: Vec<DecodedOperand>,
        target: Option<Address>,
    ) -> DecodedInsn {
        DecodedInsn {
            addr: Address::new(0x1000),
            len: 4,
            mnemonic: mnemonic.to_owned(),
            flow: if target.is_some() {
                recraft_decode::FlowKind::ConditionalBranch
            } else {
                recraft_decode::FlowKind::Next
            },
            branch_target: target,
            operands,
            reads: Vec::new(),
            writes: Vec::new(),
        }
    }

    fn x(number: u16) -> DecodedOperand {
        DecodedOperand::Register {
            name: format!("x{number}"),
            size: 8,
        }
    }

    #[test]
    fn an_indexed_load_adds_the_index_register() {
        let insn = synthetic(
            "ldrb",
            vec![
                x(7),
                DecodedOperand::Memory {
                    base: Some("x1".to_owned()),
                    index: Some("x3".to_owned()),
                    scale: 1,
                    disp: 0,
                    size: 1,
                    writeback: false,
                },
            ],
            None,
        );
        let (lifted, ok) = A64Lifter::new().lift_region(&[insn]);
        assert_eq!(ok, 1);
        let Stmt::WriteReg { value, .. } = &lifted.insns[0].stmts[0] else {
            panic!("expected a register write");
        };
        let Expr::Load { addr, size } = lifted.expr(*value) else {
            panic!("expected a load");
        };
        assert_eq!(*size, 1);
        assert!(matches!(
            lifted.expr(*addr),
            Expr::Bin { op: BinOp::Add, .. }
        ));
    }
    #[test]
    fn a_bit_test_branch_tests_the_requested_bit() {
        let insn = synthetic(
            "tbz",
            vec![
                x(0),
                DecodedOperand::Immediate(3),
                DecodedOperand::NearBranch(Address::new(0x1010)),
            ],
            Some(Address::new(0x1010)),
        );
        let (lifted, ok) = A64Lifter::new().lift_region(&[insn]);
        assert_eq!(ok, 1);
        match lifted.insns[0].flow {
            Flow::CondGoto { target, .. } => assert_eq!(target, Address::new(0x1010)),
            other => panic!("expected a conditional branch, got {other:?}"),
        }
    }

    #[test]
    fn ubfx_extracts_a_bit_field() {
        let insn = synthetic(
            "ubfx",
            vec![
                x(1),
                x(0),
                DecodedOperand::Immediate(8),
                DecodedOperand::Immediate(4),
            ],
            None,
        );
        let (lifted, ok) = A64Lifter::new().lift_region(&[insn]);
        assert_eq!(ok, 1);
        let Stmt::WriteReg { reg, .. } = &lifted.insns[0].stmts[0] else {
            panic!("expected a register write");
        };
        assert_eq!(reg.name(), "x1");
    }

    #[test]
    fn sbfx_sign_extends_the_extracted_field() {
        let insn = synthetic(
            "sbfx",
            vec![
                x(1),
                x(0),
                DecodedOperand::Immediate(4),
                DecodedOperand::Immediate(8),
            ],
            None,
        );
        let (lifted, ok) = A64Lifter::new().lift_region(&[insn]);
        assert_eq!(ok, 1);
        let Stmt::WriteReg { value, .. } = &lifted.insns[0].stmts[0] else {
            panic!("expected a register write");
        };
        assert!(matches!(
            lifted.expr(*value),
            Expr::Bin { op: BinOp::Sub, .. }
        ));
    }

    #[test]
    fn sign_and_zero_extension_aliases_lift() {
        let w = |name: &str| DecodedOperand::Register {
            name: name.to_owned(),
            size: 4,
        };
        // sxtw x0, w19
        let insn = synthetic("sxtw", vec![x(0), w("w19")], None);
        let (lifted, ok) = A64Lifter::new().lift_region(&[insn]);
        assert_eq!(ok, 1);
        let Stmt::WriteReg { value, .. } = &lifted.insns[0].stmts[0] else {
            panic!("expected a register write");
        };
        assert!(matches!(
            lifted.expr(*value),
            Expr::Cast {
                width: 8,
                signed: true,
                ..
            }
        ));

        // uxtw x0, w19
        let insn = synthetic("uxtw", vec![x(0), w("w19")], None);
        let (lifted, ok) = A64Lifter::new().lift_region(&[insn]);
        assert_eq!(ok, 1);
        let Stmt::WriteReg { value, .. } = &lifted.insns[0].stmts[0] else {
            panic!("expected a register write");
        };
        assert!(matches!(
            lifted.expr(*value),
            Expr::Cast {
                width: 8,
                signed: false,
                ..
            }
        ));
    }

    #[test]
    fn add_and_ldr_write_a_register() {
        // add x2, x0, #1 ; ldr x16, [x28, #0x10]
        let (lifted, ok) = lift(&[0x9100_0402, 0xf940_0b90]);
        assert_eq!(ok, 2);
        assert!(matches!(
            &lifted.insns[0].stmts[0],
            Stmt::WriteReg { reg, .. } if reg.name() == "x2"
        ));
        let Stmt::WriteReg { value, .. } = &lifted.insns[1].stmts[0] else {
            panic!("expected a register write");
        };
        assert!(matches!(lifted.expr(*value), Expr::Load { size: 8, .. }));
    }

    #[test]
    fn a_store_keeps_an_address_and_a_size() {
        // str x30, [sp, #-192]
        let (lifted, ok) = lift(&[0xf814_0ffe]);
        assert_eq!(ok, 1);
        assert!(matches!(
            &lifted.insns[0].stmts[0],
            Stmt::Store { size: 8, .. }
        ));
    }

    #[test]
    fn acquire_release_and_exclusive_accesses_lift_as_loads_and_stores() {
        let memory = |base: &str| DecodedOperand::Memory {
            base: Some(base.to_owned()),
            index: None,
            scale: 1,
            disp: 0,
            size: 8,
            writeback: false,
        };
        let reg = |name: &str, size: u8| DecodedOperand::Register {
            name: name.to_owned(),
            size,
        };

        // ldar x7, [x6]
        let insn = synthetic("ldar", vec![reg("x7", 8), memory("x6")], None);
        let (lifted, ok) = A64Lifter::new().lift_region(&[insn]);
        assert_eq!(ok, 1);
        assert!(matches!(
            &lifted.insns[0].stmts[0],
            Stmt::WriteReg { reg, .. } if reg.name() == "x7"
        ));

        // stlr w1, [x0]
        let insn = synthetic("stlr", vec![reg("w1", 4), memory("x0")], None);
        let (lifted, ok) = A64Lifter::new().lift_region(&[insn]);
        assert_eq!(ok, 1);
        assert!(matches!(
            lifted.insns[0].stmts[0],
            Stmt::Store { size: 4, .. }
        ));

        // stlxr w9, w7, [x8] — store, then status w9 = 0.
        let insn = synthetic(
            "stlxr",
            vec![reg("w9", 4), reg("w7", 4), memory("x8")],
            None,
        );
        let (lifted, ok) = A64Lifter::new().lift_region(&[insn]);
        assert_eq!(ok, 1);
        assert!(matches!(
            lifted.insns[0].stmts[0],
            Stmt::Store { size: 4, .. }
        ));
        assert!(matches!(
            &lifted.insns[0].stmts[1],
            Stmt::WriteReg { reg, .. } if reg.name() == "w9"
        ));
    }

    #[test]
    fn ldaddal_returns_the_old_value_and_stores_the_sum() {
        let reg = |name: &str, size: u8| DecodedOperand::Register {
            name: name.to_owned(),
            size,
        };
        let insn = synthetic(
            "ldaddal",
            vec![
                reg("w0", 4),
                reg("w1", 4),
                DecodedOperand::Memory {
                    base: Some("x3".to_owned()),
                    index: None,
                    scale: 1,
                    disp: 0,
                    size: 8,
                    writeback: false,
                },
            ],
            None,
        );
        let (lifted, ok) = A64Lifter::new().lift_region(&[insn]);
        assert_eq!(ok, 1);
        let Stmt::Store { value, size, .. } = &lifted.insns[0].stmts[0] else {
            panic!("expected the atomic store first");
        };
        assert_eq!(*size, 4);
        assert!(matches!(
            lifted.expr(*value),
            Expr::Bin { op: BinOp::Add, .. }
        ));
        assert!(matches!(
            &lifted.insns[0].stmts[1],
            Stmt::WriteReg { reg, .. } if reg.name() == "w1"
        ));
    }

    #[test]
    fn a_32bit_load_and_store_use_four_bytes() {
        // ldr w0, [sp, #0x10]
        let (lifted, ok) = lift(&[0xb940_13e0]);
        assert_eq!(ok, 1);
        let Stmt::WriteReg { value, .. } = &lifted.insns[0].stmts[0] else {
            panic!("expected a register write");
        };
        assert!(matches!(lifted.expr(*value), Expr::Load { size: 4, .. }));

        // str w0, [sp, #0x10]
        let (lifted, ok) = lift(&[0xb900_13e0]);
        assert_eq!(ok, 1);
        assert!(matches!(
            lifted.insns[0].stmts[0],
            Stmt::Store { size: 4, .. }
        ));
    }

    #[test]
    fn subs_sets_the_condition_for_the_next_branch() {
        // subs x0, x0, #1 ; b.ne +8
        let (lifted, ok) = lift(&[0xf100_0400, 0x5400_0041]);
        assert_eq!(ok, 2);
        assert!(matches!(
            &lifted.insns[0].stmts[0],
            Stmt::WriteReg { reg, .. } if reg.name() == "x0"
        ));
        assert!(matches!(lifted.insns[1].flow, Flow::CondGoto { .. }));
    }

    #[test]
    fn the_cs_and_cc_condition_aliases_lift() {
        // cmp x2, #0x20 ; b.cs +8 — `cs` is the same condition as `hs`.
        let (lifted, ok) = lift(&[0xf100_805f, 0x5400_0042]);
        assert_eq!(ok, 2);
        assert!(matches!(lifted.insns[1].flow, Flow::CondGoto { .. }));

        // ... ; b.cc +8 — `cc` is the same condition as `lo`.
        let (lifted, ok) = lift(&[0xf100_805f, 0x5400_0043]);
        assert_eq!(ok, 2);
        assert!(matches!(lifted.insns[1].flow, Flow::CondGoto { .. }));
    }

    #[test]
    fn mul_lifts_to_a_multiply() {
        let insn = synthetic("mul", vec![x(0), x(1), x(2)], None);
        let (lifted, ok) = A64Lifter::new().lift_region(&[insn]);
        assert_eq!(ok, 1);
        let Stmt::WriteReg { value, .. } = &lifted.insns[0].stmts[0] else {
            panic!("expected a register write");
        };
        assert!(matches!(
            lifted.expr(*value),
            Expr::Bin { op: BinOp::Mul, .. }
        ));
    }

    #[test]
    fn pre_and_post_index_loads_write_the_base_back() {
        // ldr x0, [x1, #8]! — load, then x1 = x1 + 8.
        let (lifted, ok) = lift(&[0xf840_8c20]);
        assert_eq!(ok, 1);
        assert_eq!(
            lifted.insns[0].stmts.len(),
            2,
            "{:?}",
            lifted.insns[0].stmts
        );
        assert!(matches!(
            &lifted.insns[0].stmts[1],
            Stmt::WriteReg { reg, .. } if reg.name() == "x1"
        ));

        // ldr x0, [x1], #8 — same effect, the offset is a separate operand.
        let (lifted, ok) = lift(&[0xf840_8420]);
        assert_eq!(ok, 1);
        assert_eq!(
            lifted.insns[0].stmts.len(),
            2,
            "{:?}",
            lifted.insns[0].stmts
        );
        assert!(matches!(
            &lifted.insns[0].stmts[1],
            Stmt::WriteReg { reg, .. } if reg.name() == "x1"
        ));
    }

    #[test]
    fn cached_values_are_invalidated_when_a_dependency_changes() {
        // mov x29, sp ; sub sp, sp, #0x10 ; ldr x0, [x29, #0x10]
        let (lifted, ok) = lift(&[0x9100_03fd, 0xd100_43ff, 0xf940_0ba0]);
        assert_eq!(ok, 3);
        let Stmt::WriteReg { value, .. } = &lifted.insns[2].stmts[0] else {
            panic!("expected a register write");
        };
        let Expr::Load { addr, .. } = lifted.expr(*value) else {
            panic!("expected a load");
        };
        let Expr::Bin { lhs, .. } = lifted.expr(*addr) else {
            panic!("expected a displacement addition");
        };
        assert!(
            matches!(lifted.expr(*lhs), Expr::Reg(view) if view.base == Reg::A64X29),
            "the stale x29 -> sp alias was not invalidated"
        );

        // sub sp, sp, #0x10 ; ldr x0, [sp, #0x10] — sp must not be expanded into
        // `(sp - 0x10)` after the self-referential update.
        let (lifted, ok) = lift(&[0xd100_43ff, 0xf940_0be0]);
        assert_eq!(ok, 2);
        let Stmt::WriteReg { value, .. } = &lifted.insns[1].stmts[0] else {
            panic!("expected a register write");
        };
        let Expr::Load { addr, .. } = lifted.expr(*value) else {
            panic!("expected a load");
        };
        let Expr::Bin { lhs, .. } = lifted.expr(*addr) else {
            panic!("expected a displacement addition");
        };
        assert!(
            matches!(lifted.expr(*lhs), Expr::Reg(view) if view.base == Reg::A64Sp),
            "sp was substituted with its pre-update expression"
        );
    }

    #[test]
    fn a_pre_index_store_pair_decrements_the_stack_pointer() {
        // stp x29, x30, [sp, #-0x10]! — two stores, then sp = sp - 0x10.
        let (lifted, ok) = lift(&[0xa9bf_7bfd]);
        assert_eq!(ok, 1);
        assert_eq!(
            lifted.insns[0].stmts.len(),
            3,
            "{:?}",
            lifted.insns[0].stmts
        );
        assert!(matches!(
            &lifted.insns[0].stmts[2],
            Stmt::WriteReg { reg, .. } if reg.name() == "sp"
        ));
    }

    #[test]
    fn a_compare_feeds_the_next_branch() {
        // cmp x2, #0x20 ; b.hi +0x18
        let (lifted, ok) = lift(&[0xf100_805f, 0x5400_00c8]);
        assert_eq!(ok, 2);
        assert!(lifted.insns[0].stmts.is_empty(), "cmp emits no statement");
        match lifted.insns[1].flow {
            Flow::CondGoto { target, .. } => assert_eq!(target, Address::new(0x101c)),
            other => panic!("expected a conditional branch, got {other:?}"),
        }
    }

    #[test]
    fn a_bl_is_a_call_and_a_b_is_a_goto() {
        // bl 0x1020 ; b 0x1000
        let (lifted, ok) = lift(&[0x9400_0008, 0x1400_0000]);
        assert_eq!(ok, 2);
        assert!(matches!(
            &lifted.insns[0].stmts[0],
            Stmt::Call { target, .. } if *target == Address::new(0x1020)
        ));
        assert_eq!(lifted.insns[1].flow, Flow::Goto(Address::new(0x1004)));
    }

    #[test]
    fn a_return_ends_the_region() {
        let (lifted, ok) = lift(&[0xd65f_03c0]);
        assert_eq!(ok, 1);
        assert_eq!(lifted.insns[0].flow, Flow::Return);
    }

    #[test]
    fn a_store_pair_becomes_two_stores() {
        // stp xzr, xzr, [x7]
        let (lifted, ok) = lift(&[0xa900_7cff]);
        assert_eq!(ok, 1);
        assert_eq!(lifted.insns[0].stmts.len(), 2);
        assert!(matches!(
            &lifted.insns[0].stmts[1],
            Stmt::Store { size: 8, .. }
        ));
    }

    #[test]
    fn an_adrp_yields_the_page_base() {
        // adrp x16, +0x10_0000 -> page-aligned constant
        let (lifted, ok) = lift(&[0xb080_0010]);
        assert_eq!(ok, 1);
        let Stmt::WriteReg { value, .. } = &lifted.insns[0].stmts[0] else {
            panic!("expected a register write");
        };
        match lifted.expr(*value) {
            Expr::Const(base) => assert_eq!(base & 0xfff, 0),
            other => panic!("expected a constant page base, got {other:?}"),
        }
    }

    #[test]
    fn blr_is_an_indirect_call_and_still_falls_through() {
        let insn = synthetic("blr", vec![x(20)], None);
        let (lifted, ok) = A64Lifter::new().lift_region(&[insn]);
        assert_eq!(ok, 1);
        assert!(
            matches!(lifted.insns[0].stmts[0], Stmt::CallIndirect { .. }),
            "{:?}",
            lifted.insns[0].stmts
        );
        assert_eq!(lifted.insns[0].flow, Flow::Fallthrough);
    }

    #[test]
    fn conditional_select_uses_the_sleigh_condition_code() {
        // cmp x0, x1 ; csel x0, x1, x2, eq
        let (lifted, ok) = lift(&[0xeb01_001f, 0x9a82_0020]);
        assert_eq!(ok, 2);
        let Stmt::WriteReg { reg, value } = &lifted.insns[1].stmts[0] else {
            panic!("expected a register write");
        };
        assert_eq!(reg.name(), "x0");
        assert!(matches!(
            lifted.expr(*value),
            Expr::Select { then, otherwise, .. }
                if *then != *otherwise
        ));
    }

    #[test]
    fn cset_uses_the_sleigh_condition_code() {
        // cmp x0, x1 ; cset w2, ne — the old Capstone adapter dropped the condition.
        let (lifted, ok) = lift(&[0xeb01_001f, 0x1a9f_07e2]);
        assert_eq!(ok, 2);
        let Stmt::WriteReg { reg, value } = &lifted.insns[1].stmts[0] else {
            panic!("expected a register write");
        };
        assert_eq!(reg.name(), "w2");
        assert!(matches!(lifted.expr(*value), Expr::Select { .. }));
    }

    #[test]
    fn cset_after_tst_immediate_lifts() {
        // tst x7, #1 ; cset x7, ne (the exact sequence in the Go/ARM64 sample).
        let (lifted, ok) = lift(&[0xf240_00ff, 0x9a9f_07e7]);
        assert_eq!(ok, 2);
        assert!(
            matches!(&lifted.insns[1].stmts[0], Stmt::WriteReg { reg, .. } if reg.name() == "x7"),
            "{:?}",
            lifted.insns[1].stmts
        );
    }

    #[test]
    fn a_condition_can_be_seeded_from_a_predecessor_compare() {
        // cmp x0, #0 (last flag setter in the predecessor) ; the block starts with
        // cset x1, ne.
        let compare = synthetic("cmp", vec![x(0), DecodedOperand::Immediate(0)], None);
        let cset = synthetic("cset", vec![x(1), DecodedOperand::Condition(1)], None);
        let mut lifter = A64Lifter::new();
        assert!(lifter.seed_condition_from(&compare));
        let (lifted, ok) = lifter.lift_region(&[cset]);
        assert_eq!(ok, 1);
        let Stmt::WriteReg { reg, value } = &lifted.insns[0].stmts[0] else {
            panic!("expected a register write");
        };
        assert_eq!(reg.name(), "x1");
        assert!(matches!(lifted.expr(*value), Expr::Select { .. }));
    }

    #[test]
    fn a_shifted_register_operand_is_applied() {
        // add x0, x0, x1, lsl #1
        let (lifted, ok) = lift(&[0x8b01_0400]);
        assert_eq!(ok, 1);
        let Stmt::WriteReg { value, .. } = &lifted.insns[0].stmts[0] else {
            panic!("expected a register write");
        };
        let Expr::Bin { op, rhs, .. } = &lifted.expr(*value) else {
            panic!("expected the addition");
        };
        assert_eq!(*op, BinOp::Add);
        assert!(matches!(
            lifted.expr(*rhs),
            Expr::Bin { op: BinOp::Shl, .. }
        ));
    }

    #[test]
    fn argument_registers_are_reads_before_the_first_write() {
        let mut lifter = A64Lifter::new();
        // add x0, x0, #1 — reads x0 before writing it.
        lifter.lift_region(&decode(&[0x9100_0400]));
        assert_eq!(lifter.arg_register_mask(), 0b0000_0001);

        let mut lifter = A64Lifter::new();
        // mov x2, x0 — x0 is an argument; x2 is only written.
        lifter.lift_region(&decode(&[0xaa00_03e2]));
        assert_eq!(lifter.arg_register_mask(), 0b0000_0001);

        let mut lifter = A64Lifter::new();
        // mov x0, x2 — x2 is an argument; x0 was written first, so it is not one.
        lifter.lift_region(&decode(&[0xaa02_03e0]));
        assert_eq!(lifter.arg_register_mask(), 0b0000_0100);
    }

    #[test]
    fn an_unmodelled_instruction_becomes_an_intrinsic() {
        // udf #0
        let (lifted, ok) = lift(&[0x0000_0000]);
        assert_eq!(ok, 0);
        assert!(matches!(&lifted.insns[0].stmts[0], Stmt::Intrinsic { .. }));
    }
}
