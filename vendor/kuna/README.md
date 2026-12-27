# Vendored Kuna SLEIGH runtime

This directory contains the SLEIGH decode runtime that ReCraft uses for AArch64
instruction decoding, vendored from [Noelo-Lab/kuna](https://github.com/Noelo-Lab/kuna)
at commit `5e8f99d69ea16ba9064c5769cb9459dafd8e8de0` (2026-12-25, release v1.1025).

- `crates/kuna-base`, `crates/kuna-num`, `crates/kuna-sleigh`: `src/` only. These are
  Apache-2.0 code (`LICENSE`, `NOTICE`); the original per-file content is unmodified.
- `specs/Ghidra/Processors/AARCH64`: the AArch64 SLEIGH specifications vendored by Kuna
  from Ghidra 12.1.2, plus a compiled `data/languages/AARCH64.sla` generated with Kuna
  v1.1025's Rust `slacomp` (`kuna specs`).
- `specs/Ghidra/Processors/x86`: **x86 spike only** — the Ghidra 12.1.2 x86 SLEIGH
  specifications and compiled `data/languages/x86-64.sla` (511,457 bytes, from
  `kuna specs x86-64.slaspec`) and `data/languages/x86.sla` (457,364 bytes, from
  `kuna specs x86.slaspec`) with Kuna v1.1025. The compiler prints several warnings
  (NOP constructors, pc-relative-simm table, unused temporaries; exit 0). This spec is
  not wired into ReCraft's default decoder; `crates/recraft-decode/tests/x86_kuna_probe.rs`
  loads it directly and shadows iced-x86 over the decodable 1,408-byte prefix of
  `corpus.exe`'s `.text` (596 instructions: lengths, flow class and direct branch
  targets agree; raw p-code was also produced for every measured instruction).
  `crates/recraft-decode/src/x86_kuna.rs` holds the experimental neutral adapter;
  see `docs/X86-KUNA-SPIKE.md` for field and timing
  results. The opt-in `RECRAFT_X86_BACKEND=kuna` switch uses it for x86/x64
  listing, neutral decoding, lifter and CFG; some x86 heuristics still use iced
  instructions. To
  decode x86-64 rather than 16-bit/compatibility mode, apply the
  `x86-64.pspec` defaults: `longMode=1`, `addrsize=2`, `opsize=1`, `rexprefix=0`
  (`Sleigh::set_context_default`). For 32-bit x86, `x86.sla` uses the `x86.pspec`
  defaults `addrsize=1`, `opsize=1`.

Local changes are limited to packaging: the three crates live in this standalone
workspace, their manifests point at it instead of the Kuna workspace, and the upstream
test targets are omitted. Two warnings in `kuna-sleigh` are silenced by deleting an
unused import and by reading a dead assignment. The SLEIGH compiler and the rest of
Kuna are not included.

ReCraft consumes these crates through path dependencies in `recraft-decode`. Alongside
the rest of ReCraft they are distributed under AGPL-3.0-only; the vendored files remain
Apache-2.0 and retain their upstream notices. See the repository `NOTICE.md` as well.
