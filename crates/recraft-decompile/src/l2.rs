// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! L2 variable recovery (first cut).
//!
//! - Windows x64: incoming integer arguments arrive in rcx, rdx, r8, r9. A register is
//!   accepted as an argument when it is read before its first write and becomes
//!   `arg1..arg4`.
//! - Win32 x86: arguments live on the stack. With a frame (`push ebp; mov ebp, esp`)
//!   `[ebp+8]`, `[ebp+0xc]`, ... are `arg1..`; without one `[esp+4]`, `[esp+8]`, ... are.
//! - Stack slots are named `var_XX` by the printer; types/SSA come later.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use recraft_common::{Address, Result};
#[cfg(test)]
use recraft_core::Session;
use recraft_core::{Arch, SessionView};
use recraft_decode::{DecodedInsn, FlowKind};
use recraft_ir::{BinOp, Expr, ExprId, Lifter, Reg, RegView, Stmt};

/// Windows x64 integer argument registers, in declaration order.
pub const X64_ARG_REGS: [Reg; 4] = [Reg::Rcx, Reg::Rdx, Reg::R8, Reg::R9];

/// System V AMD64 (ELF64) integer argument registers, in ABI order.
pub const SYSV_ARG_REGS: [Reg; 6] = [Reg::Rdi, Reg::Rsi, Reg::Rdx, Reg::Rcx, Reg::R8, Reg::R9];

/// Integer argument registers for this image's x64 ABI: ELF64 passes in `rdi`/`rsi`, PE in
/// `rcx`/`rdx`. Everything downstream (naming, gap filling, call arity) follows this list.
fn argument_registers(session: &dyn SessionView) -> &'static [Reg] {
    match (session.format(), session.image().is_64) {
        (recraft_core::Format::Elf, true) => &SYSV_ARG_REGS,
        _ => &X64_ARG_REGS,
    }
}

/// x64 scalar floating-point argument registers (`float`/`double`).
pub const X64_FLOAT_ARG_REGS: [Reg; 4] = [Reg::Xmm0, Reg::Xmm1, Reg::Xmm2, Reg::Xmm3];

const MAX_ARG_SCAN_INSNS: usize = 4096;

/// How deep a direct-call chain is followed when a callee's parameter types are needed.
/// Most pointer forwarding is one wrapper deep; deeper chains add little and can turn
/// into quadratic recovery on large binaries.
const MAX_POINTER_TYPE_DEPTH: usize = 2;

/// Recovered argument names for one function.
#[derive(Debug, Clone, Default)]
pub struct ArgNames {
    names: BTreeMap<Reg, String>,
    /// Integer argument registers in ABI order (Win64 or SysV x64), so `argN` numbering and
    /// the gap-filling in the signature follow the image, not one hard-coded ABI.
    registers: Vec<Reg>,
    /// x86 stack arguments keyed by `(base register, byte offset)`.
    stack: BTreeMap<(Reg, i64), String>,
    /// Inferred parameter types for register arguments (defaults to `int64`).
    types: BTreeMap<Reg, ArgType>,
    /// Parameter types for x86 stack arguments (from a user prototype).
    stack_types: BTreeMap<(Reg, i64), ArgType>,
    /// Type of a stack argument whose own type is unknown: the slot is 4 bytes wide on
    /// 32-bit targets and 8 on 64-bit ones.
    stack_slot_type: ArgType,
    /// Parameter order from a user prototype: register types alone cannot tell a mixed
    /// integer/float list apart, so the declared order is kept verbatim.
    declared: Option<Vec<(ArgType, String)>>,
}

/// Parameter type inferred from how the argument is used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ArgType {
    Int32,
    #[default]
    Int64,
    /// Explicit CRT prototype width (`size_t`), printed as the portable typedef rather than
    /// a fixed-width `int64` even though it has the same eight-byte register representation.
    SizeT,
    /// Byte-sized memory access through the argument.
    CharPtr,
    /// 2-byte access (`wchar_t*`).
    WCharPtr,
    Int32Ptr,
    Int64Ptr,
    /// Mixed or unknown access widths behind a pointer.
    VoidPtr,
    /// Opaque C stdio stream (`FILE*`) from a canonical CRT prototype.
    FilePtr,
    /// Scalar floating-point parameter (`xmm0`..`xmm3`).
    F32,
    F64,
}

impl ArgType {
    pub const fn c_name(self) -> &'static str {
        match self {
            ArgType::Int32 => "int32",
            ArgType::Int64 => "int64",
            ArgType::SizeT => "size_t",
            ArgType::CharPtr => "char*",
            ArgType::WCharPtr => "wchar_t*",
            ArgType::Int32Ptr => "int32*",
            ArgType::Int64Ptr => "int64*",
            ArgType::VoidPtr => "void*",
            ArgType::FilePtr => "FILE*",
            ArgType::F32 => "f32",
            ArgType::F64 => "f64",
        }
    }

    pub const fn is_pointer(self) -> bool {
        matches!(
            self,
            ArgType::CharPtr
                | ArgType::WCharPtr
                | ArgType::Int32Ptr
                | ArgType::Int64Ptr
                | ArgType::VoidPtr
                | ArgType::FilePtr
        )
    }
}

impl ArgNames {
    /// AAPCS64 integer parameters: `x0`–`x7`, with `xN` named `argN+1` where `mask` has bit
    /// N set. Types start as `int64`; the A64 signature recovery does not infer pointers yet.
    pub fn from_aarch64(mask: u16) -> Self {
        let registers: Vec<Reg> = (0..8u16)
            .map(|number| Reg::aarch64(number, 8, false).base)
            .collect();
        let mut names = BTreeMap::new();
        let mut types = BTreeMap::new();
        for (index, register) in registers.iter().enumerate() {
            if mask & (1 << index) != 0 {
                names.insert(*register, format!("arg{}", index + 1));
                types.insert(*register, ArgType::Int64);
            }
        }
        Self {
            names,
            registers,
            stack: BTreeMap::new(),
            types,
            stack_types: BTreeMap::new(),
            stack_slot_type: ArgType::Int64,
            declared: None,
        }
    }

    pub fn name_for(&self, reg: Reg) -> Option<&str> {
        self.names.get(&reg).map(String::as_str)
    }

    pub fn name_for_stack(&self, base: Reg, offset: i64) -> Option<&str> {
        self.stack.get(&(base, offset)).map(String::as_str)
    }

    /// True when the argument was inferred as a pointer (`char*`, `wchar_t*`, `int32*`,
    /// `int64*` or `void*`), i.e. field-style rendering through it is meaningful.
    /// Fill in x86 stack-argument types from how the loaded value is used: an argument whose
    /// value becomes the base of another memory access is a pointer, and the widths used
    /// through it pick `char*`/`wchar_t*`/`int32*`, or `void*` when they disagree.
    pub fn infer_stack_types(
        &mut self,
        lifted: &[recraft_ir::LiftedInsn],
        exprs: &[Expr],
        stack: &BTreeMap<(Reg, i64), String>,
    ) {
        if stack.is_empty() {
            return;
        }
        // Argument slot -> register that received its value.
        let mut registers: BTreeMap<Reg, (Reg, i64)> = BTreeMap::new();
        for item in lifted {
            for stmt in &item.stmts {
                let Stmt::WriteReg { reg, value } = stmt else {
                    continue;
                };
                let Some((base, offset)) = load_stack_slot(exprs, *value) else {
                    continue;
                };
                if stack.contains_key(&(base, offset)) {
                    registers.insert(reg.base, (base, offset));
                }
            }
        }
        if registers.is_empty() {
            return;
        }
        // Widths accessed through each argument register.
        let mut widths: BTreeMap<(Reg, i64), BTreeSet<u8>> = BTreeMap::new();
        for item in lifted {
            for stmt in &item.stmts {
                match stmt {
                    Stmt::Store { addr, .. } | Stmt::StoreFloat { addr, .. } => {
                        record_through(exprs, *addr, &registers, &mut widths);
                    }
                    Stmt::WriteReg { value, .. } => {
                        record_through(exprs, *value, &registers, &mut widths);
                    }
                    Stmt::PseudoCall { args, .. } => {
                        for arg in args {
                            record_through(exprs, *arg, &registers, &mut widths);
                        }
                    }
                    Stmt::Call { .. } | Stmt::CallIndirect { .. } | Stmt::Intrinsic { .. } => {}
                }
            }
        }
        for slot in registers.values() {
            let Some(seen) = widths.get(slot) else {
                continue;
            };
            let ty = match (seen.len(), seen.iter().next()) {
                (1, Some(1)) => ArgType::CharPtr,
                (1, Some(2)) => ArgType::WCharPtr,
                (1, Some(4)) => ArgType::Int32Ptr,
                (1, Some(8)) => ArgType::Int64Ptr,
                _ => ArgType::VoidPtr,
            };
            self.stack_types.insert(*slot, ty);
        }
    }
    pub fn is_pointer_arg(&self, reg: Reg) -> bool {
        self.types.get(&reg).is_some_and(|ty| ty.is_pointer())
    }

    /// True when the register is one of the x64 floating-point argument registers.
    pub fn is_float_arg(&self, reg: Reg) -> bool {
        X64_FLOAT_ARG_REGS.contains(&reg)
    }

    /// Element size in bytes for a pointer-typed argument (`None` for `void*`/scalars).
    pub fn pointer_elem_size(&self, reg: Reg) -> Option<u64> {
        self.types.get(&reg).and_then(|ty| match ty {
            ArgType::CharPtr => Some(1),
            ArgType::WCharPtr => Some(2),
            ArgType::Int32Ptr => Some(4),
            ArgType::Int64Ptr => Some(8),
            _ => None,
        })
    }

    /// The ABI register list in use; `Default` (and old callers) mean Win64.
    fn register_list(&self) -> &[Reg] {
        if self.registers.is_empty() {
            &X64_ARG_REGS
        } else {
            &self.registers
        }
    }

    /// Calling-convention slot (0-based) of a register argument: `argN` -> `N - 1`.
    pub fn slot_of(&self, reg: Reg) -> Option<u8> {
        self.register_list()
            .iter()
            .position(|candidate| *candidate == reg)
            .map(|index| index as u8)
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty() && self.stack.is_empty()
    }

    /// Number of recovered argument locations (register + stack).
    pub fn count(&self) -> usize {
        self.names
            .keys()
            .filter(|reg| self.register_list().contains(reg))
            .count()
            + self.stack.len()
    }

    /// Build arguments from a parsed user prototype (x64 register arguments; at most
    /// four integer and four floating-point slots are representable without stack-argument
    /// layout).
    pub fn from_prototype(params: &[ProtoParam]) -> Self {
        let mut names = BTreeMap::new();
        let mut types = BTreeMap::new();
        let mut integer_slot = 0;
        let mut float_slot = 0;
        for param in params {
            let reg = match param.ty {
                ArgType::F32 | ArgType::F64 => {
                    let Some(reg) = X64_FLOAT_ARG_REGS.get(float_slot).copied() else {
                        break;
                    };
                    float_slot += 1;
                    reg
                }
                _ => {
                    let Some(reg) = X64_ARG_REGS.get(integer_slot).copied() else {
                        break;
                    };
                    integer_slot += 1;
                    reg
                }
            };
            names.insert(reg, param.name.clone());
            types.insert(reg, param.ty);
        }
        let declared = params
            .iter()
            .map(|param| (param.ty, param.name.clone()))
            .collect();
        ArgNames {
            names,
            registers: X64_ARG_REGS.to_vec(),
            stack: BTreeMap::new(),
            types,
            stack_types: BTreeMap::new(),
            stack_slot_type: ArgType::Int64,
            declared: Some(declared),
        }
    }

