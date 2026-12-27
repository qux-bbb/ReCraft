// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Quality metrics and golden snapshots (DESIGN §7.4).
//!
//! Two independent measurements over an analysed project:
//!
//! - **Instruction semantic coverage**: instructions whose effects were lifted into IR
//!   without falling back to an `intrinsic` (`__asm("...")`). Target: >= 95%.
//! - **Structured success rate**: functions whose L1 pseudo-C contains no `goto loc_`
//!   fallback. Target: >= 70% at M3 (M2 exit gate: >= 60%).
//!
//! Golden snapshots are normalised L1 text: every `0x...` address and `loc_...` label is
//! replaced by a placeholder so snapshots survive layout shifts, while statement and
//! control-flow shapes still diff.

use std::collections::BTreeSet;
use std::path::Path;

use rayon::prelude::*;
use recraft_common::{Address, Error, Result};
use recraft_core::{Session, SessionView};
use recraft_ir::{Lifter, Stmt};

use crate::{pseudocode_l1, pseudocode_l2};

/// Per-function measurements.
#[derive(Debug, Clone)]
pub struct FunctionQuality {
    pub start: Address,
    pub name: Option<String>,
    pub instructions: u64,
    pub intrinsic_instructions: u64,
    /// `goto loc_...` lines emitted by the structurer.
    pub fallbacks: usize,
    /// `loc_...` labels emitted by the structurer.
    pub labels: usize,
    /// `__asm("...")` statements left in the pseudo-C.
    pub inline_asm: usize,
    /// `switch (...)` statements in the pseudo-C (jump tables and recovered dispatch ladders).
    pub switches: usize,
    /// Deepest statement indentation, in columns (multiples of four).
    pub max_indent: usize,
    pub structured: bool,
    pub lines: usize,
}

/// Project-wide aggregate.
#[derive(Debug, Clone)]
pub struct QualityReport {
    pub functions: Vec<FunctionQuality>,
    /// Functions beyond the requested limit (not measured).
    pub skipped: usize,
    /// How often each intrinsic mnemonic was hit (diagnostic for coverage work).
    pub intrinsics: std::collections::BTreeMap<String, u64>,
}

impl QualityReport {
    pub fn total(&self) -> usize {
        self.functions.len()
    }

    /// How many functions carry 0, 1, 2 … fallback jumps, so the shape of the remaining work is
    /// visible without listing every function.
    pub fn fallback_histogram(&self) -> std::collections::BTreeMap<usize, usize> {
        let mut histogram = std::collections::BTreeMap::new();
        for function in &self.functions {
            *histogram.entry(function.fallbacks).or_insert(0usize) += 1;
        }
        histogram
    }

    pub fn structured(&self) -> usize {
        self.functions.iter().filter(|f| f.structured).count()
    }

    pub fn instructions(&self) -> u64 {
        self.functions.iter().map(|f| f.instructions).sum()
    }

    pub fn labels(&self) -> usize {
        self.functions.iter().map(|f| f.labels).sum()
    }

    pub fn inline_asm(&self) -> usize {
        self.functions.iter().map(|f| f.inline_asm).sum()
    }

    pub fn switches(&self) -> usize {
        self.functions.iter().map(|f| f.switches).sum()
    }

    /// Deepest nesting of any measured function, in levels (four columns each).
    pub fn max_nesting(&self) -> usize {
        self.functions
            .iter()
            .map(|f| f.max_indent / 4)
            .max()
            .unwrap_or(0)
    }

    /// Functions nested eight levels or deeper: the ones whose control flow is still hard to
    /// read, without the single worst outlier hiding the rest.
    pub fn deeply_nested(&self) -> usize {
        self.functions.iter().filter(|f| f.max_indent >= 32).count()
    }

    pub fn intrinsic_instructions(&self) -> u64 {
        self.functions
            .iter()
            .map(|f| f.intrinsic_instructions)
            .sum()
    }

    pub fn structured_rate(&self) -> f64 {
        if self.functions.is_empty() {
            0.0
        } else {
            self.structured() as f64 / self.functions.len() as f64
        }
    }

    pub fn coverage(&self) -> f64 {
        let instructions = self.instructions();
        if instructions == 0 {
            0.0
        } else {
            1.0 - self.intrinsic_instructions() as f64 / instructions as f64
        }
    }

    /// The `count` most frequent intrinsic mnemonics, most frequent first.
    pub fn top_intrinsics(&self, count: usize) -> Vec<(String, u64)> {
        let mut entries: Vec<(String, u64)> = self
            .intrinsics
            .iter()
            .map(|(key, value)| (key.clone(), *value))
            .collect();
        entries.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
        entries.truncate(count);
        entries
    }
}

/// Measure structural quality and semantic coverage for up to `limit` functions.
pub fn measure(session: &mut Session, limit: usize) -> Result<QualityReport> {
    let mut functions = session.functions()?;
    functions.sort_by_key(|function| function.start);
    // A limit of zero means "measure everything": a sample with more functions than the default
    // cap (the Go binary has 3261 against a 2000 default) otherwise needs a magic large number.
    let limit = if limit == 0 {
        functions.len()
    } else {
        limit.min(functions.len())
    };
    let skipped = functions.len().saturating_sub(limit);
    functions.truncate(limit);

    let mut measured = Vec::with_capacity(functions.len());
    let mut intrinsic_histogram: std::collections::BTreeMap<String, u64> =
        std::collections::BTreeMap::new();
    for function in functions {
        let name = session.name_at(function.start)?;
        let mut instructions = 0u64;
        let mut intrinsics = 0u64;
        // Measure only instructions that analysis actually reached (CFG blocks). A linear
        // sweep of the function range would wrongly count alignment padding (`int3`),
        // jump tables and unvisited gaps as code.
        let cfg = recraft_analysis::build_cfg(session, function.start, function.end)?;
        if session.arch() == recraft_core::Arch::Aarch64 {
            // `Lifter` and `SessionView::insn_at` are x86-only; measure the same thing
            // through the neutral decoder and the A64 lifter.
            for block in &cfg.blocks {
                let mut decoded_block = Vec::new();
                for cfg_insn in &block.insns {
                    if let Some(decoded) = session.decoded_at(cfg_insn.addr)? {
                        decoded_block.push(decoded);
                    }
                }
                instructions += decoded_block.len() as u64;
                let mut lifter = recraft_ir::aarch64::A64Lifter::new();
                let (lifted, _) = lifter.lift_region(&decoded_block);
                for item in &lifted.insns {
                    let mut hit_intrinsic = false;
                    for stmt in &item.stmts {
                        if let Stmt::Intrinsic { text } = stmt {
                            let mnemonic = text
                                .split_whitespace()
                                .next()
                                .unwrap_or(text.as_str())
                                .to_owned();
                            *intrinsic_histogram.entry(mnemonic).or_default() += 1;
                            hit_intrinsic = true;
                        }
                    }
                    if hit_intrinsic {
                        intrinsics += 1;
                    }
                }
            }
        } else {
            let use_kuna = matches!(
                session.arch(),
                recraft_core::Arch::X86 | recraft_core::Arch::X64
            ) && recraft_core::x86_kuna_enabled();
            let mut lifter = Lifter::new();
            for block in &cfg.blocks {
                for cfg_insn in &block.insns {
                    let item = if use_kuna {
                        let Some(insn) = session.x86_kuna_insn_at(cfg_insn.addr)? else {
                            continue;
                        };
                        lifter.lift_kuna(&recraft_ir::KunaInsn::new(insn))
                    } else {
                        let Some(insn) = session.insn_at(cfg_insn.addr)? else {
                            continue;
                        };
                        if insn.is_invalid() {
                            continue;
                        }
                        lifter.lift(&insn)
                    };
                    instructions += 1;
                    let mut hit_intrinsic = false;
                    for stmt in &item.stmts {
                        if let Stmt::Intrinsic { text } = stmt {
                            let mnemonic = text
                                .split_whitespace()
                                .next()
                                .unwrap_or(text.as_str())
                                .to_owned();
                            *intrinsic_histogram.entry(mnemonic).or_default() += 1;
                            hit_intrinsic = true;
                        }
                    }
                    if hit_intrinsic {
                        intrinsics += 1;
                    }
                }
            }
        }

        let code = pseudocode_l1(session, function.start)?;
        let fallbacks = code
            .lines
            .iter()
            .filter(|line| line.text.contains("goto loc_"))
            .count();
        let labels = code
            .lines
            .iter()
            .filter(|line| line.text.trim_start().starts_with("loc_"))
            .count();
        let inline_asm = code
            .lines
            .iter()
            .filter(|line| line.text.contains("__asm("))
            .count();
        let switches = code
            .lines
            .iter()
            .filter(|line| line.text.trim_start().starts_with("switch ("))
            .count();
        // Indentation is the shape of the control flow: a `switch` keeps a dispatch at one
        // level while a nested `if` ladder adds one level per case.
        let max_indent = code
            .lines
            .iter()
            .map(|line| line.text.len() - line.text.trim_start().len())
            .max()
            .unwrap_or(0);
        measured.push(FunctionQuality {
            start: function.start,
            name,
            instructions,
            intrinsic_instructions: intrinsics,
            fallbacks,
            labels,
            inline_asm,
            switches,
            max_indent,
            structured: fallbacks == 0,
            lines: code.lines.len(),
        });
    }
    Ok(QualityReport {
        functions: measured,
        skipped,
        intrinsics: intrinsic_histogram,
    })
}

/// One way the emitted pseudo-C can be malformed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LintKind {
    /// A `goto loc_…` without a matching label definition.
    GotoWithoutLabel,
    /// The same label defined twice in one function.
    DuplicateLabel,
    /// Unbalanced braces outside string literals.
    UnbalancedBraces,
    /// `if ()` or `while ()` with no condition.
    EmptyCondition,
    /// The body uses an argument the signature does not declare.
    UndeclaredArgument,
    /// A `loc_` label printed above the signature line.
    LabelAboveSignature,
    /// A `case`/`default` label that is not one level inside its `switch`.
    MisplacedCaseLabel,
    /// Advisory: a raw x86 register spelling survived into the typed L2 text.
    RawRegisterIdentifier,
}

