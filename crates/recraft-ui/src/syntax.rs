// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Pseudo-C syntax classes for the decompile view.
//!
//! The decompiler prints a small C subset, so a hand-written scanner is enough
//! and keeps the pane free of a parser dependency. [`spans`] turns one row into
//! the byte ranges the pane paints in a colour; it is a pure function, so the
//! classification is testable without a window.
//!
//! The classes mirror the egui build (`append_pseudo_line` in
//! `crates/recraft-ui/src/app.rs`) so both UIs colour decompiled code the same
//! way: keywords and types blue, registers purple, symbols yellow, numbers and
//! literals green.

/// Syntax class of one slice of a pseudo-C row.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// C keywords (`if`, `return`, `goto`, …).
    Keyword,
    /// Type names the emitter prints (`u32`, `void`, `size_t`, …).
    Type,
    /// x86/x64 register names (`rax`, `xmm0`, …).
    Register,
    /// A function, label or global name (`sub_…`, `loc_…`, `SendMessageW`, a call).
    Name,
    /// Numeric literal, including `0x…`, floats and `u`/`ll`/`f` suffixes.
    Number,
    /// String or character literal.
    String,
    /// `//` or `/* … */` comment.
    Comment,
}

impl Kind {
    /// Colour taken from the active theme's listing palette.
    pub fn color(self) -> u32 {
        let listing = crate::theme::listing();
        match self {
            Kind::Keyword | Kind::Type => listing.mnemonic,
            Kind::Register => listing.register,
            Kind::Name => listing.name,
            Kind::Number => listing.number,
            Kind::String | Kind::Comment => listing.comment,
        }
    }
}

/// One coloured byte range: `text[start..end]` carries `kind`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Span {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
}

impl Span {
    /// The slice of `text` this span colours. Used by the tests, which assert on
    /// token text rather than on byte offsets.
    #[cfg(test)]
    pub fn text<'a>(&self, text: &'a str) -> &'a str {
        &text[self.start..self.end]
    }
}

/// Whether `word` is a C keyword the decompiler emits. `__asm` is an intrinsic
/// marker rather than C, but it reads like a keyword in the listing.
fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "__asm"
            | "break"
            | "case"
            | "continue"
            | "default"
            | "do"
            | "else"
            | "for"
            | "goto"
            | "if"
            | "return"
            | "sizeof"
            | "switch"
            | "while"
    )
}

/// Type names the decompiler prints: the set `recraft-decompile`'s structuring
/// recognises plus the scalar aliases recovered signatures use.
fn is_type(word: &str) -> bool {
    matches!(
        word,
        "u8" | "u16"
            | "u32"
            | "u64"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "int8"
            | "int16"
            | "int32"
            | "int64"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "f32"
            | "f64"
            | "__m128"
            | "__int128"
            | "bool"
            | "char"
            | "char16_t"
            | "double"
            | "float"
            | "int"
            | "long"
            | "short"
            | "signed"
            | "size_t"
            | "unsigned"
            | "void"
            | "wchar_t"
    )
}

/// Whether `token` names an x86/x64 register, including the 8/16/32-bit aliases
/// and the `r8b`…`r15d`, `xmm`/`ymm`/`zmm` families.
fn is_register(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    const NAMED: &[&str] = &[
        "rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rbp", "rsp", "rip", "eax", "ebx", "ecx", "edx",
        "esi", "edi", "ebp", "esp", "eip", "ax", "bx", "cx", "dx", "si", "di", "bp", "sp", "ip",
        "al", "ah", "bl", "bh", "cl", "ch", "dl", "dh", "sil", "dil", "bpl", "spl", "cs", "ds",
        "es", "fs", "gs", "ss",
    ];
    if NAMED.contains(&lower.as_str()) {
        return true;
    }
    for prefix in ["xmm", "ymm", "zmm"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            return !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit());
        }
    }
    let Some(rest) = lower.strip_prefix('r') else {
        return false;
    };
    let digits = rest
        .strip_suffix('b')
        .or_else(|| rest.strip_suffix('w'))
        .or_else(|| rest.strip_suffix('d'))
        .unwrap_or(rest);
    !digits.is_empty()
        && digits.len() <= 2
        && digits.chars().all(|ch| ch.is_ascii_digit())
        && digits
            .parse::<u8>()
            .is_ok_and(|number| (8..=15).contains(&number))
}

/// Whether a word names a function, label or global rather than a local. Auto
/// names carry the decompiler's prefixes; imported/API names carry an uppercase
/// letter (`SendMessageW`, `_CxxThrowException`), which generated locals never do.
fn is_symbol(word: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "sub_", "loc_", "off_", "unk_", "byte_", "word_", "dword_", "qword_", "xmmword_",
        "ymmword_", "zmmword_", "asc_", "stru_", "flt_", "dbl_", "ord_",
    ];
    PREFIXES.iter().any(|prefix| word.starts_with(prefix))
        || (word.len() > 1 && word.starts_with('_'))
        || word.chars().any(|ch| ch.is_ascii_uppercase())
}