    /// Override x86 stack-argument names/types from a parsed prototype, in stack order.
    pub fn apply_prototype_x86(&mut self, params: &[ProtoParam]) {
        let mut keys: Vec<(Reg, i64)> = self.stack.keys().copied().collect();
        keys.sort_by_key(|(_, offset)| *offset);
        for ((base, offset), param) in keys.iter().zip(params) {
            self.stack.insert((*base, *offset), param.name.clone());
            self.stack_types.insert((*base, *offset), param.ty);
        }
    }

    /// Register arguments in calling-convention order.
    pub fn ordered(&self) -> Vec<(&'static str, &str)> {
        self.ordered_regs()
            .into_iter()
            .map(|(reg, name)| (reg.name64(), name))
            .collect()
    }

    fn ordered_regs(&self) -> Vec<(Reg, &str)> {
        self.register_list()
            .iter()
            .filter_map(|reg| self.names.get(reg).map(|name| (*reg, name.as_str())))
            .collect()
    }

    /// Stack arguments as `([ebp+0x8], arg1)` in offset order.
    pub fn stack_ordered(&self) -> Vec<(String, &str)> {
        // One entry per argument name; the extra slot an argument may be re-read through is
        // the same parameter.
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        self.stack
            .iter()
            .filter(|(_, name)| seen.insert(name.as_str()))
            .map(|((base, offset), name)| {
                let prefix = if *base == Reg::Rbp { "ebp" } else { "esp" };
                (format!("[{prefix}+{offset:#x}]"), name.as_str())
            })
            .collect()
    }

    /// C parameter list (`int64 arg1, char* arg2`) or `void`.
    pub fn signature(&self) -> String {
        let mut params: Vec<String> = Vec::new();
        if let Some(declared) = &self.declared {
            params.extend(
                declared
                    .iter()
                    .map(|(ty, name)| format!("{} {name}", ty.c_name())),
            );
            return if params.is_empty() {
                "void".to_owned()
            } else {
                params.join(", ")
            };
        }
        // Fill gaps between recovered x64 argument registers: a function that reads rcx
        // and r8 still has the rdx parameter in its ABI, even if the body never uses it.
        if let Some(highest) = self
            .register_list()
            .iter()
            .rposition(|reg| self.names.contains_key(reg))
        {
            for (index, reg) in self.register_list().iter().enumerate().take(highest + 1) {
                let name = self
                    .names
                    .get(reg)
                    .cloned()
                    .unwrap_or_else(|| format!("arg{}", index + 1));
                let ty = self.types.get(reg).copied().unwrap_or(ArgType::Int64);
                params.push(format!("{} {name}", ty.c_name()));
            }
        }
        // One parameter per argument name: a function may read the same argument through
        // several stack slots (after a push or a sub esp), and those must not become separate
        // parameters.
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for ((base, offset), name) in &self.stack {
            if !seen.insert(name.as_str()) {
                continue;
            }
            let ty = self
                .stack_types
                .get(&(*base, *offset))
                .copied()
                .unwrap_or(self.stack_slot_type);
            params.push(format!("{} {name}", ty.c_name()));
        }
        // A function whose parameters all arrive in registers: name the floating-point ones
        // after the integer slots. Mixed integer/float parameter *order* is not recoverable
        // without prototypes, so a function with integer arguments leaves `xmmN` unnamed.
        if self.count() == 0 {
            for reg in X64_FLOAT_ARG_REGS {
                let Some(name) = self.names.get(&reg) else {
                    continue;
                };
                let ty = self.types.get(&reg).copied().unwrap_or(ArgType::F32);
                params.push(format!("{} {name}", ty.c_name()));
            }
        }
        if params.is_empty() {
            "void".to_owned()
        } else {
            params.join(", ")
        }
    }

    /// `arg1=rcx, arg2=[ebp+0x8]` for a leading comment.
    pub fn comment(&self) -> String {
        let mut parts: Vec<String> = self
            .ordered()
            .iter()
            .map(|(reg, name)| format!("{name}={reg}"))
            .collect();
        parts.extend(X64_FLOAT_ARG_REGS.iter().filter_map(|reg| {
            self.names
                .get(reg)
                .map(|name| format!("{name}={}", reg.name64()))
        }));
        parts.extend(
            self.stack_ordered()
                .iter()
                .map(|(location, name)| format!("{name}={location}")),
        );
        parts.join(", ")
    }
}

/// Inferred return type for the pseudo-C signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReturnKind {
    Void,
    Int32,
    Int64,
    SizeT,
    /// Pointer returns keep their pointee spelling in the signature (`char*`, `void*`, …)
    /// instead of collapsing to the 64-bit integer register width. The machine value still
    /// lives in `rax`; only the prototype-facing C type distinguishes them.
    CharPtr,
    WCharPtr,
    Int32Ptr,
    Int64Ptr,
    VoidPtr,
    FilePtr,
    /// Scalar floating-point return in `xmm0` (`f32`/`f64`).
    F32,
    F64,
}

impl ReturnKind {
    pub const fn c_name(self) -> &'static str {
        match self {
            ReturnKind::Void => "void",
            ReturnKind::Int32 => "int32",
            ReturnKind::Int64 => "int64",
            ReturnKind::SizeT => "size_t",
            ReturnKind::CharPtr => "char*",
            ReturnKind::WCharPtr => "wchar_t*",
            ReturnKind::Int32Ptr => "int32*",
            ReturnKind::Int64Ptr => "int64*",
            ReturnKind::VoidPtr => "void*",
            ReturnKind::FilePtr => "FILE*",
            ReturnKind::F32 => "f32",
            ReturnKind::F64 => "f64",
        }
    }
}

/// Calling convention inferred from the function epilogue (x86) or fixed (x64).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallingConvention {
    /// Windows x64 fastcall: no keyword in the signature.
    System,
    Cdecl,
    Stdcall,
}

impl CallingConvention {
    pub const fn keyword(self) -> &'static str {
        match self {
            CallingConvention::System => "",
            CallingConvention::Cdecl => "__cdecl ",
            CallingConvention::Stdcall => "__stdcall ",
        }
    }
}

/// Everything the printer needs for an L2 signature and body.
#[derive(Debug, Clone)]
pub struct L2Info {
    pub args: ArgNames,
    pub ret: ReturnKind,
    pub abi: CallingConvention,
    /// The callee spills all four x64 argument registers into the caller's home area and
    /// forwards a `va_list`; the signature must carry the trailing `...` without treating
    /// the spilled registers as fixed parameters.
    pub variadic: bool,
}

impl L2Info {
    /// Parameter list for the signature line. Ordinary functions keep the recovered list
    /// verbatim; a variadic callee appends the C `...` marker after its fixed parameters.
    pub fn signature(&self) -> String {
        let params = self.args.signature();
        if !self.variadic {
            return params;
        }
        if params == "void" {
            "...".to_owned()
        } else {
            format!("{params}, ...")
        }
    }
}

/// Recover argument names, return type and calling convention.
pub fn recover_l2(session: &dyn SessionView, start: Address, end: Address) -> Result<L2Info> {
    let abi = calling_convention(session, start, end)?;
    let mut args = recover_args(session, start, end)?;
    let mut ret = recover_return(session, start, end)?;
    // Names recognised by the built-in CRT signatures (or given by the user) can carry a
    // canonical prototype. The machine evidence still supplies the calling convention and
    // variadic flag; the prototype only fixes the types, parameter names and return width
    // that the binary cannot spell out after symbols were stripped.
    if let Some(name) = session.name_at(start)?
        && let Some(text) = builtin_prototype(&name)
        && let Some(parsed) = parse_prototype(text)
    {
        ret = parsed.ret;
        if session.image().is_64 {
            args = ArgNames::from_prototype(&parsed.params);
        } else {
            args.apply_prototype_x86(&parsed.params);
        }
    }
    let variadic =
        session.image().is_64 && crate::structuring::is_variadic_target(session, start, end);
    Ok(L2Info {
        args,
        ret,
        abi,
        variadic,
    })
}

/// L2-lite recovery for AArch64.
///
/// The x86 recovery reads `rax` and the Win64/SysV argument registers, so it cannot run on
/// an A64 function. This version recovers only what the A64 lifter already proves:
///
/// - integer parameters are `x0`–`x7` read before their first write (AAPCS64), named
///   `arg1`…; floating-point arguments are not tracked yet;
/// - the return type is `void` unless the function writes `x0`/`w0`, in which case it is
///   `int64`/`int32` (last write wins).
///
/// User prototypes and pointer/struct inference are not applied here yet.
pub fn recover_l2_aarch64(
    session: &dyn SessionView,
    start: Address,
    end: Address,
) -> Result<L2Info> {
    use recraft_ir::aarch64::A64Lifter;

    let cfg = recraft_analysis::build_cfg(session, start, end)?;
    let reachable: std::collections::BTreeSet<u64> = cfg
        .blocks
        .iter()
        .flat_map(|block| block.insns.iter().map(|insn| insn.addr.get()))
        .collect();
    let mut decoded = Vec::with_capacity(reachable.len());
    for address in reachable {
        if let Some(insn) = session.decoded_at(Address::new(address))? {
            decoded.push(insn);
        }
    }
    let mut lifter = A64Lifter::new();
    let _ = lifter.lift_region(&decoded);
    let mut ret = ReturnKind::Void;
    for insn in &decoded {
        for written in &insn.writes {
            match written.as_str() {
                "x0" => ret = ReturnKind::Int64,
                "w0" => ret = ReturnKind::Int32,
                _ => {}
            }
        }
    }
    Ok(L2Info {
        args: ArgNames::from_aarch64(lifter.arg_register_mask()),
        ret,
        abi: CallingConvention::System,
        variadic: false,
    })
}

