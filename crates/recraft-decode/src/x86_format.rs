// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! x86 instruction formatting independent of iced.
//!
//! Kuna supplies the decoded operands and its display text. This module turns that into
//! ReCraft's two spellings: the plain `0x`-hex form used by IR/intrinsics, and IDA's
//! listing form (`28h`, symbol names, `cs:` absolute operands).

use crate::x86_kuna::X86KunaInsn;
use crate::{DecodedOperand, Mode};

/// Source of names the listing substitutes for numeric addresses.
pub trait Symbols {
    /// Name of the code at `address` — a call or branch target.
    fn code(&mut self, address: u64) -> Option<String>;

    /// Name of the data at `address`, addressed with `size` bytes (`1`, `2`, `4`, `8`, …).
    fn data(&mut self, address: u64, size: u32) -> Option<String>;

    /// Name of the data an immediate operand names.
    fn offset(&mut self, address: u64) -> Option<String> {
        self.data(address, 0)
    }
}

/// Intel-syntax formatter.
///
/// [`Formatter::new`] keeps C-style `0x` hex. [`Formatter::ida`] switches to IDA's listing
/// syntax and resolves symbol names.
pub struct Formatter {
    ida: bool,
    symbols: Option<Box<dyn Symbols>>,
    output: String,
}

impl Formatter {
    pub fn new() -> Self {
        Self {
            ida: false,
            symbols: None,
            output: String::new(),
        }
    }

    pub fn ida(symbols: Option<Box<dyn Symbols>>) -> Self {
        Self {
            ida: true,
            symbols,
            output: String::new(),
        }
    }

    /// Full Intel-syntax text.
    pub fn format(&mut self, insn: &X86KunaInsn) -> &str {
        let mut output = String::new();
        render(insn, self.ida, self.symbols.as_deref_mut(), &mut output);
        self.output = output;
        &self.output
    }

    /// Split into `(mnemonic, operands)` for column-based UIs.
    pub fn format_parts(&mut self, insn: &X86KunaInsn) -> (&str, &str) {
        self.format(insn);
        match self.output.split_once(' ') {
            Some((mnemonic, operands)) => (mnemonic, operands),
            None => (&self.output, ""),
        }
    }
}

impl Default for Formatter {
    fn default() -> Self {
        Self::new()
    }
}

fn render<S: Symbols + ?Sized>(
    insn: &X86KunaInsn,
    ida: bool,
    mut symbols: Option<&mut S>,
    output: &mut String,
) {
    let mnemonic = canonical_mnemonic(insn);
    let decoded = &insn.decoded;
    let has_register_operand = decoded
        .operands
        .iter()
        .any(|operand| matches!(operand, DecodedOperand::Register { .. }));
    let omit_memory_size =
        has_register_operand || matches!(decoded.mnemonic.as_str(), "fnstcw" | "fldcw");
    let mut body = normalize_body(
        &insn.display_body,
        omit_memory_size,
        insn.mode,
        &decoded.mnemonic,
        has_register_operand,
    );
    let short_branch =
        decoded.branch_target.is_some() && decoded.len == 2 && decoded.mnemonic.starts_with('j');
    let mut operands = split_operands(&body);
    if ida {
        for (index, operand) in operands.iter_mut().enumerate() {
            let Some(decoded_operand) = decoded.operands.get(index) else {
                continue;
            };
            match decoded_operand {
                DecodedOperand::NearBranch(target) => {
                    if let Some(name) = symbols.as_deref_mut().and_then(|s| s.code(target.get())) {
                        *operand = name;
                    }
                }
                DecodedOperand::Immediate(value) if *value >= 0x1_0000 => {
                    if let Some(name) = symbols.as_deref_mut().and_then(|s| s.offset(*value as u64))
                    {
                        *operand = format!("offset {name}");
                    }
                }
                DecodedOperand::Memory {
                    base,
                    index: None,
                    disp,
                    size,
                    ..
                } if matches!(base.as_deref(), None | Some("rip")) => {
                    let address = *disp as u64;
                    let access_size = if decoded.mnemonic == "lea" {
                        0
                    } else {
                        u32::from(*size)
                    };
                    let name = symbols
                        .as_deref_mut()
                        .and_then(|s| s.data(address, access_size));
                    let segment = if insn.mode == Mode::X64 { "cs:" } else { "ds:" };
                    let existing_segment = operand
                        .split_once('[')
                        .map(|(before, _)| before.trim_end().ends_with(':'))
                        .unwrap_or(false);
                    if let Some(name) = name {
                        *operand = if decoded.mnemonic == "lea" {
                            name
                        } else if existing_segment {
                            let prefix = operand
                                .split_once('[')
                                .map(|(before, _)| before.trim_end().to_owned())
                                .unwrap_or_default();
                            format!("{prefix}{name}")
                        } else {
                            format!("{segment}{name}")
                        };
                    } else if let Some((before, rest)) = operand.split_once('[')
                        && let Some((inner, after)) = rest.split_once(']')
                    {
                        let before = before.trim_end();
                        let before = if before.ends_with(':') {
                            format!("{before} ")
                        } else if before.is_empty() {
                            segment.to_owned()
                        } else {
                            format!("{before} {segment}")
                        };
                        *operand = format!("{before}{inner}{after}");
                    }
                }
                _ => {}
            }
        }
        if short_branch && let Some(first) = operands.first_mut() {
            *first = format!("short {first}");
        }
        body = operands.join(", ");
    } else if short_branch {
        if let Some(first) = operands.first_mut() {
            *first = format!("short {first}");
        }
        body = operands.join(", ");
    }
    output.push_str(&mnemonic);
    if !body.is_empty() {
        output.push(' ');
        output.push_str(&body);
    }
    if ida {
        let converted = ida_hex(output);
        output.clear();
        output.push_str(&converted);
    }
}