impl LintKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            LintKind::GotoWithoutLabel => "goto without label",
            LintKind::DuplicateLabel => "duplicate label",
            LintKind::UnbalancedBraces => "unbalanced braces",
            LintKind::EmptyCondition => "empty condition",
            LintKind::UndeclaredArgument => "undeclared argument",
            LintKind::LabelAboveSignature => "label above signature",
            LintKind::MisplacedCaseLabel => "misplaced case label",
            LintKind::RawRegisterIdentifier => "raw register identifier",
        }
    }
}

/// A lint finding: which rule, in which function.
#[derive(Debug, Clone)]
pub struct LintFinding {
    pub start: Address,
    pub name: Option<String>,
    pub kind: LintKind,
    pub detail: String,
}

/// Aggregate of [`lint`].
#[derive(Debug, Default)]
pub struct LintReport {
    pub functions: usize,
    /// Functions whose L1 and L2 text were both checked.
    pub checked: usize,
    pub findings: Vec<LintFinding>,
    /// Advisory findings that do not break the output invariants (currently raw register
    /// spellings left in the typed L2 view). Kept separate so `ok()` and the CLI exit status
    /// keep their existing meaning while the quality problem stays visible.
    pub warnings: Vec<LintFinding>,
}

impl LintReport {
    pub fn ok(&self) -> bool {
        self.findings.is_empty()
    }

    /// Findings of one rule.
    pub fn count(&self, kind: LintKind) -> usize {
        self.findings.iter().filter(|f| f.kind == kind).count()
    }

    /// How many distinct functions have at least one finding.
    pub fn affected(&self) -> usize {
        let mut starts: Vec<u64> = self.findings.iter().map(|f| f.start.get()).collect();
        starts.sort_unstable();
        starts.dedup();
        starts.len()
    }

    /// Advisory findings of one rule.
    pub fn warning_count(&self, kind: LintKind) -> usize {
        self.warnings.iter().filter(|f| f.kind == kind).count()
    }

    /// How many distinct functions carry at least one advisory finding.
    pub fn warning_affected(&self) -> usize {
        let mut starts: Vec<u64> = self.warnings.iter().map(|f| f.start.get()).collect();
        starts.sort_unstable();
        starts.dedup();
        starts.len()
    }
}

/// Which pseudo-code levels [`lint`] checks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LintLevel {
    /// Both levels (the default).
    #[default]
    Both,
    L1,
    L2,
}

/// Check the structural invariants every emitted function must hold, on both L1 and L2 text.
///
/// These are the properties the text passes promise: a label for every `goto`, one definition per
/// label, balanced braces outside string literals, no conditionless branch, a signature that
/// declares every argument the body uses, and no label above the signature. A violation is a
/// decompiler bug, not a style question, so `recraft lint` exits non-zero when one is found.
/// Raw x86 register spellings left in typed L2 are collected separately in
/// [`LintReport::warnings`] so they surface without changing that exit contract.
pub fn lint(session: &mut Session, limit: usize, level: LintLevel) -> Result<LintReport> {
    let mut functions = session.functions()?;
    functions.sort_by_key(|function| function.start);
    let total = functions.len();
    functions.truncate(limit);
    if total == 0 {
        return Err(Error::invalid_argument(
            "no functions: run `analyze` before linting the output",
        ));
    }
    if functions.is_empty() {
        // `--limit 0` would otherwise look like a clean run that inspected nothing.
        return Err(Error::invalid_argument(
            "no texts checked: raise --limit above 0",
        ));
    }
    let mut report = LintReport {
        functions: total,
        checked: 0,
        findings: Vec::new(),
        warnings: Vec::new(),
    };
    // Every function renders independently of every other one, so the whole set is checked
    // on all cores through a read-only snapshot of the session (rendering itself needs
    // nothing but `&SessionView`). The serial `&mut Session` loop this replaced needed many
    // minutes on the Go sample.
    let view = session.snapshot()?;
    let per_text = match level {
        LintLevel::Both => 2,
        LintLevel::L1 | LintLevel::L2 => 1,
    };
    report.checked = functions.len() * per_text;
    let batches: Result<Vec<(Vec<LintFinding>, Vec<LintFinding>)>> = functions
        .par_iter()
        .map(|function| {
            let name = view.name_at(function.start)?;
            let mut texts = Vec::with_capacity(per_text);
            if level != LintLevel::L2 {
                texts.push((false, pseudocode_l1(&view, function.start)?.text()));
            }
            if level != LintLevel::L1 {
                texts.push((true, pseudocode_l2(&view, function.start)?.text()));
            }
            let mut findings = Vec::new();
            let mut warnings = Vec::new();
            for (typed, text) in texts {
                for (kind, detail) in lint_text(&text) {
                    findings.push(LintFinding {
                        start: function.start,
                        name: name.clone(),
                        kind,
                        detail,
                    });
                }
                if typed {
                    for (kind, detail) in raw_register_warnings(&text) {
                        warnings.push(LintFinding {
                            start: function.start,
                            name: name.clone(),
                            kind,
                            detail,
                        });
                    }
                }
            }
            Ok((findings, warnings))
        })
        .collect();
    for (findings, warnings) in batches? {
        report.findings.extend(findings);
        report.warnings.extend(warnings);
    }
    // Stable order so a truncated report always shows the lowest addresses.
    report
        .findings
        .sort_by_key(|finding| (finding.start.get(), finding.kind, finding.detail.clone()));
    report
        .warnings
        .sort_by_key(|finding| (finding.start.get(), finding.kind, finding.detail.clone()));
    if report.checked == 0 {
        // `--limit 0` would otherwise look like a clean run that inspected nothing.
        return Err(Error::invalid_argument(
            "no texts checked: raise --limit above 0",
        ));
    }
    Ok(report)
}

/// Raw register spellings left in the typed L2 output. L1 is register-level by design, so
/// only L2 is scanned. These are advisory: a leaked `eax` is not a broken structural
/// invariant (labels/braces remain valid), but it makes the emitted C uncompilable and is a
/// concrete readability bug in the value-flow recovery.
fn raw_register_warnings(text: &str) -> Vec<(LintKind, String)> {
    let mut warnings = Vec::new();
    let mut in_block_comment = false;
    for (index, line) in text.lines().enumerate() {
        let code = code_outside_literals_and_comments(line, &mut in_block_comment);
        let mut names = BTreeSet::new();
        for token in code.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_')) {
            if is_register_spelling(token) {
                names.insert(token.to_owned());
            }
        }
        if !names.is_empty() {
            warnings.push((
                LintKind::RawRegisterIdentifier,
                format!(
                    "line {} uses {}: {}",
                    index + 1,
                    names.into_iter().collect::<Vec<_>>().join(", "),
                    line.trim()
                ),
            ));
        }
    }
    warnings
}

/// One line with string/char literals and comments blanked out. `in_block_comment` carries
/// the `/* … */` state across lines; pseudo-C uses line comments in practice, but a block
/// comment copied from a user prototype must not make its words look like code.
fn code_outside_literals_and_comments(line: &str, in_block_comment: &mut bool) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    let mut quoted: Option<char> = None;
    let mut escaped = false;
    while let Some(ch) = chars.next() {
        if *in_block_comment {
            if ch == '*' && chars.peek() == Some(&'/') {
                chars.next();
                *in_block_comment = false;
            }
            out.push(' ');
            continue;
        }
        if let Some(quote) = quoted {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == quote {
                quoted = None;
            }
            out.push(' ');
            continue;
        }
        match ch {
            '/' if chars.peek() == Some(&'/') => break,
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                *in_block_comment = true;
                out.push(' ');
            }
            '"' | '\'' => {
                quoted = Some(ch);
                out.push(' ');
            }
            _ => out.push(ch),
        }
    }
    out
}

/// x86-64 general-purpose, segment and vector register spellings that the printer can leak
/// as bare C identifiers when a value is not recovered as a local.
fn is_register_spelling(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "rax"
            | "rbx"
            | "rcx"
            | "rdx"
            | "rsi"
            | "rdi"
            | "rbp"
            | "rsp"
            | "eax"
            | "ebx"
            | "ecx"
            | "edx"
            | "esi"
            | "edi"
            | "ebp"
            | "esp"
            | "ax"
            | "bx"
            | "cx"
            | "dx"
            | "si"
            | "di"
            | "bp"
            | "sp"
            | "al"
            | "bl"
            | "cl"
            | "dl"
            | "ah"
            | "bh"
            | "ch"
            | "dh"
            | "sil"
            | "dil"
            | "bpl"
            | "spl"
            | "rip"
            | "eip"
            | "ip"
            | "rflags"
            | "eflags"
            | "cs"
            | "ds"
            | "es"
            | "fs"
            | "gs"
            | "ss"
    ) {
        return true;
    }
    for prefix in ["r", "xmm", "ymm", "zmm"] {
        if let Some(rest) = lower.strip_prefix(prefix)
            && let Ok(number) = rest.parse::<u32>()
        {
            if prefix == "r" {
                return (8..=15).contains(&number);
            }
            return number <= 31;
        }
    }
    // 32-bit extended registers: r8d..r15d, r8w..r15w, r8b..r15b.
    if let Some(rest) = lower.strip_prefix('r')
        && let Some(index) = rest.find(|ch: char| !ch.is_ascii_digit())
        && let Ok(number) = rest[..index].parse::<u32>()
        && (8..=15).contains(&number)
    {
        return matches!(&rest[index..], "d" | "w" | "b");
    }
    false
}