/// Canonical prototypes for the library names ReCraft can recover without symbols.
///
/// These are deliberately limited to functions with a single stable C signature across the
/// Win64/SysV targets we currently lift. Crucially they are applied only when recovering a
/// function's *own* signature; call sites keep using the user-prototype map and the format
/// string arity logic, so making `printf` variadic here does not truncate its `%` arguments.
pub fn builtin_prototype(name: &str) -> Option<&'static str> {
    Some(match name {
        "printf" => "int32 printf(const char* format, ...)",
        "wprintf" => "int32 wprintf(const wchar_t* format, ...)",
        "puts" => "int32 puts(const char* text)",
        "fgets" => "char* fgets(char* buffer, int32 size, FILE* stream)",
        "fflush" => "int32 fflush(FILE* stream)",
        "fclose" => "int32 fclose(FILE* stream)",
        "fopen" => "FILE* fopen(const char* path, const char* mode)",
        "fread" | "fwrite" => "size_t fread(void* buffer, size_t size, size_t count, FILE* stream)",
        "fputs" => "int32 fputs(const char* text, FILE* stream)",
        "fputc" | "fgetc" => "int32 fgetc(FILE* stream)",
        "putchar" | "getchar" => "int32 getchar(void)",
        "strpbrk" => "char* strpbrk(const char* text, const char* accept)",
        "strchr" | "strrchr" => "char* strchr(const char* text, int32 value)",
        "strcmp" => "int32 strcmp(const char* lhs, const char* rhs)",
        "strlen" => "size_t strlen(const char* text)",
        "memcpy" | "memmove" => "void* memcpy(void* dest, const void* src, size_t count)",
        "memset" => "void* memset(void* dest, int32 value, size_t count)",
        "malloc" => "void* malloc(size_t size)",
        "calloc" => "void* calloc(size_t count, size_t size)",
        "free" => "void free(void* memory)",
        "qsort" => "void qsort(void* base, size_t count, size_t size, void* compare)",
        "abort" => "void abort(void)",
        "exit" => "void exit(int32 code)",
        "atexit" => "int32 atexit(void* function)",
        "_onexit" => "void* _onexit(void* function)",
        "__acrt_iob_func" | "_acrt_iob_func" => "FILE* __acrt_iob_func(uint32 index)",
        "strcpy_s" => "int32 strcpy_s(char* dest, size_t size, const char* src)",
        "strncpy_s" => "int32 strncpy_s(char* dest, size_t size, const char* src, size_t count)",
        _ => return None,
    })
}

/// The calling convention a function's compiler used, looked up by architecture.
///
/// x64 has a single convention (the Microsoft x64 one, which needs no keyword),
/// 32-bit x86 needs the epilogue to tell cdecl from stdcall, and AArch64 will use
/// AAPCS64 (also keyword-free) once its lifter exists.
fn calling_convention(
    session: &dyn SessionView,
    start: Address,
    end: Address,
) -> Result<CallingConvention> {
    match session.arch() {
        Arch::X86 => detect_x86_abi(session, start, end),
        Arch::X64 | Arch::Aarch64 => Ok(CallingConvention::System),
    }
}

/// `ret imm16` (stdcall) vs `ret` (cdecl) in the function epilogue.
fn detect_x86_abi(
    session: &dyn SessionView,
    start: Address,
    end: Address,
) -> Result<CallingConvention> {
    let mut addr = start;
    let mut last: Option<DecodedInsn> = None;
    while addr < end {
        let Some(insn) = session.decoded_at(addr)? else {
            break;
        };
        if insn.flow == FlowKind::Invalid {
            break;
        }
        let next = Address::new(addr.get().saturating_add(u64::from(insn.len)));
        last = Some(insn);
        if next <= addr || next >= end {
            break;
        }
        addr = next;
    }
    let Some(insn) = last else {
        return Ok(CallingConvention::Cdecl);
    };
    if insn.mnemonic == "ret" && !insn.operands.is_empty() {
        return Ok(CallingConvention::Stdcall);
    }
    Ok(CallingConvention::Cdecl)
}

/// Return type from writes to `rax`/`eax` before the epilogue, with a tail-call or call
/// fallback: a function whose value comes straight from a call returns a full register.
fn recover_return(session: &dyn SessionView, start: Address, end: Address) -> Result<ReturnKind> {
    let (lifted, _exprs) = lift_function(session, start, end)?;
    let mut width: Option<u8> = None;
    let mut float_width: Option<u8> = None;
    let mut call_like = false;
    for item in &lifted {
        for stmt in &item.stmts {
            match stmt {
                Stmt::Call { .. } => call_like = true,
                Stmt::WriteReg { reg, .. } if reg.base == Reg::Rax => width = Some(reg.width),
                Stmt::WriteReg { reg, .. } if reg.base == Reg::Xmm0 => {
                    float_width = Some(reg.width);
                }
                _ => {}
            }
        }
        if let recraft_ir::Flow::Goto(target) = item.flow
            && (target < start || target >= end)
        {
            // Tail call: the callee's value is returned unchanged.
            call_like = true;
        }
    }
    Ok(match width {
        Some(8) => ReturnKind::Int64,
        Some(_) => ReturnKind::Int32,
        // No integer return register is written: a value left in `xmm0` is a scalar float
        // return (`float f(...)`).
        None if float_width == Some(8) => ReturnKind::F64,
        None if float_width.is_some_and(|width| width < 8) => ReturnKind::F32,
        None if call_like => ReturnKind::Int64,
        None => ReturnKind::Void,
    })
}

/// Find argument locations that the function reads before writing.
pub fn recover_args(session: &dyn SessionView, start: Address, end: Address) -> Result<ArgNames> {
    let ranges = function_ranges(session)?;
    let mut memo = BTreeMap::new();
    recover_args_at(session, start, end, 0, &mut memo, &ranges)
}

/// All defined functions keyed by start, so a nested scan does not query the project once
/// per call site.
fn function_ranges(session: &dyn SessionView) -> Result<HashMap<u64, (Address, Address)>> {
    Ok(session
        .functions()?
        .into_iter()
        .map(|function| (function.start.get(), (function.start, function.end)))
        .collect())
}

/// How deep a direct-call chain is followed while a callee's argument count is needed.
/// A chain of wrappers is common (an API forwarded through a helper), while cycles and
/// very deep chains stop at the limit and simply contribute no extra arguments.
const MAX_CALL_DEPTH: usize = 4;

fn recover_args_at(
    session: &dyn SessionView,
    start: Address,
    end: Address,
    depth: usize,
    memo: &mut BTreeMap<u64, usize>,
    ranges: &HashMap<u64, (Address, Address)>,
) -> Result<ArgNames> {
    if session.image().is_64 {
        recover_x64(session, start, end, depth, memo, ranges)
    } else {
        recover_x86(session, start, end)
    }
}

fn lift_function(
    session: &dyn SessionView,
    start: Address,
    end: Address,
) -> Result<(Vec<recraft_ir::LiftedInsn>, Vec<Expr>)> {
    // The call argument list is in the image's ABI order. Win64's default order made
    // `rdi`/`rsi` invisible on ELF and cleared the wrong caller-saved set.
    let mut lifter = Lifter::with_abi(crate::call_abi(session));
    let use_kuna = matches!(
        session.arch(),
        recraft_core::Arch::X86 | recraft_core::Arch::X64
    ) && recraft_core::x86_kuna_enabled();
    let mut lifted = Vec::new();
    let mut addr = start;
    while addr < end && lifted.len() < MAX_ARG_SCAN_INSNS {
        let (item, next) = if use_kuna {
            let Some(insn) = session.x86_kuna_insn_at(addr)? else {
                break;
            };
            let insn = recraft_ir::KunaInsn::new(insn);
            let next = insn.next_addr();
            (lifter.lift_kuna(&insn), next)
        } else {
            let Some(insn) = session.insn_at(addr)? else {
                break;
            };
            if insn.is_invalid() {
                break;
            }
            let next = insn.next_addr();
            (lifter.lift(&insn), next)
        };
        lifted.push(item);
        if next <= addr || next >= end {
            break;
        }
        addr = next;
    }
    Ok((lifted, lifter.into_exprs()))
}

fn recover_x64(
    session: &dyn SessionView,
    start: Address,
    end: Address,
    depth: usize,
    memo: &mut BTreeMap<u64, usize>,
    ranges: &HashMap<u64, (Address, Address)>,
) -> Result<ArgNames> {
    let scan = scan_incoming_args(session, start, end, depth, memo, ranges)?;
    let registers = argument_registers(session);
    let mut names = BTreeMap::new();
    for (index, reg) in registers.iter().enumerate() {
        if scan.incoming.contains(reg) {
            names.insert(*reg, format!("arg{}", index + 1));
        }
    }
    // Unoptimised builds spill a parameter to a frame slot in the prologue and only read the
    // slot afterwards (`mov [rbp-0x18], rdi`). The value flow still records the register read,
    // so a store in the first instructions is the evidence that it was an incoming argument.
    let (prologue, prologue_exprs) = lift_function(session, start, end)?;
    for item in prologue.iter().take(8) {
        for stmt in &item.stmts {
            let Stmt::Store { value, .. } = stmt else {
                continue;
            };
            for (index, reg) in registers.iter().enumerate() {
                if names.contains_key(reg) {
                    continue;
                }
                let mut found = false;
                walk_live_reads(&prologue_exprs, *value, &mut |view| {
                    if view.base == *reg {
                        found = true;
                    }
                });
                if found {
                    names.insert(*reg, format!("arg{}", index + 1));
                }
            }
        }
    }
    let (mut types, weak_pointers) =
        infer_pointer_types(session, start, end, &names, depth, memo, ranges)?;
    // A parameter only ever read through its 32-bit half is an `int` in the source.
    // Memory-based pointer inference wins over the read width, but a pointer hint that
    // only came from an in-image callee is weaker than the scalar width evidence.
    for (reg, widths) in &scan.widths {
        if names.contains_key(reg)
            && (!types.contains_key(reg) || weak_pointers.contains(reg))
            && widths.len() == 1
            && widths.contains(&4)
        {
            types.insert(*reg, ArgType::Int32);
        }
    }
    // A function with no integer parameters can still take scalar floats in `xmm0`..: name
    // them in slot order and type them from the read width. Mixed integer/float argument
    // order is not recoverable without a prototype, so those stay raw registers.
    if names.is_empty() {
        for (index, reg) in X64_FLOAT_ARG_REGS.iter().enumerate() {
            let Some(read_sizes) = scan.floats.get(reg) else {
                continue;
            };
            // A 16-byte load/store is a vector operation, not a scalar parameter.
            if read_sizes.contains(&16) && read_sizes.len() == 1 {
                continue;
            }
            let ty = if read_sizes.contains(&8) {
                ArgType::F64
            } else {
                ArgType::F32
            };
            names.insert(*reg, format!("arg{}", index + 1));
            types.insert(*reg, ty);
        }
    }
    Ok(ArgNames {
        names,
        registers: registers.to_vec(),
        stack: BTreeMap::new(),
        types,
        stack_types: BTreeMap::new(),
        stack_slot_type: ArgType::Int32,
        declared: None,
    })
}

/// Argument count of the function at `[start, end)`, without the pointer-type inference
/// (which rescans the whole range). Used while following direct calls, where only the
/// arity matters.
pub(crate) fn recover_arg_count(
    session: &dyn SessionView,
    start: Address,
    end: Address,
    memo: &mut BTreeMap<u64, usize>,
    ranges: &HashMap<u64, (Address, Address)>,
) -> Result<usize> {
    if let Some(count) = memo.get(&start.get()) {
        return Ok(*count);
    }
    let count = if session.image().is_64 {
        scan_incoming_args(session, start, end, 0, memo, ranges)?
            .incoming
            .len()
    } else {
        recover_x86(session, start, end)?.count()
    };
    memo.insert(start.get(), count);
    Ok(count)
}

/// Registers whose incoming value the function consumes, and the widths those reads used.
struct IncomingScan {
    incoming: BTreeSet<Reg>,
    widths: BTreeMap<Reg, BTreeSet<u8>>,
    /// Floating-point argument registers read before being written, with read widths.
    floats: BTreeMap<Reg, BTreeSet<u8>>,
}