fn canonical_mnemonic(insn: &X86KunaInsn) -> String {
    let mut mnemonic = String::new();
    if insn.has_lock_prefix {
        mnemonic.push_str("lock ");
    }
    if insn.has_rep_prefix {
        let rep = if insn.display_mnemonic.ends_with(".repne") {
            "repne "
        } else if insn.display_mnemonic.ends_with(".repe") {
            "repe "
        } else {
            "rep "
        };
        mnemonic.push_str(rep);
    }
    mnemonic.push_str(&insn.decoded.mnemonic);
    mnemonic
}

fn split_operands(body: &str) -> Vec<String> {
    let mut operands = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (index, ch) in body.char_indices() {
        match ch {
            '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                operands.push(body[start..index].trim().to_owned());
                start = index + 1;
            }
            _ => {}
        }
    }
    if start < body.len() {
        operands.push(body[start..].trim().to_owned());
    }
    operands
}

fn normalize_body(
    body: &str,
    omit_size_keyword: bool,
    mode: Mode,
    mnemonic: &str,
    has_register_operand: bool,
) -> String {
    let mut body = body.to_owned();
    if omit_size_keyword {
        for size in [
            "zmmword ptr ",
            "ymmword ptr ",
            "xmmword ptr ",
            "oword ptr ",
            "tbyte ptr ",
            "fword ptr ",
            "qword ptr ",
            "dword ptr ",
            "word ptr ",
            "byte ptr ",
        ] {
            body = body.replace(size, "");
        }
    }
    body = body
        .replace(" + ", "+")
        .replace(" - ", "-")
        .replace(" * ", "*");
    for scale in ["1", "2", "4", "8"] {
        body = body.replace(&format!("*0x{scale}"), &format!("*{scale}"));
    }
    body = body
        .replace("*1+", "+")
        .replace("*1-", "-")
        .replace("*1]", "]")
        .replace("+-", "-");
    if mode == Mode::X86 {
        body = normalize_x86_32_displacements(&body);
    }
    body = normalize_x87_asm(mnemonic, body, has_register_operand);
    if mnemonic.starts_with("stos") && !body.is_empty() && !body.starts_with('[') {
        body = format!("[{body}]");
    }
    body.replace(',', ", ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn normalize_x86_32_displacements(body: &str) -> String {
    let bytes = body.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut in_brackets = false;
    let mut saw_register = false;
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'[' {
            in_brackets = true;
            saw_register = false;
            out.push(byte);
            index += 1;
            continue;
        }
        if byte == b']' {
            in_brackets = false;
            out.push(byte);
            index += 1;
            continue;
        }
        if in_brackets
            && matches!(byte, b'+' | b'-')
            && bytes.get(index + 1..index + 3) == Some(b"0x")
        {
            let mut end = index + 3;
            while end < bytes.len() && bytes[end].is_ascii_hexdigit() {
                end += 1;
            }
            let value = std::str::from_utf8(&bytes[index + 3..end])
                .ok()
                .and_then(|digits| u64::from_str_radix(digits, 16).ok());
            if let Some(value) = value
                && byte == b'+'
                && saw_register
                && value > 0x7fff_ffff
                && value <= 0xffff_ffff
            {
                out.push(b'-');
                out.extend_from_slice(format!("0x{:x}", 0x1_0000_0000u64 - value).as_bytes());
                index = end;
                continue;
            }
            out.extend_from_slice(&bytes[index..end]);
            index = end;
            continue;
        }
        if in_brackets && byte.is_ascii_alphabetic() {
            saw_register = true;
        }
        out.push(byte);
        index += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| body.to_owned())
}

fn normalize_x87_asm(mnemonic: &str, mut body: String, has_register_operand: bool) -> String {
    if !mnemonic.starts_with('f') {
        return body;
    }
    body = body
        .replace("float ptr ", "dword ptr ")
        .replace("double ptr ", "qword ptr ");
    match mnemonic {
        "fld" if !has_register_operand && !body.is_empty() => {
            body = format!("st, {body}");
        }
        "fistp" if !has_register_operand && !body.is_empty() => {
            body.push_str(", st");
        }
        "fadd" | "fsub" | "fsubr" | "fmul" | "fdiv" | "fdivr" if body.starts_with("st0") => {
            body = body.replacen("st0", "st", 1);
            for register in 0..8 {
                body = body.replace(&format!("st{register}"), &format!("st({register})"));
            }
        }
        _ => {}
    }
    body
}