/// Class of a bare word, before the call-syntax fallback in [`spans`].
fn word_kind(word: &str) -> Option<Kind> {
    if is_keyword(word) {
        Some(Kind::Keyword)
    } else if is_type(word) {
        Some(Kind::Type)
    } else if is_register(word) {
        Some(Kind::Register)
    } else if is_symbol(word) {
        Some(Kind::Name)
    } else {
        None
    }
}

/// Index just past the string or character literal opening at `start`
/// (an unterminated literal runs to the end of the row).
fn quoted_end(text: &str, start: usize) -> usize {
    let quote = text.as_bytes()[start];
    let mut index = start + 1;
    while index < text.len() {
        match text.as_bytes()[index] {
            b'\\' => index += 2,
            byte if byte == quote => return index + 1,
            _ => index += 1,
        }
    }
    text.len()
}

/// Index just past the number starting at `start` (`0x` hex, decimal, or a float
/// with an exponent), including integer/float suffixes.
fn number_end(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let mut index = start;
    if bytes.get(index) == Some(&b'0') && matches!(bytes.get(index + 1), Some(b'x' | b'X')) {
        index += 2;
        while index < bytes.len() && (bytes[index].is_ascii_hexdigit() || bytes[index] == b'_') {
            index += 1;
        }
    } else {
        while index < bytes.len() && (bytes[index].is_ascii_digit() || bytes[index] == b'.') {
            index += 1;
        }
        if matches!(bytes.get(index), Some(b'e' | b'E')) {
            let mut exponent = index + 1;
            if matches!(bytes.get(exponent), Some(b'+' | b'-')) {
                exponent += 1;
            }
            if bytes.get(exponent).is_some_and(u8::is_ascii_digit) {
                index = exponent;
                while index < bytes.len() && bytes[index].is_ascii_digit() {
                    index += 1;
                }
            }
        }
    }
    while matches!(
        bytes.get(index),
        Some(b'u' | b'U' | b'l' | b'L' | b'f' | b'F')
    ) {
        index += 1;
    }
    index
}