/// Registers whose incoming value the function consumes: read before their first write, or
/// consumed as an argument by a direct call.
fn scan_incoming_args(
    session: &dyn SessionView,
    start: Address,
    end: Address,
    depth: usize,
    memo: &mut BTreeMap<u64, usize>,
    ranges: &HashMap<u64, (Address, Address)>,
) -> Result<IncomingScan> {
    let (lifted, exprs) = lift_function(session, start, end)?;
    let arg_registers: BTreeSet<Reg> = argument_registers(session).iter().copied().collect();
    let mut written: BTreeSet<Reg> = BTreeSet::new();
    let mut incoming: BTreeSet<Reg> = BTreeSet::new();
    let mut widths: BTreeMap<Reg, BTreeSet<u8>> = BTreeMap::new();
    let mut floats: BTreeMap<Reg, BTreeSet<u8>> = BTreeMap::new();

    for item in &lifted {
        for stmt in &item.stmts {
            // A write's value is read *before* the write, so `xor r8d, r8d` must not look
            // like an incoming `r8`; only live registers count (self-cancelling forms are
            // constants, see `walk_live_reads`).
            let mut reads: Vec<(Reg, u8)> = Vec::new();
            let mut float_sizes: BTreeSet<u8> = BTreeSet::new();
            match stmt {
                Stmt::WriteReg { value, .. } => {
                    walk_live_reads(&exprs, *value, &mut |view| {
                        reads.push((view.base, view.width));
                    });
                    walk_float_sizes(&exprs, *value, &mut |size| {
                        float_sizes.insert(size);
                    });
                }
                Stmt::Store { addr, value, .. } | Stmt::StoreFloat { addr, value, .. } => {
                    walk_live_reads(&exprs, *addr, &mut |view| {
                        reads.push((view.base, view.width));
                    });
                    walk_live_reads(&exprs, *value, &mut |view| {
                        reads.push((view.base, view.width));
                    });
                    walk_float_sizes(&exprs, *addr, &mut |size| {
                        float_sizes.insert(size);
                    });
                    walk_float_sizes(&exprs, *value, &mut |size| {
                        float_sizes.insert(size);
                    });
                }
                Stmt::Call { .. } | Stmt::CallIndirect { .. } | Stmt::Intrinsic { .. } => {}
                Stmt::PseudoCall { args, .. } => {
                    for arg in args {
                        walk_live_reads(&exprs, *arg, &mut |view| {
                            reads.push((view.base, view.width));
                        });
                        walk_float_sizes(&exprs, *arg, &mut |size| {
                            float_sizes.insert(size);
                        });
                    }
                }
            }
            for (base, width) in reads {
                if arg_registers.contains(&base) && !written.contains(&base) {
                    incoming.insert(base);
                    widths.entry(base).or_default().insert(width);
                }
                if X64_FLOAT_ARG_REGS.contains(&base) && !written.contains(&base) {
                    let sizes = floats.entry(base).or_default();
                    sizes.insert(width);
                    // The register view of an xmm operand is 16 bytes wide even for a
                    // scalar op; the memory operand's size tells `float` from `double`.
                    for size in &float_sizes {
                        sizes.insert(*size);
                    }
                }
            }
            // A call consumes the argument registers its callee declares. Without this a
            // wrapper that forwards its incoming `rcx` to a helper (`call_str` 鈫?            // `str_probe`) looks argument-less, and the call site loses the argument too.
            if let Stmt::Call { target, args } = stmt {
                // A variadic callee takes exactly the arguments its format string names; the
                // registers behind the rest are leftovers the call site happened to hold and
                // are not incoming parameters of this function.
                let count =
                    match variadic_argument_count(session, target.get(), args, &exprs, ranges) {
                        Some(count) => count,
                        None => call_arity(session, *target, depth, memo, ranges)?,
                    };
                for reg in argument_registers(session)
                    .iter()
                    .take(count.min(args.len()))
                {
                    if !written.contains(reg) {
                        incoming.insert(*reg);
                    }
                }
            }
            if let Stmt::WriteReg { reg, .. } = stmt {
                written.insert(reg.base);
            }
            // An unmodelled instruction may write an argument register (`cpuid` writes
            // `ecx`/`edx`, a bit test updates its first operand). Treating that register
            // as written keeps its later reads from looking like parameters.
            if let Stmt::Intrinsic { text } = stmt {
                for reg in clobbered_arg_registers(text) {
                    written.insert(reg);
                }
            }
        }
    }

    Ok(IncomingScan {
        incoming,
        widths,
        floats,
    })
}

/// Visit the byte sizes of floating-point memory operands inside an expression.
/// The number of arguments a call to a variadic callee consumes: the format string plus one
/// per conversion. None when the callee is not variadic or its first argument is not a
/// literal format string, so the callee's own parameter count is used instead.
fn variadic_argument_count(
    session: &dyn SessionView,
    target: u64,
    args: &[ExprId],
    exprs: &[Expr],
    ranges: &HashMap<u64, (Address, Address)>,
) -> Option<usize> {
    let (start, end) = ranges.get(&target).copied()?;
    if !crate::structuring::is_variadic_target(session, start, end) {
        return None;
    }
    let Expr::Const(address) = exprs[*args.first()? as usize] else {
        return None;
    };
    let format = session.string_at(Address::new(address)).ok().flatten()?;
    Some(1 + crate::structuring::format_argument_count(&format))
}

fn walk_float_sizes(exprs: &[Expr], id: ExprId, visit: &mut impl FnMut(u8)) {
    match &exprs[id as usize] {
        Expr::Const(_) | Expr::Temp(_) | Expr::Reg(_) => {}
        Expr::Load { addr, .. } => walk_float_sizes(exprs, *addr, visit),
        Expr::LoadFloat { addr, size } => {
            visit(*size);
            walk_float_sizes(exprs, *addr, visit);
        }
        Expr::Bin { lhs, rhs, .. } | Expr::Cmp { lhs, rhs, .. } => {
            walk_float_sizes(exprs, *lhs, visit);
            walk_float_sizes(exprs, *rhs, visit);
        }
        Expr::Un { arg, .. } | Expr::Cast { arg, .. } => walk_float_sizes(exprs, *arg, visit),
        Expr::Select {
            cond,
            then,
            otherwise,
        } => {
            walk_float_sizes(exprs, *cond, visit);
            walk_float_sizes(exprs, *then, visit);
            walk_float_sizes(exprs, *otherwise, visit);
        }
        Expr::Builtin { arg, .. } => {
            if let Some(arg) = arg {
                walk_float_sizes(exprs, *arg, visit);
            }
        }
        Expr::UnknownCond(_) => {}
    }
}

/// Visit the registers an expression really reads, ignoring self-cancelling forms that the
/// printer folds to a constant (`xor edx, edx`, `sub edx, edx`, `and edx, 0`).
fn walk_live_reads(exprs: &[Expr], id: ExprId, visit: &mut impl FnMut(&RegView)) {
    match &exprs[id as usize] {
        Expr::Reg(view) => visit(view),
        Expr::Const(_) | Expr::Temp(_) => {}
        Expr::Bin { op, lhs, rhs } => {
            if crate::same_value(exprs, *lhs, *rhs) && matches!(op, BinOp::Xor | BinOp::Sub) {
                return;
            }
            if *op == BinOp::And
                && (matches!(exprs[*lhs as usize], Expr::Const(0))
                    || matches!(exprs[*rhs as usize], Expr::Const(0)))
            {
                return;
            }
            walk_live_reads(exprs, *lhs, visit);
            walk_live_reads(exprs, *rhs, visit);
        }
        Expr::Cmp { lhs, rhs, .. } => {
            walk_live_reads(exprs, *lhs, visit);
            walk_live_reads(exprs, *rhs, visit);
        }
        Expr::Load { addr, .. } | Expr::LoadFloat { addr, .. } => {
            walk_live_reads(exprs, *addr, visit);
        }
        Expr::Un { arg, .. } | Expr::Cast { arg, .. } => walk_live_reads(exprs, *arg, visit),
        Expr::Select {
            cond,
            then,
            otherwise,
        } => {
            walk_live_reads(exprs, *cond, visit);
            walk_live_reads(exprs, *then, visit);
            walk_live_reads(exprs, *otherwise, visit);
        }
        Expr::Builtin { arg, .. } => {
            if let Some(arg) = arg {
                walk_live_reads(exprs, *arg, visit);
            }
        }
        Expr::UnknownCond(_) => {}
    }
}

/// Argument registers an unmodelled instruction certainly writes.
///
/// The IR keeps unsupported instructions as assembly text, so the mnemonic and the first
/// register operand stand in for a write set: implicit outputs are listed (`cpuid`,
/// `rdtsc`, `rep` string ops), otherwise the first register outside a `[...]` memory
/// operand is the destination. A memory operand's base register is only read, so
/// `lock cmpxchg [rcx], rdx` does not hide a later use of `rcx`.
fn clobbered_arg_registers(text: &str) -> Vec<Reg> {
    let text = text.trim().to_ascii_lowercase();
    if matches!(text.as_str(), "int3" | "nop") {
        return Vec::new();
    }
    // Prefixes sit in front of the mnemonic (`lock cmpxchg`, `rep movsb`).
    let mut rest = text.as_str();
    loop {
        let stripped = ["lock ", "rep ", "repne ", "repe ", "bnd "]
            .iter()
            .find_map(|prefix| rest.strip_prefix(prefix));
        match stripped {
            Some(remaining) => rest = remaining,
            None => break,
        }
    }
    let (mnemonic, operands) = rest.split_once(' ').unwrap_or((rest, ""));
    let implicit: &[Reg] = match mnemonic {
        "cpuid" => &[Reg::Rax, Reg::Rbx, Reg::Rcx, Reg::Rdx],
        "rdtsc" | "rdtscp" => &[Reg::Rax, Reg::Rdx, Reg::Rcx],
        "syscall" => &[Reg::Rcx, Reg::R11],
        name if name.starts_with("movs")
            || name.starts_with("stos")
            || name.starts_with("lods")
            || name.starts_with("scas")
            || name.starts_with("cmps") =>
        {
            &[Reg::Rsi, Reg::Rdi, Reg::Rcx]
        }
        _ => &[],
    };
    let mut written: Vec<Reg> = implicit.to_vec();
    if let Some(reg) = first_argument_register(operands) {
        written.push(reg);
    }
    written
}

/// First argument register named outside a `[...]` memory operand in an operand list.
fn first_argument_register(operands: &str) -> Option<Reg> {
    let mut depth = 0usize;
    let mut token = String::new();
    for ch in operands.chars().chain(std::iter::once(' ')) {
        match ch {
            '[' => {
                depth += 1;
                token.clear();
            }
            ']' => {
                depth = depth.saturating_sub(1);
                token.clear();
            }
            _ if ch.is_ascii_alphanumeric() || ch == '_' => {
                if depth == 0 {
                    token.push(ch);
                }
            }
            _ => {
                if let Some(reg) = arg_register(&token) {
                    return Some(reg);
                }
                token.clear();
            }
        }
    }
    None
}

/// Map a register spelling to the ABI argument register it aliases.
fn arg_register(name: &str) -> Option<Reg> {
    Some(match name {
        "rax" | "eax" | "ax" | "al" | "ah" => Reg::Rax,
        "rcx" | "ecx" | "cx" | "cl" | "ch" => Reg::Rcx,
        "rdx" | "edx" | "dx" | "dl" | "dh" => Reg::Rdx,
        "r8" | "r8d" | "r8w" | "r8b" => Reg::R8,
        "r9" | "r9d" | "r9w" | "r9b" => Reg::R9,
        _ => return None,
    })
}