/// The invariant violations in one rendered function.
fn lint_text(text: &str) -> Vec<(LintKind, String)> {
    let mut findings = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let labels: Vec<String> = lines
        .iter()
        .filter_map(|line| {
            let trimmed = line.trim();
            let name = trimmed.strip_suffix(':')?;
            name.starts_with("loc_").then(|| name.to_owned())
        })
        .collect();
    for (index, line) in lines.iter().enumerate() {
        for target in goto_targets(line) {
            if !labels.iter().any(|label| label == &target) {
                findings.push((LintKind::GotoWithoutLabel, target));
            }
        }
        if line.contains("if ()") || line.contains("while ()") {
            findings.push((LintKind::EmptyCondition, (*line).trim().to_owned()));
        }
        let _ = index;
    }
    let mut reported: BTreeSet<String> = BTreeSet::new();
    for label in &labels {
        if reported.contains(label) {
            continue;
        }
        if labels
            .iter()
            .filter(|candidate| *candidate == label)
            .count()
            > 1
        {
            findings.push((LintKind::DuplicateLabel, label.clone()));
            reported.insert(label.clone());
        }
    }
    // Braces outside string literals.
    let mut depth = 0isize;
    let mut quoted = false;
    let mut escaped = false;
    for ch in text.chars() {
        match ch {
            '"' if !escaped => quoted = !quoted,
            '\\' if quoted => escaped = !escaped,
            '{' if !quoted => depth += 1,
            '}' if !quoted => depth -= 1,
            _ => escaped = false,
        }
    }
    if depth != 0 {
        findings.push((LintKind::UnbalancedBraces, format!("depth {depth}")));
    }
    findings.extend(misplaced_case_labels(&lines));
    // The signature must declare every argument the body uses.
    let signature = lines
        .iter()
        .position(|line| line.trim_end().ends_with('{') && !line.trim_start().starts_with("//"));
    if let Some(signature) = signature {
        for line in lines.iter().take(signature) {
            if line.trim().starts_with("loc_") {
                findings.push((LintKind::LabelAboveSignature, (*line).trim().to_owned()));
            }
        }
        // The parameter list is the last `(...)` of the line: a Go or C++ symbol may carry
        // parentheses in its own name (`internal/abi.(*RegArgs).IntRegArgAddr`).
        let header = lines[signature];
        let open = header.rfind('(').unwrap_or(0);
        let close = header.rfind(')').unwrap_or(header.len());
        let parameters = if close > open {
            &header[open + 1..close]
        } else {
            ""
        };
        let declared = parameters
            .split(',')
            .filter_map(|parameter| {
                let name = parameter.trim().rsplit(' ').next()?;
                name.strip_prefix("arg")?.parse::<usize>().ok()
            })
            .max()
            .unwrap_or(0);
        let used = text
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .filter_map(|token| {
                token
                    .strip_prefix("arg")
                    .and_then(|digits| digits.parse::<usize>().ok())
            })
            .max()
            .unwrap_or(0);
        if used > declared {
            findings.push((
                LintKind::UndeclaredArgument,
                format!("arg{used} > {declared}"),
            ));
        }
    }
    findings
}

/// Every `case`/`default` label must sit exactly one level inside the `switch` it belongs to.
/// A text pass that moves a ladder or an arm can leave a label at the wrong column, which reads
/// as if the arm were outside the switch (and is how one unbalanced-brace bug started).
fn misplaced_case_labels(lines: &[&str]) -> Vec<(LintKind, String)> {
    let mut findings = Vec::new();
    let mut quoted = false;
    let mut escaped = false;
    let mut depth = 0isize;
    // (brace depth right after the `switch` opened, its indentation)
    let mut switches: Vec<(isize, usize)> = Vec::new();
    for line in lines {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        let label =
            trimmed.starts_with("case ") || trimmed == "default:" || trimmed == "default: {";
        if let Some(&(_, switch_indent)) = switches.last()
            && label
            && indent != switch_indent + 4
        {
            findings.push((
                LintKind::MisplacedCaseLabel,
                format!(
                    "{} at column {indent}, switch at {switch_indent}",
                    trimmed.trim_end_matches(" {")
                ),
            ));
        }
        for ch in line.chars() {
            match ch {
                '"' if !escaped => quoted = !quoted,
                '\\' if quoted => escaped = !escaped,
                '{' if !quoted => depth += 1,
                '}' if !quoted => depth -= 1,
                _ => escaped = false,
            }
        }
        if trimmed.starts_with("switch (") && trimmed.ends_with('{') {
            switches.push((depth, indent));
        }
        while switches
            .last()
            .is_some_and(|&(open_depth, _)| depth < open_depth)
        {
            switches.pop();
        }
    }
    findings
}

/// Every `loc_…` target named by a `goto` on this line.
fn goto_targets(line: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let mut rest = line;
    while let Some(position) = rest.find("goto loc_") {
        let after = &rest[position + "goto loc_".len()..];
        let length = after
            .chars()
            .take_while(|ch| ch.is_ascii_hexdigit())
            .count();
        if length > 0 {
            targets.push(format!("loc_{}", &after[..length]));
        }
        rest = &after[length..];
    }
    targets
}

/// Result of comparing the project with a golden directory.
#[derive(Debug, Clone, Default)]
pub struct GoldenReport {
    pub checked: usize,
    /// Files present in the project but missing from the golden directory.
    pub missing: Vec<String>,
    /// `(file, expected, actual)` for different snapshots.
    pub mismatched: Vec<(String, String, String)>,
}

impl GoldenReport {
    pub fn ok(&self) -> bool {
        self.checked > 0 && self.missing.is_empty() && self.mismatched.is_empty()
    }
}

/// Write one normalised L1 snapshot per function into `dir`.
pub fn write_golden(session: &mut Session, dir: &Path) -> Result<usize> {
    write_golden_limited(session, dir, usize::MAX)
}

/// Write snapshots for at most `limit` functions (a sample of a very large project).
pub fn write_golden_limited(session: &mut Session, dir: &Path, limit: usize) -> Result<usize> {
    std::fs::create_dir_all(dir)?;
    let mut functions = sorted_functions(session)?;
    functions.truncate(limit);
    let names = golden_file_names(session, &functions)?;
    let mut written = 0usize;
    for (index, function) in functions.iter().enumerate() {
        let file = dir.join(&names[index]);
        let text = golden_text(session, function.start)?;
        std::fs::write(file, text)?;
        written += 1;
    }
    Ok(written)
}

/// Write one L2 pseudo-C file per function into `dir`. This is the export counterpart of the
/// snapshots: same file names, but the text a reader wants rather than the normalised L1 form.
pub fn export_pseudocode(
    session: &mut Session,
    dir: &Path,
    limit: usize,
    only_unstructured: bool,
) -> Result<usize> {
    std::fs::create_dir_all(dir)?;
    let mut functions = sorted_functions(session)?;
    let limit = if limit == 0 {
        functions.len()
    } else {
        limit.min(functions.len())
    };
    functions.truncate(limit);
    let names = golden_file_names(session, &functions)?;
    // The index makes a directory of a few hundred files navigable: file, address, jump count and
    // size, which is exactly what "which function should I read first" needs.
    let mut index = String::from("file\taddress\tgotos\tlines\n");
    let mut written = 0usize;
    for (position, function) in functions.iter().enumerate() {
        let code = pseudocode_l2(session, function.start)?;
        let gotos = code
            .lines
            .iter()
            .filter(|line| line.text.contains("goto loc_"))
            .count();
        // Reviewing the hard cases only: a function with no fallback jump is already structured, so
        // its file is noise in that workflow.
        if only_unstructured && gotos == 0 {
            continue;
        }
        index.push_str(&format!(
            "{}\t{:#x}\t{}\t{}\n",
            names[position],
            function.start.get(),
            gotos,
            code.lines.len()
        ));
        std::fs::write(dir.join(&names[position]), code.text())?;
        written += 1;
    }
    std::fs::write(dir.join("index.tsv"), index)?;
    Ok(written)
}

/// Compare the project against snapshots in `dir`.
pub fn check_golden(session: &mut Session, dir: &Path) -> Result<GoldenReport> {
    check_golden_limited(session, dir, usize::MAX)
}

/// Check snapshots for at most `limit` functions.
pub fn check_golden_limited(
    session: &mut Session,
    dir: &Path,
    limit: usize,
) -> Result<GoldenReport> {
    let mut functions = sorted_functions(session)?;
    functions.truncate(limit);
    let mut report = GoldenReport::default();
    if functions.is_empty() {
        return Err(Error::internal(
            "no functions: run `analyze` before checking golden snapshots",
        ));
    }
    let names = golden_file_names(session, &functions)?;
    for (index, function) in functions.iter().enumerate() {
        let file_name = names[index].clone();
        let path = dir.join(&file_name);
        let actual = golden_text(session, function.start)?;
        report.checked += 1;
        match std::fs::read_to_string(&path) {
            Ok(expected) => {
                if expected != actual {
                    report.mismatched.push((file_name, expected, actual));
                }
            }
            Err(_) => report.missing.push(file_name),
        }
    }
    Ok(report)
}

fn sorted_functions(session: &Session) -> Result<Vec<recraft_core::FunctionInfo>> {
    let mut functions = session.functions()?;
    functions.sort_by_key(|function| function.start);
    Ok(functions)
}

/// Snapshot file names keyed by symbol name so inserting functions does not renumber
/// existing files; duplicate names get an address suffix.
fn golden_file_names(
    session: &Session,
    functions: &[recraft_core::FunctionInfo],
) -> Result<Vec<String>> {
    let mut stems = Vec::with_capacity(functions.len());
    let mut counts = std::collections::BTreeMap::new();
    for function in functions {
        let name = session.name_at(function.start)?;
        let stem = sanitise_stem(name.as_deref(), function.start);
        *counts.entry(stem.clone()).or_insert(0usize) += 1;
        stems.push(stem);
    }
    Ok(stems
        .into_iter()
        .zip(functions)
        .map(|(stem, function)| {
            if counts.get(&stem).copied().unwrap_or(0) > 1 {
                format!("{stem}_{:x}.c", function.start.get())
            } else {
                format!("{stem}.c")
            }
        })
        .collect())
}