/// The coloured tokens of one row, in ascending, non-overlapping order.
///
/// The gaps between them are not returned: the row's default text colour covers
/// whitespace, operators and locals, so the caller only paints what it gets back.
pub fn spans(text: &str) -> Vec<Span> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        let (end, kind) = if byte == b'/' && bytes.get(index + 1) == Some(&b'/') {
            let end = text[index..]
                .find('\n')
                .map_or(text.len(), |offset| index + offset);
            (end, Kind::Comment)
        } else if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            let end = text[index + 2..]
                .find("*/")
                .map_or(text.len(), |offset| index + 2 + offset + 2);
            (end, Kind::Comment)
        } else if byte == b'"' || byte == b'\'' {
            (quoted_end(text, index), Kind::String)
        } else if byte.is_ascii_alphabetic() || byte == b'_' {
            let mut end = index + 1;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            let word = &text[index..end];
            match word_kind(word) {
                Some(kind) => (end, kind),
                // Lower-case CRT/API names (`wcsnlen`, `memcpy`) carry no auto prefix
                // and no upper-case letter, so recognise them by the call syntax.
                None if text[end..].trim_start().starts_with('(') => (end, Kind::Name),
                None => {
                    index = end;
                    continue;
                }
            }
        } else if byte.is_ascii_digit() {
            (number_end(text, index), Kind::Number)
        } else {
            index += text[index..].chars().next().map_or(1, char::len_utf8);
            continue;
        };
        out.push(Span {
            kind,
            start: index,
            end,
        });
        index = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<(Kind, &str)> {
        spans(text)
            .iter()
            .map(|span| (span.kind, span.text(text)))
            .collect()
    }

    #[test]
    fn keywords_types_registers_and_numbers_are_classified() {
        assert_eq!(
            kinds("if (rax != 0) return 0;"),
            vec![
                (Kind::Keyword, "if"),
                (Kind::Register, "rax"),
                (Kind::Number, "0"),
                (Kind::Keyword, "return"),
                (Kind::Number, "0"),
            ]
        );
        assert_eq!(
            kinds("u32 v5 = (u16 *)&var_30;"),
            vec![(Kind::Type, "u32"), (Kind::Type, "u16")]
        );
    }

    #[test]
    fn auto_names_and_calls_are_symbols() {
        assert_eq!(
            kinds("loc_140003510 = sub_140002000();"),
            vec![(Kind::Name, "loc_140003510"), (Kind::Name, "sub_140002000")]
        );
        // A lower-case import has no prefix and no upper-case letter: the call
        // parenthesis is what marks it as a name.
        assert_eq!(
            kinds("wcsnlen(v5, 8)"),
            vec![(Kind::Name, "wcsnlen"), (Kind::Number, "8")]
        );
        assert_eq!(
            kinds("SendMessageW(hwnd, 0, 0, 0)"),
            vec![
                (Kind::Name, "SendMessageW"),
                (Kind::Number, "0"),
                (Kind::Number, "0"),
                (Kind::Number, "0"),
            ]
        );
    }

    #[test]
    fn locals_and_operators_stay_plain() {
        // `var_30` is a stack slot, not a symbol: the pane paints it in the text colour.
        assert_eq!(kinds("var_30 = v5 + 1;"), vec![(Kind::Number, "1")]);
        assert!(spans("}").is_empty());
        assert!(spans("").is_empty());
    }

    #[test]
    fn literals_keep_their_quotes_and_escapes() {
        assert_eq!(
            kinds("memcpy(v4, \"a\\\"b\", 4)"),
            vec![
                (Kind::Name, "memcpy"),
                (Kind::String, "\"a\\\"b\""),
                (Kind::Number, "4"),
            ]
        );
        assert_eq!(kinds("v5 = 'x';"), vec![(Kind::String, "'x'")]);
        // An unterminated literal runs to the end of the row instead of eating
        // the next row's tokens.
        assert_eq!(kinds("v5 = \"oops"), vec![(Kind::String, "\"oops")]);
    }

    #[test]
    fn comments_swallow_the_rest_of_the_row_only() {
        assert_eq!(
            kinds("return 0; // 0x1400 trailing remark"),
            vec![
                (Kind::Keyword, "return"),
                (Kind::Number, "0"),
                (Kind::Comment, "// 0x1400 trailing remark"),
            ]
        );
        assert_eq!(
            kinds("/* note */ v5 = 1;"),
            vec![(Kind::Comment, "/* note */"), (Kind::Number, "1")]
        );
        assert_eq!(kinds("// orphan"), vec![(Kind::Comment, "// orphan")]);
    }

    #[test]
    fn numeric_literals_cover_hex_floats_and_suffixes() {
        assert_eq!(
            kinds("v5 = 0x1400_1000;"),
            vec![(Kind::Number, "0x1400_1000")]
        );
        assert_eq!(kinds("f = 1.5e-3f;"), vec![(Kind::Number, "1.5e-3f")]);
        assert_eq!(kinds("n = 10u;"), vec![(Kind::Number, "10u")]);
    }

    #[test]
    fn spans_are_ordered_char_boundaries_within_the_row() {
        for row in [
            "int __cdecl main(int argc, const char **argv)",
            "  v5 = sub_140001000(\"héllo\", 0x20); // 说明",
            "if (v5 != 0) goto loc_1400010A0;",
        ] {
            let mut cursor = 0;
            for span in spans(row) {
                assert!(
                    span.start >= cursor && span.end > span.start,
                    "spans must be ordered: {span:?} after {cursor} in {row:?}"
                );
                assert!(
                    row.is_char_boundary(span.start) && row.is_char_boundary(span.end),
                    "span {span:?} splits a character of {row:?}"
                );
                assert!(!span.text(row).is_empty());
                cursor = span.end;
            }
            assert!(cursor <= row.len());
        }
    }

    #[test]
    fn classes_map_onto_the_listing_palette() {
        let listing = crate::theme::listing();
        assert_eq!(Kind::Keyword.color(), listing.mnemonic);
        assert_eq!(Kind::Type.color(), listing.mnemonic);
        assert_eq!(Kind::Register.color(), listing.register);
        assert_eq!(Kind::Name.color(), listing.name);
        assert_eq!(Kind::Number.color(), listing.number);
        assert_eq!(Kind::String.color(), listing.comment);
        assert_eq!(Kind::Comment.color(), listing.comment);
    }

    #[test]
    fn both_themes_keep_every_class_distinguishable() {
        // A theme switch changes the values but must never collapse two classes
        // onto one colour, or the highlight stops carrying information.
        for listing in [crate::theme::LISTING_DARK, crate::theme::LISTING_LIGHT] {
            let mut seen = [
                (listing.mnemonic, "keyword"),
                (listing.register, "register"),
                (listing.name, "name"),
                (listing.number, "number"),
                (listing.comment, "comment"),
                (listing.line_number, "line number"),
            ];
            seen.sort_unstable();
            for pair in seen.windows(2) {
                assert_ne!(
                    pair[0].0, pair[1].0,
                    "{} and {} share a colour",
                    pair[0].1, pair[1].1
                );
            }
        }
    }
}