/// Number of arguments a direct call target consumes: a user prototype when present, else
/// the target's own recovered signature depth-first. Unknown targets (imports, thunks with
/// no recoverable body) consume nothing, so the caller's captured values still drive the
/// call-site rendering.
fn call_arity(
    session: &dyn SessionView,
    target: Address,
    depth: usize,
    memo: &mut BTreeMap<u64, usize>,
    ranges: &HashMap<u64, (Address, Address)>,
) -> Result<usize> {
    if let Some(text) = session.prototype_at(target)?
        && let Some(proto) = parse_prototype(&text)
    {
        return Ok(proto.params.len());
    }
    if let Some(count) = memo.get(&target.get()) {
        return Ok(*count);
    }
    if depth >= MAX_CALL_DEPTH {
        return Ok(0);
    }
    let Some((callee_start, callee_end)) = ranges.get(&target.get()).copied() else {
        return Ok(0);
    };
    // Insert the placeholder first so a recursive call chain stops here instead of
    // recursing until the depth limit.
    memo.insert(target.get(), 0);
    let count = if session.image().is_64 {
        scan_incoming_args(session, callee_start, callee_end, depth + 1, memo, ranges)?
            .incoming
            .len()
    } else {
        recover_x86(session, callee_start, callee_end)?.count()
    };
    memo.insert(target.get(), count);
    Ok(count)
}

/// Infer pointer parameter types from accesses through the argument register.
///
/// A single size dominates: 1 -> `char*`, 2 -> `wchar_t*`, 4 -> `int32*`, 8 ->
/// `int64*`; mixed widths become `void*`. Arguments never used as a memory base keep
/// the default `int64`.
fn infer_pointer_types(
    session: &dyn SessionView,
    start: Address,
    end: Address,
    names: &BTreeMap<Reg, String>,
    depth: usize,
    memo: &mut BTreeMap<u64, usize>,
    ranges: &HashMap<u64, (Address, Address)>,
) -> Result<(BTreeMap<Reg, ArgType>, BTreeSet<Reg>)> {
    if names.is_empty() {
        return Ok((BTreeMap::new(), BTreeSet::new()));
    }
    let (lifted, exprs) = lift_function(session, start, end)?;
    let mut written: BTreeSet<Reg> = BTreeSet::new();
    // `r10 = arg1` keeps the argument's pointee evidence as long as neither side is
    // overwritten; the printer names field/array accesses through such a copy the same way.
    let mut aliases: BTreeMap<Reg, Reg> = BTreeMap::new();
    let mut sizes: BTreeMap<Reg, BTreeSet<u8>> = BTreeMap::new();
    let stubs = crate::import_stubs(session);
    let mut file_hints: BTreeSet<Reg> = BTreeSet::new();
    let mut void_hints: BTreeSet<Reg> = BTreeSet::new();
    let mut weak_chars: BTreeSet<Reg> = BTreeSet::new();
    for item in &lifted {
        for stmt in &item.stmts {
            let mut evidence: Vec<(ExprId, u8)> = Vec::new();
            match stmt {
                Stmt::WriteReg { value, .. } => {
                    visit_loads(&exprs, *value, &mut |addr, size| {
                        evidence.push((addr, size))
                    });
                }
                Stmt::Store { addr, value, size } => {
                    evidence.push((*addr, *size));
                    visit_loads(&exprs, *addr, &mut |load, width| {
                        evidence.push((load, width))
                    });
                    visit_loads(&exprs, *value, &mut |load, width| {
                        evidence.push((load, width))
                    });
                }
                Stmt::StoreFloat { addr, value, .. } => {
                    visit_loads(&exprs, *addr, &mut |load, width| {
                        evidence.push((load, width))
                    });
                    visit_loads(&exprs, *value, &mut |load, width| {
                        evidence.push((load, width))
                    });
                }
                Stmt::Call { args, .. } | Stmt::PseudoCall { args, .. } => {
                    for arg in args {
                        visit_loads(&exprs, *arg, &mut |load, width| {
                            evidence.push((load, width))
                        });
                    }
                }
                Stmt::CallIndirect { target } => {
                    visit_loads(&exprs, *target, &mut |load, width| {
                        evidence.push((load, width))
                    });
                }
                Stmt::Intrinsic { .. } => {}
            }
            for (addr, size) in evidence {
                if let Some(reg) = pointer_argument(&exprs, addr, names, &aliases, size) {
                    sizes.entry(reg).or_default().insert(size);
                }
            }
            // A parameter forwarded to a known library function carries that function's
            // parameter type even when the caller never dereferences it (`fopen(arg1, …)`,
            // `strcmp(arg1, …)`, `fclose(arg2)`). Built-in and user prototypes are the
            // evidence here; an unknown callee contributes nothing.
            if let Stmt::Call { target, args } = stmt
                && let Some((param_types, weak)) =
                    call_parameter_types_for(session, start, *target, &stubs, depth, memo, ranges)?
            {
                for (index, arg) in args.iter().enumerate() {
                    let Some(ty) = param_types.get(index).copied() else {
                        break;
                    };
                    if !ty.is_pointer() {
                        continue;
                    }
                    let mut candidates = Vec::new();
                    address_registers(&exprs, *arg, &mut candidates);
                    for view in candidates {
                        let source = resolve_alias(&aliases, view.base);
                        if !names.contains_key(&source) {
                            continue;
                        }
                        if weak {
                            // In-image callees only ever contribute CharPtr (see
                            // `call_parameter_types_for`); keep it weak until we know
                            // the argument has no stronger local evidence.
                            if matches!(ty, ArgType::CharPtr) {
                                weak_chars.insert(source);
                            }
                            continue;
                        }
                        match ty {
                            ArgType::FilePtr => {
                                file_hints.insert(source);
                            }
                            ArgType::VoidPtr => {
                                void_hints.insert(source);
                            }
                            ArgType::CharPtr => {
                                sizes.entry(source).or_default().insert(1);
                            }
                            ArgType::WCharPtr => {
                                sizes.entry(source).or_default().insert(2);
                            }
                            ArgType::Int32Ptr => {
                                sizes.entry(source).or_default().insert(4);
                            }
                            ArgType::Int64Ptr => {
                                sizes.entry(source).or_default().insert(8);
                            }
                            _ => {}
                        }
                    }
                }
            }
            if let Stmt::WriteReg { reg, value } = stmt {
                let base = reg.base;
                written.insert(base);
                // `rax = rdi` and `lea rax, [rdi + 0x400]` both keep the argument's
                // pointee evidence: the register still addresses memory derived from it.
                // Resolve before invalidating so `rax = rax + 8` keeps its existing chain.
                let source = alias_origin(&exprs, *value).map(|reg| resolve_alias(&aliases, reg));
                aliases.remove(&base);
                if base != Reg::Rsp
                    && let Some(source) = source
                    && source != base
                {
                    aliases.insert(base, source);
                }
            }
        }
    }
    let mut types = BTreeMap::new();
    for (reg, observed) in sizes {
        let ty = if observed.len() != 1 {
            ArgType::VoidPtr
        } else {
            match observed.iter().next().copied().unwrap_or(8) {
                1 => ArgType::CharPtr,
                2 => ArgType::WCharPtr,
                4 => ArgType::Int32Ptr,
                _ => ArgType::Int64Ptr,
            }
        };
        types.insert(reg, ty);
    }
    // A stdio stream keeps its opaque name; a bare `void*` hint only fills gaps, since
    // memory-access widths are stronger evidence when both exist.
    for reg in file_hints {
        types.insert(reg, ArgType::FilePtr);
    }
    for reg in void_hints {
        types.entry(reg).or_insert(ArgType::VoidPtr);
    }
    // A callee's `char*` hint must not turn a confidently inferred `int32*` into `void*`
    // by adding a second width, so it only fills arguments with no local pointer evidence.
    let mut weak = BTreeSet::new();
    for reg in weak_chars {
        if let std::collections::btree_map::Entry::Vacant(entry) = types.entry(reg) {
            entry.insert(ArgType::CharPtr);
            weak.insert(reg);
        }
    }
    Ok((types, weak))
}

/// Integer-domain parameter types advertised by a direct call's built-in or user prototype.
///
/// Returns `None` when the target has no prototype or when it has floating-point parameters:
/// `Stmt::Call.args` lists integer argument registers (plus stack arguments), so prototypes
/// with a float slot cannot be indexed by position without per-ABI slot bookkeeping.
fn call_parameter_types(
    session: &dyn SessionView,
    target: Address,
    stubs: &HashMap<u64, crate::StubTarget>,
) -> Result<Option<Vec<ArgType>>> {
    let name = if let Some(stub) = stubs.get(&target.get()) {
        Some(stub.name.clone())
    } else {
        session.name_at(target)?
    };
    let parsed = if let Some(text) = name.as_deref().and_then(builtin_prototype) {
        parse_prototype(text)
    } else if let Some(text) = session.prototype_at(target)? {
        parse_prototype(&text)
    } else {
        None
    };
    Ok(parsed.and_then(|proto| {
        if proto
            .params
            .iter()
            .any(|param| matches!(param.ty, ArgType::F32 | ArgType::F64))
        {
            None
        } else {
            Some(proto.params.iter().map(|param| param.ty).collect())
        }
    }))
}

/// Parameter types a direct call advertises: a built-in/user prototype first, then the
/// callee's own inferred signature for an unknown in-image function (`sub_xxxx`).
fn call_parameter_types_for(
    session: &dyn SessionView,
    caller: Address,
    target: Address,
    stubs: &HashMap<u64, crate::StubTarget>,
    depth: usize,
    memo: &mut BTreeMap<u64, usize>,
    ranges: &HashMap<u64, (Address, Address)>,
) -> Result<Option<(Vec<ArgType>, bool)>> {
    if let Some(types) = call_parameter_types(session, target, stubs)? {
        return Ok(Some((types, false)));
    }
    if depth >= MAX_POINTER_TYPE_DEPTH || target == caller {
        return Ok(None);
    }
    let Some(&(callee_start, callee_end)) = ranges.get(&target.get()) else {
        return Ok(None);
    };
    let callee = recover_args_at(session, callee_start, callee_end, depth + 1, memo, ranges)?;
    // A callee's inferred `int64*`/`void*` is much weaker evidence than a direct access:
    // the callee may itself have guessed, and an eight-byte read is just as often an
    // integer/array element. Propagate only the byte-wide `char*` evidence from an
    // in-image callee; builtin/user prototypes above remain authoritative for the rest.
    let types = argument_registers(session)
        .iter()
        .map(|reg| match callee.types.get(reg).copied() {
            Some(ArgType::CharPtr) => ArgType::CharPtr,
            _ => ArgType::Int64,
        })
        .collect();
    Ok(Some((types, true)))
}