/// Longest snapshot file stem kept before the dedupe suffix is added.
const MAX_STEM: usize = 80;

fn sanitise_stem(name: Option<&str>, start: Address) -> String {
    let stem: String = name
        .unwrap_or("")
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    // Go (and C++) names can exceed the 255-byte file-name limit after sanitising, so long
    // stems are shortened; the dedupe pass appends the address when two stems collide.
    let stem: String = stem.chars().take(MAX_STEM).collect();
    if stem.is_empty() {
        format!("sub_{:x}", start.get())
    } else {
        stem
    }
}

/// Normalised L1 text for one function.
pub fn golden_text(session: &mut Session, start: Address) -> Result<String> {
    let code = pseudocode_l1(session, start)?;
    let mut text = String::new();
    for line in &code.lines {
        text.push_str(&normalise_line(&line.text));
        text.push('\n');
    }
    Ok(text)
}

/// Replace concrete addresses (`0x140001234`, `loc_140001234`) with placeholders so the
/// snapshot keeps its shape across rebuilds.
fn normalise_line(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut index = 0usize;
    while index < chars.len() {
        if chars[index] == '0'
            && index + 1 < chars.len()
            && (chars[index + 1] == 'x' || chars[index + 1] == 'X')
        {
            let mut end = index + 2;
            while end < chars.len() && chars[end].is_ascii_hexdigit() {
                end += 1;
            }
            if end > index + 2 {
                out.push_str("0xADDR");
                index = end;
                continue;
            }
        }
        // A named global (`qword_140036648`) embeds the address in the identifier, so the
        // width has to stay while the digits are masked.
        if let Some(prefix) = DATA_PREFIXES
            .iter()
            .find(|prefix| chars[index..].starts_with(&prefix.chars().collect::<Vec<_>>()))
        {
            let mut end = index + prefix.len();
            while end < chars.len() && chars[end].is_ascii_hexdigit() {
                end += 1;
            }
            if end > index + prefix.len() {
                out.push_str(prefix);
                out.push_str("ADDR");
                index = end;
                continue;
            }
        }
        if chars[index..].starts_with(&['l', 'o', 'c', '_']) {
            let mut end = index + 4;
            while end < chars.len() && chars[end].is_ascii_hexdigit() {
                end += 1;
            }
            if end > index + 4 {
                out.push_str("loc_ADDR");
                index = end;
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out.trim_end().to_owned()
}

/// Identifier prefixes of named global data, in masking order (longest first).
const DATA_PREFIXES: [&str; 7] = [
    "xmmword_", "dword_", "qword_", "byte_", "word_", "flt_", "dbl_",
];
/// Default directory for committed corpus snapshots.
pub fn default_golden_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden/corpus")
}
#[cfg(test)]
mod tests {
    use super::*;
    use recraft_analysis::{analyze, extract_strings, persist, persist_strings};
    use std::path::PathBuf;

    fn corpus_for(bits: &str) -> Option<(Session, tempfile::TempDir)> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build")
            .join(bits)
            .join("corpus.exe");
        let bytes = std::fs::read(path).ok()?;
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("quality.rcraft");
        let mut session = Session::create(&project, &bytes, &mut |_, _| {}, &|| false).unwrap();
        let result = analyze(&mut session).unwrap();
        persist(&mut session, &result).unwrap();
        Some((session, dir))
    }

    fn corpus() -> Option<(Session, tempfile::TempDir)> {
        corpus_for("x64")
    }

    #[test]
    fn corpus_quality_meets_m2_baseline() {
        let Some((mut session, _dir)) = corpus() else {
            return;
        };
        let report = measure(&mut session, 500).unwrap();
        assert!(report.total() >= 10, "too few functions");
        // v1 target is 95% semantics coverage (GPR, stack, cmov/imul, SSE subset).
        assert!(report.coverage() > 0.9, "coverage {:.3}", report.coverage());
        // M2 exit gate: structured success rate >= 60%.
        assert!(
            report.structured_rate() > 0.6,
            "structured {:.3}",
            report.structured_rate()
        );
    }

    /// The snapshot feeds the parallel lint, so it has to answer every render query exactly
    /// like the live session does: a silent difference here would change the gates' output.
    #[test]
    fn snapshot_renders_the_same_text_as_the_session() {
        let Some((session, _dir)) = corpus() else {
            return;
        };
        let snapshot = session.snapshot().unwrap();
        let functions = session.functions().unwrap();
        assert!(!functions.is_empty());
        for function in &functions {
            for (level, live, from_snapshot) in [
                (
                    "L1",
                    pseudocode_l1(&session, function.start).unwrap().text(),
                    pseudocode_l1(&snapshot, function.start).unwrap().text(),
                ),
                (
                    "L2",
                    pseudocode_l2(&session, function.start).unwrap().text(),
                    pseudocode_l2(&snapshot, function.start).unwrap().text(),
                ),
            ] {
                assert_eq!(
                    live,
                    from_snapshot,
                    "{level} text at {:#x} differs between session and snapshot",
                    function.start.get()
                );
            }
        }
    }

    /// Number of snapshots committed for the real-world crackme fixture (`corpus/real/crackme`),
    /// the same `--limit 160` selection the case set uses.
    const REAL_CRACKME_SNAPSHOTS: usize = 160;

    /// The real-world sample, rebuilt from `corpus/real/crackme/src/crackme.c`. Like the corpus,
    /// the binary is a build product: without `corpus/real/crackme/build.ps1` having run, these
    /// tests skip instead of failing a clean checkout.
    fn real_crackme() -> Option<(Session, tempfile::TempDir)> {
        let exe = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/real/crackme/crackme.exe");
        let bytes = match std::fs::read(&exe) {
            Ok(bytes) => bytes,
            Err(_) => {
                // A skip is intentional (the binary is a build product), but it must not be
                // invisible: `cargo test -- --nocapture` names the command that would run it.
                eprintln!(
                    "skipping: {} not found; run corpus/real/crackme/build.ps1",
                    exe.display()
                );
                return None;
            }
        };
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("real-crackme.rcraft");
        let mut session = Session::create(&project, &bytes, &mut |_, _| {}, &|| false).unwrap();
        let result = analyze(&mut session).unwrap();
        persist(&mut session, &result).unwrap();
        // Mirror `recraft-cli analyze`: the strings feed comments in the emitted text, and the
        // built-in CRT signatures name `main`, `strlen`, ...; both are visible in snapshots.
        let strings = extract_strings(&mut session, 4, 200_000).unwrap();
        persist_strings(&mut session, &strings).unwrap();
        crate::signature::apply_builtin(&mut session, false).unwrap();
        Some((session, dir))
    }

    /// The fixture carries a full static CRT and a messier CFG than any corpus probe; its output
    /// must still satisfy every invariant. Only the snapshot selection is linted, because the
    /// whole 495-function sample costs ~20 s in a debug build.
    #[test]
    fn the_real_crackme_fixture_passes_every_output_invariant() {
        let Some((mut session, _dir)) = real_crackme() else {
            return;
        };
        let report = lint(&mut session, REAL_CRACKME_SNAPSHOTS, LintLevel::Both).unwrap();
        assert!(report.findings.is_empty(), "{:?}", report.findings);
        assert_eq!(report.affected(), 0);
    }

    /// The L2 view is not covered by the normalised L1 golden files. Pin the signature,
    /// variadic marker and byte-array subscript improvements that the L1 snapshots cannot
    /// see, and ratchet the advisory raw-register count so a refactor cannot silently make
    /// the hard functions less readable.
    #[test]
    fn the_real_crackme_l2_keeps_prototypes_subscripts_and_warning_ratchet() {
        let Some((mut session, _dir)) = real_crackme() else {
            return;
        };
        let main = Address::new(0x140001010);
        let main_text = pseudocode_l2(&session, main).unwrap().text();
        assert!(main_text.contains("int32 main(void) {"), "{main_text}");
        assert!(main_text.contains("v13 = var_20[v11];"), "{main_text}");
        assert!(!main_text.contains("*(u8*)(&var_20 + v11)"), "{main_text}");
        assert!(!main_text.contains("goto loc_"), "{main_text}");
        assert!(
            main_text.contains("v14 = 0;")
                && main_text.contains("v14 = 1;")
                && main_text.contains("if (v14 == 0) {"),
            "the early failure exit should use the structured flag:\n{main_text}"
        );
        assert!(
            main_text.contains(
                "if (v14 == 0) {\n                    puts(\"[+] Correct! Nice reversing.\");"
            ),
            "{main_text}"
        );
        let printf_text = pseudocode_l2(&session, Address::new(0x140001170))
            .unwrap()
            .text();
        assert!(
            printf_text.contains("int32 printf(char* format, ...) {"),
            "{printf_text}"
        );
        assert!(
            printf_text.contains("    va_list ap;\n    va_start(ap, format);"),
            "{printf_text}"
        );
        assert!(
            printf_text.contains(", 0, ap);") && !printf_text.contains("&var_58"),
            "{printf_text}"
        );
        assert!(
            printf_text.contains("    uint64 v3;")
                && printf_text.contains("    uint64 v5;")
                && printf_text
                    .contains("    return sub_140006e08(*(u64*)(v5), v3, format, 0, ap);")
                && !printf_text.contains("uint64 v4;")
                && !printf_text.contains("v6 = 0;"),
            "the variadic wrapper should not keep its pure single-use copy or dead zero:\n{printf_text}"
        );
        let fgets = session.addr_of_name("fgets").unwrap().unwrap();
        let fgets_text = pseudocode_l2(&session, fgets).unwrap().text();
        assert!(
            fgets_text.contains("char* fgets(char* buffer, int32 size, FILE* stream) {"),
            "{fgets_text}"
        );
        let memcpy = session.addr_of_name("memcpy").unwrap().unwrap();
        let memcpy_text = pseudocode_l2(&session, memcpy).unwrap().text();
        assert!(
            memcpy_text.contains("void* memcpy(void* dest, void* src, size_t count) {"),
            "{memcpy_text}"
        );
        let strlen = session.addr_of_name("strlen").unwrap().unwrap();
        let strlen_text = pseudocode_l2(&session, strlen).unwrap().text();
        assert!(
            strlen_text.contains("size_t strlen(char* text) {"),
            "{strlen_text}"
        );
        let strpbrk_text = pseudocode_l2(&session, Address::new(0x140006fd0))
            .unwrap()
            .text();
        assert!(
            strpbrk_text.contains("char* strpbrk(char* text, char* accept) {"),
            "{strpbrk_text}"
        );
        assert!(
            strpbrk_text.contains("_mm_cmpeq_epi8(")
                && strpbrk_text.contains("_mm_movemask_epi8(")
                && strpbrk_text.contains("_mm_or_ps(")
                && strpbrk_text.contains("_mm_unpacklo_epi8(")
                && strpbrk_text.contains("_mm_shuffle_epi32("),
            "{strpbrk_text}"
        );
        assert!(
            !strpbrk_text.contains("__asm(\"pcmpeqb") && !strpbrk_text.contains("__asm(\"pmovmskb"),
            "{strpbrk_text}"
        );
        assert!(
            strpbrk_text.contains("case 30: {")
                && strpbrk_text.contains("case 46: {")
                && strpbrk_text.contains("v33 = 0;")
                && strpbrk_text.contains("v34 = 0;"),
            "return-tail folding must keep every jump-table case label:\n{strpbrk_text}"
        );
        let b0e0_text = pseudocode_l2(&session, Address::new(0x14000b0e0))
            .unwrap()
            .text();
        assert!(
            b0e0_text.contains("v20 = _mm_cmpeq_epi8(v19, *(__m128*)(v15));")
                && b0e0_text.contains("v21 = _mm_movemask_epi8(v20);"),
            "{b0e0_text}"
        );
        assert!(
            !b0e0_text.contains("__asm(\"pcmpeqb xmm0, [rax]\")"),
            "{b0e0_text}"
        );
        let fp_text = pseudocode_l2(&session, Address::new(0x140013fa0))
            .unwrap()
            .text();
        for intrinsic in [
            "_mm_cvtepi32_pd(",
            "_mm_srli_epi64(",
            "_mm_and_si128(",
            "_mm_sub_sd(",
            "_mm_mul_sd(",
            "_mm_fmadd_sd(",
            "_mm_fmsub_sd(",
            "_mm_add_sd(",
            "_mm_cvtsi128_si64(",
        ] {
            assert!(
                fp_text.contains(intrinsic),
                "missing {intrinsic}:\n{fp_text}"
            );
        }
        assert!(
            !fp_text.contains("__asm(\"vfmadd")
                && !fp_text.contains("__asm(\"vmulsd")
                && !fp_text.contains("__asm(\"vmovdqa")
                && fp_text.contains("*(f64*)((v31 + (v27 * 8)))"),
            "{fp_text}"
        );

        // 2026-12-22 baseline: 23 lines in 15 functions. Register-form wide multiply and
        // dword divide name both result halves, simple memory xchg/cmpxchg become
        // interlocked intrinsics, MXCSR save/restore uses _mm_getcsr/_mm_setcsr, and
        // CPUID/XGETBV with visible inputs use __cpuidex/_xgetbv; qword division with
        // visible RDX:RAX uses _udiv128/_div128; conditional-move outputs are captured once
        // after the asm boundary; CPUID leaves 0/1 pass explicit zero when ECX was folded
        // away; notepad is 35/7. Unreachable tails were removed previously.
        // Improvements must lower these constants in the same commit; regressions fail
        // before a golden diff.
        const MAX_RAW_REGISTER_LINES: usize = 23;
        const MAX_RAW_REGISTER_FUNCTIONS: usize = 15;
        let report = lint(&mut session, usize::MAX, LintLevel::L2).unwrap();
        assert_eq!(report.findings.len(), 0, "{:?}", report.findings);
        assert!(
            report.warnings.len() <= MAX_RAW_REGISTER_LINES,
            "raw register warnings rose to {} (baseline {MAX_RAW_REGISTER_LINES})",
            report.warnings.len()
        );
        assert!(
            report.warning_affected() <= MAX_RAW_REGISTER_FUNCTIONS,
            "functions with raw register warnings rose to {} (baseline {MAX_RAW_REGISTER_FUNCTIONS})",
            report.warning_affected()
        );
    }

    #[test]
    fn raw_register_warnings_scan_only_the_typed_view() {
        let Some((mut session, _dir)) = real_crackme() else {
            return;
        };
        let l1 = lint(&mut session, REAL_CRACKME_SNAPSHOTS, LintLevel::L1).unwrap();
        assert!(l1.warnings.is_empty(), "L1 is register-level by design");
        let l2 = lint(&mut session, REAL_CRACKME_SNAPSHOTS, LintLevel::L2).unwrap();
        assert!(l2.findings.is_empty(), "{:?}", l2.findings);
        assert!(!l2.warnings.is_empty());
        assert!(l2.warning_affected() > 0);
        assert!(
            l2.warnings
                .iter()
                .all(|warning| warning.kind == LintKind::RawRegisterIdentifier
                    && warning.detail.starts_with("line ")),
            "the SIMD fallback should expose its raw register spellings as line warnings"
        );
    }

    /// Committed snapshots for the fixture: `tests/golden/crackme-real` once a rebuild has
    /// diverged from the pinned case binary, `tests/golden/crackme` while it is byte-identical
    /// (see `corpus/real/crackme/README.md`).
    /// AArch64 golden set: a 6 KB ELF fixture (scripts/make-aarch64-fixture.py) with 32 tiny
    /// functions, snapshotted through the neutral decoder + A64 lifter + shared renderer.
    fn aarch64_fixture() -> Option<(Session, tempfile::TempDir)> {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/aarch64/tiny.elf");
        let bytes = std::fs::read(path).ok()?;
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("aarch64.rcraft");
        let mut session = Session::create(&project, &bytes, &mut |_, _| {}, &|| false).unwrap();
        let result = analyze(&mut session).unwrap();
        persist(&mut session, &result).unwrap();
        Some((session, dir))
    }

    /// AArch64 uses the neutral CFG + A64 lifter + shared structurer. `--l2` adds the
    /// AAPCS64 integer parameters and the `x0`/`w0` return width recovered so far.
    #[test]
    fn aarch64_structured_view_has_no_goto_fallback() {
        let Some((mut session, _dir)) = aarch64_fixture() else {
            return;
        };
        let start = Address::new(0x1024);
        let text = crate::pseudocode_l1(&session, start)
            .expect("aarch64 L1 renders")
            .text();
        assert!(
            text.contains("// L1 structure recovery (3 blocks)"),
            "{text}"
        );
        assert!(text.contains("if ("), "{text}");
        assert!(!text.contains("goto loc_"), "{text}");

        let l2 = crate::pseudocode_l2(&session, start)
            .expect("aarch64 L2 renders")
            .text();
        assert!(l2.contains("// L2 structure recovery (3 blocks)"), "{l2}");
        assert!(l2.contains("int64 fixture_03(int64 arg1)"), "{l2}");
        // x0 is not overwritten before this block, so the incoming x0 reads as arg1.
        assert!(l2.contains("arg1 >= 4"), "{l2}");
        assert!(l2.contains("return x0;"), "{l2}");
        assert_ne!(l2, text);

        let simple = crate::pseudocode_l2(&session, Address::new(0x1000))
            .expect("aarch64 L2 simple function renders")
            .text();
        assert!(simple.contains("int64 fixture_00(int64 arg1)"), "{simple}");
        assert!(simple.contains("return (arg1 + 1);"), "{simple}");

        let report = measure(&mut session, 0).expect("aarch64 metrics");
        assert_eq!(report.total(), 32);
        assert_eq!(report.structured(), 32);
        assert_eq!(report.instructions(), 104);
        assert_eq!(report.intrinsic_instructions(), 0);
        assert_eq!(report.coverage(), 1.0);
    }
    #[test]
    fn the_aarch64_fixture_matches_its_snapshots() {
        let Some((session, _dir)) = aarch64_fixture() else {
            eprintln!("skipping: tests/fixtures/aarch64/tiny.elf is missing");
            return;
        };
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden/aarch64");
        let update = std::env::var_os("RECRAFT_UPDATE_GOLDEN").is_some();
        if update {
            std::fs::create_dir_all(&dir).unwrap();
        }
        let mut checked = 0usize;
        let mut stale = Vec::new();
        for function in session.functions().unwrap() {
            let text = crate::pseudocode_l0(&session, function.start, 4096)
                .unwrap()
                .text();
            let name = session
                .name_at(function.start)
                .unwrap()
                .unwrap_or_else(|| format!("sub_{:x}", function.start.get()));
            let path = dir.join(format!("{name}.c"));
            if update {
                std::fs::write(&path, &text).unwrap();
            }
            match std::fs::read_to_string(&path) {
                Ok(expected) if expected == text => checked += 1,
                _ => stale.push(name),
            }
        }
        assert!(
            stale.is_empty(),
            "{checked} snapshots ok, {} missing or stale in {}: {stale:?}",
            stale.len(),
            dir.display()
        );
        assert!(
            checked >= 30,
            "expected at least 30 snapshots, got {checked}"
        );
    }

    #[test]
    fn the_real_crackme_fixture_matches_its_snapshots() {
        let Some((mut session, _dir)) = real_crackme() else {
            return;
        };
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let real = root.join("tests/golden/crackme-real");
        let has_real_snapshots = std::fs::read_dir(&real)
            .map(|entries| {
                entries.flatten().any(|entry| {
                    entry.path().extension().and_then(|value| value.to_str()) == Some("c")
                })
            })
            .unwrap_or(false);
        let dir = if has_real_snapshots {
            real
        } else {
            root.join("tests/golden/crackme")
        };
        let report = check_golden_limited(&mut session, &dir, REAL_CRACKME_SNAPSHOTS).unwrap();
        assert!(
            report.ok(),
            "{} checked, {} missing, {} mismatched in {}",
            report.checked,
            report.missing.len(),
            report.mismatched.len(),
            dir.display()
        );
    }

    /// The Linux build of the same fixture, from `corpus/real/crackme/build-linux.sh`: a
    /// dynamically linked PIE with glibc, `.symtab` names and PLT stubs. It has neither
    /// `.pdata` nor an export table, so it covers the discovery path the Windows sample cannot.
    fn real_crackme_elf() -> Option<(Session, tempfile::TempDir)> {
        let exe = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/real/crackme-linux/crackme.elf");
        let bytes = match std::fs::read(&exe) {
            Ok(bytes) => bytes,
            Err(_) => {
                eprintln!(
                    "skipping: {} not found; run corpus/real/crackme/build-linux.sh on Linux",
                    exe.display()
                );
                return None;
            }
        };
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("real-crackme-elf.rcraft");
        let mut session = Session::create(&project, &bytes, &mut |_, _| {}, &|| false).unwrap();
        let result = analyze(&mut session).unwrap();
        persist(&mut session, &result).unwrap();
        Some((session, dir))
    }

    /// The same C source through the ELF front end: `main` comes from `.symtab`, imports from
    /// the PLT, and the output still has to satisfy every invariant at both levels.
    #[test]
    fn the_real_crackme_elf_passes_every_output_invariant() {
        let Some((mut session, _dir)) = real_crackme_elf() else {
            return;
        };
        let report = lint(&mut session, usize::MAX, LintLevel::Both).unwrap();
        assert!(report.findings.is_empty(), "{:?}", report.findings);
        assert_eq!(report.affected(), 0);
        assert!(
            report.functions >= 10,
            "only {} functions",
            report.functions
        );
        let names: Vec<String> = session
            .functions()
            .unwrap()
            .iter()
            .filter_map(|function| session.name_at(function.start).unwrap())
            .collect();
        assert!(
            names.iter().any(|name| name == "main"),
            "the ELF build lost its `main` symbol: {names:?}"
        );
        let quality = measure(&mut session, 0).unwrap();
        assert!(
            quality.structured_rate() > 0.8,
            "structured {:.3}",
            quality.structured_rate()
        );
        assert!(
            quality.coverage() > 0.9,
            "coverage {:.3}",
            quality.coverage()
        );
    }

    /// Snapshots are optional here: the ELF image embeds the host gcc/glibc startup code, so a
    /// committed set would drift with every toolchain update. `build-linux.sh --snapshots`
    /// writes `tests/golden/crackme-elf`; when it exists, it is checked like any other set.
    /// `int 0x29` is Windows' fast-fail; it reads as a call, not an opaque asm block.
    #[test]
    fn windows_fast_fail_is_rendered_as_a_call() {
        let Some((session, _dir)) = real_crackme() else {
            return;
        };
        let Some(start) = session.addr_of_name("__scrt_fastfail").unwrap() else {
            return;
        };
        let text = pseudocode_l1(&session, start).unwrap().text();
        assert!(text.contains("__fastfail("), "{text}");
        assert!(!text.contains("int 0x"), "{text}");
    }

    /// A cold path that jumps back into a short shared epilogue is copied instead of
    /// leaving a `goto` across the main `return;` (see `copy_return_tail`).
    #[test]
    fn a_shared_return_tail_is_copied_instead_of_a_backward_goto() {
        let Some((session, _dir)) = real_crackme() else {
            return;
        };
        let text = pseudocode_l1(&session, Address::new(0x1400079a8))
            .unwrap()
            .text();
        assert!(
            !text.contains("goto loc_"),
            "the shared tail is copied:\n{text}"
        );
        assert!(
            text.matches("sub_140008ee0(0);").count() >= 2,
            "the tail appears on both paths:\n{text}"
        );
    }

    /// A user-named stack variable replaces the generated slot in the L2 text, while L1 (the
    /// golden form) keeps `var_<offset>`.
    #[test]
    fn a_user_named_stack_variable_changes_the_l2_text() {
        let Some((mut session, _dir)) = real_crackme_elf() else {
            return;
        };
        let main = session
            .functions()
            .unwrap()
            .into_iter()
            .find(|function| session.name_at(function.start).unwrap().as_deref() == Some("main"))
            .expect("main is in .symtab")
            .start;
        let text = pseudocode_l2(&session, main).unwrap().text();
        let Some((offset, slot)) = first_stack_slot(&text) else {
            panic!("main has no stack slot to rename:\n{text}");
        };
        session
            .execute(recraft_core::Command::RenameVar {
                func: main,
                offset,
                name: Some("renamed_buffer".to_owned()),
            })
            .unwrap();
        let renamed = pseudocode_l2(&session, main).unwrap().text();
        assert!(renamed.contains("renamed_buffer"), "{renamed}");
        assert!(
            !renamed.contains(&slot),
            "the generated slot {slot} is gone:\n{renamed}"
        );
        let l1 = pseudocode_l1(&session, main).unwrap().text();
        assert!(
            l1.contains(&slot),
            "L1 stays the register-level golden form"
        );
    }

    /// A user-named recovered local/parameter replaces the generated identifier in L2
    /// only; clearing the alias restores `arg1`/`v1`, and L1 is untouched.
    #[test]
    fn a_user_named_local_variable_changes_only_the_l2_text() {
        let Some((mut session, _dir)) = real_crackme_elf() else {
            return;
        };
        let main = session
            .functions()
            .unwrap()
            .into_iter()
            .find(|function| session.name_at(function.start).unwrap().as_deref() == Some("main"))
            .expect("main is in .symtab")
            .start;
        let pseudo = pseudocode_l2(&session, main).unwrap();
        let text = pseudo.text();
        let original = crate::declared_locals(&pseudo.lines)
            .into_iter()
            .find(|name| {
                (name.starts_with('v') && name[1..].chars().all(|ch| ch.is_ascii_digit()))
                    || (name.starts_with("arg") && name[3..].chars().all(|ch| ch.is_ascii_digit()))
            })
            .expect("main has a declared local or parameter");
        let renamed = "renamed_local";
        assert!(!text.contains(renamed), "{text}");

        session
            .execute(recraft_core::Command::RenameLocalVar {
                func: main,
                original: original.clone(),
                name: Some(renamed.to_owned()),
            })
            .unwrap();
        assert_eq!(
            session.local_var_names(main).unwrap().get(&original),
            Some(&renamed.to_owned()),
            "the command stored the alias for {original}"
        );
        let l2 = pseudocode_l2(&session, main).unwrap().text();
        assert!(
            l2.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                .any(|token| token == renamed),
            "the alias for {original:?} is printed in L2:\n{l2}"
        );
        assert!(
            !l2.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                .any(|token| token == original),
            "the generated name {original} is gone from L2:\n{l2}"
        );
        let l1 = pseudocode_l1(&session, main).unwrap().text();
        assert!(
            !l1.contains(renamed),
            "L1 stays the register-level golden form:\n{l1}"
        );

        session
            .execute(recraft_core::Command::RenameLocalVar {
                func: main,
                original: original.clone(),
                name: None,
            })
            .unwrap();
        assert_eq!(pseudocode_l2(&session, main).unwrap().text(), text);
        assert!(
            session
                .execute(recraft_core::Command::RenameLocalVar {
                    func: main,
                    original: original.clone(),
                    name: Some("v9".to_owned()),
                })
                .is_err(),
            "a generated-looking local name is refused"
        );
    }

    /// Unicode variable aliases (typed through the UI's IME) render in L2 for both
    /// recovered locals and stack slots, can be renamed again, and clear cleanly.
    #[test]
    fn chinese_variable_aliases_render_in_l2_and_restore() {
        let Some((mut session, _dir)) = real_crackme_elf() else {
            return;
        };
        let main = session
            .functions()
            .unwrap()
            .into_iter()
            .find(|function| session.name_at(function.start).unwrap().as_deref() == Some("main"))
            .expect("main is in .symtab")
            .start;
        let has_token = |text: &str, name: &str| {
            text.split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
                .any(|token| token == name)
        };
        let pseudo = pseudocode_l2(&session, main).unwrap();
        let text = pseudo.text();
        let original = crate::declared_locals(&pseudo.lines)
            .into_iter()
            .find(|name| {
                (name.starts_with('v') && name[1..].chars().all(|ch| ch.is_ascii_digit()))
                    || (name.starts_with("arg") && name[3..].chars().all(|ch| ch.is_ascii_digit()))
            })
            .expect("main has a declared local or parameter");

        session
            .execute(recraft_core::Command::RenameLocalVar {
                func: main,
                original: original.clone(),
                name: Some("计数值".to_owned()),
            })
            .unwrap();
        let l2 = pseudocode_l2(&session, main).unwrap().text();
        assert!(has_token(&l2, "计数值"), "{l2}");
        assert!(!has_token(&l2, &original), "{l2}");

        // Renaming the displayed Chinese alias updates the same underlying alias.
        session
            .execute(recraft_core::Command::RenameLocalVar {
                func: main,
                original: original.clone(),
                name: Some("总数2".to_owned()),
            })
            .unwrap();
        let l2 = pseudocode_l2(&session, main).unwrap().text();
        assert!(has_token(&l2, "总数2"), "{l2}");
        assert!(!has_token(&l2, "计数值"), "{l2}");
        session
            .execute(recraft_core::Command::RenameLocalVar {
                func: main,
                original: original.clone(),
                name: None,
            })
            .unwrap();
        assert_eq!(pseudocode_l2(&session, main).unwrap().text(), text);

        if let Some((offset, slot)) = first_stack_slot(&text) {
            session
                .execute(recraft_core::Command::RenameVar {
                    func: main,
                    offset,
                    name: Some("缓冲区".to_owned()),
                })
                .unwrap();
            let l2 = pseudocode_l2(&session, main).unwrap().text();
            assert!(has_token(&l2, "缓冲区"), "{l2}");
            assert!(!has_token(&l2, &slot), "{l2}");
            session
                .execute(recraft_core::Command::RenameVar {
                    func: main,
                    offset,
                    name: None,
                })
                .unwrap();
            assert_eq!(pseudocode_l2(&session, main).unwrap().text(), text);
        }
    }

    /// Find the first stack-slot token (`var_20` / `var_n8`) in rendered pseudo-C.
    fn first_stack_slot(text: &str) -> Option<(i64, String)> {
        for token in text.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_')) {
            if let Some(hex) = token.strip_prefix("var_n") {
                if let Ok(value) = i64::from_str_radix(hex, 16) {
                    return Some((-value, token.to_owned()));
                }
            } else if let Some(hex) = token.strip_prefix("var_")
                && let Ok(value) = i64::from_str_radix(hex, 16)
            {
                return Some((value, token.to_owned()));
            }
        }
        None
    }

    #[test]
    fn the_real_crackme_elf_keeps_optional_snapshots() {
        let Some((mut session, _dir)) = real_crackme_elf() else {
            return;
        };
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden/crackme-elf");
        if !dir.exists() {
            eprintln!("skipping: no local ELF crackme snapshots; run build-linux.sh --snapshots");
            return;
        }
        let report = check_golden(&mut session, &dir).unwrap();
        assert!(report.mismatched.is_empty(), "{:?}", report.mismatched);
        assert!(report.missing.is_empty(), "{:?}", report.missing);
    }

    /// The ELF `main` reads like its source: a string literal is spelled at its call site and
    /// the stack-protector bookkeeping is not pseudo-C. The remaining `goto`s are the
    /// multi-entry loop gap tracked in `docs/NEXT.md` §1, not a literal-rendering problem.
    #[test]
    fn the_real_crackme_elf_main_reads_like_its_source() {
        let Some((session, _dir)) = real_crackme_elf() else {
            return;
        };
        let main = session
            .functions()
            .unwrap()
            .into_iter()
            .find(|function| session.name_at(function.start).unwrap().as_deref() == Some("main"))
            .expect("main is in .symtab")
            .start;
        let text = pseudocode_l2(&session, main).unwrap().text();
        assert!(
            !text.contains("fs:[0x28]"),
            "the stack guard is bookkeeping:\n{text}"
        );
        assert!(text.contains("strpbrk(&var_0, \"\\r\\n\")"), "{text}");
        assert!(text.contains("__printf_chk(2, \"Enter flag: \")"), "{text}");
        assert!(text.contains("return 0;"), "{text}");
        assert!(!text.contains("return eax;"), "{text}");
    }

    #[test]
    fn the_32bit_corpus_passes_every_output_invariant() {
        let Some((mut session, _dir)) = corpus_for("x86") else {
            return;
        };
        assert!(!session.image().is_64);
        let report = lint(&mut session, usize::MAX, LintLevel::Both).unwrap();
        assert!(report.findings.is_empty(), "{:?}", report.findings);
        assert_eq!(report.affected(), 0);
    }
    #[test]
    fn exporting_only_unstructured_skips_a_fully_structured_sample() {
        let Some((mut session, _dir)) = corpus_for("x64") else {
            return;
        };
        let out = std::env::temp_dir().join(format!("recraft-hard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        let written = export_pseudocode(&mut session, &out, 0, true).expect("export");
        assert_eq!(written, 0, "the x64 corpus is fully structured");
        let files: Vec<_> = std::fs::read_dir(&out)
            .expect("read dir")
            .map(|entry| entry.expect("entry").file_name().into_string().unwrap())
            .collect();
        assert_eq!(files, vec!["index.tsv".to_owned()]);
        let index = std::fs::read_to_string(out.join("index.tsv")).expect("index");
        assert_eq!(index.lines().count(), 1, "only the header");
        std::fs::remove_dir_all(&out).expect("clean up");
    }

    #[test]
    fn the_histogram_counts_functions_by_fallback_jumps() {
        let Some((mut session, _dir)) = corpus_for("x64") else {
            return;
        };
        let report = measure(&mut session, 0).expect("measure");
        let histogram = report.fallback_histogram();
        let counted: usize = histogram.values().sum();
        assert_eq!(counted, report.total());
        // A structured function contributes to the "0 jumps" bucket.
        assert_eq!(histogram.get(&0).copied().unwrap_or(0), report.structured());
    }

    #[test]
    fn a_zero_limit_measures_every_function() {
        let Some((mut session, _dir)) = corpus_for("x64") else {
            return;
        };
        let all = measure(&mut session, 0).expect("measure all");
        let capped = measure(&mut session, 5).expect("measure five");
        assert!(all.total() > capped.total());
        assert_eq!(capped.total(), 5);
        assert_eq!(capped.skipped, all.total() - 5);
    }

    #[test]
    fn checking_a_directory_without_snapshots_reports_them_all_missing() {
        let Some((mut session, _dir)) = corpus_for("x64") else {
            return;
        };
        let empty = std::env::temp_dir().join(format!("recraft-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&empty);
        std::fs::create_dir_all(&empty).expect("create dir");
        let report = check_golden_limited(&mut session, &empty, usize::MAX).expect("check");
        assert!(report.mismatched.is_empty());
        assert_eq!(report.missing.len(), report.checked);
        std::fs::remove_dir_all(&empty).expect("clean up");
    }

    #[test]
    fn exporting_pseudocode_writes_one_l2_file_per_function() {
        let Some((mut session, _dir)) = corpus_for("x64") else {
            return;
        };
        let out = std::env::temp_dir().join(format!("recraft-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        let written = export_pseudocode(&mut session, &out, 0, false).expect("export");
        assert!(written >= 30, "only {written} functions exported");
        let files: Vec<_> = std::fs::read_dir(&out)
            .expect("read dir")
            .map(|entry| entry.expect("entry").path())
            .collect();
        // One file per function plus the index.
        assert_eq!(files.len(), written + 1);
        let index = std::fs::read_to_string(out.join("index.tsv")).expect("index");
        assert_eq!(index.lines().count(), written + 1, "index rows");
        let l2 = files
            .iter()
            .filter(|path| {
                std::fs::read_to_string(path)
                    .map(|text| text.contains("// L2 structure recovery"))
                    .unwrap_or(false)
            })
            .count();
        assert_eq!(l2, written, "exported text is not the L2 rendering");
        std::fs::remove_dir_all(&out).expect("clean up");
    }

    #[test]
    fn the_corpus_keeps_its_structured_rate_and_coverage() {
        // A structured-rate regression would not show up in the text snapshots (they store the L1
        // shape), so the measurement itself is fenced here.
        for bits in ["x64", "x86"] {
            let Some((mut session, _dir)) = corpus_for(bits) else {
                continue;
            };
            let report = measure(&mut session, usize::MAX).unwrap();
            assert_eq!(
                report.structured(),
                report.total(),
                "{bits}: {} of {} functions structured",
                report.structured(),
                report.total()
            );
            // The corpus is rebuilt with whatever MSVC the machine has, so its instruction mix —
            // and therefore this number — drifts between toolchains: the 2026-11-05 build measured
            // 97.4% (x64) / 97.6% (x86), the 2026-11-08 CI build 97.0%. A 0.96 floor still catches
            // a real semantic regression (DESIGN §7.4 asks for 95%) without failing on a compiler
            // update. The measured value is printed so CI logs show the drift.
            let coverage = report.coverage();
            println!(
                "{bits}: {} functions, coverage {coverage:.3}",
                report.total()
            );
            assert!(coverage >= 0.96, "{bits}: coverage {coverage:.3}");
            assert!(
                report.total() >= 30,
                "{bits}: only {} functions",
                report.total()
            );
        }
    }
    #[test]
    fn the_corpus_passes_every_output_invariant() {
        let Some((mut session, _dir)) = corpus() else {
            return;
        };
        let report = lint(&mut session, usize::MAX, LintLevel::Both).unwrap();
        assert!(report.findings.is_empty(), "{:?}", report.findings);
        assert_eq!(report.affected(), 0);
        assert_eq!(report.checked, report.functions * 2);
    }

    /// The Linux ELF corpus, built by `corpus/build-linux.sh`. Like every other corpus
    /// binary it is a build product, so a clean checkout skips these tests.
    fn linux_corpus_file(file: &str) -> Option<(Session, tempfile::TempDir)> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/linux")
            .join(file);
        let bytes = std::fs::read(path).ok()?;
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("linux-corpus.rcraft");
        let mut session = Session::create(&project, &bytes, &mut |_, _| {}, &|| false).unwrap();
        let result = analyze(&mut session).unwrap();
        persist(&mut session, &result).unwrap();
        Some((session, dir))
    }

    fn linux_corpus(stripped: bool) -> Option<(Session, tempfile::TempDir)> {
        let name = if stripped {
            "libcorpus-stripped.so"
        } else {
            "libcorpus.so"
        };
        linux_corpus_file(name)
    }

    #[test]
    fn the_linux_corpus_passes_every_output_invariant() {
        let Some((mut session, _dir)) = linux_corpus(false) else {
            return;
        };
        let report = lint(&mut session, usize::MAX, LintLevel::Both).unwrap();
        assert!(report.findings.is_empty(), "{:?}", report.findings);
        assert!(
            report.functions >= 25,
            "the ELF corpus should expose at least 25 functions, found {}",
            report.functions
        );
    }

    #[test]
    fn the_stripped_linux_corpus_is_discovered_from_eh_frame() {
        let Some((session, _dir)) = linux_corpus(true) else {
            return;
        };
        let functions = session.functions().unwrap();
        // No `.symtab`: every function here comes from `.eh_frame` FDEs.
        assert!(
            functions.len() >= 20,
            "only {} functions found in the stripped object",
            functions.len()
        );
    }

    #[test]
    fn the_linux_corpus_keeps_its_snapshots() {
        let Some((mut session, _dir)) = linux_corpus(false) else {
            return;
        };
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden/elf");
        if !dir.exists() {
            eprintln!("skipping: no committed ELF snapshots yet");
            return;
        }
        let report = check_golden(&mut session, &dir).unwrap();
        assert!(report.mismatched.is_empty(), "{:?}", report.mismatched);
        assert!(report.missing.is_empty(), "{:?}", report.missing);
    }

    #[test]
    fn the_debug_elf_corpus_carries_a_line_table() {
        let Some((session, _dir)) = linux_corpus_file("libcorpus-debug.so") else {
            return;
        };
        let lines = &session.image().debug_lines;
        assert!(!lines.is_empty(), "the -g build should carry .debug_line");
        assert!(
            lines.iter().any(|row| row.file.contains("functions.c")),
            "line table should point at functions.c, first row: {:?}",
            lines.first()
        );
        assert!(
            lines.iter().any(|row| row.line > 1),
            "line numbers never advanced past line 1"
        );
    }

    #[test]
    fn the_cpp_elf_corpus_demangles_itanium_names() {
        let Some((mut session, _dir)) = linux_corpus_file("libcorpus-cpp.so") else {
            return;
        };
        let functions = session.functions().unwrap();
        let mut demangled = 0;
        for function in &functions {
            if let Some(name) = session.name_at(function.start).unwrap()
                && name.contains("recraft::")
            {
                demangled += 1;
            }
        }
        assert!(
            demangled >= 3,
            "expected demangled Itanium names, got {demangled} of {} functions",
            functions.len()
        );
        let report = lint(&mut session, usize::MAX, LintLevel::Both).unwrap();
        assert!(report.findings.is_empty(), "{:?}", report.findings);
    }

    /// The Rust `cdylib` keeps `.symtab`, so its legacy `_ZN…` names must arrive as
    /// `corpus_rust::…` with the per-crate hash suffix dropped, and the std-heavy
    /// image must still satisfy every output invariant.
    #[test]
    fn the_rust_elf_corpus_demangles_legacy_names() {
        let Some((mut session, _dir)) = linux_corpus_file("libcorpus-rust.so") else {
            return;
        };
        let functions = session.functions().unwrap();
        let mut demangled = 0;
        for function in &functions {
            let Some(name) = session.name_at(function.start).unwrap() else {
                continue;
            };
            if !name.contains("corpus_rust::") {
                continue;
            }
            demangled += 1;
            if let Some((_, hash)) = name.rsplit_once("::h") {
                assert!(
                    !(hash.len() == 16 && hash.chars().all(|c| c.is_ascii_hexdigit())),
                    "the legacy hash suffix survived demangling: {name}"
                );
            }
        }
        assert!(
            demangled >= 5,
            "expected demangled Rust names, got {demangled} of {} functions",
            functions.len()
        );
        let report = lint(&mut session, usize::MAX, LintLevel::Both).unwrap();
        assert!(report.findings.is_empty(), "{:?}", report.findings);
    }

    #[test]
    fn the_cpp_elf_corpus_keeps_its_snapshots() {
        let Some((mut session, _dir)) = linux_corpus_file("libcorpus-cpp.so") else {
            return;
        };
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden/elf-cpp");
        if !dir.exists() {
            eprintln!("skipping: no committed C++ ELF snapshots yet");
            return;
        }
        let report = check_golden(&mut session, &dir).unwrap();
        assert!(report.mismatched.is_empty(), "{:?}", report.mismatched);
        assert!(report.missing.is_empty(), "{:?}", report.missing);
    }
    #[test]
    fn lint_catches_each_invariant_violation() {
        let kinds = |text: &str| -> Vec<LintKind> {
            lint_text(text).into_iter().map(|(kind, _)| kind).collect()
        };
        // A clean function reports nothing.
        assert!(kinds("int32 sub_1(int64 arg1) {\n    return arg1;\n}\n").is_empty());
        // A jump without a label.
        assert!(
            kinds("int32 sub_1(int64 arg1) {\n    goto loc_10;\n}\n")
                .contains(&LintKind::GotoWithoutLabel)
        );
        // The same label twice.
        assert!(
            kinds("int32 sub_1(int64 arg1) {\n    loc_10:\n    loc_10:\n}\n")
                .contains(&LintKind::DuplicateLabel)
        );
        // Unbalanced braces.
        assert!(
            kinds("int32 sub_1(int64 arg1) {\n    if (arg1) {\n}\n")
                .contains(&LintKind::UnbalancedBraces)
        );
        // A conditionless branch.
        assert!(
            kinds("int32 sub_1(int64 arg1) {\n    if () {\n    }\n}\n")
                .contains(&LintKind::EmptyCondition)
        );
        // An argument the signature does not declare.
        assert!(
            kinds("int32 sub_1(int64 arg1) {\n    return arg2;\n}\n")
                .contains(&LintKind::UndeclaredArgument)
        );
        // A label above the signature.
        assert!(
            kinds("loc_10:\nint32 sub_1(int64 arg1) {\n}\n")
                .contains(&LintKind::LabelAboveSignature)
        );
        // A `case` label that escaped its switch body.
        assert!(
            kinds(
                "int32 sub_1(int32 arg1) {\n    switch (arg1) {\n        case 0x1: {\n        break;\n        }\n    case 0x2: {\n        break;\n    }\n    }\n}\n"
            )
            .contains(&LintKind::MisplacedCaseLabel)
        );
        // The same switch with both labels one level inside is clean.
        assert!(
            kinds(
                "int32 sub_1(int32 arg1) {\n    switch (arg1) {\n        case 0x1: {\n            break;\n        }\n        default: {\n            break;\n        }\n    }\n}\n"
            )
            .is_empty()
        );
        // A nested switch judges its labels against its own column.
        assert!(
            kinds(
                "int32 sub_1(int32 arg1) {\n    switch (arg1) {\n        case 0x1: {\n            switch (arg1) {\n                case 0x2: {\n                    break;\n                }\n            }\n            break;\n        }\n    }\n}\n"
            )
            .is_empty()
        );
    }
    #[test]
    fn raw_register_leaks_are_advisory_but_reported() {
        let text = concat!(
            "int32 sub_1(void) {\n",
            "    eax = 1;\n",
            "    rax_count = 2;\n",
            "    log(\"edx\"); // rbx\n",
            "    __asm(\"mov ecx, 1\");\n",
            "    return 0;\n",
            "}\n",
        );
        let warnings = raw_register_warnings(text);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0].0, LintKind::RawRegisterIdentifier);
        assert!(warnings[0].1.contains("eax"), "{warnings:?}");
        assert!(!warnings[0].1.contains("edx"), "{warnings:?}");
        assert!(!warnings[0].1.contains("rbx"), "{warnings:?}");
        assert!(!warnings[0].1.contains("ecx"), "{warnings:?}");
        assert!(!warnings[0].1.contains("rax_count"), "{warnings:?}");

        // The invariant lint itself stays clean: the warning is advisory, not a broken
        // structural contract, and must not fail the existing `lint` exit status.
        assert!(lint_text(text).is_empty());
        assert_eq!(
            raw_register_warnings("int32 f(void) { r8d = r15b; }").len(),
            1
        );
        assert_eq!(
            raw_register_warnings("int32 f(void) { xmm3 = 0; zmm32 = 0; }").len(),
            1
        );
    }
    #[test]
    fn long_names_are_shortened_for_snapshots() {
        let stem = sanitise_stem(
            Some(
                "internal/abi.(*RegArgs).SomeVeryLongMethodNameThatKeepsGoingAndGoingAndGoingAndGoingPastTheLimit",
            ),
            Address::new(0x140001000),
        );
        assert!(stem.len() <= MAX_STEM, "{stem}");
        assert!(!stem.contains('/'), "{stem}");
        assert!(!stem.contains('('), "{stem}");
    }
    #[test]
    fn normalisation_replaces_addresses() {
        assert_eq!(
            normalise_line("if (x) goto loc_140001234;"),
            "if (x) goto loc_ADDR;"
        );
        assert_eq!(
            normalise_line("*(u64*)((rsp + 0x28)) = 0x140001000;"),
            "*(u64*)((rsp + 0xADDR)) = 0xADDR;"
        );
    }

    #[test]
    fn golden_roundtrip_and_regression_detection() {
        let Some((mut session, _dir)) = corpus() else {
            return;
        };
        let golden = tempfile::tempdir().unwrap();
        let written = write_golden(&mut session, golden.path()).unwrap();
        assert_eq!(written, session.functions().unwrap().len());
        let report = check_golden(&mut session, golden.path()).unwrap();
        assert!(report.ok(), "roundtrip mismatch: {:?}", report.mismatched);

        let first = std::fs::read_dir(golden.path())
            .unwrap()
            .next()
            .expect("snapshot file")
            .unwrap()
            .path();
        let mut text = std::fs::read_to_string(&first).unwrap();
        text.push_str("// tampered\n");
        std::fs::write(&first, text).unwrap();
        let report = check_golden(&mut session, golden.path()).unwrap();
        assert!(!report.ok(), "tampering was not detected");
    }
}