/// IDA's number spelling: `28h`, `0Ah`, but small values in decimal (`1`, `8`).
fn ida_hex(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0usize;
    while index < bytes.len() {
        let starts_number = bytes[index] == b'0'
            && bytes.get(index + 1) == Some(&b'x')
            && bytes
                .get(index + 2)
                .is_some_and(|byte| byte.is_ascii_hexdigit());
        if starts_number {
            let mut end = index + 2;
            while end < bytes.len() && bytes[end].is_ascii_hexdigit() {
                end += 1;
            }
            if let Ok(value) = u64::from_str_radix(&text[index + 2..end], 16) {
                if value <= 9 {
                    out.push_str(&value.to_string());
                } else {
                    let digits = format!("{value:X}");
                    if digits.starts_with(|ch: char| ch.is_ascii_alphabetic()) {
                        out.push('0');
                    }
                    out.push_str(&digits);
                    out.push('h');
                }
                index = end;
                continue;
            }
        }
        let ch = text[index..].chars().next().unwrap_or('\0');
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::x86_kuna::decode_x86_full;
    use recraft_common::Address;

    fn kuna(bytes: &[u8], ip: u64) -> X86KunaInsn {
        decode_x86_full(bytes, Address::new(ip), Mode::X64).expect("Kuna decode")
    }

    struct Names(Vec<(u64, &'static str)>);

    impl Symbols for Names {
        fn code(&mut self, address: u64) -> Option<String> {
            self.0
                .iter()
                .find(|(target, _)| *target == address)
                .map(|(_, name)| (*name).to_owned())
        }

        fn data(&mut self, address: u64, _size: u32) -> Option<String> {
            self.code(address)
        }
    }

    #[test]
    fn c_style_keeps_0x_hex_and_spaces() {
        let mut formatter = Formatter::new();
        assert_eq!(
            formatter.format(&kuna(&[0x48, 0x83, 0xec, 0x28], 0x140001424)),
            "sub rsp, 0x28"
        );
        assert_eq!(
            formatter.format(&kuna(&[0x48, 0x89, 0x5c, 0x24, 0x08], 0x140001010)),
            "mov [rsp+0x8], rbx"
        );
    }

    #[test]
    fn ida_syntax_writes_h_suffixed_hex() {
        let mut formatter = Formatter::ida(None);
        assert_eq!(
            formatter.format(&kuna(&[0x48, 0x83, 0xec, 0x28], 0x140001424)),
            "sub rsp, 28h"
        );
        assert_eq!(
            formatter.format(&kuna(&[0x24, 0x0a], 0x140001000)),
            "and al, 0Ah"
        );
    }

    #[test]
    fn ida_syntax_resolves_branches_and_absolute_memory() {
        let mut formatter = Formatter::ida(Some(Box::new(Names(vec![
            (0x140001678, "sub_140001678"),
            (0x140001466, "loc_140001466"),
            (0x140023b40, "byte_140023B40"),
        ]))));
        assert_eq!(
            formatter.format(&kuna(&[0xe8, 0x4b, 0x02, 0x00, 0x00], 0x140001428)),
            "call sub_140001678"
        );
        assert_eq!(
            formatter.format(&kuna(&[0x74, 0x21], 0x140001443)),
            "je short loc_140001466"
        );
        assert_eq!(
            formatter.format(&kuna(
                &[0xc6, 0x05, 0xc5, 0x26, 0x02, 0x00, 0x01],
                0x140001474
            )),
            "mov cs:byte_140023B40, 1"
        );
    }

    #[test]
    fn ida_absolute_memory_names_and_brackets() {
        struct Globals;
        impl Symbols for Globals {
            fn code(&mut self, _address: u64) -> Option<String> {
                None
            }
            fn data(&mut self, address: u64, size: u32) -> Option<String> {
                match (address, size) {
                    (0x140018438, _) => Some("aEnterFlag".to_owned()),
                    (0x140023b38, 8) => Some("qword_140023B38".to_owned()),
                    (0x140024bd0, 0) => Some("unk_140024BD0".to_owned()),
                    _ => None,
                }
            }
        }
        let mut formatter = Formatter::ida(Some(Box::new(Globals)));
        assert_eq!(
            formatter.format(&kuna(
                &[0x48, 0x8d, 0x0d, 0xd1, 0x73, 0x01, 0x00],
                0x140001060
            )),
            "lea rcx, aEnterFlag"
        );
        assert_eq!(
            formatter.format(&kuna(
                &[0xf0, 0x48, 0x0f, 0xb1, 0x0d, 0xd4, 0x26, 0x02, 0x00],
                0x14000145b
            )),
            "lock cmpxchg cs:qword_140023B38, rcx"
        );
        assert_eq!(
            formatter.format(&kuna(
                &[0x48, 0x8d, 0x05, 0xc9, 0x3b, 0x02, 0x00],
                0x140001000
            )),
            "lea rax, unk_140024BD0"
        );
        assert_eq!(
            formatter.format(&kuna(&[0x48, 0x89, 0x5c, 0x24, 0x08], 0x140001010)),
            "mov [rsp+8], rbx"
        );
    }
}