/// Visit every memory load inside an expression with its address and width.
fn visit_loads(exprs: &[Expr], id: ExprId, visit: &mut impl FnMut(ExprId, u8)) {
    match &exprs[id as usize] {
        Expr::Load { addr, size } => {
            visit(*addr, *size);
            visit_loads(exprs, *addr, visit);
        }
        Expr::LoadFloat { addr, .. } => visit_loads(exprs, *addr, visit),
        Expr::Bin { lhs, rhs, .. } | Expr::Cmp { lhs, rhs, .. } => {
            visit_loads(exprs, *lhs, visit);
            visit_loads(exprs, *rhs, visit);
        }
        Expr::Un { arg, .. } | Expr::Cast { arg, .. } => visit_loads(exprs, *arg, visit),
        Expr::Select {
            cond,
            then,
            otherwise,
        } => {
            visit_loads(exprs, *cond, visit);
            visit_loads(exprs, *then, visit);
            visit_loads(exprs, *otherwise, visit);
        }
        Expr::Builtin { arg, .. } => {
            if let Some(arg) = arg {
                visit_loads(exprs, *arg, visit);
            }
        }
        Expr::UnknownCond(_) => {}
        Expr::Reg(_) | Expr::Const(_) | Expr::Temp(_) => {}
    }
}

/// Argument register whose pointer the memory address is based on, if the access width
/// identifies a pointee type. The address only has to originate from the argument: a copy
/// (`r10 = arg1`) or pointer arithmetic (`arg1 + 8`) keeps the pointee evidence.
fn pointer_argument(
    exprs: &[Expr],
    address: ExprId,
    names: &BTreeMap<Reg, String>,
    aliases: &BTreeMap<Reg, Reg>,
    size: u8,
) -> Option<Reg> {
    if !matches!(size, 1 | 2 | 4 | 8) {
        return None;
    }
    let mut candidates = Vec::new();
    address_registers(exprs, address, &mut candidates);
    for view in candidates {
        let source = resolve_alias(aliases, view.base);
        if names.contains_key(&source) {
            return Some(source);
        }
    }
    None
}

/// Registers of an address expression in preference order: the unscaled base first, then
/// fallbacks. A scaled index (`idx * 4`, `idx << 2`) is an element index, not the pointee.
fn address_registers(exprs: &[Expr], id: ExprId, out: &mut Vec<RegView>) {
    match &exprs[id as usize] {
        Expr::Reg(view) => out.push(*view),
        Expr::Cast { arg, .. } => address_registers(exprs, *arg, out),
        Expr::Bin {
            op: BinOp::Add | BinOp::Sub,
            lhs,
            rhs,
        } => {
            address_registers(exprs, *lhs, out);
            address_registers(exprs, *rhs, out);
        }
        _ => {}
    }
}

/// Follow `dst = src` copies back to the register that still holds the argument
/// (`rdx = r10; r10 = rcx` resolves to `rcx`). Reassigning a copy drops its alias, so the
/// chain stops at whichever register was overwritten last.
fn resolve_alias(aliases: &BTreeMap<Reg, Reg>, reg: Reg) -> Reg {
    let mut current = reg;
    for _ in 0..8 {
        match aliases.get(&current) {
            Some(next) if *next != current => current = *next,
            _ => break,
        }
    }
    current
}

/// The single argument register whose value `expr` still is, after copies, casts, and
/// constant pointer arithmetic. `rdi + 0x400` is still `rdi`; `rdi & rsi` and a loaded
/// value are not a pointer derived from an argument.
fn alias_origin(exprs: &[Expr], id: ExprId) -> Option<Reg> {
    match &exprs[id as usize] {
        Expr::Reg(view) => Some(view.base),
        Expr::Cast { arg, .. } => alias_origin(exprs, *arg),
        Expr::Bin {
            op: BinOp::Sub,
            lhs,
            rhs,
        } => {
            // `const - reg` is not pointer arithmetic.
            let reg = alias_origin(exprs, *lhs)?;
            matches!(exprs[*rhs as usize], Expr::Const(_)).then_some(reg)
        }
        Expr::Bin {
            op: BinOp::Add,
            lhs,
            rhs,
        } => {
            let left = alias_origin(exprs, *lhs);
            let right = alias_origin(exprs, *rhs);
            match (left, right) {
                (Some(reg), None) if matches!(exprs[*rhs as usize], Expr::Const(_)) => Some(reg),
                (None, Some(reg)) if matches!(exprs[*lhs as usize], Expr::Const(_)) => Some(reg),
                _ => None,
            }
        }
        _ => None,
    }
}

fn recover_x86(session: &dyn SessionView, start: Address, end: Address) -> Result<ArgNames> {
    let (lifted, exprs) = lift_function(session, start, end)?;
    let mut frame_established = false;
    let mut esp_delta: i64 = 0;
    let mut esp_unknown = false;
    let mut ebp_offsets: BTreeSet<i64> = BTreeSet::new();
    // adjusted argument offset -> observed `[esp+N]` offsets that produced it.
    let mut esp_args: BTreeMap<i64, Vec<i64>> = BTreeMap::new();

    for item in &lifted {
        for stmt in &item.stmts {
            if let Stmt::WriteReg { reg, value } = stmt {
                if reg.base == Reg::Rbp
                    && matches!(&exprs[*value as usize], Expr::Reg(view) if view.base == Reg::Rsp)
                {
                    frame_established = true;
                } else if reg.base == Reg::Rsp && !frame_established {
                    // Track the cumulative stack movement so `[esp+N]` reads after
                    // prologue pushes still map to incoming arguments.
                    match rsp_adjustment(&exprs, *value) {
                        Some(delta) => esp_delta += delta,
                        None => esp_unknown = true,
                    }
                }
            }
            walk_stmt_loads(stmt, &exprs, &mut |addr| {
                let Some((base, offset)) = stack_add(&exprs, addr) else {
                    return;
                };
                if frame_established && base == Reg::Rbp && offset >= 8 && (offset - 8) % 4 == 0 {
                    ebp_offsets.insert(offset);
                } else if !frame_established
                    && !esp_unknown
                    && base == Reg::Rsp
                    && offset >= 4
                    && offset % 4 == 0
                {
                    let adjusted = offset + esp_delta;
                    if adjusted >= 4 && adjusted % 4 == 0 {
                        esp_args.entry(adjusted).or_default().push(offset);
                    }
                }
            });
        }
    }

    let mut stack = BTreeMap::new();
    if frame_established {
        for (index, offset) in ebp_offsets.iter().enumerate() {
            stack.insert((Reg::Rbp, *offset), format!("arg{}", index + 1));
        }
    } else if !esp_unknown {
        for (index, (_, observed)) in esp_args.iter().enumerate() {
            for offset in observed {
                stack.insert((Reg::Rsp, *offset), format!("arg{}", index + 1));
            }
        }
    }
    let mut args = ArgNames {
        names: BTreeMap::new(),
        registers: X64_ARG_REGS.to_vec(),
        stack: stack.clone(),
        types: BTreeMap::new(),
        stack_types: BTreeMap::new(),
        stack_slot_type: ArgType::Int32,
        declared: None,
    };
    args.infer_stack_types(&lifted, &exprs, &stack);
    Ok(args)
}

/// Stack-pointer adjustment encoded in `rsp = rsp 卤 const` (push/pop/sub/add esp).
// `[base + offset]` when the expression is a constant displacement off a stack register.
fn load_stack_slot(exprs: &[Expr], id: ExprId) -> Option<(Reg, i64)> {
    let Expr::Load { addr, .. } = &exprs[id as usize] else {
        return None;
    };
    stack_add(exprs, *addr)
}

/// Record the access widths reachable through the argument registers named in `registers`.
fn record_through(
    exprs: &[Expr],
    id: ExprId,
    registers: &BTreeMap<Reg, (Reg, i64)>,
    widths: &mut BTreeMap<(Reg, i64), BTreeSet<u8>>,
) {
    match &exprs[id as usize] {
        Expr::Load { addr, size } | Expr::LoadFloat { addr, size } => {
            if let Some(base) = address_base(exprs, *addr)
                && let Some(slot) = registers.get(&base)
            {
                widths.entry(*slot).or_default().insert(*size);
            }
            record_through(exprs, *addr, registers, widths);
        }
        Expr::Bin { lhs, rhs, .. } | Expr::Cmp { lhs, rhs, .. } => {
            record_through(exprs, *lhs, registers, widths);
            record_through(exprs, *rhs, registers, widths);
        }
        Expr::Select {
            cond,
            then,
            otherwise,
        } => {
            record_through(exprs, *cond, registers, widths);
            record_through(exprs, *then, registers, widths);
            record_through(exprs, *otherwise, registers, widths);
        }
        Expr::Builtin { arg, .. } => {
            if let Some(arg) = arg {
                record_through(exprs, *arg, registers, widths);
            }
        }
        Expr::UnknownCond(_) => {}
        Expr::Un { arg, .. } | Expr::Cast { arg, .. } => {
            record_through(exprs, *arg, registers, widths);
        }
        Expr::Reg(_) | Expr::Const(_) | Expr::Temp(_) => {}
    }
}

/// The base register of a `[reg + const]` (or bare `[reg]`) address.
fn address_base(exprs: &[Expr], id: ExprId) -> Option<Reg> {
    match &exprs[id as usize] {
        Expr::Reg(view) => Some(view.base),
        Expr::Bin { lhs, rhs, .. } => {
            if let Expr::Reg(view) = &exprs[*lhs as usize] {
                Some(view.base)
            } else if let Expr::Reg(view) = &exprs[*rhs as usize] {
                Some(view.base)
            } else {
                None
            }
        }
        _ => None,
    }
}
fn rsp_adjustment(exprs: &[Expr], value: ExprId) -> Option<i64> {
    let Expr::Bin { op, lhs, rhs } = &exprs[value as usize] else {
        return None;
    };
    let lhs_is_rsp = matches!(&exprs[*lhs as usize], Expr::Reg(view) if view.base == Reg::Rsp);
    if !lhs_is_rsp {
        return None;
    }
    let amount = match &exprs[*rhs as usize] {
        Expr::Const(value) => *value as i64,
        _ => return None,
    };
    match op {
        BinOp::Sub => Some(-amount),
        BinOp::Add => Some(amount),
        _ => None,
    }
}

fn stack_add(exprs: &[Expr], id: ExprId) -> Option<(Reg, i64)> {
    let Expr::Bin { op, lhs, rhs } = &exprs[id as usize] else {
        return None;
    };
    if *op != BinOp::Add {
        return None;
    }
    let base_of = |id: ExprId| match &exprs[id as usize] {
        Expr::Reg(view) if matches!(view.base, Reg::Rsp | Reg::Rbp) => Some(view.base),
        _ => None,
    };
    let const_of = |id: ExprId| match &exprs[id as usize] {
        Expr::Const(value) => Some(*value as i64),
        _ => None,
    };
    if let Some(base) = base_of(*lhs)
        && let Some(offset) = const_of(*rhs)
    {
        return Some((base, offset));
    }
    if let Some(base) = base_of(*rhs)
        && let Some(offset) = const_of(*lhs)
    {
        return Some((base, offset));
    }
    None
}

fn walk_stmt_loads(stmt: &Stmt, exprs: &[Expr], visit: &mut impl FnMut(ExprId)) {
    match stmt {
        Stmt::WriteReg { value, .. } => walk_expr_loads(exprs, *value, visit),
        Stmt::Store { addr, value, .. } | Stmt::StoreFloat { addr, value, .. } => {
            walk_expr_loads(exprs, *addr, visit);
            walk_expr_loads(exprs, *value, visit);
        }
        Stmt::Call { .. } | Stmt::CallIndirect { .. } | Stmt::Intrinsic { .. } => {}
        Stmt::PseudoCall { args, .. } => {
            for arg in args {
                walk_expr_loads(exprs, *arg, visit);
            }
        }
    }
}

/// Visits the address expression of every `Load` reachable from `id`.
fn walk_expr_loads(exprs: &[Expr], id: ExprId, visit: &mut impl FnMut(ExprId)) {
    match &exprs[id as usize] {
        Expr::Load { addr, .. } | Expr::LoadFloat { addr, .. } => {
            visit(*addr);
            walk_expr_loads(exprs, *addr, visit);
        }
        Expr::Bin { lhs, rhs, .. } | Expr::Cmp { lhs, rhs, .. } => {
            walk_expr_loads(exprs, *lhs, visit);
            walk_expr_loads(exprs, *rhs, visit);
        }
        Expr::Select {
            cond,
            then,
            otherwise,
        } => {
            walk_expr_loads(exprs, *cond, visit);
            walk_expr_loads(exprs, *then, visit);
            walk_expr_loads(exprs, *otherwise, visit);
        }
        Expr::Un { arg, .. } | Expr::Cast { arg, .. } => walk_expr_loads(exprs, *arg, visit),
        Expr::Builtin { arg, .. } => {
            if let Some(arg) = arg {
                walk_expr_loads(exprs, *arg, visit);
            }
        }
        Expr::UnknownCond(_) => {}
        Expr::Reg(_) | Expr::Const(_) | Expr::Temp(_) => {}
    }
}

/// One parameter of a parsed user prototype.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtoParam {
    pub ty: ArgType,
    /// Parameter name, or a generated `argN` when the declaration omitted it.
    pub name: String,
}

/// Parsed form of a user prototype like `int __stdcall foo(const char* text, int count)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtoSig {
    pub ret: ReturnKind,
    /// Function name from the declaration, when present.
    pub name: Option<String>,
    pub cc: Option<CallingConvention>,
    pub params: Vec<ProtoParam>,
}

/// Best-effort parser for a single C function declaration.
///
/// Supports `RET [__cdecl|__stdcall|__fastcall|__thiscall] name(TYPE [name], ...)`
/// with `const`/`volatile`/`struct` qualifiers and pointer stars; nested parentheses
/// (function pointers) and arrays are not supported and yield `None`.
pub fn parse_prototype(text: &str) -> Option<ProtoSig> {
    let text = text.trim().trim_end_matches(';').trim();
    if text.is_empty() {
        return None;
    }
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close < open {
        return None;
    }
    let head = text[..open].trim();
    let inside = text[open + 1..close].trim();
    if head.contains('(') || inside.contains('(') {
        return None; // function pointers / nested declarators
    }

    let mut cc = None;
    let mut head_tokens: Vec<&str> = Vec::new();
    for token in head.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        if lower.contains("__stdcall") || lower == "stdcall" {
            cc = Some(CallingConvention::Stdcall);
        } else if lower.contains("__cdecl") || lower == "cdecl" {
            cc = Some(CallingConvention::Cdecl);
        } else if lower.contains("__fastcall") || lower.contains("__thiscall") {
            cc = Some(CallingConvention::System);
        } else {
            head_tokens.push(token);
        }
    }
    let name = head_tokens
        .iter()
        .rev()
        .find(|token| is_identifier(token))
        .map(|token| (*token).to_owned());
    if let Some(name_token) = name.as_ref()
        && let Some(index) = head_tokens.iter().rposition(|token| token == name_token)
    {
        head_tokens.remove(index);
    }
    let ret_text = head_tokens.join(" ");
    let ret = parse_return(&ret_text)?;

    let params = if inside.is_empty() || inside.eq_ignore_ascii_case("void") {
        Vec::new()
    } else {
        let mut params = Vec::new();
        for (index, raw) in inside.split(',').enumerate() {
            // `...` is the variadic marker, not a parameter: the call prints exactly the
            // arguments its format string names, so a prototype must not add one.
            if raw.trim() == "..." {
                continue;
            }
            let param = parse_param(raw, index)?;
            params.push(param);
        }
        params
    };
    Some(ProtoSig {
        ret,
        name,
        cc,
        params,
    })
}

fn is_identifier(token: &str) -> bool {
    let mut chars = token.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first == '_' || first.is_ascii_alphabetic())
        && chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
        && !matches!(
            token.to_ascii_lowercase().as_str(),
            "void"
                | "int"
                | "char"
                | "short"
                | "long"
                | "unsigned"
                | "signed"
                | "const"
                | "volatile"
                | "struct"
                | "int32"
                | "int64"
                | "wchar_t"
                | "bool"
                | "float"
                | "double"
                | "size_t"
        )
}

fn parse_return(text: &str) -> Option<ReturnKind> {
    let normalized = text.trim();
    if normalized.is_empty() {
        return None;
    }
    let pointer = normalized.contains('*');
    let lower = normalized.to_ascii_lowercase();
    if !pointer && (lower == "void" || lower.ends_with(" void")) {
        return Some(ReturnKind::Void);
    }
    if !pointer && lower.contains("float") {
        return Some(ReturnKind::F32);
    }
    if !pointer && lower.contains("double") {
        return Some(ReturnKind::F64);
    }
    if pointer {
        // Normalize the same way parameters do so `const char*`, `char *` and
        // `const wchar_t*` keep their pointer type in the signature.
        let base = normalized
            .replace(['*', '&'], " ")
            .split_whitespace()
            .filter(|token| {
                !matches!(
                    token.to_ascii_lowercase().as_str(),
                    "const" | "volatile" | "struct" | "unsigned" | "signed"
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        return Some(match base.to_ascii_lowercase().as_str() {
            "char" | "int8_t" | "uint8_t" => ReturnKind::CharPtr,
            "wchar_t" | "char16_t" => ReturnKind::WCharPtr,
            "int" | "int32" | "int32_t" | "uint32" | "uint32_t" => ReturnKind::Int32Ptr,
            "int64" | "int64_t" | "uint64" | "uint64_t" | "long long" => ReturnKind::Int64Ptr,
            "file" | "file_t" => ReturnKind::FilePtr,
            _ => ReturnKind::VoidPtr,
        });
    }
    if lower.trim() == "size_t" {
        return Some(ReturnKind::SizeT);
    }
    if lower.contains("int64") || lower.contains("long long") {
        return Some(ReturnKind::Int64);
    }
    Some(ReturnKind::Int32)
}

fn parse_param(raw: &str, index: usize) -> Option<ProtoParam> {
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }
    let mut name = format!("arg{}", index + 1);
    let mut type_tokens = tokens.clone();
    if tokens.len() > 1 {
        let last = tokens[tokens.len() - 1];
        if is_identifier(last) {
            name = last.to_owned();
            type_tokens.truncate(tokens.len() - 1);
        }
    }
    let type_text = type_tokens.join(" ");
    if type_text.trim().is_empty() || type_text.contains('[') {
        return None;
    }
    let pointer = type_text.contains('*');
    let base = type_text
        .replace(['*', '&'], " ")
        .split_whitespace()
        .filter(|token| {
            !matches!(
                token.to_ascii_lowercase().as_str(),
                "const" | "volatile" | "struct" | "unsigned" | "signed"
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    let ty = if pointer {
        match base.to_ascii_lowercase().as_str() {
            "char" | "int8_t" | "uint8_t" => ArgType::CharPtr,
            "wchar_t" | "char16_t" => ArgType::WCharPtr,
            "int" | "int32" | "int32_t" | "uint32" | "uint32_t" => ArgType::Int32Ptr,
            "int64" | "int64_t" | "uint64" | "uint64_t" | "long long" => ArgType::Int64Ptr,
            "file" | "file_t" => ArgType::FilePtr,
            _ => ArgType::VoidPtr,
        }
    } else if base == "size_t" {
        ArgType::SizeT
    } else if base.contains("int64") || base == "long long" {
        ArgType::Int64
    } else if base == "float" {
        ArgType::F32
    } else if base == "double" {
        ArgType::F64
    } else {
        ArgType::Int32
    };
    Some(ProtoParam { ty, name })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_prototype_declarations() {
        let parsed = parse_prototype("int __stdcall field_probe(const int* values, int count)")
            .expect("valid prototype");
        assert_eq!(parsed.ret, ReturnKind::Int32);
        assert_eq!(parsed.cc, Some(CallingConvention::Stdcall));
        assert_eq!(parsed.name.as_deref(), Some("field_probe"));
        assert_eq!(parsed.params.len(), 2);
        assert_eq!(parsed.params[0].ty, ArgType::Int32Ptr);
        assert_eq!(parsed.params[0].name, "values");
        assert_eq!(parsed.params[1].ty, ArgType::Int32);
        assert_eq!(parsed.params[1].name, "count");

        let void = parse_prototype("void __cdecl cleanup(void);").expect("void prototype");
        assert_eq!(void.ret, ReturnKind::Void);
        assert_eq!(void.cc, Some(CallingConvention::Cdecl));
        assert!(void.params.is_empty());

        let ptr = parse_prototype("char* dup(const char* text)").expect("pointer return");
        assert_eq!(ptr.ret, ReturnKind::CharPtr);
        assert_eq!(
            parse_prototype("void* alloc(size_t size)").unwrap().ret,
            ReturnKind::VoidPtr
        );
        assert_eq!(
            parse_prototype("const wchar_t* wide(void)").unwrap().ret,
            ReturnKind::WCharPtr
        );
        assert_eq!(
            parse_prototype("int32* slot(void)").unwrap().ret,
            ReturnKind::Int32Ptr
        );
        assert_eq!(
            parse_prototype("int64* slot64(void)").unwrap().ret,
            ReturnKind::Int64Ptr
        );
        let stream = parse_prototype("FILE* fopen(const char* path, const char* mode)")
            .expect("FILE pointer return");
        assert_eq!(stream.ret, ReturnKind::FilePtr);
        assert_eq!(stream.params[0].ty, ArgType::CharPtr);
        let read = parse_prototype("size_t fread(void* buffer, size_t size, FILE* stream)")
            .expect("FILE pointer parameter");
        assert_eq!(read.params[2].ty, ArgType::FilePtr);
        let sized = parse_prototype("size_t fread(void* buffer, size_t size, FILE* stream)")
            .expect("size_t prototype");
        assert_eq!(sized.ret, ReturnKind::SizeT);
        assert_eq!(sized.params[1].ty, ArgType::SizeT);
        assert_eq!(ptr.params[0].ty, ArgType::CharPtr);

        assert!(parse_prototype("int (*callback)(int)").is_none());

        // `...` marks a variadic callee; it is not a parameter of its own.
        let variadic = parse_prototype("int printf(const char* format, ...)").expect("variadic");
        assert_eq!(variadic.params.len(), 1);
        assert_eq!(variadic.params[0].name, "format");
    }

    #[test]
    fn builtin_prototypes_are_parsed_and_variadic_printf_keeps_its_marker() {
        for name in [
            "printf", "wprintf", "puts", "fgets", "fflush", "strpbrk", "strcmp", "strlen",
            "memcpy", "memset", "malloc", "free", "qsort", "strcpy_s",
        ] {
            let text = builtin_prototype(name).unwrap_or_else(|| panic!("no prototype: {name}"));
            assert!(parse_prototype(text).is_some(), "{name}: {text}");
        }
        let printf = parse_prototype(builtin_prototype("printf").unwrap()).unwrap();
        assert_eq!(printf.ret, ReturnKind::Int32);
        assert_eq!(printf.params.len(), 1);
        assert_eq!(printf.params[0].ty, ArgType::CharPtr);
        assert_eq!(printf.params[0].name, "format");
        let info = L2Info {
            args: ArgNames::from_prototype(&printf.params),
            ret: printf.ret,
            abi: CallingConvention::System,
            variadic: true,
        };
        assert_eq!(info.signature(), "char* format, ...");
        assert_eq!(info.args.count(), 1);
    }

    #[test]
    fn unmodelled_instructions_report_the_argument_registers_they_write() {
        assert!(clobbered_arg_registers("cpuid").contains(&Reg::Rcx));
        assert!(clobbered_arg_registers("cpuid").contains(&Reg::Rdx));
        assert_eq!(clobbered_arg_registers("btr edx, 0x1f"), vec![Reg::Rdx]);
        assert_eq!(clobbered_arg_registers("sbb edx, edx"), vec![Reg::Rdx]);
        // A memory operand only reads its base register.
        assert_eq!(
            clobbered_arg_registers("lock cmpxchg [rcx], rdx"),
            vec![Reg::Rdx]
        );
        assert_eq!(
            clobbered_arg_registers("rep movsb"),
            vec![Reg::Rsi, Reg::Rdi, Reg::Rcx]
        );
        assert!(clobbered_arg_registers("pshufd xmm1, xmm1, 0x0").is_empty());
        assert!(clobbered_arg_registers("nop").is_empty());
    }
    use std::path::PathBuf;

    fn corpus_session(arch: &str) -> Option<(Session, tempfile::TempDir)> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../corpus/build/{arch}/corpus.exe"));
        let bytes = std::fs::read(path).ok()?;
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("l2.rcraft");
        let mut session = Session::create(&project, &bytes, &mut |_, _| {}, &|| false).unwrap();
        let result = recraft_analysis::analyze(&mut session).unwrap();
        recraft_analysis::persist(&mut session, &result).unwrap();
        Some((session, dir))
    }

    fn bounds(session: &Session, name: &str) -> (Address, Address) {
        let start = session.addr_of_name(name).unwrap().unwrap();
        let function = session
            .functions()
            .unwrap()
            .into_iter()
            .find(|function| function.start == start)
            .unwrap_or_else(|| panic!("{name} function missing"));
        (function.start, function.end)
    }

    #[test]
    fn x64_add_leaf_uses_two_argument_registers() {
        let Some((session, _dir)) = corpus_session("x64") else {
            return;
        };
        let (start, end) = bounds(&session, "add_leaf");
        let args = recover_args(&session, start, end).unwrap();
        let ordered = args.ordered();
        assert_eq!(ordered.len(), 2, "{ordered:?}");
        assert_eq!(ordered[0], ("rcx", "arg1"));
        assert_eq!(ordered[1], ("rdx", "arg2"));
    }

    #[test]
    fn x64_written_registers_are_not_arguments() {
        let Some((session, _dir)) = corpus_session("x64") else {
            return;
        };
        let (start, end) = bounds(&session, "branchy");
        let args = recover_args(&session, start, end).unwrap();
        assert_eq!(args.ordered().len(), 1, "{:?}", args.ordered());
    }

    #[test]
    fn signature_fills_gaps_between_argument_registers() {
        let mut args = ArgNames::default();
        args.names.insert(Reg::Rcx, "arg1".to_owned());
        args.names.insert(Reg::R8, "arg3".to_owned());
        args.names.insert(Reg::R9, "arg4".to_owned());
        assert_eq!(
            args.signature(),
            "int64 arg1, int64 arg2, int64 arg3, int64 arg4"
        );
    }

    #[test]
    fn float_arguments_print_with_their_type() {
        let mut args = ArgNames::default();
        args.names.insert(Reg::Xmm0, "arg1".to_owned());
        args.names.insert(Reg::Xmm1, "arg2".to_owned());
        args.types.insert(Reg::Xmm0, ArgType::F32);
        args.types.insert(Reg::Xmm1, ArgType::F64);
        assert_eq!(args.signature(), "f32 arg1, f64 arg2");
        assert_eq!(args.comment(), "arg1=xmm0, arg2=xmm1");
        // Float parameters do not count as integer ABI slots.
        assert_eq!(args.count(), 0);

        // With integer arguments the float order is unknown, so xmm stays unnamed.
        let mut mixed = ArgNames::default();
        mixed.names.insert(Reg::Rcx, "arg1".to_owned());
        mixed.names.insert(Reg::Xmm0, "arg2".to_owned());
        assert_eq!(mixed.signature(), "int64 arg1");
    }

    #[test]
    fn float_prototype_types_and_order_are_kept() {
        let parsed = parse_prototype("float scale(float factor, int count)").expect("prototype");
        assert_eq!(parsed.ret, ReturnKind::F32);
        let args = ArgNames::from_prototype(&parsed.params);
        assert_eq!(args.signature(), "f32 factor, int32 count");
        assert_eq!(args.count(), 1);
        assert_eq!(
            parse_prototype("double half(double value)").unwrap().ret,
            ReturnKind::F64
        );
    }

    #[test]
    fn x86_stack_arguments_are_recovered() {
        let Some((session, _dir)) = corpus_session("x86") else {
            return;
        };
        assert!(!session.image().is_64);
        let (start, end) = bounds(&session, "add_leaf");
        let args = recover_args(&session, start, end).unwrap();
        let stack = args.stack_ordered();
        assert_eq!(stack.len(), 2, "{stack:?}");
        assert_eq!(stack[0].1, "arg1");
        assert_eq!(stack[1].1, "arg2");
        // A 32-bit slot is four bytes wide, so the unknown type is `int32`, not `int64`.
        assert!(
            args.signature().contains("int32 arg1"),
            "{}",
            args.signature()
        );
    }

    #[test]
    fn x86_stack_arguments_get_pointer_types() {
        let Some((session, _dir)) = corpus_session("x86") else {
            return;
        };
        let (start, end) = bounds(&session, "str_probe");
        let args = recover_args(&session, start, end).unwrap();
        assert!(
            args.signature().contains("char* arg1"),
            "{}",
            args.signature()
        );
        let (start, end) = bounds(&session, "array_probe");
        let args = recover_args(&session, start, end).unwrap();
        assert!(
            args.signature().contains("int32* arg1, int32 arg2"),
            "{}",
            args.signature()
        );
    }

    #[test]
    fn an_argument_read_through_two_slots_is_one_parameter() {
        let Some((session, _dir)) = corpus_session("x86") else {
            return;
        };
        // nested_loops re-reads its argument after the prologue moves esp; that is still one
        // parameter, not two with the same name.
        let (start, end) = bounds(&session, "nested_loops");
        let args = recover_args(&session, start, end).unwrap();
        let signature = args.signature();
        assert_eq!(signature.matches("arg1").count(), 1, "{signature}");
    }
    #[test]
    fn return_types_and_x64_abi() {
        let Some((session, _dir)) = corpus_session("x64") else {
            return;
        };
        let (start, end) = bounds(&session, "add_leaf");
        let info = recover_l2(&session, start, end).unwrap();
        assert_eq!(info.ret, ReturnKind::Int32);
        assert_eq!(info.abi, CallingConvention::System);
        assert_eq!(info.args.ordered().len(), 2);
    }

    #[test]
    fn x86_cdecl_vs_stdcall_is_detected() {
        let Some((session, _dir)) = corpus_session("x86") else {
            return;
        };
        let (start, end) = bounds(&session, "add_leaf");
        let cdecl = recover_l2(&session, start, end).unwrap();
        assert_eq!(cdecl.abi, CallingConvention::Cdecl);
        assert_eq!(cdecl.ret, ReturnKind::Int32);

        // The stdcall probe is exported under both the plain and decorated names.
        let (start, end) = bounds(&session, "_stdcall_add@8");
        let stdcall = recover_l2(&session, start, end).unwrap();
        assert_eq!(stdcall.abi, CallingConvention::Stdcall);
        assert_eq!(stdcall.ret, ReturnKind::Int32);
    }

    #[test]
    fn pointer_arguments_are_typed_from_memory_access_width() {
        let Some((session, _dir)) = corpus_session("x64") else {
            return;
        };
        let (start, end) = bounds(&session, "str_probe");
        let args = recover_args(&session, start, end).unwrap();
        assert!(
            args.signature().contains("char* arg1"),
            "{}",
            args.signature()
        );

        let (start, end) = bounds(&session, "wide_probe");
        let args = recover_args(&session, start, end).unwrap();
        assert!(
            args.signature().contains("wchar_t* arg1"),
            "{}",
            args.signature()
        );

        // Pure arithmetic arguments stay int64.
        let (start, end) = bounds(&session, "add_leaf");
        let args = recover_args(&session, start, end).unwrap();
        assert!(
            args.signature().contains("int64 arg1"),
            "{}",
            args.signature()
        );
    }

    #[test]
    fn x86_prologue_pushes_do_not_hide_arguments() {
        let Some((session, _dir)) = corpus_session("x86") else {
            return;
        };
        // noinline_helper pushes before touching its arguments; the cumulative esp
        // adjustment still maps the observed [esp+N] reads back to incoming arguments.
        let (start, end) = bounds(&session, "noinline_helper");
        let args = recover_args(&session, start, end).unwrap();
        let stack = args.stack_ordered();
        assert_eq!(stack.len(), 2, "{stack:?}");
        assert_eq!(stack[0].1, "arg1");
        assert_eq!(stack[1].1, "arg2");
        assert!(args.signature().contains("arg1"), "{}", args.signature());
    }

    #[test]
    fn alias_origin_keeps_constant_pointer_offsets() {
        let exprs = vec![
            Expr::Reg(RegView::full(Reg::Rdi)),
            Expr::Const(0x400),
            Expr::Bin {
                op: BinOp::Add,
                lhs: 0,
                rhs: 1,
            },
            Expr::Bin {
                op: BinOp::Sub,
                lhs: 1,
                rhs: 0,
            },
            Expr::Const(4),
            Expr::Bin {
                op: BinOp::Xor,
                lhs: 0,
                rhs: 4,
            },
        ];
        assert_eq!(alias_origin(&exprs, 0), Some(Reg::Rdi));
        assert_eq!(alias_origin(&exprs, 2), Some(Reg::Rdi));
        // A constant on the left of a subtraction is not pointer arithmetic.
        assert_eq!(alias_origin(&exprs, 3), None);
        assert_eq!(alias_origin(&exprs, 5), None);
    }

    #[test]
    fn aarch64_arg_names_fill_register_gaps() {
        let args = ArgNames::from_aarch64(0b0000_0101);
        assert_eq!(
            args.signature(),
            "int64 arg1, int64 arg2, int64 arg3",
            "{}",
            args.signature()
        );
        assert_eq!(
            args.slot_of(Reg::aarch64(2, 8, false).base),
            Some(2),
            "x2 is the third slot"
        );
        assert_eq!(ArgNames::from_aarch64(0).signature(), "void");
    }
}
